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

fn default_quiet_hours_start_hour() -> u8 {
    23
}

fn default_quiet_hours_end_hour() -> u8 {
    8
}

fn default_quiet_hours_tz() -> String {
    "UTC".to_string()
}

fn default_daily_proactive_token_cap() -> u64 {
    30_000
}

fn default_daily_chat_nudge_cap() -> u32 {
    4
}

fn default_daily_moment_cap() -> u32 {
    3
}

fn default_min_chat_cooldown_secs() -> u64 {
    1_800
}

/// Real, persistent per-bot runtime policy enforced across agent turns, computer use,
/// local scripts/workflows, file tools, folder confinement, proactive butler scheduling,
/// and LLM model failover.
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
    #[serde(default = "default_true")]
    pub proactive_enabled: bool,
    #[serde(default = "default_true")]
    pub proactive_idle_only: bool,
    #[serde(default = "default_true")]
    pub quiet_hours_enabled: bool,
    #[serde(default = "default_quiet_hours_start_hour")]
    pub quiet_hours_start_hour: u8,
    #[serde(default = "default_quiet_hours_end_hour")]
    pub quiet_hours_end_hour: u8,
    #[serde(default = "default_quiet_hours_tz")]
    pub quiet_hours_tz: String,
    #[serde(default = "default_daily_proactive_token_cap")]
    pub daily_proactive_token_cap: u64,
    #[serde(default = "default_daily_chat_nudge_cap")]
    pub daily_chat_nudge_cap: u32,
    #[serde(default = "default_daily_moment_cap")]
    pub daily_moment_cap: u32,
    #[serde(default = "default_min_chat_cooldown_secs")]
    pub min_chat_cooldown_secs: u64,
    #[serde(default = "default_true")]
    pub dreaming_enabled: bool,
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
            proactive_enabled: true,
            proactive_idle_only: true,
            quiet_hours_enabled: true,
            quiet_hours_start_hour: default_quiet_hours_start_hour(),
            quiet_hours_end_hour: default_quiet_hours_end_hour(),
            quiet_hours_tz: default_quiet_hours_tz(),
            daily_proactive_token_cap: default_daily_proactive_token_cap(),
            daily_chat_nudge_cap: default_daily_chat_nudge_cap(),
            daily_moment_cap: default_daily_moment_cap(),
            min_chat_cooldown_secs: default_min_chat_cooldown_secs(),
            dreaming_enabled: true,
            updated_at_ms: 0,
        }
    }
}

impl BotRuntimePolicy {
    /// Normalizes limits, whitespace, duplicates, timezone, and enum strings in-place.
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
        self.quiet_hours_start_hour = self.quiet_hours_start_hour.min(23);
        self.quiet_hours_end_hour = self.quiet_hours_end_hour.min(23);
        let tz_trimmed = self.quiet_hours_tz.trim();
        self.quiet_hours_tz = if !tz_trimmed.is_empty()
            && crate::scheduler::parse_timezone(Some(tz_trimmed)).is_ok()
        {
            tz_trimmed.to_string()
        } else {
            default_quiet_hours_tz()
        };
        self.daily_proactive_token_cap = self.daily_proactive_token_cap.min(5_000_000);
        self.daily_chat_nudge_cap = self.daily_chat_nudge_cap.min(100);
        self.daily_moment_cap = self.daily_moment_cap.min(50);
        self.min_chat_cooldown_secs = self.min_chat_cooldown_secs.min(86_400);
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

