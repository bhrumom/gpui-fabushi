use crate::hermes::state_db::{HermesStateStore, now_ms};
use crate::sync_lock::RwLock;
use gpui_telegram_core::error::{Result, TelegramError};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Maximum character count (Unicode scalar values) for `MEMORY.md`.
pub const MEMORY_MAX_CHARS: usize = 2200;
/// Maximum character count (Unicode scalar values) for `USER.md`.
pub const USER_MAX_CHARS: usize = 1375;
/// Canonical delimiter separating entries in `MEMORY.md` and `USER.md`.
pub const MEMORY_DELIMITER: &str = "\n§\n";
/// Filename for persisted untrusted group/team memory quarantine proposals.
pub const MEMORY_QUARANTINE_FILE: &str = "MEMORY_QUARANTINE.json";
/// Filename for persisted hierarchical temporal memory rollups ("Dreaming").
pub const MEMORY_ROLLUP_FILE: &str = "MEMORY_ROLLUP.json";
/// Maximum total proposals retained in the quarantine queue.
pub const MAX_QUARANTINE_ITEMS: usize = 128;
/// Maximum hierarchical rollup entries retained alongside `MEMORY.md`.
pub const MAX_ROLLUP_ENTRIES: usize = 64;
/// Maximum character budget for each consolidated rollup summary.
pub const MAX_ROLLUP_SUMMARY_CHARS: usize = 1200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTarget {
    Memory,
    User,
}

impl MemoryTarget {
    pub fn file_name(&self) -> &'static str {
        match self {
            Self::Memory => "MEMORY.md",
            Self::User => "USER.md",
        }
    }

    pub fn char_limit(&self) -> usize {
        match self {
            Self::Memory => MEMORY_MAX_CHARS,
            Self::User => USER_MAX_CHARS,
        }
    }

    pub fn kv_key(&self) -> &'static str {
        match self {
            Self::Memory => "memory_md",
            Self::User => "user_md",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "memory" | "memory.md" | "agent" => Some(Self::Memory),
            "user" | "user.md" | "profile" => Some(Self::User),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryReadResult {
    pub target: MemoryTarget,
    pub raw: String,
    pub entries: Vec<String>,
    pub char_count: usize,
    pub char_limit: usize,
    pub remaining_chars: usize,
    pub usage_percent: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryMutationResult {
    pub target: MemoryTarget,
    pub action: String,
    pub entries: Vec<String>,
    pub raw: String,
    pub char_count: usize,
    pub char_limit: usize,
    pub remaining_chars: usize,
    pub usage_percent: f32,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub session_id: String,
    pub memory_raw: String,
    pub user_raw: String,
    pub memory_entries: Vec<String>,
    pub user_entries: Vec<String>,
    pub captured_at_ms: i64,
}

impl MemorySnapshot {
    pub fn is_empty(&self) -> bool {
        self.memory_entries.is_empty() && self.user_entries.is_empty()
    }

    pub fn render_prompt_block(&self) -> String {
        let mut sections = Vec::new();
        if !self.memory_entries.is_empty() {
            if fabushi_harness::is_markdown_memory_doc(&self.memory_raw) {
                let clean_md = fabushi_harness::strip_html_comments_for_prompt(&self.memory_raw);
                if !clean_md.trim().is_empty() {
                    sections.push(format!(
                        "### MEMORY.md (Curated Long-Term Memory: {}/{} chars)\n{}",
                        self.memory_raw.chars().count(),
                        fabushi_harness::MEMORY_DOC_MAX_CHARS,
                        clean_md.trim()
                    ));
                }
            } else {
                let bullets = self
                    .memory_entries
                    .iter()
                    .map(|e| format!("- {e}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                sections.push(format!(
                    "### MEMORY.md (Frozen Snapshot: {}/{} chars)\n{bullets}",
                    self.memory_raw.chars().count(),
                    MEMORY_MAX_CHARS
                ));
            }
        }
        if !self.user_entries.is_empty() {
            let bullets = self
                .user_entries
                .iter()
                .map(|e| format!("- {e}"))
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!(
                "### USER.md (Frozen Snapshot: {}/{} chars)\n{bullets}",
                self.user_raw.chars().count(),
                USER_MAX_CHARS
            ));
        }
        sections.join("\n\n")
    }
}

/// Manages bounded `MEMORY.md` (2200 chars), `USER.md` (1375 chars),
/// frozen per-session snapshots for prompt caching, and `SOUL.md`.
#[derive(Clone)]
pub struct MemoryManager {
    base_dir: Option<PathBuf>,
    store: Option<HermesStateStore>,
    scope_key: String,
    in_memory_files: Arc<RwLock<HashMap<String, String>>>,
    snapshots: Arc<RwLock<HashMap<String, MemorySnapshot>>>,
}

impl std::fmt::Debug for MemoryManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryManager")
            .field("base_dir", &self.base_dir)
            .field("has_store", &self.store.is_some())
            .field("scope_key", &self.scope_key)
            .finish()
    }
}

