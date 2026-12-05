//! Unified Bot, Group, Items, Up-Next, Webhook, Automation, Memory & Relay server operations
//! backed strictly by [`crate::storage::FabushiStateDb`], [`crate::memory::FabushiMemoryService`],
//! and [`crate::mcp::FabushiToolRelay`].

use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::mcp::{
    BotRelayGrant, LoopbackToolRelay, LoopbackToolRelayConfig, RelayToolRegistration,
};
use crate::memory::{FabushiMemoryService, MemoryAddOutcome, MemorySearchHit};
use crate::storage::FabushiStateDb;

use super::types::{
    AutomationWatchRecord, BotGroupRecord, BotItemRecord, BotRecord, CreateBotInput, PatchBotInput,
    ServerOpsError, UpNextEntry, WebhookCallRecord, WebhookRecord,
};

/// Unified bot lifecycle, items, groups, webhooks, automations, memory & relay operations.
pub struct FabushiBotsOps {
    state_db: Arc<FabushiStateDb>,
    memory: Arc<FabushiMemoryService>,
    relay: Mutex<Option<Arc<LoopbackToolRelay>>>,
    usage_limit_continue: Mutex<bool>,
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

    fn save_json<T: Serialize>(&self, key: &str, val: &T) -> Result<(), ServerOpsError> {
        let raw = serde_json::to_string(val)?;
        self.state_db.kv_set(key, &raw)?;
        Ok(())
    }

