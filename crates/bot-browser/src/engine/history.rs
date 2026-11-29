//! Persistent SQLite browsing history and frecency omnibox search matching OpenCode (`history/`).
//!
//! - Stores at most `MAX_PAGES` (`50_000`) `http(s)` web pages in `history.sqlite` with
//!   `PRAGMA secure_delete = ON`.
//! - Never records `file:`, `about:`, `data:`, credentialed URLs, or private contexts.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

use crate::engine::address::bare_url;

pub const MAX_PAGES: usize = 50_000;
pub const MAX_TITLE_LENGTH: usize = 512;
pub const MAX_URL_LENGTH: usize = 4_096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryVisit {
    pub url: String,
    pub title: String,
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
             CREATE TABLE IF NOT EXISTS pages (
                 url TEXT PRIMARY KEY,
                 bare TEXT NOT NULL,
                 title TEXT NOT NULL,
                 favicon TEXT,
                 visit_count INTEGER NOT NULL DEFAULT 1,
                 last_visited_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_pages_last_visited ON pages(last_visited_ms DESC);",
        )
        .map_err(|e| e.to_string())
    }

    pub fn record(&self, url: &str, title: &str, favicon: Option<&str>) {
        let Some(clean_url) = canonical_recordable_url(url) else {
            return;
        };
        let clean_title = truncate_chars(title.trim(), MAX_TITLE_LENGTH);
        let bare = bare_url(&clean_url);
        let ts = now_ms();
        let _ = self.conn.execute(
            "INSERT INTO pages (url, bare, title, favicon, visit_count, last_visited_ms)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(url) DO UPDATE SET
                 title = CASE WHEN length(excluded.title) > 0 THEN excluded.title ELSE pages.title END,
                 favicon = COALESCE(excluded.favicon, pages.favicon),
                 visit_count = pages.visit_count + 1,
                 last_visited_ms = excluded.last_visited_ms",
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
        let mut stmt = match self.conn.prepare(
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
        self.conn
            .execute("DELETE FROM pages WHERE url = ?1", params![url.trim()])
            .map(|n| n > 0)
            .unwrap_or(false)
    }

    pub fn clear_all(&self) -> bool {
        self.conn.execute("DELETE FROM pages", []).is_ok()
    }

    pub fn count(&self) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM pages", [], |r| r.get::<_, i64>(0))
            .map(|c| c.max(0) as usize)
            .unwrap_or(0)
    }
}