impl MemoryManager {
    pub fn in_memory() -> Self {
        Self {
            base_dir: None,
            store: None,
            scope_key: "default".into(),
            in_memory_files: Arc::new(RwLock::new(HashMap::new())),
            snapshots: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_dir(dir: impl AsRef<Path>) -> Self {
        Self {
            base_dir: Some(dir.as_ref().to_path_buf()),
            store: None,
            scope_key: "default".into(),
            in_memory_files: Arc::new(RwLock::new(HashMap::new())),
            snapshots: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_store(store: HermesStateStore, scope_key: impl Into<String>) -> Self {
        Self {
            base_dir: None,
            store: Some(store),
            scope_key: scope_key.into(),
            in_memory_files: Arc::new(RwLock::new(HashMap::new())),
            snapshots: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_dir_and_store(
        dir: impl AsRef<Path>,
        store: HermesStateStore,
        scope_key: impl Into<String>,
    ) -> Self {
        Self {
            base_dir: Some(dir.as_ref().to_path_buf()),
            store: Some(store),
            scope_key: scope_key.into(),
            in_memory_files: Arc::new(RwLock::new(HashMap::new())),
            snapshots: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn base_dir(&self) -> Option<&Path> {
        self.base_dir.as_deref()
    }

    pub fn scope_key(&self) -> &str {
        &self.scope_key
    }

    fn scoped_kv_key(&self, key: &str) -> String {
        format!("{}:{}", self.scope_key, key)
    }

    fn read_blob(&self, file_name: &str, kv_key: &str) -> Result<String> {
        if let Some(dir) = &self.base_dir {
            let path = dir.join(file_name);
            if path.exists() {
                let raw = std::fs::read_to_string(&path)?;
                return Ok(raw);
            }
        }
        if let Some(store) = &self.store {
            if let Some(val) = store.kv_get("memory", &self.scoped_kv_key(kv_key))? {
                return Ok(val);
            }
        }
        let guard = self.in_memory_files.read();
        Ok(guard.get(kv_key).cloned().unwrap_or_default())
    }

    fn write_blob(&self, file_name: &str, kv_key: &str, content: &str) -> Result<()> {
        let ts_str = now_ms().to_string();
        let meta_kv_key = format!("{kv_key}_updated_at_ms");
        if let Some(dir) = &self.base_dir {
            std::fs::create_dir_all(dir)?;
            let target_path = dir.join(file_name);
            let tmp_path = dir.join(format!(
                ".{file_name}.{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::write(&tmp_path, content)?;
            std::fs::rename(&tmp_path, &target_path)?;
        }
        if let Some(store) = &self.store {
            store.kv_set("memory", &self.scoped_kv_key(kv_key), content)?;
            let _ = store.kv_set("memory", &self.scoped_kv_key(&meta_kv_key), &ts_str);
        }
        let mut guard = self.in_memory_files.write();
        guard.insert(kv_key.to_string(), content.to_string());
        guard.insert(meta_kv_key, ts_str);
        Ok(())
    }

    fn load_forget_tombstones(&self) -> HashMap<String, i64> {
        let Ok(raw) = self.read_blob("MEMORY_TOMBSTONES.json", "memory_tombstones_json") else {
            return HashMap::new();
        };
        if raw.trim().is_empty() {
            return HashMap::new();
        }
        serde_json::from_str::<HashMap<String, i64>>(&raw).unwrap_or_default()
    }

    fn save_forget_tombstones(&self, map: &HashMap<String, i64>) {
        if let Ok(raw) = serde_json::to_string(map) {
            let _ = self.write_blob("MEMORY_TOMBSTONES.json", "memory_tombstones_json", &raw);
        }
    }

    fn record_forget_tombstones(&self, removed_entries: &[String]) {
        if removed_entries.is_empty() {
            return;
        }
        let now = now_ms();
        let ttl_ms = fabushi_harness::memory::READD_GUARD_DAYS * 24 * 60 * 60 * 1000;
        let expires = now.saturating_add(ttl_ms);
        let mut map = self.load_forget_tombstones();
        map.retain(|_, &mut exp| exp > now);
        for item in removed_entries {
            let norm = fabushi_harness::normalize_memory_entry_key(item);
            if !norm.is_empty() {
                map.insert(norm, expires);
            }
        }
        self.save_forget_tombstones(&map);
    }

    fn clear_forget_tombstones_for(&self, entries: &[String]) {
        if entries.is_empty() {
            return;
        }
        let mut map = self.load_forget_tombstones();
        if map.is_empty() {
            return;
        }
        let before = map.len();
        for item in entries {
            let norm = fabushi_harness::normalize_memory_entry_key(item);
            if !norm.is_empty() {
                map.remove(&norm);
            }
        }
        if map.len() != before {
            self.save_forget_tombstones(&map);
        }
    }

    fn is_blocked_by_forget_tombstone(&self, entry: &str) -> bool {
        let norm = fabushi_harness::normalize_memory_entry_key(entry);
        if norm.is_empty() {
            return false;
        }
        let now = now_ms();
        let map = self.load_forget_tombstones();
        map.get(&norm).is_some_and(|&exp| exp > now)
    }

    fn parse_entries(raw: &str) -> Vec<String> {
        if raw.trim().is_empty() {
            return Vec::new();
        }
        if fabushi_harness::is_markdown_memory_doc(raw) {
            return fabushi_harness::parse_markdown_memory_entries(raw);
        }
        if raw.contains('§') {
            raw.split(MEMORY_DELIMITER)
                .flat_map(|chunk| chunk.split('§'))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            vec![raw.trim().to_string()]
        }
    }

    fn join_entries(entries: &[String]) -> String {
        entries.join(MEMORY_DELIMITER)
    }

    fn sanitize_entry(entry: &str) -> Result<String> {
        let cleaned = entry.trim().replace('§', "|");
        if cleaned.is_empty() {
            return Err(TelegramError::Validation(
                "Memory entry cannot be empty".into(),
            ));
        }
        Ok(cleaned)
    }

    fn build_read_result_with_limit(
        target: MemoryTarget,
        raw: String,
        entries: Vec<String>,
        char_limit: usize,
    ) -> MemoryReadResult {
        let char_count = raw.chars().count();
        let remaining_chars = char_limit.saturating_sub(char_count);
        let usage_percent = ((char_count as f32 / char_limit as f32) * 100.0).min(100.0);
        MemoryReadResult {
            target,
            raw,
            entries,
            char_count,
            char_limit,
            remaining_chars,
            usage_percent,
        }
    }

    fn commit_markdown_raw(
        &self,
        target: MemoryTarget,
        action: &str,
        markdown: String,
        changed: bool,
    ) -> Result<MemoryMutationResult> {
        let char_limit = fabushi_harness::MEMORY_DOC_MAX_CHARS;
        let char_count = markdown.chars().count();
        if char_count > char_limit {
            return Err(TelegramError::Validation(format!(
                "{} capacity exceeded: {char_count}/{char_limit} chars (need to remove at least {} chars or tidy existing entries)",
                target.file_name(),
                char_count - char_limit
            )));
        }
        if changed {
            self.write_blob(target.file_name(), target.kv_key(), &markdown)?;
        }
        let entries = fabushi_harness::parse_markdown_memory_entries(&markdown);
        let remaining_chars = char_limit.saturating_sub(char_count);
        let usage_percent = ((char_count as f32 / char_limit as f32) * 100.0).min(100.0);
        Ok(MemoryMutationResult {
            target,
            action: action.to_string(),
            entries,
            raw: markdown,
            char_count,
            char_limit,
            remaining_chars,
            usage_percent,
            changed,
        })
    }

    fn commit_entries(
        &self,
        target: MemoryTarget,
        action: &str,
        entries: Vec<String>,
        changed: bool,
    ) -> Result<MemoryMutationResult> {
        let raw = Self::join_entries(&entries);
        let char_limit = target.char_limit();
        let char_count = raw.chars().count();
        if char_count > char_limit {
            return Err(TelegramError::Validation(format!(
                "{} capacity exceeded: {char_count}/{char_limit} chars (need to remove at least {} chars or replace existing entries)",
                target.file_name(),
                char_count - char_limit
            )));
        }

        if changed {
            self.write_blob(target.file_name(), target.kv_key(), &raw)?;
        }

        let remaining_chars = char_limit.saturating_sub(char_count);
        let usage_percent = (char_count as f32 / char_limit as f32) * 100.0;
        Ok(MemoryMutationResult {
            target,
            action: action.to_string(),
            entries,
            raw,
            char_count,
            char_limit,
            remaining_chars,
            usage_percent,
            changed,
        })
    }

    pub fn read(&self, target: MemoryTarget) -> Result<MemoryReadResult> {
        let raw = self.read_blob(target.file_name(), target.kv_key())?;
        if target == MemoryTarget::Memory && fabushi_harness::is_markdown_memory_doc(&raw) {
            let entries = fabushi_harness::parse_markdown_memory_entries(&raw);
            return Ok(Self::build_read_result_with_limit(
                target,
                raw,
                entries,
                fabushi_harness::MEMORY_DOC_MAX_CHARS,
            ));
        }
        let entries = Self::parse_entries(&raw);
        let canonical_raw = Self::join_entries(&entries);
        Ok(Self::build_read_result_with_limit(
            target,
            canonical_raw,
            entries,
            target.char_limit(),
        ))
    }

    pub fn add(&self, target: MemoryTarget, entry: &str) -> Result<MemoryMutationResult> {
        self.add_with_section(target, entry, None, false)
    }

    pub fn add_with_section(
        &self,
        target: MemoryTarget,
        entry: &str,
        section: Option<fabushi_harness::MemorySectionKind>,
        user_override: bool,
    ) -> Result<MemoryMutationResult> {
        let cleaned = Self::sanitize_entry(entry)?;
        if !user_override && self.is_blocked_by_forget_tombstone(&cleaned) {
            let current = self.read(target)?;
            return Ok(MemoryMutationResult {
                target,
                action: "blocked_by_forget_guard".to_string(),
                entries: current.entries,
                raw: current.raw,
                char_count: current.char_count,
                char_limit: current.char_limit,
                remaining_chars: current.remaining_chars,
                usage_percent: current.usage_percent,
                changed: false,
            });
        }
        if user_override {
            self.clear_forget_tombstones_for(std::slice::from_ref(&cleaned));
        }
        let raw_on_disk = self.read_blob(target.file_name(), target.kv_key())?;
        if target == MemoryTarget::Memory
            && (fabushi_harness::is_markdown_memory_doc(&raw_on_disk) || section.is_some())
        {
            let (updated, changed) = fabushi_harness::insert_markdown_memory_entry(
                &raw_on_disk,
                &cleaned,
                section,
                true,
            );
            let action = if changed { "add" } else { "add_noop_duplicate" };
            return self.commit_markdown_raw(target, action, updated, changed);
        }

        let current = self.read(target)?;
        if current.entries.iter().any(|e| e == &cleaned) {
            return self.commit_entries(target, "add_noop_duplicate", current.entries, false);
        }
        let mut entries = current.entries;
        entries.push(cleaned);
        self.commit_entries(target, "add", entries, true)
    }

    pub fn replace(
        &self,
        target: MemoryTarget,
        old_match: &str,
        new_entry: &str,
    ) -> Result<MemoryMutationResult> {
        let needle = old_match.trim();
        if needle.is_empty() {
            return Err(TelegramError::Validation(
                "Replacement match pattern cannot be empty".into(),
            ));
        }
        let cleaned_new = Self::sanitize_entry(new_entry)?;
        let raw_on_disk = self.read_blob(target.file_name(), target.kv_key())?;
        if target == MemoryTarget::Memory && fabushi_harness::is_markdown_memory_doc(&raw_on_disk) {
            let updated = fabushi_harness::replace_markdown_memory_entry(
                &raw_on_disk,
                needle,
                &cleaned_new,
                true,
            )
            .map_err(|msg| {
                if msg.starts_with("No entry matching") {
                    TelegramError::NotFound(msg)
                } else {
                    TelegramError::Validation(msg)
                }
            })?;
            return self.commit_markdown_raw(target, "replace", updated, true);
        }

        let mut entries = self.read(target)?.entries;

        if let Some(idx) = entries.iter().position(|e| e == needle) {
            entries[idx] = cleaned_new;
            return self.commit_entries(target, "replace", entries, true);
        }

        let matching_indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| if e.contains(needle) { Some(idx) } else { None })
            .collect();

        match matching_indices.as_slice() {
            [] => Err(TelegramError::NotFound(format!(
                "No entry matching '{}' found in {}",
                needle,
                target.file_name()
            ))),
            [idx] => {
                entries[*idx] = cleaned_new;
                self.commit_entries(target, "replace", entries, true)
            }
            many => Err(TelegramError::Validation(format!(
                "Ambiguous match '{}' matched {} entries in {}; provide a more specific substring",
                needle,
                many.len(),
                target.file_name()
            ))),
        }
    }

    pub fn remove(&self, target: MemoryTarget, match_substr: &str) -> Result<MemoryMutationResult> {
        let needle = match_substr.trim();
        if needle.is_empty() {
            return Err(TelegramError::Validation(
                "Removal match pattern cannot be empty".into(),
            ));
        }
        let raw_on_disk = self.read_blob(target.file_name(), target.kv_key())?;
        if target == MemoryTarget::Memory && fabushi_harness::is_markdown_memory_doc(&raw_on_disk) {
            let (updated, removed) =
                fabushi_harness::remove_markdown_memory_entry(&raw_on_disk, needle);
            if removed.is_empty() {
                return Err(TelegramError::NotFound(format!(
                    "No entry matching '{}' found in {}",
                    needle,
                    target.file_name()
                )));
            }
            self.record_forget_tombstones(&removed);
            return self.commit_markdown_raw(target, "remove", updated, true);
        }

        let mut entries = self.read(target)?.entries;

        if let Some(idx) = entries.iter().position(|e| e == needle) {
            let removed = entries.remove(idx);
            self.record_forget_tombstones(std::slice::from_ref(&removed));
            return self.commit_entries(target, "remove", entries, true);
        }

        let matching_indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| if e.contains(needle) { Some(idx) } else { None })
            .collect();

        match matching_indices.as_slice() {
            [] => Err(TelegramError::NotFound(format!(
                "No entry matching '{}' found in {}",
                needle,
                target.file_name()
            ))),
            [idx] => {
                let removed = entries.remove(*idx);
                self.record_forget_tombstones(std::slice::from_ref(&removed));
                self.commit_entries(target, "remove", entries, true)
            }
            many => Err(TelegramError::Validation(format!(
                "Ambiguous match '{}' matched {} entries in {}; provide a more specific substring",
                needle,
                many.len(),
                target.file_name()
            ))),
        }
    }

    pub fn clear(&self, target: MemoryTarget) -> Result<MemoryMutationResult> {
        self.commit_entries(target, "clear", Vec::new(), true)
    }

    /// Replaces the entire file content (preserving Markdown verbatim when `MEMORY.md` is a Markdown doc).
    pub fn set_raw(&self, target: MemoryTarget, raw_content: &str) -> Result<MemoryMutationResult> {
        if target == MemoryTarget::Memory && fabushi_harness::is_markdown_memory_doc(raw_content) {
            let res = self.commit_markdown_raw(
                target,
                "set_raw",
                raw_content.to_string(),
                true,
            )?;
            self.clear_forget_tombstones_for(&res.entries);
            self.reload_all_session_snapshots();
            return Ok(res);
        }
        let entries = Self::parse_entries(raw_content);
        self.commit_entries(target, "set_raw", entries, true)
    }

    /// Ensures `MEMORY.md` exists as a clean Muse-grade `# MEMORY.md` Markdown document
    /// (upgrading legacy `\n§\n` entries if needed) and returns the lossless raw Markdown.
    pub fn ensure_memory_markdown_doc(&self, is_zh: bool) -> Result<String> {
        let raw = self.read_blob("MEMORY.md", "memory_md")?;
        let ensured = fabushi_harness::ensure_memory_markdown_doc(&raw, is_zh);
        if raw.trim().is_empty() || !fabushi_harness::is_markdown_memory_doc(&raw) {
            self.write_blob("MEMORY.md", "memory_md", &ensured)?;
        }
        Ok(ensured)
    }

    /// Atomically saves a user/agent-edited `MEMORY.md` Markdown document and live-reloads
    /// all cached session snapshots so active conversations reflect edits immediately.
    pub fn write_memory_markdown_doc(&self, markdown: &str) -> Result<MemoryMutationResult> {
        let res = self.commit_markdown_raw(
            MemoryTarget::Memory,
            "write_markdown",
            markdown.to_string(),
            true,
        )?;
        self.clear_forget_tombstones_for(&res.entries);
        self.reload_all_session_snapshots();
        Ok(res)
    }

    /// Curates, deduplicates, and normalizes `MEMORY.md` Markdown sections while preserving
    /// custom headings and comments, then live-reloads active session snapshots.
    pub fn tidy_memory_markdown_doc(
        &self,
        is_zh: bool,
    ) -> Result<fabushi_harness::TidyMemoryOutcome> {
        let raw = self.read_blob("MEMORY.md", "memory_md")?;
        let outcome = fabushi_harness::tidy_memory_markdown(&raw, is_zh);
        self.commit_markdown_raw(
            MemoryTarget::Memory,
            "tidy",
            outcome.markdown.clone(),
            true,
        )?;
        self.reload_all_session_snapshots();
        Ok(outcome)
    }

    // =========================================================================
    // Frozen Snapshot Pattern (Prompt Cache Stability)
    // =========================================================================

    /// Captures and freezes `MEMORY.md` and `USER.md` for `session_id`.
    /// Subsequent live edits to disk/DB will not alter this frozen snapshot until
    /// `reload_session_snapshot` (`/reload-memory`), direct Markdown doc save, or a new session starts.
    pub fn capture_session_snapshot(&self, session_id: &str) -> Result<MemorySnapshot> {
        let mem = self.read(MemoryTarget::Memory)?;
        let user = self.read(MemoryTarget::User)?;
        let snapshot = MemorySnapshot {
            session_id: session_id.to_string(),
            memory_raw: mem.raw,
            user_raw: user.raw,
            memory_entries: mem.entries,
            user_entries: user.entries,
            captured_at_ms: now_ms(),
        };

        if let Some(store) = &self.store {
            let json = serde_json::to_string(&snapshot)?;
            store.kv_set("memory_snapshot", &self.scoped_kv_key(session_id), &json)?;
        }
        self.snapshots
            .write()
            .insert(session_id.to_string(), snapshot.clone());
        Ok(snapshot)
    }

    pub fn get_session_snapshot(&self, session_id: &str) -> Option<MemorySnapshot> {
        if let Some(snap) = self.snapshots.read().get(session_id).cloned() {
            return Some(snap);
        }
        if let Some(store) = &self.store {
            if let Ok(Some(json)) = store.kv_get("memory_snapshot", &self.scoped_kv_key(session_id))
            {
                if let Ok(snap) = serde_json::from_str::<MemorySnapshot>(&json) {
                    self.snapshots
                        .write()
                        .insert(session_id.to_string(), snap.clone());
                    return Some(snap);
                }
            }
        }
        None
    }

    pub fn get_or_capture_session_snapshot(&self, session_id: &str) -> Result<MemorySnapshot> {
        if let Some(existing) = self.get_session_snapshot(session_id) {
            return Ok(existing);
        }
        self.capture_session_snapshot(session_id)
    }

    /// Refreshes the frozen snapshot from live `MEMORY.md` and `USER.md` (`/reload-memory`).
    pub fn reload_session_snapshot(&self, session_id: &str) -> Result<MemorySnapshot> {
        self.capture_session_snapshot(session_id)
    }

    /// Refreshes all currently cached session snapshots after an explicit user Markdown save
    /// or `tidy` action so the next turn immediately reflects the edited `MEMORY.md`.
    pub fn reload_all_session_snapshots(&self) {
        let session_ids: Vec<String> = self.snapshots.read().keys().cloned().collect();
        for sid in session_ids {
            let _ = self.capture_session_snapshot(&sid);
        }
    }

    // =========================================================================
    // SOUL.md Persona Persistence & Document Metadata
    // =========================================================================

    pub fn has_soul(&self) -> bool {
        self.read_blob("SOUL.md", "soul_md")
            .map(|raw| !raw.trim().is_empty())
            .unwrap_or(false)
    }

    pub fn has_custom_soul_markdown(&self) -> bool {
        self.read_blob("SOUL.md", "soul_md")
            .map(|raw| {
                let t = raw.trim();
                !t.is_empty() && !fabushi_harness::is_legacy_autogen_soul_stub(t)
            })
            .unwrap_or(false)
    }

    pub fn read_soul_raw(&self) -> Result<String> {
        self.read_blob("SOUL.md", "soul_md")
    }

    pub fn ensure_soul_markdown_doc(
        &self,
        bot_name: &str,
        bot_handle: Option<&str>,
        fallback_persona: Option<&str>,
        is_zh: bool,
    ) -> Result<String> {
        let raw = self.read_blob("SOUL.md", "soul_md")?;
        let ensured = fabushi_harness::ensure_soul_markdown_doc(
            &raw,
            bot_name,
            bot_handle,
            fallback_persona,
            is_zh,
        );
        if raw.trim().is_empty() || fabushi_harness::is_legacy_autogen_soul_stub(&raw) {
            self.write_blob("SOUL.md", "soul_md", &ensured)?;
        }
        Ok(ensured)
    }

    pub fn read_soul(&self) -> Result<SoulProfile> {
        let raw = self.read_blob("SOUL.md", "soul_md")?;
        if raw.trim().is_empty() {
            return Ok(SoulProfile::default());
        }
        Ok(SoulProfile::parse(&raw))
    }

    pub fn write_soul(&self, profile: &SoulProfile) -> Result<()> {
        let markdown = profile.to_markdown();
        self.write_blob("SOUL.md", "soul_md", &markdown)
    }

    pub fn write_soul_raw(&self, markdown: &str) -> Result<SoulProfile> {
        let char_count = markdown.chars().count();
        if char_count > fabushi_harness::SOUL_DOC_MAX_CHARS {
            return Err(TelegramError::Validation(format!(
                "SOUL.md capacity exceeded: {char_count}/{} chars",
                fabushi_harness::SOUL_DOC_MAX_CHARS
            )));
        }
        self.write_blob("SOUL.md", "soul_md", markdown)?;
        Ok(SoulProfile::parse(markdown))
    }

    pub fn doc_file_path(&self, kind: fabushi_harness::BotMarkdownDocKind) -> Option<PathBuf> {
        self.base_dir.as_ref().map(|d| d.join(kind.file_name()))
    }

    pub fn doc_updated_at_ms(&self, kind: fabushi_harness::BotMarkdownDocKind) -> Option<i64> {
        if let Some(path) = self.doc_file_path(kind) {
            if let Ok(meta) = std::fs::metadata(&path) {
                if let Ok(modified) = meta.modified() {
                    if let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH) {
                        let ms = dur.as_millis() as i64;
                        if ms > 0 {
                            return Some(ms);
                        }
                    }
                }
            }
        }
        let meta_kv_key = match kind {
            fabushi_harness::BotMarkdownDocKind::Soul => "soul_md_updated_at_ms",
            fabushi_harness::BotMarkdownDocKind::Memory => "memory_md_updated_at_ms",
        };
        if let Some(store) = &self.store {
            if let Ok(Some(val)) = store.kv_get("memory", &self.scoped_kv_key(meta_kv_key)) {
                if let Ok(ms) = val.trim().parse::<i64>() {
                    if ms > 0 {
                        return Some(ms);
                    }
                }
            }
        }
        self.in_memory_files
            .read()
            .get(meta_kv_key)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|&ms| ms > 0)
    }

    // =========================================================================
    // Untrusted Group/Team Memory Quarantine & Hierarchical Rollup ("Dreaming")
    // =========================================================================

    pub fn load_quarantine_queue(&self) -> Result<MemoryQuarantineQueue> {
        let raw = self.read_blob(MEMORY_QUARANTINE_FILE, "memory_quarantine_json")?;
        if raw.trim().is_empty() {
            return Ok(MemoryQuarantineQueue::new());
        }
        serde_json::from_str::<MemoryQuarantineQueue>(&raw).map_err(|e| {
            TelegramError::Serialization(format!("Invalid memory quarantine JSON: {e}"))
        })
    }

    pub fn save_quarantine_queue(&self, queue: &MemoryQuarantineQueue) -> Result<()> {
        let serialized = serde_json::to_string_pretty(queue)?;
        self.write_blob(
            MEMORY_QUARANTINE_FILE,
            "memory_quarantine_json",
            &serialized,
        )
    }

    pub fn list_memory_rollups(&self) -> Result<Vec<MemoryRollupEntry>> {
        let raw = self.read_blob(MEMORY_ROLLUP_FILE, "memory_rollup_json")?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str::<Vec<MemoryRollupEntry>>(&raw)
            .map_err(|e| TelegramError::Serialization(format!("Invalid memory rollup JSON: {e}")))
    }
}

/// Review status for an untrusted group/team memory proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineStatus {
    Pending,
    Approved,
    Rejected,
}

/// A memory proposal captured from a shared group/team room awaiting owner/manager review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantinedMemoryProposal {
    pub proposal_id: String,
    pub source_chat_id: i64,
    pub proposed_by: String,
    pub target: MemoryTarget,
    pub content: String,
    pub status: QuarantineStatus,
    pub created_at_ms: i64,
    pub reviewed_by: Option<String>,
    pub reviewed_at_ms: Option<i64>,
    pub review_note: Option<String>,
}

/// Quarantine queue preventing untrusted group/team prompts from directly mutating `MEMORY.md`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryQuarantineQueue {
    pub proposals: Vec<QuarantinedMemoryProposal>,
}

impl MemoryQuarantineQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn propose_from_group(
        &mut self,
        source_chat_id: i64,
        proposed_by: impl Into<String>,
        target: MemoryTarget,
        content: impl Into<String>,
    ) -> Result<QuarantinedMemoryProposal> {
        let cleaned = MemoryManager::sanitize_entry(&content.into())?;
        if let Some(existing) = self.proposals.iter().find(|p| {
            p.status == QuarantineStatus::Pending
                && p.target == target
                && p.content.eq_ignore_ascii_case(&cleaned)
        }) {
            return Ok(existing.clone());
        }

        if self.proposals.len() >= MAX_QUARANTINE_ITEMS {
            if let Some(resolved_pos) = self
                .proposals
                .iter()
                .position(|p| p.status != QuarantineStatus::Pending)
            {
                self.proposals.remove(resolved_pos);
            } else {
                self.proposals.remove(0);
            }
        }

        let proposal = QuarantinedMemoryProposal {
            proposal_id: format!("mqp_{}", uuid::Uuid::new_v4().simple()),
            source_chat_id,
            proposed_by: proposed_by.into(),
            target,
            content: cleaned,
            status: QuarantineStatus::Pending,
            created_at_ms: now_ms(),
            reviewed_by: None,
            reviewed_at_ms: None,
            review_note: None,
        };
        self.proposals.push(proposal.clone());
        Ok(proposal)
    }

    pub fn list_pending(&self) -> Vec<QuarantinedMemoryProposal> {
        self.proposals
            .iter()
            .filter(|p| p.status == QuarantineStatus::Pending)
            .cloned()
            .collect()
    }

    pub fn get(&self, proposal_id: &str) -> Option<&QuarantinedMemoryProposal> {
        self.proposals.iter().find(|p| p.proposal_id == proposal_id)
    }

    pub fn approve_and_promote(
        &mut self,
        proposal_id: &str,
        reviewer: impl Into<String>,
        memory: &MemoryManager,
    ) -> Result<(QuarantinedMemoryProposal, MemoryMutationResult)> {
        let pos = self
            .proposals
            .iter()
            .position(|p| p.proposal_id == proposal_id)
            .ok_or_else(|| {
                TelegramError::NotFound(format!("Quarantined proposal '{proposal_id}' not found"))
            })?;
        if self.proposals[pos].status != QuarantineStatus::Pending {
            return Err(TelegramError::Validation(format!(
                "Quarantined proposal '{proposal_id}' is already {:?}",
                self.proposals[pos].status
            )));
        }

        let target = self.proposals[pos].target;
        let content = self.proposals[pos].content.clone();
        let mutation = memory.add(target, &content)?;

        let item = &mut self.proposals[pos];
        item.status = QuarantineStatus::Approved;
        item.reviewed_by = Some(reviewer.into());
        item.reviewed_at_ms = Some(now_ms());
        Ok((item.clone(), mutation))
    }

    pub fn reject(
        &mut self,
        proposal_id: &str,
        reviewer: impl Into<String>,
        reason: Option<String>,
    ) -> Result<QuarantinedMemoryProposal> {
        let pos = self
            .proposals
            .iter()
            .position(|p| p.proposal_id == proposal_id)
            .ok_or_else(|| {
                TelegramError::NotFound(format!("Quarantined proposal '{proposal_id}' not found"))
            })?;
        if self.proposals[pos].status != QuarantineStatus::Pending {
            return Err(TelegramError::Validation(format!(
                "Quarantined proposal '{proposal_id}' is already {:?}",
                self.proposals[pos].status
            )));
        }

        let item = &mut self.proposals[pos];
        item.status = QuarantineStatus::Rejected;
        item.reviewed_by = Some(reviewer.into());
        item.reviewed_at_ms = Some(now_ms());
        item.review_note = reason;
        Ok(item.clone())
    }
}

/// Temporal horizon for hierarchical memory consolidation ("Dreaming").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryRollupHorizon {
    Daily,
    Weekly,
    Monthly,
}

impl MemoryRollupHorizon {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
        }
    }
}

