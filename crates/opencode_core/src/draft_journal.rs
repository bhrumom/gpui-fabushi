//! Crash-safe composer draft journal with write-behind coalescing, hide/close
//! flush hooks, atomic `.tmp -> sync_all -> rename` snapshots, corrupt-tail
//! recovery, and POSIX owner-only `0600` storage hygiene (`OC-F07`).

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default write-behind coalescing interval in milliseconds.
pub const DEFAULT_COALESCE_MS: u64 = 250;

/// Lifecycle reason triggering a [`DraftJournal::flush_now`] persistence write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FlushReason {
    Hide,
    Close,
    Quit,
    SessionEnd,
    Explicit,
    Coalesced,
}

/// Persisted composer draft entry tagged with a monotonic `draft_rev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftEntry {
    pub chat_key: String,
    pub text: String,
    pub draft_rev: u64,
    pub updated_at_ms: u64,
}

/// Errors returned by [`DraftJournal`] persistence and recovery operations.
#[derive(Debug, Error)]
pub enum DraftJournalError {
    #[error("draft journal I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("draft journal serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Enforces owner-only POSIX `0600` permissions on `path` (if it exists) AND
/// sibling SQLite `-wal` and `-shm` sidecars (`<path>-wal`, `<path>-shm`).
///
/// On non-Unix platforms this is a clean no-op returning `Ok(())`.
pub fn enforce_owner_only_0600(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let perms = fs::Permissions::from_mode(0o600);
        for target in [
            path.to_path_buf(),
            append_suffix(path, "-wal"),
            append_suffix(path, "-shm"),
        ] {
            if target.exists() {
                fs::set_permissions(&target, perms.clone())?;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn append_suffix(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Crash-safe NDJSON-backed composer draft journal with write-behind coalescing.
#[derive(Debug, Clone)]
pub struct DraftJournal {
    path: PathBuf,
    coalesce_ms: u64,
    entries: HashMap<String, DraftEntry>,
    /// Secondary ordered index `(draft_rev, chat_key)` eliminating O(N log N) re-sorting on every
    /// `all_entries()` and `flush_now()` call while remaining collision-free even if recovered
    /// records share a `draft_rev`.
    by_rev: BTreeSet<(u64, String)>,
    current_rev: u64,
    dirty: bool,
    dirty_since_ms: Option<u64>,
    last_flush_reason: Option<FlushReason>,
    flush_count: u64,
}

impl DraftJournal {
    /// Opens or initializes a [`DraftJournal`] at `path`, recovering any valid
    /// existing entries from disk (tolerating truncated/corrupt tail records).
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, DraftJournalError> {
        let path = path.into();
        let recovered = Self::recover_from_disk(&path)?;
        let mut entries = HashMap::with_capacity(recovered.len());
        let mut by_rev = BTreeSet::new();
        let mut max_rev = 0u64;
        for entry in recovered {
            max_rev = max_rev.max(entry.draft_rev);
            by_rev.insert((entry.draft_rev, entry.chat_key.clone()));
            entries.insert(entry.chat_key.clone(), entry);
        }
        Ok(Self {
            path,
            coalesce_ms: DEFAULT_COALESCE_MS,
            entries,
            by_rev,
            current_rev: max_rev,
            dirty: false,
            dirty_since_ms: None,
            last_flush_reason: None,
            flush_count: 0,
        })
    }

    /// Creates a fresh empty in-memory [`DraftJournal`] bound to `path` and `coalesce_ms`.
    pub fn new(path: impl Into<PathBuf>, coalesce_ms: u64) -> Self {
        Self {
            path: path.into(),
            coalesce_ms,
            entries: HashMap::new(),
            by_rev: BTreeSet::new(),
            current_rev: 0,
            dirty: false,
            dirty_since_ms: None,
            last_flush_reason: None,
            flush_count: 0,
        }
    }

    /// Overrides the write-behind coalescing window in milliseconds.
    pub const fn with_coalesce_ms(mut self, coalesce_ms: u64) -> Self {
        self.coalesce_ms = coalesce_ms;
        self
    }

    /// Returns the backing journal file path.
    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the configured coalescing interval in milliseconds.
    #[inline]
    pub const fn coalesce_ms(&self) -> u64 {
        self.coalesce_ms
    }

    /// Returns the latest monotonic `draft_rev`.
    #[inline]
    pub const fn current_rev(&self) -> u64 {
        self.current_rev
    }

    /// Returns `true` when there are unflushed edits in memory.
    #[inline]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Returns the reason of the most recent completed disk flush, if any.
    #[inline]
    pub const fn last_flush_reason(&self) -> Option<FlushReason> {
        self.last_flush_reason
    }

    /// Returns the total number of disk flushes performed by this instance.
    #[inline]
    pub const fn flush_count(&self) -> u64 {
        self.flush_count
    }

    /// Looks up the latest draft entry for `chat_key` in `O(1)`.
    pub fn get(&self, chat_key: &str) -> Option<&DraftEntry> {
        self.entries.get(chat_key)
    }

    /// Returns all tracked draft entries ordered by `draft_rev` ascending in `O(N)`.
    pub fn all_entries(&self) -> Vec<&DraftEntry> {
        let mut out = Vec::with_capacity(self.by_rev.len());
        for (_, key) in &self.by_rev {
            if let Some(entry) = self.entries.get(key) {
                out.push(entry);
            }
        }
        out
    }

    /// Records a composer edit, returning its new monotonic `draft_rev`.
    pub fn record_edit(
        &mut self,
        chat_key: impl Into<String>,
        text: impl Into<String>,
        now_ms: u64,
    ) -> u64 {
        self.current_rev = self.current_rev.saturating_add(1);
        let key = chat_key.into();
        if let Some(old) = self.entries.get(&key) {
            self.by_rev.remove(&(old.draft_rev, key.clone()));
        }
        let entry = DraftEntry {
            chat_key: key.clone(),
            text: text.into(),
            draft_rev: self.current_rev,
            updated_at_ms: now_ms,
        };
        self.by_rev.insert((self.current_rev, key.clone()));
        self.entries.insert(key, entry);
        self.dirty = true;
        if self.dirty_since_ms.is_none() {
            self.dirty_since_ms = Some(now_ms);
        }
        self.current_rev
    }

    /// Clears a chat's draft by recording an empty string at a newer `draft_rev`
    /// so crash recovery cannot resurrect stale draft text.
    pub fn clear_draft(&mut self, chat_key: impl Into<String>, now_ms: u64) -> u64 {
        self.record_edit(chat_key, String::new(), now_ms)
    }

    /// Returns `true` iff buffered edits have waited at least `coalesce_ms`.
    pub fn should_flush(&self, now_ms: u64) -> bool {
        self.dirty
            && self
                .dirty_since_ms
                .is_some_and(|since| now_ms.saturating_sub(since) >= self.coalesce_ms)
    }

    /// Flushes dirty drafts if the coalescing window has elapsed. Returns `Ok(true)` if flushed.
    pub fn tick_flush(&mut self, now_ms: u64) -> Result<bool, DraftJournalError> {
        if self.should_flush(now_ms) {
            self.flush_now(FlushReason::Coalesced)
        } else {
            Ok(false)
        }
    }

    /// Atomically flushes drafts via sibling `.tmp` + `BufWriter` + `sync_all()` + `rename()` + `0600`.
    ///
    /// Returns `Ok(true)` if a disk write occurred, or `Ok(false)` if nothing was dirty
    /// (except [`FlushReason::Explicit`] when the journal file does not yet exist on disk).
    pub fn flush_now(&mut self, reason: FlushReason) -> Result<bool, DraftJournalError> {
        if !self.dirty && !(reason == FlushReason::Explicit && !self.path.exists()) {
            return Ok(false);
        }

        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let tmp_path = append_suffix(&self.path, ".tmp");
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let file = opts.open(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        for (_, key) in &self.by_rev {
            if let Some(entry) = self.entries.get(key) {
                serde_json::to_writer(&mut writer, entry)?;
                writer.write_all(b"\n")?;
            }
        }
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|e| DraftJournalError::Io(e.into_error()))?;
        file.sync_all()?;
        drop(file);

        fs::rename(&tmp_path, &self.path)?;
        enforce_owner_only_0600(&self.path)?;

        self.dirty = false;
        self.dirty_since_ms = None;
        self.last_flush_reason = Some(reason);
        self.flush_count = self.flush_count.saturating_add(1);
        Ok(true)
    }

    /// Recovers all valid [`DraftEntry`] records from `path`, safely surviving
    /// truncated or corrupt tail lines.
    pub fn recover_from_disk(path: &Path) -> Result<Vec<DraftEntry>, DraftJournalError> {
        Self::recover_from_disk_since(path, 0)
    }

    /// Recovers all valid [`DraftEntry`] records strictly newer than `min_rev`
    /// (`entry.draft_rev > min_rev`), deduplicating per `chat_key` by highest
    /// `draft_rev` and surviving truncated/corrupt tail records cleanly.
    pub fn recover_from_disk_since(
        path: &Path,
        min_rev: u64,
    ) -> Result<Vec<DraftEntry>, DraftJournalError> {
        if !path.exists() {
            return Ok(Vec::new());
        }

        let raw = fs::read(path)?;
        let mut latest_by_chat: HashMap<String, DraftEntry> = HashMap::new();

        for chunk in raw.split(|&b| b == b'\n') {
            if chunk.is_empty() {
                continue;
            }
            let Ok(line) = std::str::from_utf8(chunk) else {
                // Corrupt non-UTF8 record (e.g., torn write at tail): skip safely.
                continue;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<DraftEntry>(trimmed) else {
                // Truncated/corrupt JSON record: skip safely without aborting recovery.
                continue;
            };
            if entry.draft_rev <= min_rev {
                continue;
            }
            match latest_by_chat.get(&entry.chat_key) {
                Some(existing) if existing.draft_rev >= entry.draft_rev => {}
                _ => {
                    latest_by_chat.insert(entry.chat_key.clone(), entry);
                }
            }
        }

        let mut out: Vec<DraftEntry> = latest_by_chat.into_values().collect();
        out.sort_unstable_by_key(|e| e.draft_rev);
        Ok(out)
    }
}