    fn load_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, ServerOpsError> {
        match self.state_db.kv_get(key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    fn list_prefix_json<T: DeserializeOwned>(
        &self,
        prefix: &str,
    ) -> Result<Vec<T>, ServerOpsError> {
        let pairs = self.state_db.kv_list_prefix(prefix)?;
        let mut out = Vec::with_capacity(pairs.len());
        for (_, raw) in pairs {
            if let Ok(item) = serde_json::from_str::<T>(&raw) {
                out.push(item);
            }
        }
        Ok(out)
    }

    // ---- Bots CRUD & Home Files ----

    pub fn list_bots(&self) -> Result<Vec<BotRecord>, ServerOpsError> {
        self.list_prefix_json("ops:bot:")
    }

    pub fn get_bot(&self, bot_id: &str) -> Result<BotRecord, ServerOpsError> {
        self.load_json(&format!("ops:bot:{bot_id}"))?
            .ok_or_else(|| ServerOpsError::NotFound(format!("bot `{bot_id}`")))
    }

    pub fn create_bot(&self, input: CreateBotInput) -> Result<BotRecord, ServerOpsError> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                "bot name cannot be empty".into(),
            ));
        }
        let id = input
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("bot_{}", Uuid::new_v4().simple()));
        let key = format!("ops:bot:{id}");
        if self.state_db.kv_get(&key)?.is_some() {
            return Err(ServerOpsError::Conflict(format!(
                "bot `{id}` already exists"
            )));
        }
        let now = Utc::now().to_rfc3339();
        let rec = BotRecord {
            id: id.clone(),
            name: name.to_string(),
            agent: input.agent.unwrap_or_else(|| "fabushi".into()),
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
        Ok(rec)
    }

    pub fn patch_bot(
        &self,
        bot_id: &str,
        patch: PatchBotInput,
    ) -> Result<BotRecord, ServerOpsError> {
        let mut rec = self.get_bot(bot_id)?;
        if let Some(name) = patch.name.filter(|s| !s.trim().is_empty()) {
            rec.name = name.trim().to_string();
        }
        if let Some(agent) = patch.agent {
            rec.agent = agent;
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
        self.save_json(&format!("ops:bot:{bot_id}"), &rec)?;
        Ok(rec)
    }

    pub fn delete_bot(&self, bot_id: &str) -> Result<bool, ServerOpsError> {
        let deleted = self.state_db.kv_delete(&format!("ops:bot:{bot_id}"))?;
        for (k, _) in self
            .state_db
            .kv_list_prefix(&format!("ops:bot_home:{bot_id}:"))?
        {
            let _ = self.state_db.kv_delete(&k);
        }
        for (k, _) in self
            .state_db
            .kv_list_prefix(&format!("ops:item:{bot_id}:"))?
        {
            let _ = self.state_db.kv_delete(&k);
        }
        for (k, _) in self
            .state_db
            .kv_list_prefix(&format!("ops:up_next:{bot_id}:"))?
        {
            let _ = self.state_db.kv_delete(&k);
        }
        Ok(deleted)
    }

    pub fn list_bot_home_files(
        &self,
        bot_id: &str,
    ) -> Result<Vec<(String, String)>, ServerOpsError> {
        let prefix = format!("ops:bot_home:{bot_id}:");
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
        let clean = rel_path.trim().trim_start_matches('/');
        if clean.is_empty() || clean.contains("..") || clean.contains('\\') {
            return Err(ServerOpsError::InvalidArgument(
                "invalid bot home file path".into(),
            ));
        }
        self.state_db
            .kv_set(&format!("ops:bot_home:{bot_id}:{clean}"), content)?;
        Ok(())
    }

    // ---- Bot Items ----

    pub fn list_items(&self, bot_id: &str) -> Result<Vec<BotItemRecord>, ServerOpsError> {
        self.list_prefix_json(&format!("ops:item:{bot_id}:"))
    }

    pub fn create_item(
        &self,
        bot_id: &str,
        title: String,
        body: String,
        priority: Option<String>,
    ) -> Result<BotItemRecord, ServerOpsError> {
        let now = Utc::now().to_rfc3339();
        let item = BotItemRecord {
            id: format!("item_{}", Uuid::new_v4().simple()),
            bot_id: bot_id.to_string(),
            title,
            body,
            status: "open".into(),
            priority: priority.unwrap_or_else(|| "normal".into()),
            metadata: Default::default(),
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_json(&format!("ops:item:{bot_id}:{}", item.id), &item)?;
        Ok(item)
    }

    pub fn update_item_status(
        &self,
        bot_id: &str,
        item_id: &str,
        status: &str,
    ) -> Result<BotItemRecord, ServerOpsError> {
        let key = format!("ops:item:{bot_id}:{item_id}");
        let mut item: BotItemRecord = self
            .load_json(&key)?
            .ok_or_else(|| ServerOpsError::NotFound(format!("item `{item_id}`")))?;
        item.status = status.to_string();
        item.updated_at = Utc::now().to_rfc3339();
        self.save_json(&key, &item)?;
        Ok(item)
    }

    pub fn delete_item(&self, bot_id: &str, item_id: &str) -> Result<bool, ServerOpsError> {
        Ok(self
            .state_db
            .kv_delete(&format!("ops:item:{bot_id}:{item_id}"))?)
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
        let now = Utc::now().to_rfc3339();
        let group = BotGroupRecord {
            id: format!("grp_{}", Uuid::new_v4().simple()),
            name,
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
        self.list_prefix_json(&format!("ops:up_next:{bot_id}:"))
    }

    pub fn enqueue_up_next(
        &self,
        bot_id: &str,
        prompt: String,
    ) -> Result<UpNextEntry, ServerOpsError> {
        let entry = UpNextEntry {
            id: format!("upn_{}", Uuid::new_v4().simple()),
            bot_id: bot_id.to_string(),
            prompt,
            status: "queued".into(),
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:up_next:{bot_id}:{}", entry.id), &entry)?;
        Ok(entry)
    }

    pub fn delete_up_next(&self, bot_id: &str, entry_id: &str) -> Result<bool, ServerOpsError> {
        Ok(self
            .state_db
            .kv_delete(&format!("ops:up_next:{bot_id}:{entry_id}"))?)
    }

    // ---- Webhooks & Automations ----

    pub fn list_webhooks(&self) -> Result<Vec<WebhookRecord>, ServerOpsError> {
        self.list_prefix_json("ops:webhook:")
    }

    pub fn create_webhook(
        &self,
        bot_id: String,
        name: String,
        raw_secret: &str,
    ) -> Result<WebhookRecord, ServerOpsError> {
        let secret_sha256 = hex::encode(Sha256::digest(raw_secret.as_bytes()));
        let rec = WebhookRecord {
            id: format!("wh_{}", Uuid::new_v4().simple()),
            bot_id,
            name,
            secret_sha256,
            enabled: true,
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:webhook:{}", rec.id), &rec)?;
        Ok(rec)
    }

    pub fn delete_webhook(&self, hook_id: &str) -> Result<bool, ServerOpsError> {
        Ok(self.state_db.kv_delete(&format!("ops:webhook:{hook_id}"))?)
    }

    pub fn ingest_webhook(
        &self,
        hook_id: &str,
        event: String,
        payload: Value,
    ) -> Result<WebhookCallRecord, ServerOpsError> {
        let _: WebhookRecord = self
            .load_json(&format!("ops:webhook:{hook_id}"))?
            .ok_or_else(|| ServerOpsError::NotFound(format!("webhook `{hook_id}`")))?;
        let call = WebhookCallRecord {
            call_id: format!("whc_{}", Uuid::new_v4().simple()),
            hook_id: hook_id.to_string(),
            event,
            payload,
            status: "accepted".into(),
            received_at: Utc::now().to_rfc3339(),
        };
        self.save_json(
            &format!("ops:webhook_call:{hook_id}:{}", call.call_id),
            &call,
        )?;
        Ok(call)
    }

    pub fn list_webhook_calls(
        &self,
        hook_id: &str,
    ) -> Result<Vec<WebhookCallRecord>, ServerOpsError> {
        self.list_prefix_json(&format!("ops:webhook_call:{hook_id}:"))
    }

    pub fn list_automations(&self) -> Result<Vec<AutomationWatchRecord>, ServerOpsError> {
        self.list_prefix_json("ops:automation:")
    }

    pub fn create_automation(
        &self,
        bot_id: String,
        kind: String,
        target: String,
        config: Value,
    ) -> Result<AutomationWatchRecord, ServerOpsError> {
        let rec = AutomationWatchRecord {
            id: format!("auto_{}", Uuid::new_v4().simple()),
            bot_id,
            kind,
            target,
            status: "active".into(),
            config,
            created_at: Utc::now().to_rfc3339(),
            last_woken_at: None,
        };
        self.save_json(&format!("ops:automation:{}", rec.id), &rec)?;
        Ok(rec)
    }

    pub fn get_automation(&self, watch_id: &str) -> Result<AutomationWatchRecord, ServerOpsError> {
        self.load_json(&format!("ops:automation:{watch_id}"))?
            .ok_or_else(|| ServerOpsError::NotFound(format!("automation `{watch_id}`")))
    }

    pub fn wake_automation(&self, watch_id: &str) -> Result<AutomationWatchRecord, ServerOpsError> {
        let mut rec = self.get_automation(watch_id)?;
        rec.last_woken_at = Some(Utc::now().to_rfc3339());
        self.save_json(&format!("ops:automation:{watch_id}"), &rec)?;
        Ok(rec)
    }

    // ---- Memory, Package, Relay & Usage Policy ----

    pub fn search_memory(
        &self,
        query: &str,
        scope_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemorySearchHit>, ServerOpsError> {
        Ok(self.memory.search_memory(query, scope_filter, limit)?)
    }

    pub fn add_memory_fact(
        &self,
        scope: &str,
        content: &str,
        tags: Vec<String>,
        user_override: bool,
    ) -> Result<MemoryAddOutcome, ServerOpsError> {
        Ok(self
            .memory
            .add_memory_fact(scope, content, tags, user_override)?)
    }

    pub fn forget_memory_fact(&self, fact_text: &str) -> Result<usize, ServerOpsError> {
        Ok(self.memory.forget_memory_fact(fact_text)?)
    }

    pub fn export_bot_package(&self, bot_id: &str) -> Result<Value, ServerOpsError> {
        let bot = self.get_bot(bot_id)?;
        let files = self.list_bot_home_files(bot_id)?;
        let items = self.list_items(bot_id)?;
        Ok(json!({
            "schema": "fabushi.bot.package.v1",
            "bot": bot,
            "home_files": files,
            "items": items,
        }))
    }

    pub fn import_bot_package(&self, package: Value) -> Result<BotRecord, ServerOpsError> {
        let bot_val = package.get("bot").ok_or_else(|| {
            ServerOpsError::InvalidArgument("missing `bot` object in package".into())
        })?;
        let bot: BotRecord = serde_json::from_value(bot_val.clone())?;
        self.create_bot(CreateBotInput {
            id: None,
            name: bot.name,
            agent: Some(bot.agent),
            soul_md: Some(bot.soul_md),
            avatar: bot.avatar,
            avatar_color: bot.avatar_color,
            skill_projects: bot.skill_projects,
            metadata: bot.metadata,
        })
    }

    pub fn set_usage_limit_continue(&self, enabled: bool) {
        *self.usage_limit_continue.lock() = enabled;
    }

    pub fn usage_limit_continue(&self) -> bool {
        *self.usage_limit_continue.lock()
    }

    pub async fn ensure_tool_relay(&self) -> Result<Arc<LoopbackToolRelay>, ServerOpsError> {
        if let Some(existing) = self.relay.lock().clone() {
            return Ok(existing);
        }
        let relay = LoopbackToolRelay::start(LoopbackToolRelayConfig::default())
            .await
            .map_err(|e| ServerOpsError::Unavailable(format!("tool relay start failed: {e}")))?;
        let arc = Arc::new(relay);
        *self.relay.lock() = Some(Arc::clone(&arc));
        Ok(arc)
    }

    pub fn tool_relay(&self) -> Option<Arc<LoopbackToolRelay>> {
        self.relay.lock().clone()
    }

    pub async fn register_relay_tool(
        &self,
        reg: RelayToolRegistration,
    ) -> Result<(), ServerOpsError> {
        let relay = self.ensure_tool_relay().await?;
        relay
            .register_tool(reg)
            .map_err(|e| ServerOpsError::InvalidArgument(e.to_string()))?;
        Ok(())
    }

    pub async fn register_relay_grant(&self, grant: BotRelayGrant) -> Result<(), ServerOpsError> {
        let relay = self.ensure_tool_relay().await?;
        relay
            .register_bot_grant(grant)
            .map_err(|e| ServerOpsError::InvalidArgument(e.to_string()))?;
        Ok(())
    }

    pub fn revoke_relay_bot(&self, bot_id: &str) -> bool {
        if let Some(r) = self.relay.lock().as_ref() {
            r.revoke_bot(bot_id);
            true
        } else {
            false
        }
    }
}