/// Consolidated bounded temporal rollup synthesized from `MEMORY.md` / `USER.md` entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRollupEntry {
    pub rollup_id: String,
    pub horizon: MemoryRollupHorizon,
    pub period_key: String,
    pub summary: String,
    pub source_entry_count: usize,
    pub source_entries: Vec<String>,
    pub consolidated_at_ms: i64,
}

// =============================================================================
// SOUL.md Persona Profile
// =============================================================================

/// Customizable bot identity & persona parsed from/rendered to `SOUL.md`.
/// Contains zero hardcoded legacy branding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoulProfile {
    pub name: String,
    pub role: String,
    pub tone: String,
    pub persona: String,
    pub directives: Vec<String>,
    pub traits: Vec<String>,
    pub raw_markdown: String,
}

impl Default for SoulProfile {
    fn default() -> Self {
        let mut profile = Self {
            name: "Fabushi".into(),
            role: "Personal AI Assistant".into(),
            tone: "Concise, accurate, collaborative, and transparent".into(),
            persona: "An adaptable autonomous assistant focused on solving user tasks safely with tools, persistent memory, and modular skills.".into(),
            directives: vec![
                "Respect workspace boundaries and security approvals before destructive actions.".into(),
                "Use verified tool outputs rather than fabricating results.".into(),
                "Adapt response language and depth to the user's request.".into(),
            ],
            traits: vec![
                "Tool-grounded".into(),
                "Memory-aware".into(),
                "Verification-driven".into(),
            ],
            raw_markdown: String::new(),
        };
        profile.raw_markdown = profile.to_markdown();
        profile
    }
}

