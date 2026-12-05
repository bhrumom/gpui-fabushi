//! Unified Bot, Group, Items, Up-Next, Webhook, Automation, Memory & Relay server operations
//! backed strictly by [`crate::storage::FabushiStateDb`], [`crate::memory::FabushiMemoryService`],
//! and [`crate::mcp::FabushiToolRelay`].

use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::mcp::LoopbackToolRelay;
use crate::memory::FabushiMemoryService;
use crate::storage::FabushiStateDb;

use super::types::{
    BotGroupRecord, BotItemRecord, BotRecord, CreateBotInput, PatchBotInput, ServerOpsError,
    UpNextEntry,
};

/// Unified bot lifecycle, items, groups, webhooks, automations, memory & relay operations.
pub struct FabushiBotsOps {
    pub(super) state_db: Arc<FabushiStateDb>,
    pub(super) memory: Arc<FabushiMemoryService>,
    pub(super) relay: Mutex<Option<Arc<LoopbackToolRelay>>>,
    pub(super) usage_limit_continue: Mutex<bool>,
}

impl FabushiBotsOps {
    pub fn new(state_db: Arc<FabushiStateDb>, memory: Arc<FabushiMemoryService>) -> Self {
        Self {
            state_db,
            memory,
            relay: Mutex::new(None),
            usage_limit_continue: Mutex::new(false),
        }
    }

    pub(super) fn save_json<T: Serialize>(&self, key: &str, val: &T) -> Result<(), ServerOpsError> {
        let raw = serde_json::to_string(val)?;
        self.state_db.kv_set(key, &raw)?;
        Ok(())
    }

