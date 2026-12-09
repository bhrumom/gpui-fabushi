//! Thin Desktop wiring helpers & regression tests for Fabushi's single canonical Layer-2
//! [`FabushiBotWorkflowAiDriver`] (`gpui_telegram_agent::hermes::workflow_backends`).
//!
//! Per `AGENTS.md` §1 (single kernel, zero parallel runtime wheels), Desktop does **not**
//! implement a second `WorkflowAiDriver`. Instead, [`FabushiBotHost::set_workflow_service`]
//! attaches the single canonical Layer-2 `FabushiBotWorkflowAiDriver`,
//! `FabushiBotWorkflowComputerBackend`, and `FabushiBotWorkflowToolExecutor` onto
//! `FabushiLocalHarness`'s unified `FabushiWorkflowService`, with Desktop's `BotPolicyStore`,
//! `BotActivityStore`, and active single-user `user_id` bound directly on `FabushiBotHost`.

use std::sync::Arc;

use fabushi_harness::BotActivityStore;
use fabushi_harness::security::BotPolicyStore;
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
pub use gpui_telegram_agent::hermes::workflow_backends::{
    FabushiBotWorkflowAiDriver, parse_owner_bot_user_id,
};

/// Configures `host` with Desktop's [`BotPolicyStore`], [`BotActivityStore`], and optional
/// active single-user `user_id`, and returns the canonical Layer-2 [`FabushiBotWorkflowAiDriver`].
pub fn build_desktop_workflow_ai_driver(
    host: &Arc<FabushiBotHost>,
    bot_policies: Arc<BotPolicyStore>,
    activity_store: Arc<BotActivityStore>,
    user_id: Option<String>,
) -> FabushiBotWorkflowAiDriver {
    host.set_bot_policies(bot_policies);
    host.set_activity_store(activity_store);
    host.set_default_workflow_user_id(user_id);
    host.build_workflow_ai_driver()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_harness::storage::FabushiStateDb;
    use fabushi_harness::workflows::{
        DurableWorkflow, FlowNode, FlowNodeKind, SelfHealPolicy, WorkflowAiDriver,
    };

    fn build_ephemeral_driver() -> (
        tempfile::TempDir,
        Arc<FabushiBotHost>,
        Arc<BotPolicyStore>,
        Arc<BotActivityStore>,
        FabushiBotWorkflowAiDriver,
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
        let driver = build_desktop_workflow_ai_driver(
            &host,
            Arc::clone(&bot_policies),
            Arc::clone(&activity_store),
            None,
        );
        (tmp, host, bot_policies, activity_store, driver)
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
        let (_tmp, _host, bot_policies, _activity_store, driver) = build_ephemeral_driver();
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
        let (_tmp, _host, _bot_policies, _activity_store, driver) = build_ephemeral_driver();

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
        assert!(
            heal_err.contains("no_llm_provider_configured"),
            "unexpected self-heal error: {heal_err}"
        );
    }
}
