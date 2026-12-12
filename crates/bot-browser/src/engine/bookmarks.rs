//! Persistent, sync-ready browser bookmark store (`browser-bookmarks.json`) with LWW tombstones.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_BOOKMARKS: usize = 5_000;
const MAX_TITLE_CHARS: usize = 512;
const MAX_URL_LEN: usize = 4_096;
const MAX_FOLDER_CHARS: usize = 128;
const TOMBSTONE_TTL_MS: i64 = 90 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBookmark {
    pub id: String,
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub deleted: bool,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn sanitize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return None;
    }
    browser_policy::destination_origin(trimmed)?;
    Some(trimmed.to_owned())
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

fn normalized_url_key(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

#[derive(Clone, Debug, Default)]
pub struct BookmarkStore {
    items: Vec<BrowserBookmark>,
    storage_path: Option<PathBuf>,
}

impl BookmarkStore {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let p = path.as_ref().to_path_buf();
        let mut items = std::fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<BrowserBookmark>>(&raw).ok())
            .unwrap_or_default();
        items.retain(|b| sanitize_url(&b.url).is_some() && !b.id.trim().is_empty());
        Self {
            items,
            storage_path: Some(p),
        }
    }

    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Returns all active (non-deleted) bookmarks ordered newest-first.
    pub fn list(&self) -> Vec<BrowserBookmark> {
        let mut active: Vec<BrowserBookmark> = self
            .items
            .iter()
            .filter(|b| !b.deleted)
            .cloned()
            .collect();
        active.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| a.title.cmp(&b.title))
        });
        active
    }

    /// Exports all records including recent tombstones for cross-device LWW sync.
    pub fn export_all_for_sync(&self) -> Vec<BrowserBookmark> {
        let cutoff = now_ms().saturating_sub(TOMBSTONE_TTL_MS);
        let mut out: Vec<BrowserBookmark> = self
            .items
            .iter()
            .filter(|b| !b.deleted || b.updated_at_ms >= cutoff)
            .cloned()
            .collect();
        out.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        out.truncate(MAX_BOOKMARKS);
        out
    }

    pub fn count(&self) -> usize {
        self.items.iter().filter(|b| !b.deleted).count()
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        let Some(clean) = sanitize_url(url) else {
            return false;
        };
        let key = normalized_url_key(&clean);
        self.items
            .iter()
            .any(|b| !b.deleted && normalized_url_key(&b.url) == key)
    }

    pub fn find_by_url(&self, url: &str) -> Option<BrowserBookmark> {
        let clean = sanitize_url(url)?;
        let key = normalized_url_key(&clean);
        self.items
            .iter()
            .find(|b| !b.deleted && normalized_url_key(&b.url) == key)
            .cloned()
    }

    /// Adds or updates a bookmark for `url`. Returns the saved bookmark or `None` for non-http(s) URLs.
    pub fn upsert(
        &mut self,
        url: &str,
        title: &str,
        folder: &str,
        favicon: Option<&str>,
    ) -> Option<BrowserBookmark> {
        let clean_url = sanitize_url(url)?;
        let key = normalized_url_key(&clean_url);
        let ts = now_ms();
        let clean_title = {
            let t = truncate_chars(title, MAX_TITLE_CHARS);
            if t.is_empty() {
                crate::engine::address::bare_url(&clean_url)
            } else {
                t
            }
        };
        let clean_folder = truncate_chars(folder, MAX_FOLDER_CHARS);
        let clean_favicon = favicon
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= MAX_URL_LEN)
            .map(ToOwned::to_owned);

        if let Some(existing) = self
            .items
            .iter_mut()
            .find(|b| normalized_url_key(&b.url) == key)
        {
            existing.url = clean_url;
            existing.title = clean_title;
            existing.folder = clean_folder;
            if clean_favicon.is_some() {
                existing.favicon = clean_favicon;
            }
            existing.deleted = false;
            existing.updated_at_ms = ts.max(existing.updated_at_ms.saturating_add(1));
            let saved = existing.clone();
            self.flush();
            return Some(saved);
        }

        let created = BrowserBookmark {
            id: format!("bm_{}", Uuid::new_v4().simple()),
            url: clean_url,
            title: clean_title,
            folder: clean_folder,
            favicon: clean_favicon,
            created_at_ms: ts,
            updated_at_ms: ts,
            deleted: false,
        };
        self.items.push(created.clone());
        self.prune_overflow();
        self.flush();
        Some(created)
    }

    /// Toggles bookmark state for `url`. Returns `(is_now_bookmarked, bookmark)` when URL is valid.
    pub fn toggle(
        &mut self,
        url: &str,
        title: &str,
        favicon: Option<&str>,
    ) -> Option<(bool, BrowserBookmark)> {
        let clean_url = sanitize_url(url)?;
        let key = normalized_url_key(&clean_url);
        if let Some(existing) = self
            .items
            .iter_mut()
            .find(|b| !b.deleted && normalized_url_key(&b.url) == key)
        {
            existing.deleted = true;
            existing.updated_at_ms = now_ms().max(existing.updated_at_ms.saturating_add(1));
            let removed = existing.clone();
            self.flush();
            return Some((false, removed));
        }
        let saved = self.upsert(&clean_url, title, "", favicon)?;
        Some((true, saved))
    }

    pub fn remove_by_url(&mut self, url: &str) -> bool {
        let Some(clean_url) = sanitize_url(url) else {
            return false;
        };
        let key = normalized_url_key(&clean_url);
        let ts = now_ms();
        let mut changed = false;
        for b in &mut self.items {
            if !b.deleted && normalized_url_key(&b.url) == key {
                b.deleted = true;
                b.updated_at_ms = ts.max(b.updated_at_ms.saturating_add(1));
                changed = true;
            }
        }
        if changed {
            self.flush();
        }
        changed
    }

    pub fn remove_by_id(&mut self, id: &str) -> bool {
        let target = id.trim();
        let ts = now_ms();
        let mut changed = false;
        for b in &mut self.items {
            if !b.deleted && b.id == target {
                b.deleted = true;
                b.updated_at_ms = ts.max(b.updated_at_ms.saturating_add(1));
                changed = true;
            }
        }
        if changed {
            self.flush();
        }
        changed
    }

    /// Merges remote bookmarks using deterministic LWW (`updated_at_ms`), deduplicating by both
    /// bookmark `id` and normalized URL. Returns the count of local changes applied.
    pub fn merge_from_sync(&mut self, remote: &[BrowserBookmark]) -> usize {
        let mut by_url: HashMap<String, BrowserBookmark> = HashMap::new();
        for local in &self.items {
            if sanitize_url(&local.url).is_none() || local.id.trim().is_empty() {
                continue;
            }
            let key = normalized_url_key(&local.url);
            by_url
                .entry(key)
                .and_modify(|cur| {
                    if local.updated_at_ms > cur.updated_at_ms {
                        *cur = local.clone();
                    }
                })
                .or_insert_with(|| local.clone());
        }

        let mut changed = 0usize;
        for inc in remote {
            let Some(clean_url) = sanitize_url(&inc.url) else {
                continue;
            };
            if inc.id.trim().is_empty() {
                continue;
            }
            let normalized = BrowserBookmark {
                id: inc.id.trim().to_owned(),
                url: clean_url,
                title: truncate_chars(&inc.title, MAX_TITLE_CHARS),
                folder: truncate_chars(&inc.folder, MAX_FOLDER_CHARS),
                favicon: inc
                    .favicon
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= MAX_URL_LEN)
                    .map(ToOwned::to_owned),
                created_at_ms: inc.created_at_ms,
                updated_at_ms: inc.updated_at_ms,
                deleted: inc.deleted,
            };
            let key = normalized_url_key(&normalized.url);
            match by_url.get_mut(&key) {
                Some(existing) => {
                    if normalized.updated_at_ms > existing.updated_at_ms
                        || (normalized.updated_at_ms == existing.updated_at_ms
                            && normalized.deleted
                            && !existing.deleted)
                    {
                        if *existing != normalized {
                            *existing = normalized;
                            changed += 1;
                        }
                    }
                }
                None => {
                    by_url.insert(key, normalized);
                    changed += 1;
                }
            }
        }

        let cutoff = now_ms().saturating_sub(TOMBSTONE_TTL_MS);
        let mut merged: Vec<BrowserBookmark> = by_url
            .into_values()
            .filter(|b| !b.deleted || b.updated_at_ms >= cutoff)
            .collect();
        merged.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        merged.truncate(MAX_BOOKMARKS);

        if changed > 0 || merged.len() != self.items.len() {
            self.items = merged;
            self.flush();
        }
        changed
    }

    fn prune_overflow(&mut self) {
        if self.items.len() <= MAX_BOOKMARKS {
            return;
        }
        let cutoff = now_ms().saturating_sub(TOMBSTONE_TTL_MS);
        self.items.retain(|b| !b.deleted || b.updated_at_ms >= cutoff);
        self.items.sort_by(|a, b| {
            a.deleted
                .cmp(&b.deleted)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
        });
        self.items.truncate(MAX_BOOKMARKS);
    }

    fn flush(&self) {
        let Some(ref path) = self.storage_path else {
            return;
        };
        if let Ok(json) = serde_json::to_string(&self.items) {
            let _ = crate::engine::write_bytes_atomic(path, json.as_bytes());
        }
    }
}