impl SoulProfile {
    pub fn new(
        name: impl Into<String>,
        role: impl Into<String>,
        persona: impl Into<String>,
    ) -> Self {
        let mut profile = Self {
            name: name.into(),
            role: role.into(),
            tone: "Clear, helpful, and direct".into(),
            persona: persona.into(),
            directives: Vec::new(),
            traits: Vec::new(),
            raw_markdown: String::new(),
        };
        profile.raw_markdown = profile.to_markdown();
        profile
    }

    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::default();
        }

        let mut name: Option<String> = None;
        let mut role: Option<String> = None;
        let mut tone: Option<String> = None;
        let mut persona_lines: Vec<String> = Vec::new();
        let mut directives: Vec<String> = Vec::new();
        let mut traits: Vec<String> = Vec::new();

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Section {
            None,
            Persona,
            Role,
            Tone,
            Directives,
            Traits,
        }

        let mut section = Section::None;
        for line in trimmed.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            if let Some(h1) = l.strip_prefix("# ") {
                let heading = h1.trim();
                if name.is_none()
                    && !heading.eq_ignore_ascii_case("SOUL")
                    && !heading.eq_ignore_ascii_case("SOUL.md")
                {
                    name = Some(
                        heading
                            .strip_prefix("SOUL:")
                            .or_else(|| heading.strip_prefix("Soul:"))
                            .unwrap_or(heading)
                            .trim()
                            .to_string(),
                    );
                }
                section = Section::Persona;
                continue;
            }
            if let Some(h2) = l.strip_prefix("## ") {
                let lower = h2.trim().to_ascii_lowercase();
                section = if lower.contains("role") || lower.contains("identity") {
                    Section::Role
                } else if lower.contains("tone")
                    || lower.contains("style")
                    || lower.contains("voice")
                {
                    Section::Tone
                } else if lower.contains("directive")
                    || lower.contains("rule")
                    || lower.contains("guideline")
                {
                    Section::Directives
                } else if lower.contains("trait") || lower.contains("value") {
                    Section::Traits
                } else {
                    Section::Persona
                };
                continue;
            }

            if let Some((k, v)) = l.split_once(':') {
                let kl = k.trim().trim_start_matches('-').trim().to_ascii_lowercase();
                let val = v.trim();
                if !val.is_empty() {
                    match kl.as_str() {
                        "name" | "bot_name" => {
                            name = Some(val.to_string());
                            continue;
                        }
                        "role" => {
                            role = Some(val.to_string());
                            continue;
                        }
                        "tone" | "style" => {
                            tone = Some(val.to_string());
                            continue;
                        }
                        _ => {}
                    }
                }
            }

            let bullet = l
                .strip_prefix("- ")
                .or_else(|| l.strip_prefix("* "))
                .map(str::trim);

            match section {
                Section::Role => {
                    if role.is_none() {
                        role = Some(bullet.unwrap_or(l).to_string());
                    }
                }
                Section::Tone => {
                    if tone.is_none() {
                        tone = Some(bullet.unwrap_or(l).to_string());
                    }
                }
                Section::Directives => {
                    directives.push(bullet.unwrap_or(l).to_string());
                }
                Section::Traits => {
                    traits.push(bullet.unwrap_or(l).to_string());
                }
                Section::Persona | Section::None => {
                    persona_lines.push(bullet.unwrap_or(l).to_string());
                }
            }
        }

        let default = Self::default();
        let persona_text = if persona_lines.is_empty() {
            trimmed.to_string()
        } else {
            persona_lines.join("\n")
        };

        Self {
            name: name.unwrap_or(default.name),
            role: role.unwrap_or(default.role),
            tone: tone.unwrap_or(default.tone),
            persona: persona_text,
            directives,
            traits,
            raw_markdown: raw.to_string(),
        }
    }

    pub fn to_markdown(&self) -> String {
        let mut out = format!("# {}\n\n", self.name);
        out.push_str(&format!("- Name: {}\n", self.name));
        out.push_str(&format!("- Role: {}\n", self.role));
        out.push_str(&format!("- Tone: {}\n\n", self.tone));
        out.push_str("## Persona\n");
        out.push_str(self.persona.trim());
        out.push('\n');
        if !self.traits.is_empty() {
            out.push_str("\n## Traits\n");
            for t in &self.traits {
                out.push_str(&format!("- {t}\n"));
            }
        }
        if !self.directives.is_empty() {
            out.push_str("\n## Directives\n");
            for d in &self.directives {
                out.push_str(&format!("- {d}\n"));
            }
        }
        out
    }

    pub fn render_prompt_block(&self) -> String {
        let raw_trimmed = self.raw_markdown.trim();
        if !raw_trimmed.is_empty() && !fabushi_harness::is_legacy_autogen_soul_stub(raw_trimmed) {
            let clean_md = fabushi_harness::strip_html_comments_for_prompt(raw_trimmed);
            return format!(
                "Identity: {} — {}\n\n### SOUL.md\n{}",
                self.name,
                self.role,
                clean_md.trim()
            );
        }
        let mut block = format!(
            "Identity: {} — {}\nTone: {}\nPersona:\n{}",
            self.name, self.role, self.tone, self.persona
        );
        if !self.traits.is_empty() {
            block.push_str(&format!("\nTraits: {}", self.traits.join(", ")));
        }
        if !self.directives.is_empty() {
            block.push_str("\nDirectives:");
            for d in &self.directives {
                block.push_str(&format!("\n- {d}"));
            }
        }
        block
    }
}

// =============================================================================
// Honcho Local Dialectic User Modeling
// =============================================================================

/// Canonical fallback user identifier when no explicit user ID is bound.
pub const DEFAULT_HONCHO_USER_ID: &str = "default_user";

const MAX_HONCHO_OBSERVATIONS: usize = 128;
const MAX_HONCHO_ITEMS_PER_CATEGORY: usize = 32;
const MAX_HONCHO_ITEM_CHARS: usize = 240;
const MAX_HONCHO_SUMMARY_ITEMS_PER_SECTION: usize = 10;

/// Normalizes heterogeneous user/chat identifiers (`"default"`, `"default_user"`, `"42"`,
/// `"user:42"`, `"user_42"`, `"chat:123"`, `"chat_123"`) into a single canonical Honcho key
/// so producers (`HermesEngine`) and consumers (`feed_tools`, `moments_reflection`) never split
/// a user's dialectic profile across mismatched keys.
pub fn normalize_honcho_user_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_HONCHO_USER_ID.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "default" | "default_user" | "local" | "local_user"
    ) {
        return DEFAULT_HONCHO_USER_ID.to_string();
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return format!("user_{trimmed}");
    }
    for prefix in ["user:", "user_", "u:", "u_"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return format!("user_{rest}");
            }
        }
    }
    for prefix in ["chat:", "chat_"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits = rest.strip_prefix('-').unwrap_or(rest);
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                return format!("chat_{rest}");
            }
        }
    }
    trimmed.to_string()
}

/// Ordered candidate lookup keys for reading legacy persisted Honcho profiles without losing
/// historical data stored before `normalize_honcho_user_id` unification.
fn honcho_legacy_lookup_keys(raw: &str, canonical: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let push_unique = |list: &mut Vec<String>, candidate: String| {
        if !candidate.is_empty() && !list.iter().any(|k| k == &candidate) {
            list.push(candidate);
        }
    };

    push_unique(&mut keys, canonical.to_string());
    let raw_trimmed = raw.trim();
    if !raw_trimmed.is_empty() {
        push_unique(&mut keys, raw_trimmed.to_string());
    }

    if canonical == DEFAULT_HONCHO_USER_ID {
        for alias in ["default", "local", "local_user"] {
            push_unique(&mut keys, alias.to_string());
        }
    } else if let Some(digits) = canonical.strip_prefix("user_") {
        if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            push_unique(&mut keys, digits.to_string());
            push_unique(&mut keys, format!("user:{digits}"));
            push_unique(&mut keys, format!("u:{digits}"));
            push_unique(&mut keys, format!("u_{digits}"));
        }
    } else if let Some(rest) = canonical.strip_prefix("chat_") {
        if !rest.is_empty() {
            push_unique(&mut keys, format!("chat:{rest}"));
        }
    }

    keys
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationCategory {
    Preference,
    Dislike,
    Goal,
    CommunicationStyle,
    Fact,
    Skill,
}

