//! Persistent per-bot runtime permissions & configuration policy (`BotPolicyStore`).
//!
//! Backed by the single Layer-1 WAL SQLite database (`FabushiStateDb`) with an in-process
//! read-through cache so Desktop Profile Card toggles (`仅工作区` / `先询问` / `完全访问`,
//! `Computer Use`, `本地脚本`, `备用模型`, `文件夹权限`, `忙碌时新消息策略`) immediately
//! persist across restarts and are enforced directly by `FabushiBotHost`, `HermesEngine`,
//! `DesktopComputerCloudProvider`, and `FabushiWorkflowService` — including for the official
//! `@fabushi_bot` (`777_000`) and offline execution.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::storage::{FabushiStateDb, StorageError};

pub const BOT_POLICY_KV_PREFIX: &str = "bot.runtime_policy.v1.";
pub const MAX_BOT_BACKUP_MODELS: usize = 8;
pub const MAX_BOT_FOLDER_RULES: usize = 8;

/// Canonical 3-tier access permission level matching the Bot Profile Card UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BotAccessLevel {
    /// Restricts writes to the bot workspace and explicitly allowed shared folders;
    /// reads and network remain available.
    Workspace,
    /// Requests explicit user approval before sensitive tools, external writes, or commands.
    #[default]
    Ask,
    /// Direct execution across workspace and local computer without prompting first
    /// (excluded folders and hard OS credential blocklists remain enforced).
    Full,
}

impl BotAccessLevel {
    pub fn as_ui_code(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Ask => "ask",
            Self::Full => "full",
        }
    }

    pub fn as_server_approval_mode(self) -> &'static str {
        match self {
            Self::Workspace => "strict",
            Self::Ask => "prompt",
            Self::Full => "autonomous",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "workspace" | "strict" | "workspace_only" => Self::Workspace,
            "full" | "autonomous" | "yolo" | "auto" | "always" => Self::Full,
            _ => Self::Ask,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_busy_mode() -> String {
    "steer".to_string()
}

/// Real, persistent per-bot runtime policy enforced across agent turns, computer use,
/// local scripts/workflows, file tools, folder confinement, and LLM model failover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotRuntimePolicy {
    pub access_level: BotAccessLevel,
    #[serde(default = "default_true")]
    pub computer_use: bool,
    #[serde(default = "default_true")]
    pub allow_local_scripts: bool,
    #[serde(default = "default_true")]
    pub backup_models_auto: bool,
    #[serde(default)]
    pub backup_models: Vec<String>,
    #[serde(default)]
    pub additional_folders: Vec<String>,
    #[serde(default)]
    pub excluded_folders: Vec<String>,
    #[serde(default = "default_busy_mode")]
    pub busy_mode: String,
    #[serde(default = "default_true")]
    pub allow_autonomous_moments: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona_override: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for BotRuntimePolicy {
    fn default() -> Self {
        Self {
            access_level: BotAccessLevel::Ask,
            computer_use: true,
            allow_local_scripts: true,
            backup_models_auto: true,
            backup_models: Vec::new(),
            additional_folders: Vec::new(),
            excluded_folders: Vec::new(),
            busy_mode: default_busy_mode(),
            allow_autonomous_moments: true,
            persona_override: None,
            updated_at_ms: 0,
        }
    }
}

impl BotRuntimePolicy {
    /// Normalizes limits, whitespace, duplicates, and enum strings in-place.
    pub fn normalize(&mut self) {
        self.backup_models = dedup_bounded(&self.backup_models, MAX_BOT_BACKUP_MODELS, true);
        self.additional_folders = dedup_bounded(&self.additional_folders, MAX_BOT_FOLDER_RULES, false);
        self.excluded_folders = dedup_bounded(&self.excluded_folders, MAX_BOT_FOLDER_RULES, false);
        self.busy_mode = if self.busy_mode.trim().eq_ignore_ascii_case("queue") {
            "queue".to_string()
        } else {
            "steer".to_string()
        };
        if let Some(ref mut p) = self.persona_override {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                self.persona_override = None;
            } else {
                *p = trimmed.to_string();
            }
        }
    }
}

fn dedup_bounded(items: &[String], max_len: usize, ascii_case_insensitive: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let exists = if ascii_case_insensitive {
            out.iter().any(|x| x.eq_ignore_ascii_case(trimmed))
        } else {
            out.iter().any(|x| x == trimmed)
        };
        if !exists {
            out.push(trimmed.to_string());
            if out.len() >= max_len {
                break;
            }
        }
    }
    out
}

