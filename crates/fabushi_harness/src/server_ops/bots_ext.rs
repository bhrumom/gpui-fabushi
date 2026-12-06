//! Extended Bot Webhook, Automation, Memory, Package & Tool Relay operations on [`FabushiBotsOps`].

use std::sync::Arc;

use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::mcp::{
    BotRelayGrant, LoopbackToolRelay, LoopbackToolRelayConfig, RelayToolRegistration,
};
use crate::memory::{MemoryAddOutcome, MemorySearchHit};

use super::bots::FabushiBotsOps;
use super::types::{
    AutomationWatchRecord, BotRecord, CreateBotInput, ServerOpsError, WebhookCallRecord,
    WebhookRecord,
};

impl FabushiBotsOps {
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
        let clean_bot_id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            &bot_id,
            128,
            "pass the target bot's `bot_id` from GET /api/v1/fabushi/bots",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "webhook creation failed",
                    "name",
                    "<empty>",
                    "non-empty webhook name",
                    "pass {\"bot_id\": \"bot_<id>\", \"name\": \"GitHub Push\"}",
                ),
            ));
        }
        let clean_secret = raw_secret.trim();
        if clean_secret.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                "webhook creation failed: `raw_secret` cannot be empty. Fix: provide a non-empty signing secret or omit `secret` on HTTP creation to auto-generate one".into(),
            ));
        }
        let secret_sha256 = hex::encode(Sha256::digest(clean_secret.as_bytes()));
        let rec = WebhookRecord {
            id: format!("wh_{}", Uuid::new_v4().simple()),
            bot_id: clean_bot_id.to_string(),
            name: clean_name.to_string(),
            secret_sha256,
            enabled: true,
            created_at: Utc::now().to_rfc3339(),
        };
        self.save_json(&format!("ops:webhook:{}", rec.id), &rec)?;
        tracing::info!(
            hook_id = %rec.id,
            bot_id = %rec.bot_id,
            phase = "server_ops_webhook_created",
            "Registered Fabushi webhook"
        );
        Ok(rec)
    }

    pub fn delete_webhook(&self, hook_id: &str) -> Result<bool, ServerOpsError> {
        Ok(self.state_db.kv_delete(&format!("ops:webhook:{hook_id}"))?)
    }

    pub fn ingest_webhook(
        &self,
        hook_id: &str,
        provided_secret: Option<&str>,
        event: String,
        payload: Value,
    ) -> Result<WebhookCallRecord, ServerOpsError> {
        let rec: WebhookRecord = self
            .load_json(&format!("ops:webhook:{hook_id}"))?
            .ok_or_else(|| ServerOpsError::NotFound(format!("webhook `{hook_id}`")))?;
        let expected = hex::decode(rec.secret_sha256.trim()).map_err(|_| {
            ServerOpsError::Unauthorized(
                "webhook signing secret is not configured; ingest rejected".into(),
            )
        })?;
        if expected.len() != 32 {
            return Err(ServerOpsError::Unauthorized(
                "webhook signing secret is not configured; ingest rejected".into(),
            ));
        }
        let secret = provided_secret
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ServerOpsError::Unauthorized("missing webhook signing secret".into()))?;
        let presented = Sha256::digest(secret.as_bytes());
        if !bool::from(expected.as_slice().ct_eq(presented.as_slice())) {
            return Err(ServerOpsError::Unauthorized(
                "invalid webhook signing secret".into(),
            ));
        }
        if !rec.enabled {
            return Err(ServerOpsError::PermissionDenied(format!(
                "webhook `{hook_id}` is disabled. Fix: re-enable the webhook before ingesting events"
            )));
        }
        let event_clean = event.trim();
        if event_clean.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "webhook ingest failed",
                    "event",
                    "<empty>",
                    "non-empty event name",
                    "pass {\"event\": \"push\", ...}",
                ),
            ));
        }
        let call = WebhookCallRecord {
            call_id: format!("whc_{}", Uuid::new_v4().simple()),
            hook_id: hook_id.to_string(),
            event: event_clean.to_string(),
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
        let clean_bot_id = crate::engine::p0::validate_safe_identifier(
            "bot_id",
            &bot_id,
            128,
            "pass the target bot's `bot_id`",
        )
        .map_err(ServerOpsError::InvalidArgument)?;
        let clean_kind = kind.trim();
        if clean_kind.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "automation creation failed",
                    "kind",
                    "<empty>",
                    "non-empty automation kind (e.g. `watch_pr`, `watch_repo`)",
                    "pass {\"bot_id\": \"bot_<id>\", \"kind\": \"watch_pr\", \"target\": \"...\"}",
                ),
            ));
        }
        let clean_target = target.trim();
        if clean_target.is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "automation creation failed",
                    "target",
                    "<empty>",
                    "non-empty automation target (PR URL or repository slug)",
                    "pass {\"bot_id\": \"bot_<id>\", \"target\": \"owner/repo#123\"}",
                ),
            ));
        }
        let rec = AutomationWatchRecord {
            id: format!("auto_{}", Uuid::new_v4().simple()),
            bot_id: clean_bot_id.to_string(),
            kind: clean_kind.to_string(),
            target: clean_target.to_string(),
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
        if fact_text.trim().is_empty() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "forget memory failed",
                    "fact",
                    "<empty>",
                    "non-empty fact text or substring to forget",
                    "pass {\"fact\": \"<fact text to forget>\"}",
                ),
            ));
        }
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
        if !package.is_object() {
            return Err(ServerOpsError::InvalidArgument(
                crate::engine::p0::format_actionable_error(
                    "bot package import failed",
                    "package",
                    crate::engine::p0::json_type_name(&package),
                    "JSON object with top-level `bot` object",
                    "export a package via POST /api/v1/fabushi/bots/{bot_id}/package/export",
                ),
            ));
        }
        let bot_val = package.get("bot").ok_or_else(|| {
            ServerOpsError::InvalidArgument(
                "missing `bot` object in package. Fix: pass {\"schema\": \"fabushi.bot.package.v1\", \"bot\": {\"name\": \"...\", ...}}".into(),
            )
        })?;
        let bot: BotRecord = serde_json::from_value(bot_val.clone()).map_err(|e| {
            ServerOpsError::InvalidArgument(format!(
                "invalid `bot` definition in package: {e}. Fix: ensure `bot` matches BotRecord exported by Fabushi"
            ))
        })?;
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
        let started = LoopbackToolRelay::start(LoopbackToolRelayConfig::default())
            .await
            .map_err(|e| ServerOpsError::Unavailable(format!("tool relay start failed: {e}")))?;
        let (winner, redundant) = {
            let mut guard = self.relay.lock();
            if let Some(existing) = guard.clone() {
                (existing, Some(started))
            } else {
                let arc = Arc::new(started);
                *guard = Some(Arc::clone(&arc));
                (arc, None)
            }
        };
        if let Some(extra) = redundant {
            extra.shutdown().await;
        }
        Ok(winner)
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
