//! Persistent SQLite browsing history and frecency omnibox search matching OpenCode (`history/`).
//!
//! - Stores at most `MAX_PAGES` (`50_000`) `http(s)` web pages in `history.sqlite` with
//!   `PRAGMA secure_delete = ON`.
//! - Never records `file:`, `about:`, `data:`, credentialed URLs, or private contexts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::engine::address::bare_url;

pub const MAX_PAGES: usize = 50_000;
pub const MAX_TITLE_LENGTH: usize = 512;
pub const MAX_URL_LENGTH: usize = 4_096;
const HISTORY_TOMBSTONE_TTL_MS: i64 = 90 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryVisit {
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    pub visit_count: u64,
    pub last_visited_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    pub text: String,
    pub matched: bool,
}

/// Splits `content` into highlighted spans matching case-insensitive query words (`history.highlight`).
pub fn highlight_matches(content: &str, query: &str) -> Vec<HighlightSpan> {
    let trimmed = query.trim();
    if trimmed.is_empty() || content.is_empty() {
        return vec![HighlightSpan {
            text: content.to_owned(),
            matched: false,
        }];
    }
    let terms: Vec<String> = trimmed
        .split_whitespace()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .collect();
    if terms.is_empty() {
        return vec![HighlightSpan {
            text: content.to_owned(),
            matched: false,
        }];
    }
    let lower_chars: Vec<char> = content.to_lowercase().chars().collect();
    let orig_chars: Vec<char> = content.chars().collect();
    if lower_chars.len() != orig_chars.len() {
        // Fallback for rare Unicode case-expansion length mismatch
        return vec![HighlightSpan {
            text: content.to_owned(),
            matched: false,
        }];
    }
    let mut flags = vec![false; orig_chars.len()];
    for term in &terms {
        let tchars: Vec<char> = term.chars().collect();
        if tchars.is_empty() || tchars.len() > lower_chars.len() {
            continue;
        }
        let mut i = 0;
        while i + tchars.len() <= lower_chars.len() {
            if lower_chars[i..i + tchars.len()] == tchars[..] {
                for f in &mut flags[i..i + tchars.len()] {
                    *f = true;
                }
                i += tchars.len();
            } else {
                i += 1;
            }
        }
    }
    let mut spans = Vec::new();
    let mut idx = 0;
    while idx < orig_chars.len() {
        let flag = flags[idx];
        let start = idx;
        while idx < orig_chars.len() && flags[idx] == flag {
            idx += 1;
        }
        spans.push(HighlightSpan {
            text: orig_chars[start..idx].iter().collect(),
            matched: flag,
        });
    }
    spans
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn canonical_recordable_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LENGTH {
        return None;
    }
    browser_policy::destination_origin(trimmed)?;
    Some(trimmed.to_owned())
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

pub struct HistoryStore {
    path: PathBuf,
    conn: Connection,
}

impl std::fmt::Debug for HistoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryStore")
            .field("path", &self.path)
            .finish()
    }
}