/// Thread-safe, SQLite-backed store for [`BotRuntimePolicy`].
pub struct BotPolicyStore {
    state_db: Arc<FabushiStateDb>,
    cache: RwLock<HashMap<u64, BotRuntimePolicy>>,
}

impl std::fmt::Debug for BotPolicyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotPolicyStore")
            .field("cached_bots", &self.cache.read().len())
            .finish()
    }
}

impl BotPolicyStore {
    pub fn new(state_db: Arc<FabushiStateDb>) -> Self {
        Self {
            state_db,
            cache: RwLock::new(HashMap::new()),
        }
    }

    fn kv_key(bot_id: u64) -> String {
        format!("{BOT_POLICY_KV_PREFIX}{bot_id}")
    }

    /// Returns the persisted policy for `bot_id` if one has ever been saved locally.
    pub fn get_persisted(&self, bot_id: u64) -> Option<BotRuntimePolicy> {
        if bot_id == 0 {
            return None;
        }
        if let Some(cached) = self.cache.read().get(&bot_id).cloned() {
            return Some(cached);
        }
        let raw = self.state_db.kv_get(&Self::kv_key(bot_id)).ok().flatten()?;
        let mut parsed: BotRuntimePolicy = serde_json::from_str(&raw).ok()?;
        parsed.normalize();
        self.cache.write().insert(bot_id, parsed.clone());
        Some(parsed)
    }

    /// Returns the effective local policy for `bot_id`, falling back to safe defaults (`Ask`).
    pub fn get(&self, bot_id: u64) -> BotRuntimePolicy {
        self.get_persisted(bot_id).unwrap_or_default()
    }

    /// Persists a full normalized [`BotRuntimePolicy`] to SQLite and updates the in-memory cache.
    pub fn save(
        &self,
        bot_id: u64,
        mut policy: BotRuntimePolicy,
    ) -> Result<BotRuntimePolicy, StorageError> {
        policy.normalize();
        policy.updated_at_ms = Utc::now().timestamp_millis();
        if bot_id > 0 {
            let encoded = serde_json::to_string(&policy)?;
            self.state_db.kv_set(&Self::kv_key(bot_id), &encoded)?;
            self.cache.write().insert(bot_id, policy.clone());
        }
        Ok(policy)
    }

    /// Atomically reads, mutates, normalizes, and persists the policy for `bot_id`.
    pub fn update(
        &self,
        bot_id: u64,
        mutate: impl FnOnce(&mut BotRuntimePolicy),
    ) -> Result<BotRuntimePolicy, StorageError> {
        let mut current = self.get(bot_id);
        mutate(&mut current);
        self.save(bot_id, current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_policy_store_persists_normalizes_and_reloads_from_sqlite() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("state.db");
        let (db1, _) = FabushiStateDb::open_with_recovery(&db_path).expect("open db1");
        let store1 = BotPolicyStore::new(Arc::new(db1));

        assert!(store1.get_persisted(777_000).is_none());
        let saved = store1
            .update(777_000, |p| {
                p.access_level = BotAccessLevel::Workspace;
                p.computer_use = false;
                p.allow_local_scripts = false;
                p.backup_models_auto = false;
                p.backup_models = vec![
                    " gpt-5.4 ".into(),
                    "GPT-5.4".into(),
                    "claude-sonnet-4-5".into(),
                ];
                p.additional_folders = vec![" /tmp/shared ".into(), "/tmp/shared".into()];
                p.excluded_folders = vec!["/etc".into(), "/Users/me/.ssh".into()];
                p.busy_mode = "QUEUE".into();
            })
            .expect("save policy");
        assert_eq!(saved.access_level, BotAccessLevel::Workspace);
        assert!(!saved.computer_use);
        assert!(!saved.allow_local_scripts);
        assert!(!saved.backup_models_auto);
        assert_eq!(saved.backup_models, vec!["gpt-5.4", "claude-sonnet-4-5"]);
        assert_eq!(saved.additional_folders, vec!["/tmp/shared"]);
        assert_eq!(saved.excluded_folders, vec!["/etc", "/Users/me/.ssh"]);
        assert_eq!(saved.busy_mode, "queue");
        assert!(saved.updated_at_ms > 0);
        drop(store1);

        // Fresh store against same SQLite DB must hydrate identical values.
        let (db2, _) = FabushiStateDb::open_with_recovery(&db_path).expect("open db2");
        let store2 = BotPolicyStore::new(Arc::new(db2));
        let loaded = store2.get_persisted(777_000).expect("persisted policy");
        assert_eq!(loaded, saved);
    }
}