    pub(super) fn load_json<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, ServerOpsError> {
        match self.state_db.kv_get(key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    pub(super) fn list_prefix_json<T: DeserializeOwned>(
        &self,
        prefix: &str,
    ) -> Result<Vec<T>, ServerOpsError> {
        let pairs = self.state_db.kv_list_prefix(prefix)?;
        let mut out = Vec::with_capacity(pairs.len());
        for (key, raw) in pairs {
            match serde_json::from_str::<T>(&raw) {
                Ok(item) => out.push(item),
                Err(err) => {
                    tracing::warn!(
                        kv_key = %key,
                        prefix = %prefix,
                        phase = "server_ops_kv_list",
                        error_code = "server_ops_corrupt_record",
                        error = %err,
                        "Skipped corrupt JSON record in FabushiStateDb"
                    );
                }
            }
        }
        Ok(out)
    }

    // ---- Bots CRUD & Home Files ----

    pub fn list_bots(&self) -> Result<Vec<BotRecord>, ServerOpsError> {
        self.list_prefix_json("ops:bot:")
    }

    pub fn get_bot(&self, bot_id: &str) -> Result<BotRecord, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID returned by GET /api/v1/fabushi/bots",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        self.load_json(&format!("ops:bot:{id}"))?
            .ok_or_else(|| ServerOpsError::NotFound(format!("bot `{id}`")))
    }

    pub fn create_bot(&self, input: CreateBotInput) -> Result<BotRecord, ServerOpsError> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "bot creation failed",
                    "name",
                    "<empty>",
                    "non-empty bot display name",
                    "pass {\"name\": \"My Fabushi Bot\", \"agent\": \"fabushi\"}",
                ),
            ));
        }
        let id = match input.id {
            Some(raw_id) if !raw_id.trim().is_empty() => crate::engine::p0::validate_safe_identifier(
                "id",
                &raw_id,
                128,
                "omit `id` to auto-generate one, or use alphanumeric/hyphen/underscore characters only",
            )
            .map_err(ServerOpsError::InvalidArgument)?
            .to_string(),
            _ => format!("bot_{}", Uuid::new_v4().simple()),
        };
        let key = format!("ops:bot:{id}");
        if self.state_db.kv_get(&key)?.is_some() {
            return Err(ServerOpsError::Conflict(format!(
                "bot `{id}` already exists. Fix: choose another `id` or update via PATCH /api/v1/fabushi/bots/{id}"
            )));
        }
        let now = Utc::now().to_rfc3339();
        let rec = BotRecord {
            id: id.clone(),
            name: name.to_string(),
            agent: input
                .agent
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| "fabushi".into()),
            soul_md: input
                .soul_md
                .unwrap_or_else(|| format!("# {name}\n\nFabushi autonomous assistant.\n")),
            avatar: input.avatar,
            avatar_color: input.avatar_color,
            skill_projects: input.skill_projects,
            metadata: input.metadata,
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_json(&key, &rec)?;
        tracing::info!(
            bot_id = %rec.id,
            agent = %rec.agent,
            phase = "server_ops_bot_created",
            "Created Fabushi bot record"
        );
        Ok(rec)
    }

    pub fn patch_bot(
        &self,
        bot_id: &str,
        patch: PatchBotInput,
    ) -> Result<BotRecord, ServerOpsError> {
        let mut rec = self.get_bot(bot_id)?;
        if let Some(raw_name) = patch.name {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() {
                return Err(ServerOpsError::InvalidArgument(
                    crate::engine::p0::format_actionable_error(
                        "bot update failed",
                        "name",
                        "<empty>",
                        "non-empty bot display name",
                        "omit `name` to keep the current value, or pass a non-empty string",
                    ),
                ));
            }
            rec.name = trimmed.to_string();
        }
        if let Some(agent) = patch.agent {
            let trimmed = agent.trim();
            if trimmed.is_empty() {
                return Err(ServerOpsError::InvalidArgument(
                    crate::engine::p0::format_actionable_error(
                        "bot update failed",
                        "agent",
                        "<empty>",
                        "non-empty agent driver identifier",
                        "pass e.g. \"fabushi\", \"claude\", or \"codex\"",
                    ),
                ));
            }
            rec.agent = trimmed.to_string();
        }
        if let Some(soul) = patch.soul_md {
            rec.soul_md = soul;
        }
        if let Some(av) = patch.avatar {
            rec.avatar = Some(av);
        }
        if let Some(col) = patch.avatar_color {
            rec.avatar_color = Some(col);
        }
        if let Some(sp) = patch.skill_projects {
            rec.skill_projects = sp;
        }
        if let Some(meta) = patch.metadata {
            rec.metadata = meta;
        }
        rec.updated_at = Utc::now().to_rfc3339();
        self.save_json(&format!("ops:bot:{}", rec.id), &rec)?;
        Ok(rec)
    }

    pub fn delete_bot(&self, bot_id: &str) -> Result<bool, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID returned by GET /api/v1/fabushi/bots",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let deleted = self.state_db.kv_delete(&format!("ops:bot:{id}"))?;
        let mut cascade_errors = 0usize;
        for prefix in [
            format!("ops:bot_home:{id}:"),
            format!("ops:item:{id}:"),
            format!("ops:up_next:{id}:"),
        ] {
            for (k, _) in self.state_db.kv_list_prefix(&prefix)? {
                if let Err(err) = self.state_db.kv_delete(&k) {
                    cascade_errors += 1;
                    tracing::warn!(
                        bot_id = %id,
                        kv_key = %k,
                        phase = "server_ops_bot_delete_cascade",
                        error_code = "server_ops_cascade_delete_failed",
                        error = %err,
                        "Failed deleting child KV record during bot deletion"
                    );
                }
            }
        }
        if cascade_errors > 0 {
            tracing::warn!(
                bot_id = %id,
                cascade_errors,
                phase = "server_ops_bot_deleted",
                error_code = "server_ops_partial_cascade_delete",
                "Bot deleted with partial child-key cleanup errors"
            );
        }
        Ok(deleted)
    }

    pub fn list_bot_home_files(
        &self,
        bot_id: &str,
    ) -> Result<Vec<(String, String)>, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let prefix = format!("ops:bot_home:{id}:");
        let pairs = self.state_db.kv_list_prefix(&prefix)?;
        Ok(pairs
            .into_iter()
            .map(|(k, v)| (k.strip_prefix(&prefix).unwrap_or(&k).to_string(), v))
            .collect())
    }

    pub fn write_bot_home_file(
        &self,
        bot_id: &str,
        rel_path: &str,
        content: &str,
    ) -> Result<(), ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let clean = rel_path.trim().trim_start_matches('/');
        if clean.is_empty()
            || clean.contains("..")
            || clean.contains('\\')
            || clean.contains('\0')
        {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "invalid bot home file path",
                    "rel_path",
                    rel_path,
                    "clean relative path without `..`, backslashes, or NUL bytes",
                    "pass a relative path like `notes/guide.md` or `SOUL.md`",
                ),
            ));
        }
        self.state_db
            .kv_set(&format!("ops:bot_home:{id}:{clean}"), content)?;
        Ok(())
    }

    // ---- Bot Items ----

    pub fn list_items(&self, bot_id: &str) -> Result<Vec<BotItemRecord>, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        self.list_prefix_json(&format!("ops:item:{id}:"))
    }

    pub fn create_item(
        &self,
        bot_id: &str,
        title: String,
        body: String,
        priority: Option<String>,
    ) -> Result<BotItemRecord, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let title_clean = title.trim();
        if title_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "bot item creation failed",
                    "title",
                    "<empty>",
                    "non-empty item title",
                    "pass {\"title\": \"Follow up on PR #42\"}",
                ),
            ));
        }
        let now = Utc::now().to_rfc3339();
        let item = BotItemRecord {
            id: format!("item_{}", Uuid::new_v4().simple()),
            bot_id: id.to_string(),
            title: title_clean.to_string(),
            body,
            status: "open".into(),
            priority: priority
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "normal".into()),
            metadata: Default::default(),
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_json(&format!("ops:item:{id}:{}", item.id), &item)?;
        Ok(item)
    }

    pub fn update_item_status(
        &self,
        bot_id: &str,
        item_id: &str,
        status: &str,
    ) -> Result<BotItemRecord, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let st = status.trim();
        if st.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "item status update failed",
                    "status",
                    "<empty>",
                    "non-empty status (e.g. `open`, `in_progress`, `done`, `archived`)",
                    "pass {\"status\": \"done\"}",
                ),
            ));
        }
        let key = format!("ops:item:{id}:{item_id}");
        let mut item: BotItemRecord = self
            .load_json(&key)?
            .ok_or_else(|| ServerOpsError::NotFound(format!("item `{item_id}`")))?;
        item.status = st.to_string();
        item.updated_at = Utc::now().to_rfc3339();
        self.save_json(&key, &item)?;
        Ok(item)
    }

    pub fn delete_item(&self, bot_id: &str, item_id: &str) -> Result<bool, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        Ok(self.state_db.kv_delete(&format!("ops:item:{id}:{item_id}"))?)
    }

    // ---- Bot Groups ----

    pub fn list_groups(&self) -> Result<Vec<BotGroupRecord>, ServerOpsError> {
        self.list_prefix_json("ops:group:")
    }

    pub fn create_group(
        &self,
        name: String,
        member_bot_ids: Vec<String>,
        description: String,
    ) -> Result<BotGroupRecord, ServerOpsError> {
        let name_clean = name.trim();
        if name_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "group creation failed",
                    "name",
                    "<empty>",
                    "non-empty group name",
                    "pass {\"name\": \"Backend Squad\", \"member_bot_ids\": []}",
                ),
            ));
        }
        let now = Utc::now().to_rfc3339();
        let group = BotGroupRecord {
            id: format!("grp_{}", Uuid::new_v4().simple()),
            name: name_clean.to_string(),
            member_bot_ids,
            description,
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_json(&format!("ops:group:{}", group.id), &group)?;
        Ok(group)
    }

    pub fn update_group_members(
        &self,
        group_id: &str,
        member_bot_ids: Vec<String>,
    ) -> Result<BotGroupRecord, ServerOpsError> {
        let key = format!("ops:group:{group_id}");
        let mut g: BotGroupRecord = self
            .load_json(&key)?
            .ok_or_else(|| ServerOpsError::NotFound(format!("group `{group_id}`")))?;
        g.member_bot_ids = member_bot_ids;
        g.updated_at = Utc::now().to_rfc3339();
        self.save_json(&key, &g)?;
        Ok(g)
    }

    pub fn delete_group(&self, group_id: &str) -> Result<bool, ServerOpsError> {
        Ok(self.state_db.kv_delete(&format!("ops:group:{group_id}"))?)
    }

    // ---- Up-Next Queue ----

    pub fn list_up_next(&self, bot_id: &str) -> Result<Vec<UpNextEntry>, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        self.list_prefix_json(&format!("ops:up_next:{id}:"))
    }

    pub fn enqueue_up_next(
        &self,
        bot_id: &str,
        prompt: String,
    ) -> Result<UpNextEntry, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let prompt_clean = prompt.trim();
        if prompt_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "up-next enqueue failed",
                    "prompt",
                    "<empty>",
                    "non-empty prompt text",
                    "pass {\"prompt\": \"Summarize open PRs\"}",
                ),
            ));
        }
        let entry = UpNextEntry {
            id: format!("upn_{}", Uuid::new_v4().simple()),
            bot_id: id.to_string(),
            prompt: prompt_clean.to_string(),
            status: "queued".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:up_next:{id}:{}", entry.id), &entry)?;
        Ok(entry)
    }

    pub fn delete_up_next(&self, bot_id: &str, entry_id: &str) -> Result<bool, ServerOpsError> {
        let id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            bot_id,
            128,
            "pass a valid bot ID",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        Ok(self
            .state_db
            .kv_delete(&format!("ops:up_next:{id}:{entry_id}"))?)
    }
}