impl HistoryStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let p = path.as_ref().to_path_buf();
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let conn = Connection::open(&p).map_err(|e| e.to_string())?;
        Self::init_conn(&conn)?;
        Ok(Self { path: p, conn })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::init_conn(&conn)?;
        Ok(Self {
            path: PathBuf::from(":memory:"),
            conn,
        })
    }

    fn init_conn(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "PRAGMA secure_delete = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16384;
             CREATE TABLE IF NOT EXISTS pages (
                 url TEXT PRIMARY KEY,
                 bare TEXT NOT NULL,
                 title TEXT NOT NULL,
                 favicon TEXT,
                 visit_count INTEGER NOT NULL DEFAULT 1,
                 last_visited_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_pages_last_visited ON pages(last_visited_ms DESC);
             CREATE TABLE IF NOT EXISTS history_tombstones (
                 url TEXT PRIMARY KEY,
                 deleted_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS history_meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .map_err(|e| e.to_string())
    }

    pub fn record(&self, url: &str, title: &str, favicon: Option<&str>) {
        self.record_at(url, title, favicon, now_ms());
    }

    pub fn record_at(&self, url: &str, title: &str, favicon: Option<&str>, ts_ms: i64) {
        let Some(clean_url) = canonical_recordable_url(url) else {
            return;
        };
        let clean_title = truncate_chars(title.trim(), MAX_TITLE_LENGTH);
        let bare = bare_url(&clean_url);
        let ts = if ts_ms > 0 { ts_ms } else { now_ms() };
        let _ = self.conn.execute(
            "DELETE FROM history_tombstones WHERE url = ?1 AND deleted_at_ms <= ?2",
            params![clean_url, ts],
        );
        let _ = self.conn.execute(
            "INSERT INTO pages (url, bare, title, favicon, visit_count, last_visited_ms)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(url) DO UPDATE SET
                 title = CASE WHEN length(excluded.title) > 0 THEN excluded.title ELSE pages.title END,
                 favicon = COALESCE(excluded.favicon, pages.favicon),
                 visit_count = pages.visit_count + 1,
                 last_visited_ms = MAX(pages.last_visited_ms, excluded.last_visited_ms)",
            params![clean_url, bare, clean_title, favicon, ts],
        );
        // Bound history size cleanly
        let _ = self.conn.execute(
            "DELETE FROM pages WHERE url IN (
                SELECT url FROM pages ORDER BY last_visited_ms DESC LIMIT -1 OFFSET ?1
            )",
            params![MAX_PAGES as i64],
        );
    }

    pub fn recent(&self, limit: usize) -> Vec<HistoryVisit> {
        let mut stmt = match self.conn.prepare_cached(
            "SELECT url, title, favicon, visit_count, last_visited_ms
             FROM pages
             ORDER BY last_visited_ms DESC
             LIMIT ?1",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map(params![limit as i64], |r| {
            Ok(HistoryVisit {
                url: r.get(0)?,
                title: r.get(1)?,
                favicon: r.get(2)?,
                visit_count: r.get::<_, i64>(3)?.max(0) as u64,
                last_visited_ms: r.get(4)?,
            })
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.flatten().collect()
    }

    /// Frecency-ranked omnibox search matching all whitespace-separated query words in URL or title.
    pub fn search(&self, query: &str, limit: usize) -> Vec<HistoryVisit> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.recent(limit);
        }
        let terms: Vec<String> = trimmed
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase())
            .collect();
        if terms.is_empty() {
            return self.recent(limit);
        }
        let candidates = self.recent(500);
        let now = now_ms() as f64;
        let mut scored: Vec<(f64, HistoryVisit)> = candidates
            .into_iter()
            .filter_map(|visit| {
                let u_low = visit.url.to_lowercase();
                let b_low = bare_url(&visit.url).to_lowercase();
                let t_low = visit.title.to_lowercase();
                if !terms
                    .iter()
                    .all(|term| u_low.contains(term) || t_low.contains(term))
                {
                    return None;
                }
                let age_hours = ((now - visit.last_visited_ms as f64).max(0.0)) / 3_600_000.0;
                let recency = 1.0 / (1.0 + age_hours / 48.0);
                let freq = ((visit.visit_count as f64) + 1.0).ln();
                let prefix_bonus = if b_low.starts_with(&terms[0]) {
                    2.5
                } else if t_low.starts_with(&terms[0]) {
                    1.5
                } else {
                    0.0
                };
                let score = freq * recency + prefix_bonus;
                Some((score, visit))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.into_iter().take(limit).map(|(_, v)| v).collect()
    }

    pub fn forget(&self, url: &str) -> bool {
        let trimmed = url.trim();
        let ts = now_ms();
        let removed = self
            .conn
            .execute("DELETE FROM pages WHERE url = ?1", params![trimmed])
            .map(|n| n > 0)
            .unwrap_or(false);
        if let Some(clean) = canonical_recordable_url(trimmed) {
            let _ = self.conn.execute(
                "INSERT INTO history_tombstones (url, deleted_at_ms) VALUES (?1, ?2)
                 ON CONFLICT(url) DO UPDATE SET deleted_at_ms = MAX(history_tombstones.deleted_at_ms, excluded.deleted_at_ms)",
                params![clean, ts],
            );
        }
        removed
    }

    pub fn clear_all(&self) -> bool {
        let ts = now_ms();
        let ok = self.conn.execute("DELETE FROM pages", []).is_ok();
        let _ = self.conn.execute("DELETE FROM history_tombstones", []);
        let _ = self.set_cleared_before_ms(ts);
        ok
    }

    pub fn cleared_before_ms(&self) -> i64 {
        self.conn
            .query_row(
                "SELECT value FROM history_meta WHERE key = 'cleared_before_ms'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
    }

    fn set_cleared_before_ms(&self, ts_ms: i64) -> bool {
        let current = self.cleared_before_ms();
        let next = current.max(ts_ms);
        self.conn
            .execute(
                "INSERT INTO history_meta (key, value) VALUES ('cleared_before_ms', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![next.to_string()],
            )
            .is_ok()
    }

    pub fn tombstones(&self) -> BTreeMap<String, i64> {
        let cutoff = now_ms().saturating_sub(HISTORY_TOMBSTONE_TTL_MS);
        let mut out = BTreeMap::new();
        let Ok(mut stmt) = self.conn.prepare_cached(
            "SELECT url, deleted_at_ms FROM history_tombstones WHERE deleted_at_ms >= ?1",
        ) else {
            return out;
        };
        if let Ok(rows) = stmt.query_map(params![cutoff], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        }) {
            for (url, ts) in rows.flatten() {
                out.insert(url, ts);
            }
        }
        out
    }

    /// Exports recent history visits, tombstones, and clear watermark for cloud sync.
    pub fn export_for_sync(
        &self,
        max_entries: usize,
    ) -> (Vec<HistoryVisit>, BTreeMap<String, i64>, i64) {
        let visits = self.recent(max_entries.min(MAX_PAGES));
        let tombstones = self.tombstones();
        let cleared_before_ms = self.cleared_before_ms();
        (visits, tombstones, cleared_before_ms)
    }

    /// Merges remote history visits, tombstones, and `cleared_before_ms` watermark into SQLite.
    /// Returns the number of local rows inserted, updated, or deleted.
    pub fn merge_from_sync(
        &self,
        remote_visits: &[HistoryVisit],
        remote_tombstones: &BTreeMap<String, i64>,
        remote_cleared_before_ms: i64,
    ) -> usize {
        let mut changed = 0usize;
        let effective_cleared = self.cleared_before_ms().max(remote_cleared_before_ms);
        if effective_cleared > self.cleared_before_ms() {
            let _ = self.set_cleared_before_ms(effective_cleared);
        }
        if effective_cleared > 0 {
            if let Ok(n) = self.conn.execute(
                "DELETE FROM pages WHERE last_visited_ms <= ?1",
                params![effective_cleared],
            ) {
                changed += n;
            }
            let _ = self.conn.execute(
                "DELETE FROM history_tombstones WHERE deleted_at_ms <= ?1",
                params![effective_cleared],
            );
        }

        let mut merged_tombstones = self.tombstones();
        for (raw_url, &del_ms) in remote_tombstones {
            let Some(clean_url) = canonical_recordable_url(raw_url) else {
                continue;
            };
            if del_ms <= effective_cleared {
                continue;
            }
            let prev = merged_tombstones.get(&clean_url).copied().unwrap_or(0);
            if del_ms > prev {
                merged_tombstones.insert(clean_url.clone(), del_ms);
                let _ = self.conn.execute(
                    "INSERT INTO history_tombstones (url, deleted_at_ms) VALUES (?1, ?2)
                     ON CONFLICT(url) DO UPDATE SET deleted_at_ms = MAX(history_tombstones.deleted_at_ms, excluded.deleted_at_ms)",
                    params![clean_url, del_ms],
                );
            }
            if let Ok(n) = self.conn.execute(
                "DELETE FROM pages WHERE url = ?1 AND last_visited_ms <= ?2",
                params![clean_url, del_ms],
            ) {
                changed += n;
            }
        }

        for visit in remote_visits {
            let Some(clean_url) = canonical_recordable_url(&visit.url) else {
                continue;
            };
            if visit.last_visited_ms <= effective_cleared {
                continue;
            }
            if merged_tombstones
                .get(&clean_url)
                .is_some_and(|&del_ms| del_ms >= visit.last_visited_ms)
            {
                continue;
            }
            let clean_title = truncate_chars(visit.title.trim(), MAX_TITLE_LENGTH);
            let bare = bare_url(&clean_url);
            let existing: Option<(String, Option<String>, i64, i64)> = self
                .conn
                .query_row(
                    "SELECT title, favicon, visit_count, last_visited_ms FROM pages WHERE url = ?1",
                    params![clean_url],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .ok()
                .flatten();

            let remote_count = visit.visit_count.max(1) as i64;
            match existing {
                None => {
                    if self
                        .conn
                        .execute(
                            "INSERT INTO pages (url, bare, title, favicon, visit_count, last_visited_ms)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            params![
                                clean_url,
                                bare,
                                clean_title,
                                visit.favicon.as_deref(),
                                remote_count,
                                visit.last_visited_ms,
                            ],
                        )
                        .is_ok()
                    {
                        changed += 1;
                    }
                }
                Some((local_title, local_fav, local_count, local_ts)) => {
                    let next_count = local_count.max(remote_count);
                    let next_ts = local_ts.max(visit.last_visited_ms);
                    let next_title = if visit.last_visited_ms >= local_ts && !clean_title.is_empty()
                    {
                        clean_title
                    } else if local_title.is_empty() {
                        clean_title
                    } else {
                        local_title.clone()
                    };
                    let next_fav = if visit.last_visited_ms >= local_ts && visit.favicon.is_some() {
                        visit.favicon.clone()
                    } else {
                        local_fav.clone().or_else(|| visit.favicon.clone())
                    };
                    if next_count != local_count
                        || next_ts != local_ts
                        || next_title != local_title
                        || next_fav != local_fav
                    {
                        if self
                            .conn
                            .execute(
                                "UPDATE pages SET title = ?1, favicon = ?2, visit_count = ?3, last_visited_ms = ?4 WHERE url = ?5",
                                params![next_title, next_fav.as_deref(), next_count, next_ts, clean_url],
                            )
                            .is_ok()
                        {
                            changed += 1;
                        }
                    }
                }
            }
        }

        let _ = self.conn.execute(
            "DELETE FROM pages WHERE url IN (
                SELECT url FROM pages ORDER BY last_visited_ms DESC LIMIT -1 OFFSET ?1
            )",
            params![MAX_PAGES as i64],
        );
        changed
    }

    pub fn count(&self) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM pages", [], |r| r.get::<_, i64>(0))
            .map(|c| c.max(0) as usize)
            .unwrap_or(0)
    }
}