    fn kv_key_str(bot_key: &str) -> String {
        format!("{BOT_POLICY_KV_PREFIX}{}", bot_key.trim())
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

    /// Returns the effective local policy for a string `bot_id` (routing numeric IDs through
    /// the cached `u64` path so Desktop/Server numeric bot IDs share one canonical key).
    pub fn get_by_key(&self, bot_id: &str) -> BotRuntimePolicy {
        let trimmed = bot_id.trim();
        if trimmed.is_empty() {
            return BotRuntimePolicy::default();
        }
        if let Ok(num) = trimmed.parse::<u64>() {
            if num > 0 {
                return self.get(num);
            }
        }
        let Some(raw) = self
            .state_db
            .kv_get(&Self::kv_key_str(trimmed))
            .ok()
            .flatten()
        else {
            return BotRuntimePolicy::default();
        };
        let mut parsed: BotRuntimePolicy = serde_json::from_str(&raw).unwrap_or_default();
        parsed.normalize();
        parsed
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

    /// Persists a normalized [`BotRuntimePolicy`] for a string `bot_id`.
    pub fn save_by_key(
        &self,
        bot_id: &str,
        mut policy: BotRuntimePolicy,
    ) -> Result<BotRuntimePolicy, StorageError> {
        let trimmed = bot_id.trim();
        if let Ok(num) = trimmed.parse::<u64>() {
            if num > 0 {
                return self.save(num, policy);
            }
        }
        policy.normalize();
        policy.updated_at_ms = Utc::now().timestamp_millis();
        if !trimmed.is_empty() {
            let encoded = serde_json::to_string(&policy)?;
            self.state_db.kv_set(&Self::kv_key_str(trimmed), &encoded)?;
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

    /// Atomically reads, mutates, normalizes, and persists the policy for a string `bot_id`.
    pub fn update_by_key(
        &self,
        bot_id: &str,
        mutate: impl FnOnce(&mut BotRuntimePolicy),
    ) -> Result<BotRuntimePolicy, StorageError> {
        let mut current = self.get_by_key(bot_id);
        mutate(&mut current);
        self.save_by_key(bot_id, current)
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
                p.quiet_hours_tz = "Asia/Shanghai".into();
                p.quiet_hours_start_hour = 22;
                p.quiet_hours_end_hour = 7;
                p.daily_proactive_token_cap = 45_000;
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
        assert_eq!(saved.quiet_hours_tz, "Asia/Shanghai");
        assert_eq!(saved.quiet_hours_start_hour, 22);
        assert_eq!(saved.quiet_hours_end_hour, 7);
        assert_eq!(saved.daily_proactive_token_cap, 45_000);
        assert!(saved.updated_at_ms > 0);
        drop(store1);

        // Fresh store against same SQLite DB must hydrate identical values.
        let (db2, _) = FabushiStateDb::open_with_recovery(&db_path).expect("open db2");
        let store2 = BotPolicyStore::new(Arc::new(db2));
        let loaded = store2.get_persisted(777_000).expect("persisted policy");
        assert_eq!(loaded, saved);
        assert_eq!(store2.get_by_key("777000"), saved);
    }

    #[test]
    fn legacy_policy_json_deserializes_with_safe_proactive_defaults() {
        let legacy = r#"{"access_level":"ask","computer_use":true}"#;
        let mut parsed: BotRuntimePolicy = serde_json::from_str(legacy).expect("parse legacy");
        assert!(parsed.proactive_enabled);
        assert!(parsed.proactive_idle_only);
        assert!(parsed.quiet_hours_enabled);
        assert_eq!(parsed.quiet_hours_start_hour, 23);
        assert_eq!(parsed.quiet_hours_end_hour, 8);
        assert_eq!(parsed.quiet_hours_tz, "UTC");
        assert_eq!(parsed.daily_proactive_token_cap, 30_000);
        assert_eq!(parsed.daily_chat_nudge_cap, 4);
        assert_eq!(parsed.daily_moment_cap, 3);
        assert_eq!(parsed.min_chat_cooldown_secs, 1_800);
        assert!(parsed.dreaming_enabled);

        parsed.quiet_hours_tz = "Invalid/Nowhere".into();
        parsed.quiet_hours_start_hour = 99;
        parsed.normalize();
        assert_eq!(parsed.quiet_hours_tz, "UTC");
        assert_eq!(parsed.quiet_hours_start_hour, 23);
    }
}
