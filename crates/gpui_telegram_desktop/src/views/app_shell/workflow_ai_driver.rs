//! Production Desktop [`WorkflowAiDriver`] bridging Layer-1 `FabushiWorkflowService` `AiStep`
//! nodes directly to the live in-process [`FabushiBotHost`] / `HermesEngine`.
//!
//! Enforces per-bot [`BotRuntimePolicy`] (`allow_local_scripts`), verifies that a real usable
//! LLM provider is configured (strictly rejecting offline `local_hermes` stubs), records real
//! tool execution steps into [`BotActivityStore`], and fails closed on empty responses or
//! unconfigured providers.

use std::sync::Arc;

use async_trait::async_trait;
use fabushi_harness::security::BotPolicyStore;
use fabushi_harness::workflows::{
    AiStepOutcome, DurableWorkflow, FlowNode, SelfHealPatchProposal, WorkflowAiDriver,
};
use fabushi_harness::{
    BotActivityKind, BotActivityStatus, BotActivityStore, RecordBotActivityInput,
};
use gpui_telegram_agent::fabushi_bot::{FabushiBotHost, OFFICIAL_DEFAULT_BOT_USER_ID};
use gpui_telegram_agent::hermes::HermesTurnRequest;
use serde_json::json;

use crate::views::app_shell::local_subscription_bridge::is_provider_router_usable;

const MAX_TOOL_DETAIL_CHARS: usize = 240;

/// Live Desktop [`WorkflowAiDriver`] backed by [`FabushiBotHost`], [`BotPolicyStore`], and
/// [`BotActivityStore`].
pub struct FabushiHostWorkflowAiDriver {
    host: Arc<FabushiBotHost>,
    bot_policies: Arc<BotPolicyStore>,
    activity_store: Arc<BotActivityStore>,
    user_id: Option<String>,
}

impl FabushiHostWorkflowAiDriver {
    pub fn new(
        host: Arc<FabushiBotHost>,
        bot_policies: Arc<BotPolicyStore>,
        activity_store: Arc<BotActivityStore>,
    ) -> Self {
        Self {
            host,
            bot_policies,
            activity_store,
            user_id: None,
        }
    }

    /// Optionally binds the active Desktop account's `user_id` so workflow AI steps resolve the
    /// user's isolated `ProviderRouter` consistently with interactive Desktop turns.
    pub fn with_user_id(mut self, user_id: Option<String>) -> Self {
        self.user_id = user_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }
}

fn parse_owner_bot_user_id(owner_bot_id: Option<&str>) -> Option<i64> {
    let raw = owner_bot_id?.trim();
    if raw.is_empty() {
        return None;
    }
    let stripped = raw
        .strip_prefix("bot-")
        .or_else(|| raw.strip_prefix("bot_"))
        .unwrap_or(raw)
        .trim();
    stripped.parse::<i64>().ok().filter(|id| *id > 0)
}