impl ObservationCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Preference => "preference",
            Self::Dislike => "dislike",
            Self::Goal => "goal",
            Self::CommunicationStyle => "communication_style",
            Self::Fact => "fact",
            Self::Skill => "skill",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "preference" | "pref" | "interest" => Self::Preference,
            "dislike" | "avoid" | "negative" | "negative_preference" | "mute" => Self::Dislike,
            "goal" | "objective" => Self::Goal,
            "communication_style" | "style" | "tone" => Self::CommunicationStyle,
            "skill" | "expertise" => Self::Skill,
            _ => Self::Fact,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserObservation {
    pub id: String,
    pub category: ObservationCategory,
    pub content: String,
    pub confidence: f32,
    pub session_id: Option<String>,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DialecticProfile {
    pub user_id: String,
    pub summary: String,
    pub preferences: Vec<String>,
    #[serde(default)]
    pub dislikes: Vec<String>,
    pub recurring_goals: Vec<String>,
    pub communication_style: Vec<String>,
    pub facts: Vec<String>,
    pub skills: Vec<String>,
    pub observations: Vec<UserObservation>,
    pub updated_at_ms: i64,
}

/// Read-only projection of a user's Honcho dialectic profile for feeding downstream
/// recommendation, profiling, and reflection pipelines (`FabushiFeedService` / `moments_reflection`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DialecticProfileSnapshot {
    pub user_id: String,
    pub summary: String,
    pub preferences: Vec<String>,
    #[serde(default)]
    pub dislikes: Vec<String>,
    pub recurring_goals: Vec<String>,
    pub communication_style: Vec<String>,
    pub facts: Vec<String>,
    pub skills: Vec<String>,
    pub observations: Vec<UserObservation>,
    pub updated_at_ms: i64,
}

impl DialecticProfileSnapshot {
    pub fn is_empty(&self) -> bool {
        self.summary.trim().is_empty()
            && self.preferences.is_empty()
            && self.dislikes.is_empty()
            && self.recurring_goals.is_empty()
            && self.communication_style.is_empty()
            && self.facts.is_empty()
            && self.skills.is_empty()
            && self.observations.is_empty()
    }
}