fn truncate_concise_detail(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut iter = collapsed.chars();
    let prefix: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[async_trait]
impl WorkflowAiDriver for FabushiHostWorkflowAiDriver {
    async fn run_ai_step(
        &self,
        prompt: &str,
        model: Option<&str>,
        max_tokens: Option<u32>,
    ) -> Result<AiStepOutcome, String> {
        self.run_ai_step_with_context(prompt, model, max_tokens, None, "adhoc")
            .await
    }

    async fn run_ai_step_with_context(
        &self,
        prompt: &str,
        model: Option<&str>,
        max_tokens: Option<u32>,
        owner_bot_id: Option<&str>,
        workflow_id: &str,
    ) -> Result<AiStepOutcome, String> {
        let trimmed_prompt = prompt.trim();
        if trimmed_prompt.is_empty() {
            return Err("workflow AI step prompt cannot be empty".to_string());
        }

        let bot_uid = parse_owner_bot_user_id(owner_bot_id);
        let policy_opt = bot_uid.map(|uid| self.bot_policies.get(uid as u64));
        if let Some(ref policy) = policy_opt {
            if !policy.allow_local_scripts {
                return Err("local scripts/automation disabled for this bot".to_string());
            }
        }

        let engine = match bot_uid {
            Some(uid) if uid != OFFICIAL_DEFAULT_BOT_USER_ID => self.host.engine_for_bot(Some(uid)),
            _ => self.host.core_engine(),
        };

        // Fail closed honestly if no real LLM provider or active subscription is configured
        // (strictly disallowing the offline `local_hermes` rule-bot fallback).
        let router = engine.resolve_providers(self.user_id.as_deref());
        if !is_provider_router_usable(&router) {
            return Err(
                "no_llm_provider_configured: no usable real LLM provider is configured for workflow AI execution"
                    .to_string(),
            );
        }

        let backup_models = policy_opt
            .as_ref()
            .map(|p| p.backup_models.clone())
            .unwrap_or_default();
        let backup_models_auto = policy_opt.as_ref().map(|p| p.backup_models_auto);
        let system_prompt = policy_opt
            .as_ref()
            .and_then(|p| p.persona_override.clone());
        let resolved_model = model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .or_else(|| {
                bot_uid.and_then(|uid| {
                    self.host.get_by_user_id(uid).and_then(|inst| {
                        let pref = inst.settings().preferred_model.trim().to_string();
                        (!pref.is_empty()
                            && !pref.eq_ignore_ascii_case("hermes-local-v1")
                            && !pref.eq_ignore_ascii_case("auto")
                            && !pref.eq_ignore_ascii_case("default"))
                        .then_some(pref)
                    })
                })
            });

        let normalized_bot_id = owner_bot_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let req = HermesTurnRequest {
            session_id: Some(format!("workflow:{workflow_id}")),
            bot_id: normalized_bot_id.clone(),
            user_id: self.user_id.clone(),
            source: "workflow_schedule".to_string(),
            prompt: trimmed_prompt.to_string(),
            model: resolved_model,
            system_prompt,
            max_tokens,
            skip_slash_commands: true,
            backup_models,
            backup_models_auto,
            bot_runtime_policy: policy_opt,
            ..Default::default()
        };

        let turn = engine
            .run_turn(req)
            .await
            .map_err(|e| format!("workflow AI execution failed: {e}"))?;

        if turn.provider.trim().eq_ignore_ascii_case("local_hermes") {
            return Err(
                "workflow AI execution failed: local_hermes offline stub is disallowed".to_string(),
            );
        }

        if turn.response_text.trim().is_empty() && turn.tool_calls.is_empty() {
            return Err("workflow AI step returned empty response".to_string());
        }

        if let Some(ref bid) = normalized_bot_id {
            let source_ref = Some(format!("workflow:{workflow_id}"));
            for step in &turn.tool_calls {
                let status = if step.success {
                    BotActivityStatus::Completed
                } else {
                    BotActivityStatus::Failed
                };
                let detail = truncate_concise_detail(&step.output, MAX_TOOL_DETAIL_CHARS);
                let _ = self.activity_store.record(RecordBotActivityInput {
                    bot_id: bid.clone(),
                    kind: BotActivityKind::Tool,
                    title: step.tool_name.clone(),
                    detail,
                    status,
                    source_ref: source_ref.clone(),
                    created_at_ms: None,
                });
            }
        }

        let tokens_used = turn.usage.total_tokens.max(
            turn.usage
                .input_tokens
                .saturating_add(turn.usage.output_tokens),
        );

        Ok(AiStepOutcome {
            output: json!({
                "response": turn.response_text,
                "model": turn.model,
                "provider": turn.provider,
                "tool_calls": turn.tool_calls.len(),
            }),
            tokens_used,
        })
    }

    async fn propose_self_heal_patch(
        &self,
        _workflow: &DurableWorkflow,
        _failed_node: &FlowNode,
        _error_summary: &str,
    ) -> Result<SelfHealPatchProposal, String> {
        Err("self_heal_patch_proposal_requires_explicit_approval".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_harness::storage::FabushiStateDb;
    use fabushi_harness::workflows::{FlowNodeKind, SelfHealPolicy};

    fn build_ephemeral_driver() -> (
        tempfile::TempDir,
        Arc<BotPolicyStore>,
        Arc<BotActivityStore>,
        FabushiHostWorkflowAiDriver,
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("fabushi_state.db");
        let (db, _) = FabushiStateDb::open_with_recovery(&db_path).expect("open state db");
        let state_db = Arc::new(db);
        let bot_policies = Arc::new(BotPolicyStore::new(Arc::clone(&state_db)));
        let activity_store = Arc::new(BotActivityStore::new(Arc::clone(&state_db)));
        let host = Arc::new(
            FabushiBotHost::new_unified_ephemeral("hermes-local-v1")
                .expect("create ephemeral FabushiBotHost"),
        );
        let driver = FabushiHostWorkflowAiDriver::new(
            host,
            Arc::clone(&bot_policies),
            Arc::clone(&activity_store),
        )
        .with_user_id(None);
        (tmp, bot_policies, activity_store, driver)
    }

    #[test]
    fn parse_owner_bot_user_id_handles_prefixes_and_invalid_values() {
        assert_eq!(parse_owner_bot_user_id(Some("777000")), Some(777_000));
        assert_eq!(parse_owner_bot_user_id(Some("bot-777000")), Some(777_000));
        assert_eq!(parse_owner_bot_user_id(Some("bot_42")), Some(42));
        assert_eq!(parse_owner_bot_user_id(Some("  101  ")), Some(101));
        assert_eq!(parse_owner_bot_user_id(Some("0")), None);
        assert_eq!(parse_owner_bot_user_id(Some("-9")), None);
        assert_eq!(parse_owner_bot_user_id(Some("non-numeric")), None);
        assert_eq!(parse_owner_bot_user_id(Some("   ")), None);
        assert_eq!(parse_owner_bot_user_id(None), None);
    }

    #[tokio::test]
    async fn policy_block_disabling_local_scripts_fails_closed() {
        let (_tmp, bot_policies, _activity_store, driver) = build_ephemeral_driver();
        bot_policies
            .update(42, |p| {
                p.allow_local_scripts = false;
            })
            .expect("disable allow_local_scripts for bot 42");

        let err_prefixed = driver
            .run_ai_step_with_context(
                "Summarize today's updates",
                None,
                None,
                Some("bot-42"),
                "wf_policy_block",
            )
            .await
            .expect_err("disabled allow_local_scripts must fail closed");
        assert!(
            err_prefixed.contains("local scripts/automation disabled"),
            "unexpected error: {err_prefixed}"
        );

        let err_plain = driver
            .run_ai_step_with_context(
                "Summarize today's updates",
                None,
                None,
                Some("42"),
                "wf_policy_block",
            )
            .await
            .expect_err("disabled allow_local_scripts for numeric bot id must fail closed");
        assert!(
            err_plain.contains("local scripts/automation disabled"),
            "unexpected error: {err_plain}"
        );
    }

    #[tokio::test]
    async fn unconfigured_provider_on_ephemeral_host_fails_closed_without_fake_success() {
        let (_tmp, _bot_policies, _activity_store, driver) = build_ephemeral_driver();

        let err_ctx = driver
            .run_ai_step_with_context(
                "Check today's reminders",
                None,
                Some(256),
                Some("777000"),
                "wf_unconfigured",
            )
            .await
            .expect_err("unconfigured ephemeral host must fail closed, never fake success");
        assert!(
            err_ctx.contains("no_llm_provider_configured"),
            "unexpected error: {err_ctx}"
        );

        let err_direct = driver
            .run_ai_step("Check today's reminders", None, None)
            .await
            .expect_err("run_ai_step without configured provider must fail closed");
        assert!(
            err_direct.contains("no_llm_provider_configured"),
            "unexpected error: {err_direct}"
        );

        let node = FlowNode::new(
            "n1",
            "Node 1",
            FlowNodeKind::Trigger {
                source: "manual".to_string(),
            },
        );
        let wf = DurableWorkflow {
            workflow_id: "wf_heal".to_string(),
            name: "Heal Test".to_string(),
            version: 1,
            description: String::new(),
            nodes: vec![node.clone()],
            self_heal: SelfHealPolicy::default(),
        };
        let heal_err = driver
            .propose_self_heal_patch(&wf, &node, "boom")
            .await
            .expect_err("self-heal proposal must never fabricate a dummy patch");
        assert_eq!(
            heal_err,
            "self_heal_patch_proposal_requires_explicit_approval"
        );
    }
}