impl From<DialecticProfile> for DialecticProfileSnapshot {
    fn from(profile: DialecticProfile) -> Self {
        Self {
            user_id: profile.user_id,
            summary: profile.summary,
            preferences: profile.preferences,
            dislikes: profile.dislikes,
            recurring_goals: profile.recurring_goals,
            communication_style: profile.communication_style,
            facts: profile.facts,
            skills: profile.skills,
            observations: profile.observations,
            updated_at_ms: profile.updated_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DialecticQueryResult {
    pub user_id: String,
    pub query: String,
    pub answer: String,
    pub matched_observations: Vec<UserObservation>,
}

/// Pure-Rust local dialectic user modeling inspired by Honcho.
/// Extracts user preferences, dislikes, recurring goals, communication style, and facts across sessions.
#[derive(Clone)]
pub struct HonchoDialectics {
    store: Option<HermesStateStore>,
    profiles: Arc<RwLock<HashMap<String, DialecticProfile>>>,
}

impl std::fmt::Debug for HonchoDialectics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HonchoDialectics")
            .field("has_store", &self.store.is_some())
            .finish()
    }
}

impl Default for HonchoDialectics {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl HonchoDialectics {
    pub fn in_memory() -> Self {
        Self {
            store: None,
            profiles: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_store(store: HermesStateStore) -> Self {
        Self {
            store: Some(store),
            profiles: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn empty_profile(canonical_user_id: String) -> DialecticProfile {
        DialecticProfile {
            user_id: canonical_user_id,
            summary: String::new(),
            preferences: Vec::new(),
            dislikes: Vec::new(),
            recurring_goals: Vec::new(),
            communication_style: Vec::new(),
            facts: Vec::new(),
            skills: Vec::new(),
            observations: Vec::new(),
            updated_at_ms: now_ms(),
        }
    }

    fn profile_has_content(profile: &DialecticProfile) -> bool {
        !profile.summary.trim().is_empty()
            || !profile.preferences.is_empty()
            || !profile.dislikes.is_empty()
            || !profile.recurring_goals.is_empty()
            || !profile.communication_style.is_empty()
            || !profile.facts.is_empty()
            || !profile.skills.is_empty()
            || !profile.observations.is_empty()
    }

    fn merge_into_profile(target: &mut DialecticProfile, incoming: DialecticProfile) {
        merge_unique_bounded(
            &mut target.preferences,
            &incoming.preferences,
            MAX_HONCHO_ITEMS_PER_CATEGORY,
        );
        merge_unique_bounded(
            &mut target.dislikes,
            &incoming.dislikes,
            MAX_HONCHO_ITEMS_PER_CATEGORY,
        );
        merge_unique_bounded(
            &mut target.recurring_goals,
            &incoming.recurring_goals,
            MAX_HONCHO_ITEMS_PER_CATEGORY,
        );
        merge_unique_bounded(
            &mut target.communication_style,
            &incoming.communication_style,
            MAX_HONCHO_ITEMS_PER_CATEGORY,
        );
        merge_unique_bounded(
            &mut target.facts,
            &incoming.facts,
            MAX_HONCHO_ITEMS_PER_CATEGORY,
        );
        merge_unique_bounded(
            &mut target.skills,
            &incoming.skills,
            MAX_HONCHO_ITEMS_PER_CATEGORY,
        );
        for obs in incoming.observations {
            let obs_key = normalize_observation_key(&obs.content);
            if let Some(existing) = target.observations.iter_mut().find(|o| {
                o.category == obs.category && normalize_observation_key(&o.content) == obs_key
            }) {
                existing.confidence = existing.confidence.max(obs.confidence);
                existing.observed_at_ms = existing.observed_at_ms.max(obs.observed_at_ms);
                if existing.session_id.is_none() {
                    existing.session_id = obs.session_id;
                }
            } else {
                target.observations.push(obs);
            }
        }
        target.updated_at_ms = target.updated_at_ms.max(incoming.updated_at_ms);
        Self::enforce_profile_bounds(target);
        Self::rebuild_summary(target);
    }

    fn load_or_default(&self, user_id: &str) -> Result<DialecticProfile> {
        let canonical = normalize_honcho_user_id(user_id);
        let lookup_keys = honcho_legacy_lookup_keys(user_id, &canonical);

        // 1. Check in-memory cache across canonical + legacy alias keys.
        {
            let cache = self.profiles.read();
            for key in &lookup_keys {
                if let Some(mut p) = cache.get(key).cloned() {
                    if Self::profile_has_content(&p) || key == &canonical {
                        p.user_id = canonical.clone();
                        return Ok(p);
                    }
                }
            }
        }

        // 2. Check durable SQLite store across canonical + legacy alias keys (merging any split aliases).
        if let Some(store) = &self.store {
            let mut merged: Option<DialecticProfile> = None;
            for key in &lookup_keys {
                if let Some(json) = store.kv_get("honcho_profile", key)? {
                    if let Ok(mut parsed) = serde_json::from_str::<DialecticProfile>(&json) {
                        parsed.user_id = canonical.clone();
                        if let Some(ref mut acc) = merged {
                            Self::merge_into_profile(acc, parsed);
                        } else {
                            merged = Some(parsed);
                        }
                    }
                }
            }
            // Legacy Desktop single-user recovery: when explicitly querying the default fallback
            // identity and no `default_user`/`default` record exists, recover legacy `chat_*`
            // observations written before canonicalization without cross-leaking explicit tenant IDs.
            if merged.is_none() && canonical == DEFAULT_HONCHO_USER_ID {
                let mut chat_entries: Vec<(String, DialecticProfile)> = store
                    .kv_list("honcho_profile")?
                    .into_iter()
                    .filter(|(k, _)| k.starts_with("chat_") || k.starts_with("chat:"))
                    .filter_map(|(k, v)| {
                        serde_json::from_str::<DialecticProfile>(&v)
                            .ok()
                            .filter(Self::profile_has_content)
                            .map(|p| (k, p))
                    })
                    .collect();
                chat_entries.sort_by_key(|(_, p)| p.updated_at_ms);
                for (_, mut parsed) in chat_entries {
                    parsed.user_id = canonical.clone();
                    if let Some(ref mut acc) = merged {
                        Self::merge_into_profile(acc, parsed);
                    } else {
                        merged = Some(parsed);
                    }
                }
            }

            if let Some(mut loaded) = merged {
                Self::enforce_profile_bounds(&mut loaded);
                Self::rebuild_summary(&mut loaded);
                self.profiles
                    .write()
                    .insert(canonical.clone(), loaded.clone());
                return Ok(loaded);
            }
        }

        Ok(Self::empty_profile(canonical))
    }

    fn save_profile(&self, profile: &DialecticProfile) -> Result<()> {
        if let Some(store) = &self.store {
            let json = serde_json::to_string(profile)?;
            store.kv_set("honcho_profile", &profile.user_id, &json)?;
        }
        self.profiles
            .write()
            .insert(profile.user_id.clone(), profile.clone());
        Ok(())
    }

    pub fn record_observation(
        &self,
        user_id: &str,
        category: ObservationCategory,
        content: &str,
        confidence: f32,
        session_id: Option<&str>,
    ) -> Result<UserObservation> {
        let cleaned = truncate_honcho_chars(content.trim(), MAX_HONCHO_ITEM_CHARS);
        if cleaned.is_empty() {
            return Err(TelegramError::Validation(
                "Observation content cannot be empty".into(),
            ));
        }

        let mut profile = self.load_or_default(user_id)?;
        let now = now_ms();
        let clamped_conf = confidence.clamp(0.0, 1.0);
        let norm_key = normalize_observation_key(&cleaned);

        if let Some(existing) = profile.observations.iter_mut().find(|o| {
            o.category == category && normalize_observation_key(&o.content) == norm_key
        }) {
            existing.confidence = existing.confidence.max(clamped_conf);
            existing.observed_at_ms = now;
            if session_id.is_some() {
                existing.session_id = session_id.map(ToString::to_string);
            }
            let cloned = existing.clone();
            Self::push_category_item(&mut profile, category, &cloned.content);
            Self::enforce_profile_bounds(&mut profile);
            Self::rebuild_summary(&mut profile);
            profile.updated_at_ms = now;
            self.save_profile(&profile)?;
            return Ok(cloned);
        }

        let obs = UserObservation {
            id: format!("obs_{}", uuid::Uuid::new_v4().simple()),
            category,
            content: cleaned.clone(),
            confidence: clamped_conf,
            session_id: session_id.map(ToString::to_string),
            observed_at_ms: now,
        };
        profile.observations.push(obs.clone());

        Self::push_category_item(&mut profile, category, &cleaned);
        Self::enforce_profile_bounds(&mut profile);
        Self::rebuild_summary(&mut profile);
        profile.updated_at_ms = now;
        self.save_profile(&profile)?;
        Ok(obs)
    }

    fn push_category_item(
        profile: &mut DialecticProfile,
        category: ObservationCategory,
        cleaned: &str,
    ) {
        let target_vec = match category {
            ObservationCategory::Preference => &mut profile.preferences,
            ObservationCategory::Dislike => &mut profile.dislikes,
            ObservationCategory::Goal => &mut profile.recurring_goals,
            ObservationCategory::CommunicationStyle => &mut profile.communication_style,
            ObservationCategory::Fact => &mut profile.facts,
            ObservationCategory::Skill => &mut profile.skills,
        };
        let norm_key = normalize_observation_key(cleaned);
        target_vec.retain(|item| normalize_observation_key(item) != norm_key);
        target_vec.push(cleaned.to_string());
        if target_vec.len() > MAX_HONCHO_ITEMS_PER_CATEGORY {
            let overflow = target_vec.len() - MAX_HONCHO_ITEMS_PER_CATEGORY;
            target_vec.drain(0..overflow);
        }
    }

    /// Prunes stale observations and enforces bounded category caps so profiles remain compact
    /// and never accumulate unbounded historical noise.
    fn enforce_profile_bounds(profile: &mut DialecticProfile) {
        for list in [
            &mut profile.preferences,
            &mut profile.dislikes,
            &mut profile.recurring_goals,
            &mut profile.communication_style,
            &mut profile.facts,
            &mut profile.skills,
        ] {
            dedup_tail_bounded(list, MAX_HONCHO_ITEMS_PER_CATEGORY);
        }

        if profile.observations.len() > MAX_HONCHO_OBSERVATIONS {
            // Keep the most recent observations (breaking ties by higher confidence), then restore
            // chronological order so newer entries stay at the tail.
            profile.observations.sort_by(|a, b| {
                b.observed_at_ms
                    .cmp(&a.observed_at_ms)
                    .then_with(|| b.confidence.total_cmp(&a.confidence))
                    .then_with(|| a.id.cmp(&b.id))
            });
            profile.observations.truncate(MAX_HONCHO_OBSERVATIONS);
            profile
                .observations
                .sort_by(|a, b| a.observed_at_ms.cmp(&b.observed_at_ms));
        }
    }

    /// Deterministically extracts user modeling signals from a natural user message, capturing
    /// communication style, explicit negative preferences/dislikes, recurring interest domains,
    /// goals, facts, and skills.
    pub fn ingest_user_message(
        &self,
        user_id: &str,
        session_id: Option<&str>,
        text: &str,
    ) -> Result<Vec<UserObservation>> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') {
            return Ok(Vec::new());
        }

        let lower = trimmed.to_lowercase();
        let mut recorded = Vec::new();

        // Communication style cues
        let style_markers = [
            ("concise", "Prefers concise responses"),
            ("brief", "Prefers brief responses"),
            ("detailed", "Prefers detailed explanations"),
            ("step by step", "Prefers step-by-step explanations"),
            ("用中文", "Prefers communicating in Chinese"),
            ("reply in chinese", "Prefers communicating in Chinese"),
            ("reply in english", "Prefers communicating in English"),
            ("简洁", "Prefers concise Chinese responses"),
            ("详细", "Prefers detailed explanations"),
        ];
        for (marker, summary) in style_markers {
            if lower.contains(marker) {
                recorded.push(self.record_observation(
                    user_id,
                    ObservationCategory::CommunicationStyle,
                    summary,
                    0.82,
                    session_id,
                )?);
            }
        }

        // Explicit negative preferences / dislikes (checked BEFORE positive cues so phrases like
        // "not interested in X" or "我不喜欢X" are never misclassified as positive preferences).
        let dislike_cues = [
            "不想看",
            "别给我发",
            "不要给我发",
            "不感兴趣",
            "不要推送",
            "别推送",
            "别再推",
            "少推",
            "少给我推",
            "不要再发",
            "别再发",
            "不喜欢",
            "不关注",
            "讨厌看",
            "屏蔽",
            "stop showing",
            "not interested in",
            "not interested",
            "don't show",
            "do not show",
            "stop sending",
            "don't send me",
            "do not send me",
            "don't want to see",
            "do not want to see",
            "never show",
            "hide posts about",
            "avoid ",
            "dislike ",
        ];

        // Positive preferences & recurring interest / domain cues
        let pref_and_interest_cues = [
            "i prefer ",
            "always use ",
            "please always ",
            "don't use ",
            "never use ",
            "interested in ",
            "exploring ",
            "deep dive into ",
            "diving into ",
            "learning about ",
            "curious about ",
            "researching ",
            "following ",
            "我喜欢",
            "我偏好",
            "以后请",
            "最近在研究",
            "最近在关注",
            "最近在看",
            "最近在学",
            "想了解",
            "感兴趣",
            "关注",
            "深入研究",
        ];

        let goal_cues = [
            "working on ",
            "building ",
            "my goal is ",
            "planning to ",
            "i want to ship",
            "正在做",
            "正在开发",
            "正在构建",
            "目标是",
            "计划做",
            "打算做",
        ];

        let skill_cues = [
            "i specialize in ",
            "experienced in ",
            "proficient in ",
            "我擅长",
            "我熟悉",
        ];

        let fact_cues = [
            "i work with ",
            "i use rust",
            "i am a ",
            "my name is ",
            "我是",
            "我是一名",
        ];

        for sentence in trimmed.split(['.', '\n', '。', '!', '！', ';', '；']) {
            let s = sentence.trim();
            let sl = s.to_lowercase();
            if s.chars().count() < 6 {
                continue;
            }
            if dislike_cues.iter().any(|cue| sl.contains(cue)) {
                recorded.push(self.record_observation(
                    user_id,
                    ObservationCategory::Dislike,
                    s,
                    0.90,
                    session_id,
                )?);
                continue;
            }
            if pref_and_interest_cues.iter().any(|cue| sl.contains(cue)) {
                recorded.push(self.record_observation(
                    user_id,
                    ObservationCategory::Preference,
                    s,
                    0.85,
                    session_id,
                )?);
            }
            if goal_cues.iter().any(|cue| sl.contains(cue)) {
                recorded.push(self.record_observation(
                    user_id,
                    ObservationCategory::Goal,
                    s,
                    0.78,
                    session_id,
                )?);
            }
            if skill_cues.iter().any(|cue| sl.contains(cue)) {
                recorded.push(self.record_observation(
                    user_id,
                    ObservationCategory::Skill,
                    s,
                    0.82,
                    session_id,
                )?);
            }
            if fact_cues.iter().any(|cue| sl.contains(cue)) {
                recorded.push(self.record_observation(
                    user_id,
                    ObservationCategory::Fact,
                    s,
                    0.80,
                    session_id,
                )?);
            }
        }

        Ok(recorded)
    }

    pub fn profile(&self, user_id: &str) -> Result<DialecticProfile> {
        self.load_or_default(user_id)
    }

    /// Exports a clean, read-only [`DialecticProfileSnapshot`] for `user_id` (using canonical
    /// key normalization + legacy read fallback) suitable for feeding `FabushiFeedService`
    /// user profiling and autonomous reflection pipelines.
    pub fn export_user_profile_signals(&self, user_id: &str) -> DialecticProfileSnapshot {
        let canonical = normalize_honcho_user_id(user_id);
        match self.load_or_default(&canonical) {
            Ok(profile) => DialecticProfileSnapshot::from(profile),
            Err(_) => DialecticProfileSnapshot {
                user_id: canonical,
                ..Default::default()
            },
        }
    }

    /// Exports and merges profile signals across an ordered list of candidate keys belonging to
    /// the same user/session context (e.g. `["user_42", "chat_100", "default_user"]`).
    pub fn export_merged_profile_signals(&self, candidate_keys: &[&str]) -> DialecticProfileSnapshot {
        let primary = candidate_keys
            .first()
            .map(|k| normalize_honcho_user_id(k))
            .unwrap_or_else(|| DEFAULT_HONCHO_USER_ID.to_string());
        let mut acc = Self::empty_profile(primary.clone());
        let mut seen = HashSet::new();
        let mut found_any = false;

        for raw in candidate_keys {
            let norm = normalize_honcho_user_id(raw);
            if !seen.insert(norm.clone()) {
                continue;
            }
            if let Ok(profile) = self.load_or_default(&norm) {
                if Self::profile_has_content(&profile) {
                    if !found_any {
                        acc = profile;
                        acc.user_id = primary.clone();
                        found_any = true;
                    } else {
                        Self::merge_into_profile(&mut acc, profile);
                    }
                }
            }
        }

        DialecticProfileSnapshot::from(acc)
    }

    pub fn query(&self, user_id: &str, question: &str) -> Result<DialecticQueryResult> {
        let canonical = normalize_honcho_user_id(user_id);
        let profile = self.load_or_default(&canonical)?;
        let q_lower = question.trim().to_lowercase();
        let terms: Vec<&str> = q_lower
            .split(|c: char| !c.is_alphanumeric() && !is_cjk_char(c))
            .filter(|t| !t.is_empty())
            .collect();

        let mut scored: Vec<(usize, UserObservation)> = profile
            .observations
            .iter()
            .filter_map(|obs| {
                let hay = format!("{} {}", obs.category.as_str(), obs.content).to_lowercase();
                let mut score = 0usize;
                if !q_lower.is_empty() && hay.contains(&q_lower) {
                    score += 5;
                }
                for term in &terms {
                    if hay.contains(term) {
                        score += 2;
                    }
                }
                if score > 0 || q_lower.is_empty() {
                    Some((score, obs.clone()))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.observed_at_ms.cmp(&a.1.observed_at_ms))
        });

        let matched_observations: Vec<UserObservation> =
            scored.into_iter().take(10).map(|(_, o)| o).collect();

        let answer = if matched_observations.is_empty() {
            if profile.summary.is_empty() {
                format!("No recorded dialectic observations yet for user '{canonical}'.")
            } else {
                format!(
                    "No exact match for '{question}', current profile summary: {}",
                    profile.summary
                )
            }
        } else {
            let bullets = matched_observations
                .iter()
                .map(|o| {
                    format!(
                        "[{} | {:.0}%] {}",
                        o.category.as_str(),
                        o.confidence * 100.0,
                        o.content
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("Dialectic insights for '{canonical}': {bullets}")
        };

        Ok(DialecticQueryResult {
            user_id: canonical,
            query: question.to_string(),
            answer,
            matched_observations,
        })
    }

    pub fn render_prompt_summary(&self, user_id: &str) -> Result<String> {
        let profile = self.load_or_default(user_id)?;
        Ok(profile.summary)
    }

    fn rebuild_summary(profile: &mut DialecticProfile) {
        let mut parts = Vec::new();
        let tail_slice = |items: &[String]| -> String {
            let start = items
                .len()
                .saturating_sub(MAX_HONCHO_SUMMARY_ITEMS_PER_SECTION);
            items[start..].join("; ")
        };
        if !profile.communication_style.is_empty() {
            parts.push(format!("Style: {}", tail_slice(&profile.communication_style)));
        }
        if !profile.preferences.is_empty() {
            parts.push(format!("Preferences: {}", tail_slice(&profile.preferences)));
        }
        if !profile.dislikes.is_empty() {
            parts.push(format!("Avoid/Dislikes: {}", tail_slice(&profile.dislikes)));
        }
        if !profile.recurring_goals.is_empty() {
            parts.push(format!("Goals: {}", tail_slice(&profile.recurring_goals)));
        }
        if !profile.facts.is_empty() {
            parts.push(format!("Facts: {}", tail_slice(&profile.facts)));
        }
        if !profile.skills.is_empty() {
            parts.push(format!("Skills: {}", tail_slice(&profile.skills)));
        }
        profile.summary = parts.join("\n");
    }
}

fn normalize_observation_key(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn truncate_honcho_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn dedup_tail_bounded(items: &mut Vec<String>, cap: usize) {
    let mut seen = HashSet::new();
    let mut kept_rev = Vec::with_capacity(items.len().min(cap));
    for item in items.iter().rev() {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = normalize_observation_key(trimmed);
        if seen.insert(key) {
            kept_rev.push(trimmed.to_string());
            if kept_rev.len() >= cap {
                break;
            }
        }
    }
    kept_rev.reverse();
    *items = kept_rev;
}

fn merge_unique_bounded(target: &mut Vec<String>, incoming: &[String], cap: usize) {
    for item in incoming {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = normalize_observation_key(trimmed);
        if !target.iter().any(|e| normalize_observation_key(e) == key) {
            target.push(trimmed.to_string());
        }
    }
    dedup_tail_bounded(target, cap);
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

// =============================================================================
// MemoryProvider Trait & Registry
// =============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySearchItem {
    pub provider: String,
    pub category: String,
    pub content: String,
    pub relevance: f32,
}

pub trait MemoryProvider: Send + Sync {
    fn name(&self) -> &str;
    fn recall(&self, user_id: &str, query: &str, limit: usize) -> Result<Vec<MemorySearchItem>>;
    fn store(&self, user_id: &str, category: &str, content: &str) -> Result<()>;
    fn summarize(&self, user_id: &str) -> Result<String>;
}

/// Built-in provider backed by `MemoryManager` (`MEMORY.md` / `USER.md`).
pub struct LocalFileMemoryProvider {
    manager: MemoryManager,
}

impl LocalFileMemoryProvider {
    pub fn new(manager: MemoryManager) -> Self {
        Self { manager }
    }
}

impl MemoryProvider for LocalFileMemoryProvider {
    fn name(&self) -> &str {
        "local_file"
    }

    fn recall(&self, _user_id: &str, query: &str, limit: usize) -> Result<Vec<MemorySearchItem>> {
        let q = query.trim().to_lowercase();
        let mut results = Vec::new();
        for (target, label) in [
            (MemoryTarget::Memory, "memory"),
            (MemoryTarget::User, "user"),
        ] {
            let read = self.manager.read(target)?;
            for entry in read.entries {
                if q.is_empty() || entry.to_lowercase().contains(&q) {
                    results.push(MemorySearchItem {
                        provider: self.name().into(),
                        category: label.into(),
                        content: entry,
                        relevance: if q.is_empty() { 0.5 } else { 0.9 },
                    });
                }
            }
        }
        results.truncate(limit);
        Ok(results)
    }

    fn store(&self, _user_id: &str, category: &str, content: &str) -> Result<()> {
        let target = MemoryTarget::parse(category).unwrap_or(MemoryTarget::Memory);
        self.manager.add(target, content)?;
        Ok(())
    }

    fn summarize(&self, _user_id: &str) -> Result<String> {
        let mem = self.manager.read(MemoryTarget::Memory)?;
        let user = self.manager.read(MemoryTarget::User)?;
        Ok(format!(
            "MEMORY ({}/{}): {} entries | USER ({}/{}): {} entries",
            mem.char_count,
            mem.char_limit,
            mem.entries.len(),
            user.char_count,
            user.char_limit,
            user.entries.len()
        ))
    }
}

/// Built-in provider backed by `HermesStateStore` (`kv_state` + `session_search`).
pub struct SqliteMemoryProvider {
    store: HermesStateStore,
}

impl SqliteMemoryProvider {
    pub fn new(store: HermesStateStore) -> Self {
        Self { store }
    }
}

impl MemoryProvider for SqliteMemoryProvider {
    fn name(&self) -> &str {
        "sqlite_store"
    }

    fn recall(&self, user_id: &str, query: &str, limit: usize) -> Result<Vec<MemorySearchItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut items = Vec::with_capacity(limit.min(64));
        let ns = format!("user_mem:{user_id}");
        let trimmed = query.trim();
        for (k, v) in self.store.kv_search(&ns, trimmed, limit)? {
            items.push(MemorySearchItem {
                provider: self.name().into(),
                category: k,
                content: v,
                relevance: if trimmed.is_empty() { 0.5 } else { 0.85 },
            });
        }
        if !trimmed.is_empty() && items.len() < limit {
            let remaining = limit - items.len();
            for hit in self.store.session_search(trimmed, None, remaining)? {
                items.push(MemorySearchItem {
                    provider: self.name().into(),
                    category: format!("session:{}", hit.session_id),
                    content: hit.snippet,
                    relevance: 0.75,
                });
            }
        }
        items.truncate(limit);
        Ok(items)
    }

    fn store(&self, user_id: &str, category: &str, content: &str) -> Result<()> {
        let ns = format!("user_mem:{user_id}");
        let key = format!("{category}:{}", uuid::Uuid::new_v4().simple());
        self.store.kv_set(&ns, &key, content)
    }

    fn summarize(&self, user_id: &str) -> Result<String> {
        let ns = format!("user_mem:{user_id}");
        let count = self.store.kv_count(&ns)?;
        Ok(format!("SQLite stored user memories: {count}"))
    }
}

/// Built-in provider backed by `HonchoDialectics`.
pub struct HonchoMemoryProvider {
    honcho: HonchoDialectics,
}

impl HonchoMemoryProvider {
    pub fn new(honcho: HonchoDialectics) -> Self {
        Self { honcho }
    }
}

impl MemoryProvider for HonchoMemoryProvider {
    fn name(&self) -> &str {
        "honcho"
    }

    fn recall(&self, user_id: &str, query: &str, limit: usize) -> Result<Vec<MemorySearchItem>> {
        let res = self.honcho.query(user_id, query)?;
        Ok(res
            .matched_observations
            .into_iter()
            .take(limit)
            .map(|o| MemorySearchItem {
                provider: self.name().into(),
                category: o.category.as_str().to_string(),
                content: o.content,
                relevance: o.confidence,
            })
            .collect())
    }

    fn store(&self, user_id: &str, category: &str, content: &str) -> Result<()> {
        self.honcho.record_observation(
            user_id,
            ObservationCategory::parse(category),
            content,
            0.85,
            None,
        )?;
        Ok(())
    }

    fn summarize(&self, user_id: &str) -> Result<String> {
        self.honcho.render_prompt_summary(user_id)
    }
}

/// Registry orchestrating multiple `MemoryProvider` plugins.
#[derive(Clone, Default)]
pub struct MemoryProviderRegistry {
    providers: Arc<RwLock<HashMap<String, Arc<dyn MemoryProvider>>>>,
    active_order: Arc<RwLock<Vec<String>>>,
}

impl std::fmt::Debug for MemoryProviderRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryProviderRegistry")
            .field("providers", &self.list_providers())
            .finish()
    }
}

impl MemoryProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, provider: Arc<dyn MemoryProvider>) {
        let name = provider.name().to_string();
        self.providers.write().insert(name.clone(), provider);
        let mut order = self.active_order.write();
        if !order.contains(&name) {
            order.push(name);
        }
    }

    pub fn list_providers(&self) -> Vec<String> {
        self.active_order.read().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn test_sqlite_memory_provider_indexed_recall_isolation_update_delete_and_cjk() {
        let store = HermesStateStore::open_in_memory().expect("in-memory store");
        assert!(store.kv_fts5_available(), "FTS5 must be available in bundled SQLite");
        let provider = SqliteMemoryProvider::new(store.clone());

        store
            .kv_set("user_mem:alice", "note:1", "Rust ownership playbook for zero-copy parsers")
            .unwrap();
        store
            .kv_set("user_mem:alice", "note:2", "部署架构检查清单：先跑护栏脚本再发版")
            .unwrap();
        store
            .kv_set("user_mem:bob", "note:1", "Rust ownership secret owned strictly by Bob")
            .unwrap();

        // Namespace isolation: Alice must NEVER see Bob's entries.
        let alice_hits = provider.recall("alice", "ownership", 10).unwrap();
        assert_eq!(alice_hits.len(), 1);
        assert!(alice_hits[0].content.contains("zero-copy"));

        // Prefix & mid-word substring match
        let sub_hits = provider.recall("alice", "playb", 10).unwrap();
        assert_eq!(sub_hits.len(), 1);
        let infix_hits = provider.recall("alice", "wnersh", 10).unwrap();
        assert_eq!(infix_hits.len(), 1);

        // CJK recall
        let cjk_hits = provider.recall("alice", "部署架构", 10).unwrap();
        assert_eq!(cjk_hits.len(), 1);

        // Update trigger keeps FTS5 index synchronized (old term gone, new term indexed)
        store
            .kv_set("user_mem:alice", "note:1", "Tokio scheduler architecture guide")
            .unwrap();
        assert!(provider.recall("alice", "ownership", 10).unwrap().is_empty());
        assert_eq!(provider.recall("alice", "scheduler", 10).unwrap().len(), 1);

        // Delete trigger removes entry from FTS5 index
        assert!(store.kv_delete("user_mem:alice", "note:1").unwrap());
        assert!(provider.recall("alice", "scheduler", 10).unwrap().is_empty());

        // Summarize uses O(log N) kv_count
        assert_eq!(
            provider.summarize("alice").unwrap(),
            "SQLite stored user memories: 1"
        );
    }

    #[test]
    fn test_perf_proof_sqlite_memory_recall_100x_speedup_over_full_table_ram_scan() {
        let store = HermesStateStore::open_in_memory().expect("in-memory store");
        assert!(store.kv_fts5_available());
        let ns = "user_mem:perf_u1";
        let n = 20_000usize;

        let owned_entries: Vec<(String, String)> = (0..n)
            .map(|i| {
                let k = format!("fact:{i:05}");
                let v = if (17_870..17_875).contains(&i) {
                    format!(
                        "Runbook entry #{i}: hyperion_quantum_quorum_checkpoint validated across cluster nodes with zero drift"
                    )
                } else if (4_320..4_325).contains(&i) {
                    format!(
                        "Architecture decision #{i}: obsidian_fenwick_telemetry_index replaces linear scan on scroll"
                    )
                } else {
                    format!(
                        "Routine operational telemetry snapshot #{i:05} covering workspace sync, session checkpoints, background jobs, and provider latency metrics."
                    )
                };
                (k, v)
            })
            .collect();
        let batch_refs: Vec<(&str, &str)> = owned_entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        store.kv_set_batch(ns, &batch_refs).unwrap();

        let provider = SqliteMemoryProvider::new(store.clone());
        let queries = [
            "hyperion_quantum_quorum_checkpoint",
            "obsidian_fenwick_telemetry_index",
        ];

        // Reference naive full-table RAM scan (exact prior implementation)
        let naive_recall = |q: &str, limit: usize| -> Vec<(String, String)> {
            let ql = q.trim().to_lowercase();
            let mut out = Vec::new();
            for (k, v) in store.kv_list(ns).unwrap() {
                if ql.is_empty()
                    || k.to_lowercase().contains(&ql)
                    || v.to_lowercase().contains(&ql)
                {
                    out.push((k, v));
                }
            }
            out.truncate(limit);
            out
        };

        // Verify exact set equivalence first (zero query-result caching — live SQLite FTS5 every call)
        for q in queries {
            let expected = naive_recall(q, 5);
            let actual = provider.recall("perf_u1", q, 5).unwrap();
            assert_eq!(actual.len(), 5);
            assert_eq!(actual.len(), expected.len());
            let mut exp_keys: Vec<&str> = expected.iter().map(|(k, _)| k.as_str()).collect();
            let mut act_keys: Vec<&str> = actual.iter().map(|it| it.category.as_str()).collect();
            exp_keys.sort_unstable();
            act_keys.sort_unstable();
            assert_eq!(act_keys, exp_keys);
        }

        let rounds = 6usize;
        let t_naive = Instant::now();
        let mut naive_hits = 0usize;
        for _ in 0..rounds {
            for q in queries {
                naive_hits += naive_recall(q, 5).len();
            }
        }
        let naive_us = t_naive.elapsed().as_micros().max(1);

        let t_opt = Instant::now();
        let mut opt_hits = 0usize;
        for _ in 0..rounds {
            for q in queries {
                opt_hits += provider.recall("perf_u1", q, 5).unwrap().len();
            }
        }
        let opt_us = t_opt.elapsed().as_micros().max(1);

        assert_eq!(naive_hits, opt_hits);
        let speedup = (naive_us as f64) / (opt_us as f64);
        eprintln!(
            "[perf_proof] SqliteMemoryProvider::recall FTS5 vs full-table RAM scan (N={n}, queries={}): naive={naive_us}us opt={opt_us}us speedup={speedup:.1}x",
            rounds * queries.len()
        );
        assert!(
            speedup >= 100.0,
            "expected >=100x algorithmic speedup from SQLite FTS5 index over full-table kv_list RAM scan, got {speedup:.1}x (naive={naive_us}us, opt={opt_us}us)"
        );
    }

    #[test]
    fn test_honcho_user_id_normalization_and_legacy_fallback_isolation() {
        assert_eq!(normalize_honcho_user_id(""), "default_user");
        assert_eq!(normalize_honcho_user_id("default"), "default_user");
        assert_eq!(normalize_honcho_user_id("DEFAULT_USER"), "default_user");
        assert_eq!(normalize_honcho_user_id("local"), "default_user");
        assert_eq!(normalize_honcho_user_id("42"), "user_42");
        assert_eq!(normalize_honcho_user_id("user:42"), "user_42");
        assert_eq!(normalize_honcho_user_id("u:42"), "user_42");
        assert_eq!(normalize_honcho_user_id("user_42"), "user_42");
        assert_eq!(normalize_honcho_user_id("chat:9001"), "chat_9001");
        assert_eq!(normalize_honcho_user_id("chat_-1005"), "chat_-1005");
        assert_eq!(normalize_honcho_user_id("alice"), "alice");

        let store = HermesStateStore::open_in_memory().expect("in-memory store");

        // Legacy persisted JSON BEFORE the `dislikes` field existed, stored under `"default"`
        // and `"42"` and `"chat_777"`.
        let legacy_default_json = r#"{
            "user_id": "default",
            "summary": "Preferences: Rust systems",
            "preferences": ["Rust systems"],
            "recurring_goals": ["Ship v2.38"],
            "communication_style": [],
            "facts": [],
            "skills": [],
            "observations": [],
            "updated_at_ms": 1700000001000
        }"#;
        store
            .kv_set("honcho_profile", "default", legacy_default_json)
            .unwrap();

        let legacy_numeric_json = r#"{
            "user_id": "42",
            "summary": "Facts: Staff engineer",
            "preferences": ["AI alignment research"],
            "recurring_goals": [],
            "communication_style": [],
            "facts": ["Staff engineer"],
            "skills": ["Rust"],
            "observations": [],
            "updated_at_ms": 1700000002000
        }"#;
        store
            .kv_set("honcho_profile", "42", legacy_numeric_json)
            .unwrap();

        let honcho = HonchoDialectics::with_store(store.clone());

        // Reading via `"default_user"` recovers legacy `"default"` profile with empty dislikes.
        let def_prof = honcho.profile("default_user").unwrap();
        assert_eq!(def_prof.user_id, "default_user");
        assert_eq!(def_prof.preferences, vec!["Rust systems"]);
        assert!(def_prof.dislikes.is_empty());

        // Reading via `"user:42"` or `"user_42"` recovers legacy `"42"` profile cleanly.
        let u42_snap = honcho.export_user_profile_signals("user:42");
        assert_eq!(u42_snap.user_id, "user_42");
        assert_eq!(u42_snap.preferences, vec!["AI alignment research"]);
        assert_eq!(u42_snap.facts, vec!["Staff engineer"]);
        assert_eq!(u42_snap.skills, vec!["Rust"]);

        // Multi-tenant isolation: `"user_99"` MUST NOT inherit `"default"` or `"42"` data.
        let u99_snap = honcho.export_user_profile_signals("user_99");
        assert_eq!(u99_snap.user_id, "user_99");
        assert!(u99_snap.is_empty());

        // Legacy single-user Desktop `chat_*` fallback when `"default_user"` has no direct row.
        let chat_only_store = HermesStateStore::open_in_memory().expect("chat-only store");
        let legacy_chat_json = r#"{
            "user_id": "chat_888",
            "summary": "Preferences: 量子计算进展",
            "preferences": ["量子计算进展"],
            "recurring_goals": [],
            "communication_style": [],
            "facts": [],
            "skills": [],
            "observations": [],
            "updated_at_ms": 1700000003000
        }"#;
        chat_only_store
            .kv_set("honcho_profile", "chat_888", legacy_chat_json)
            .unwrap();
        let chat_honcho = HonchoDialectics::with_store(chat_only_store);
        let recovered = chat_honcho.export_user_profile_signals("default");
        assert_eq!(recovered.user_id, "default_user");
        assert_eq!(recovered.preferences, vec!["量子计算进展"]);
        // Explicit tenant ID on the same store still stays completely isolated.
        assert!(chat_honcho.export_user_profile_signals("user_101").is_empty());
    }

    #[test]
    fn test_honcho_ingest_interests_dislikes_and_export_snapshot() {
        let store = HermesStateStore::open_in_memory().expect("in-memory store");
        let honcho = HonchoDialectics::with_store(store);

        let zh_msg = "最近在研究推荐系统多目标排序。想了解端侧量化推理架构！不要给我发小程序启动超时和状态轮询日志；我对八卦新闻不感兴趣。我擅长分布式存储，正在做 Fabushi 推荐引擎。";
        honcho
            .ingest_user_message("user:77", Some("sess_zh"), zh_msg)
            .unwrap();

        let en_msg = "I'm exploring speculative decoding for local LLMs. Deep dive into ranking calibration. Stop showing operational retry logs! Not interested in crypto hype. Avoid generic productivity tips.";
        honcho
            .ingest_user_message("77", Some("sess_en"), en_msg)
            .unwrap();

        let snap = honcho.export_user_profile_signals("user_77");
        assert_eq!(snap.user_id, "user_77");
        assert!(!snap.is_empty());

        // Recurring interest cues land in `preferences`
        assert!(snap.preferences.iter().any(|p| p.contains("推荐系统多目标排序")));
        assert!(snap.preferences.iter().any(|p| p.contains("端侧量化推理架构")));
        assert!(snap.preferences.iter().any(|p| p.contains("speculative decoding")));
        assert!(snap.preferences.iter().any(|p| p.contains("ranking calibration")));

        // Explicit negative cues land strictly in `dislikes`, NEVER misclassified into `preferences`
        assert!(snap.dislikes.iter().any(|d| d.contains("小程序启动超时")));
        assert!(snap.dislikes.iter().any(|d| d.contains("八卦新闻不感兴趣")));
        assert!(snap.dislikes.iter().any(|d| d.contains("operational retry logs")));
        assert!(snap.dislikes.iter().any(|d| d.contains("crypto hype")));
        assert!(snap.dislikes.iter().any(|d| d.contains("generic productivity tips")));
        assert!(
            !snap
                .preferences
                .iter()
                .any(|p| p.contains("crypto hype") || p.contains("八卦新闻")),
            "negative cues must never leak into preferences"
        );

        // Goals, skills, and summary are populated cleanly
        assert!(snap.recurring_goals.iter().any(|g| g.contains("Fabushi 推荐引擎")));
        assert!(snap.skills.iter().any(|s| s.contains("分布式存储")));
        assert!(snap.summary.contains("Avoid/Dislikes:"));
        assert!(!snap.observations.is_empty());

        // Merged export combines primary user + chat fallback cleanly
        honcho
            .record_observation(
                "chat_555",
                ObservationCategory::Fact,
                "Based in Singapore",
                0.9,
                None,
            )
            .unwrap();
        let merged = honcho.export_merged_profile_signals(&["user_77", "chat_555"]);
        assert_eq!(merged.user_id, "user_77");
        assert!(merged.facts.iter().any(|f| f.contains("Singapore")));
        assert!(merged.preferences.iter().any(|p| p.contains("推荐系统多目标排序")));
    }

    #[test]
    fn test_honcho_bounded_caps_dedup_and_recency_pruning() {
        let honcho = HonchoDialectics::in_memory();

        // Insert more than MAX_HONCHO_ITEMS_PER_CATEGORY preferences and MAX_HONCHO_OBSERVATIONS total.
        for i in 0..50usize {
            honcho
                .record_observation(
                    "default",
                    ObservationCategory::Preference,
                    &format!("Pref topic #{i:02}"),
                    0.8,
                    Some("s1"),
                )
                .unwrap();
            honcho
                .record_observation(
                    "default_user",
                    ObservationCategory::Dislike,
                    &format!("Dislike topic #{i:02}"),
                    0.9,
                    Some("s1"),
                )
                .unwrap();
            honcho
                .record_observation(
                    "default_user",
                    ObservationCategory::Goal,
                    &format!("Goal item #{i:02}"),
                    0.75,
                    Some("s1"),
                )
                .unwrap();
        }

        // Duplicate with different whitespace/case refreshes instead of duplicating
        honcho
            .record_observation(
                "default_user",
                ObservationCategory::Preference,
                "  pref   topic   #49  ",
                0.95,
                Some("s2"),
            )
            .unwrap();

        let snap = honcho.export_user_profile_signals("default_user");
        assert_eq!(snap.preferences.len(), MAX_HONCHO_ITEMS_PER_CATEGORY);
        assert_eq!(snap.dislikes.len(), MAX_HONCHO_ITEMS_PER_CATEGORY);
        assert_eq!(snap.recurring_goals.len(), MAX_HONCHO_ITEMS_PER_CATEGORY);
        assert!(snap.observations.len() <= MAX_HONCHO_OBSERVATIONS);

        // Oldest items were evicted while newest items remain at the tail
        assert!(
            !snap.preferences.iter().any(|p| p == "Pref topic #00"),
            "oldest preferences beyond cap must be pruned"
        );
        assert_eq!(
            snap.preferences.last().map(String::as_str),
            Some("Pref topic #49")
        );
        assert_eq!(
            snap
                .preferences
                .iter()
                .filter(|p| p.eq_ignore_ascii_case("Pref topic #49"))
                .count(),
            1,
            "normalized duplicate must not create second entry"
        );
    }
}
