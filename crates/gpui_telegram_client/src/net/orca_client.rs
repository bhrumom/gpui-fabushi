//! Typed async client for all Orca REST & Unified RPC v3 routes (`/api/v1/fabushi/*`).
//!
//! Preserves exact Orca `snake_case` error codes (`bot_name_taken`, `approval_required`,
//! `system_shortcut_blocked`, `stale_dispatch`, etc.) extracted from nested JSON envelopes
//! `{"error": {"code": "...", "message": "..."}}`.

use std::fmt;

use gpui_telegram_proto::orca_contracts::{
    OrcaAutomationCreateRequest, OrcaAutomationPatchRequest, OrcaBotChatReplyRequest,
    OrcaChatTreeRequest, OrcaCreateAccessRequest, OrcaCreateBotChatRequest, OrcaCreateBotRequest,
    OrcaCreateGroupRequest, OrcaCreateGroupThreadRequest, OrcaCreateItemRequest,
    OrcaDecideAccessRequest, OrcaDeleteBotResponse, OrcaFromTemplateRequest, OrcaHandOverRequest,
    OrcaImportDiscoverRequest, OrcaItemCommentRequest, OrcaItemSnoozeRequest,
    OrcaLookAroundRequest, OrcaMemoryForgetRequest, OrcaMemoryUndoRequest, OrcaMemoryWriteRequest,
    OrcaPackageExportRequest, OrcaPackageImportRequest, OrcaRelayRegisterGrantRequest,
    OrcaRelayRegisterToolRequest, OrcaRelayRevokeRequest, OrcaRelayStartResponse,
    OrcaRelayStatusResponse, OrcaRpcRequest, OrcaRpcResponse, OrcaSendGroupMessageRequest,
    OrcaShareOpenRequest, OrcaShareSealRequest, OrcaTelegramCardPostRequest,
    OrcaTelegramLinkRequest, OrcaTidyUpRequest, OrcaTidyUpUndoRequest, OrcaUpNextActionRequest,
    OrcaUpdateBotRequest, OrcaUpdateItemRequest, OrcaWatchPrRequest, OrcaWebhookCreateRequest,
    OrcaWebhookPatchRequest,
};
use orca_core::bot_ecosystem::TeamSharePublicIdentity;
use orca_core::bot_groups::BotGroup;
use orca_core::bot_items::BotItem;
use orca_core::bot_types::OrcaBotRecord;
use orca_core::orchestration_protocol::{
    ComputerUseGuardDecision, ComputerUsePolicy, ComputerUseRequest, DiffAnnotation,
    HibernationDecision,
};
use orca_core::workspace_layout::OrcaYamlConfig;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use crate::net::fabushi_client::{build_query_path, send_fabushi_json};
pub use crate::net::fabushi_client::{
    extract_fabushi_error_fields as extract_orca_error_fields,
    FabushiClientError as OrcaClientError,
};
use crate::net::http_client::HttpClient;
use crate::net::http_helpers::percent_encode_rfc3986;

/// Typed async client for Fabushi Bot OS, Multi-Agent Orchestration, and Agent IDE endpoints
/// (`/api/v1/fabushi/*`), preserving the `OrcaClient` compatibility type name for existing callers.
#[derive(Clone)]
pub struct OrcaClient {
    http: HttpClient,
    token: Option<String>,
}

impl fmt::Debug for OrcaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrcaClient")
            .field("base_url", &self.http.base_url)
            .field("has_token", &self.token.is_some())
            .finish()
    }
}

impl OrcaClient {
    pub fn new(http: HttpClient) -> Self {
        Self { http, token: None }
    }

    pub fn from_url(base_url: impl Into<String>, token: Option<String>) -> Self {
        Self {
            http: HttpClient::new(base_url.into()),
            token,
        }
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    async fn send_json<B: Serialize + ?Sized, R: DeserializeOwned + Send + 'static>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<R, OrcaClientError> {
        send_fabushi_json(&self.http, self.token.as_deref(), method, path, body).await
    }

    // -----------------------------------------------------------------------
    // 1. Unified RPC v3
    // -----------------------------------------------------------------------

    pub async fn rpc(&self, req: &OrcaRpcRequest) -> Result<OrcaRpcResponse, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/rpc", Some(req))
            .await
    }

    // -----------------------------------------------------------------------
    // 2. Bots Fleet & Built-in Templates
    // -----------------------------------------------------------------------

    pub async fn list_bots(&self) -> Result<Vec<OrcaBotRecord>, OrcaClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/bots", None::<&()>)
            .await
    }

    pub async fn create_bot(
        &self,
        req: &OrcaCreateBotRequest,
    ) -> Result<OrcaBotRecord, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/bots", Some(req))
            .await
    }

    pub async fn get_bot(&self, bot_id: &str) -> Result<OrcaBotRecord, OrcaClientError> {
        let path = format!("/api/v1/fabushi/bots/{}", percent_encode_rfc3986(bot_id));
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn update_bot(
        &self,
        bot_id: &str,
        req: &OrcaUpdateBotRequest,
    ) -> Result<OrcaBotRecord, OrcaClientError> {
        let path = format!("/api/v1/fabushi/bots/{}", percent_encode_rfc3986(bot_id));
        self.send_json(Method::PATCH, &path, Some(req)).await
    }

    pub async fn delete_bot(&self, bot_id: &str) -> Result<OrcaDeleteBotResponse, OrcaClientError> {
        let path = format!("/api/v1/fabushi/bots/{}", percent_encode_rfc3986(bot_id));
        self.send_json(Method::DELETE, &path, None::<&()>).await
    }

    pub async fn list_templates(
        &self,
        category: Option<&str>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(cat) = category.filter(|s| !s.trim().is_empty()) {
            q.push(("category", cat.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/bots/templates", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_from_template(
        &self,
        req: &OrcaFromTemplateRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/bots/from-template", Some(req))
            .await
    }

    // -----------------------------------------------------------------------
    // 3. Memory Governance & Overnight Tidy-Up
    // -----------------------------------------------------------------------

    pub async fn get_memory(&self, bot_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/memory",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn update_memory(
        &self,
        bot_id: &str,
        req: &OrcaMemoryWriteRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/memory",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn memory_forget(
        &self,
        bot_id: &str,
        req: &OrcaMemoryForgetRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/memory/forget",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn memory_undo(
        &self,
        bot_id: &str,
        req: &OrcaMemoryUndoRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/memory/undo",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn tidy_up(
        &self,
        bot_id: &str,
        req: &OrcaTidyUpRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/tidy-up",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn tidy_up_undo(
        &self,
        bot_id: &str,
        req: &OrcaTidyUpUndoRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/tidy-up/undo",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    // -----------------------------------------------------------------------
    // 4. Bot Items, Needs You, Look Around & Up Next
    // -----------------------------------------------------------------------

    pub async fn list_items(
        &self,
        bot_id: &str,
        include_closed: bool,
        include_snoozed: bool,
        status: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Result<Vec<BotItem>, OrcaClientError> {
        let mut q = Vec::new();
        if include_closed {
            q.push(("include_closed", "true".to_string()));
        }
        if include_snoozed {
            q.push(("include_snoozed", "true".to_string()));
        }
        if let Some(st) = status.filter(|s| !s.trim().is_empty()) {
            q.push(("status", st.to_string()));
        }
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        if let Some(o) = offset {
            q.push(("offset", o.to_string()));
        }
        let base = format!(
            "/api/v1/fabushi/bots/{}/items",
            percent_encode_rfc3986(bot_id)
        );
        let path = build_query_path(&base, &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_item(
        &self,
        bot_id: &str,
        req: &OrcaCreateItemRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/items",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn get_item(&self, item_num_or_uid: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/items/{}",
            percent_encode_rfc3986(item_num_or_uid)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn patch_item(
        &self,
        item_num_or_uid: &str,
        req: &OrcaUpdateItemRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/items/{}",
            percent_encode_rfc3986(item_num_or_uid)
        );
        self.send_json(Method::PATCH, &path, Some(req)).await
    }

    pub async fn comment_item(
        &self,
        item_num_or_uid: &str,
        req: &OrcaItemCommentRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/items/{}/comment",
            percent_encode_rfc3986(item_num_or_uid)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn snooze_item(
        &self,
        item_num_or_uid: &str,
        req: &OrcaItemSnoozeRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/items/{}/snooze",
            percent_encode_rfc3986(item_num_or_uid)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn needs_you(
        &self,
        bot_id: Option<&str>,
        focused_uid: Option<&str>,
        cap: Option<usize>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(b) = bot_id.filter(|s| !s.trim().is_empty()) {
            q.push(("bot_id", b.to_string()));
        }
        if let Some(f) = focused_uid.filter(|s| !s.trim().is_empty()) {
            q.push(("focused_uid", f.to_string()));
        }
        if let Some(c) = cap {
            q.push(("cap", c.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/needs-you", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn get_look_around(&self, bot_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/look-around",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn post_look_around(
        &self,
        bot_id: &str,
        req: &OrcaLookAroundRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/look-around",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn get_up_next(&self, bot_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/up-next",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn post_up_next(
        &self,
        bot_id: &str,
        req: &OrcaUpNextActionRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/up-next",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    // -----------------------------------------------------------------------
    // 5. Groups, Access, Hand-Over, Chat Tree & Bot Chats/Reply
    // -----------------------------------------------------------------------

    pub async fn list_groups(&self) -> Result<Vec<BotGroup>, OrcaClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/groups", None::<&()>)
            .await
    }

    pub async fn create_group(
        &self,
        req: &OrcaCreateGroupRequest,
    ) -> Result<BotGroup, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/groups", Some(req))
            .await
    }

    pub async fn get_group(&self, group_id: &str) -> Result<BotGroup, OrcaClientError> {
        let path = format!("/api/v1/fabushi/groups/{}", percent_encode_rfc3986(group_id));
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_group_thread(
        &self,
        group_id: &str,
        req: &OrcaCreateGroupThreadRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/groups/{}/threads",
            percent_encode_rfc3986(group_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn send_group_message(
        &self,
        group_id: &str,
        req: &OrcaSendGroupMessageRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/groups/{}/send",
            percent_encode_rfc3986(group_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn list_group_messages(
        &self,
        group_id: &str,
        thread_id: Option<&str>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(tid) = thread_id.filter(|s| !s.trim().is_empty()) {
            q.push(("thread_id", tid.to_string()));
        }
        let base = format!(
            "/api/v1/fabushi/groups/{}/messages",
            percent_encode_rfc3986(group_id)
        );
        let path = build_query_path(&base, &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn list_access(
        &self,
        bot_id: Option<&str>,
        status: Option<&str>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(st) = status.filter(|s| !s.trim().is_empty()) {
            q.push(("status", st.to_string()));
        }
        let base = match bot_id.filter(|s| !s.trim().is_empty()) {
            Some(bid) => format!("/api/v1/fabushi/bots/{}/access", percent_encode_rfc3986(bid)),
            None => "/api/v1/fabushi/access".to_string(),
        };
        let path = build_query_path(&base, &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_access_request(
        &self,
        bot_id: &str,
        req: &OrcaCreateAccessRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/access",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn decide_access(
        &self,
        bot_id: &str,
        req: &OrcaDecideAccessRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/access/decide",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn hand_over(
        &self,
        bot_id: &str,
        req: &OrcaHandOverRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/hand-over",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn chat_tree(
        &self,
        bot_id: &str,
        req: Option<&OrcaChatTreeRequest>,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/chat-tree",
            percent_encode_rfc3986(bot_id)
        );
        match req {
            Some(body) => self.send_json(Method::POST, &path, Some(body)).await,
            None => self.send_json(Method::GET, &path, None::<&()>).await,
        }
    }

    pub async fn list_bot_chats(&self, bot_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/chats",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_bot_chat(
        &self,
        bot_id: &str,
        req: &OrcaCreateBotChatRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/chats",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn bot_reply(
        &self,
        bot_id: &str,
        req: &OrcaBotChatReplyRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/reply",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    // -----------------------------------------------------------------------
    // 6. Packages, E2EE Team Share, Import, Tool Relay & Telegram Fusion
    // -----------------------------------------------------------------------

    pub async fn package_export(
        &self,
        bot_id: &str,
        req: &OrcaPackageExportRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/package/export",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn package_import(
        &self,
        req: &OrcaPackageImportRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/bots/package/import", Some(req))
            .await
    }

    pub async fn share_identity(&self) -> Result<TeamSharePublicIdentity, OrcaClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/bots/share/identity", None::<&()>)
            .await
    }

    pub async fn share_seal(
        &self,
        bot_id: &str,
        req: &OrcaShareSealRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/share/seal",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn share_open(
        &self,
        req: &OrcaShareOpenRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/bots/share/open", Some(req))
            .await
    }

    pub async fn import_discover(&self) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::GET,
            "/api/v1/fabushi/bots/import/discover",
            None::<&()>,
        )
        .await
    }

    pub async fn import_discover_post(
        &self,
        req: &OrcaImportDiscoverRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/bots/import/discover", Some(req))
            .await
    }

    pub async fn relay_start(&self) -> Result<OrcaRelayStartResponse, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/relay/start", None::<&()>)
            .await
    }

    pub async fn relay_status(&self) -> Result<OrcaRelayStatusResponse, OrcaClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/relay/status", None::<&()>)
            .await
    }

    pub async fn relay_register_tool(
        &self,
        req: &OrcaRelayRegisterToolRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/relay/tools", Some(req))
            .await
    }

    pub async fn relay_register_grant(
        &self,
        req: &OrcaRelayRegisterGrantRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/relay/grants", Some(req))
            .await
    }

    pub async fn relay_revoke(
        &self,
        req: &OrcaRelayRevokeRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/relay/revoke", Some(req))
            .await
    }

    pub async fn telegram_link_get(&self, bot_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/im/link",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn telegram_link(
        &self,
        bot_id: &str,
        req: &OrcaTelegramLinkRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/im/link",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    pub async fn telegram_post_card(
        &self,
        bot_id: &str,
        req: &OrcaTelegramCardPostRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/bots/{}/im/card",
            percent_encode_rfc3986(bot_id)
        );
        self.send_json(Method::POST, &path, Some(req)).await
    }

    // -----------------------------------------------------------------------
    // 7. Webhooks & Automations / Watch-PR
    // -----------------------------------------------------------------------

    pub async fn list_webhooks(
        &self,
        bot_id: Option<&str>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(b) = bot_id.filter(|s| !s.trim().is_empty()) {
            q.push(("bot_id", b.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/webhooks", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_webhook(
        &self,
        req: &OrcaWebhookCreateRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/webhooks", Some(req))
            .await
    }

    pub async fn show_webhook(&self, hook_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/webhooks/{}",
            percent_encode_rfc3986(hook_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn patch_webhook(
        &self,
        hook_id: &str,
        req: &OrcaWebhookPatchRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/webhooks/{}",
            percent_encode_rfc3986(hook_id)
        );
        self.send_json(Method::PATCH, &path, Some(req)).await
    }

    pub async fn rotate_webhook_secret(&self, hook_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/webhooks/{}/rotate-secret",
            percent_encode_rfc3986(hook_id)
        );
        self.send_json(Method::POST, &path, None::<&()>).await
    }

    pub async fn webhook_calls(
        &self,
        hook_id: &str,
        call_id: Option<&str>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(cid) = call_id.filter(|s| !s.trim().is_empty()) {
            q.push(("call_id", cid.to_string()));
        }
        let base = format!(
            "/api/v1/fabushi/webhooks/{}/calls",
            percent_encode_rfc3986(hook_id)
        );
        let path = build_query_path(&base, &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn list_automations(
        &self,
        bot_id: Option<&str>,
        local_only: bool,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(b) = bot_id.filter(|s| !s.trim().is_empty()) {
            q.push(("bot_id", b.to_string()));
        }
        if local_only {
            q.push(("local_only", "true".to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/automations", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_automation(
        &self,
        req: &OrcaAutomationCreateRequest,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/automations", Some(req))
            .await
    }

    pub async fn patch_automation(
        &self,
        id: &str,
        req: &OrcaAutomationPatchRequest,
    ) -> Result<Value, OrcaClientError> {
        let path = format!("/api/v1/fabushi/automations/{}", percent_encode_rfc3986(id));
        self.send_json(Method::PATCH, &path, Some(req)).await
    }

    pub async fn remove_automation(&self, id: &str) -> Result<Value, OrcaClientError> {
        let path = format!("/api/v1/fabushi/automations/{}", percent_encode_rfc3986(id));
        self.send_json(Method::DELETE, &path, None::<&()>).await
    }

    pub async fn watch_pr(&self, req: &OrcaWatchPrRequest) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/automations/watch-pr", Some(req))
            .await
    }

    pub async fn watch_pr_get(&self, watch_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/automations/watch-pr/{}",
            percent_encode_rfc3986(watch_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn watch_pr_wake(
        &self,
        watch_id: &str,
        body: &Value,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/automations/watch-pr/{}/wake",
            percent_encode_rfc3986(watch_id)
        );
        self.send_json(Method::POST, &path, Some(body)).await
    }

    // -----------------------------------------------------------------------
    // 8. Multi-Agent Orchestration & Federation
    // -----------------------------------------------------------------------

    pub async fn create_run(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/orchestration/runs", Some(body))
            .await
    }

    pub async fn list_runs(&self, status: Option<&str>) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(st) = status.filter(|s| !s.trim().is_empty()) {
            q.push(("status", st.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/orchestration/runs", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn get_run(&self, run_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/orchestration/runs/{}",
            percent_encode_rfc3986(run_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn create_task(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/orchestration/tasks", Some(body))
            .await
    }

    pub async fn transition_task(
        &self,
        task_id: &str,
        body: &Value,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/orchestration/tasks/{}",
            percent_encode_rfc3986(task_id)
        );
        self.send_json(Method::PATCH, &path, Some(body)).await
    }

    pub async fn start_worker(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/orchestration/workers/start",
            Some(body),
        )
        .await
    }

    pub async fn complete_worker(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/orchestration/workers/done",
            Some(body),
        )
        .await
    }

    pub async fn read_worker_archive(&self, dispatch_id: &str) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/orchestration/workers/{}/archive",
            percent_encode_rfc3986(dispatch_id)
        );
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn release_worker(
        &self,
        dispatch_id: &str,
        now_ms: Option<i64>,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/orchestration/workers/{}/release",
            percent_encode_rfc3986(dispatch_id)
        );
        let body = match now_ms {
            Some(ms) => json!({ "now_ms": ms }),
            None => json!({}),
        };
        self.send_json(Method::POST, &path, Some(&body)).await
    }

    pub async fn send_orchestration_message(
        &self,
        body: &Value,
    ) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/orchestration/messages",
            Some(body),
        )
        .await
    }

    pub async fn check_mailbox(
        &self,
        recipient_id: &str,
        dispatch_id: Option<&str>,
        expected_generation: Option<u64>,
        now_ms: Option<i64>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = vec![("recipient_id", recipient_id.to_string())];
        if let Some(d) = dispatch_id.filter(|s| !s.trim().is_empty()) {
            q.push(("dispatch_id", d.to_string()));
        }
        if let Some(g) = expected_generation {
            q.push(("expected_generation", g.to_string()));
        }
        if let Some(ms) = now_ms {
            q.push(("now_ms", ms.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/orchestration/mailbox", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn ask_question(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/orchestration/questions",
            Some(body),
        )
        .await
    }

    pub async fn create_gate(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/orchestration/gates", Some(body))
            .await
    }

    pub async fn resolve_gate(
        &self,
        gate_id: &str,
        body: &Value,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/orchestration/gates/{}/resolve",
            percent_encode_rfc3986(gate_id)
        );
        self.send_json(Method::POST, &path, Some(body)).await
    }

    pub async fn list_hosts(&self) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::GET,
            "/api/v1/fabushi/orchestration/hosts",
            None::<&()>,
        )
        .await
    }

    pub async fn register_host(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/orchestration/hosts", Some(body))
            .await
    }

    pub async fn select_host(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/orchestration/hosts/select",
            Some(body),
        )
        .await
    }

    // -----------------------------------------------------------------------
    // 9. Agent IDE (`orca.yaml`, Worktrees, Diffs, Vault, Plugins, Artifacts,
    //    ComputerUse, Usage, Hibernation, E2EE v2 & ProfileState)
    // -----------------------------------------------------------------------

    pub async fn parse_orca_yaml(&self, yaml: &str) -> Result<OrcaYamlConfig, OrcaClientError> {
        let body = json!({ "yaml": yaml });
        self.send_json(Method::POST, "/api/v1/fabushi/ide/config/parse", Some(&body))
            .await
    }

    pub async fn list_worktrees(&self) -> Result<Value, OrcaClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/worktrees", None::<&()>)
            .await
    }

    pub async fn create_worktree(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/worktrees", Some(body))
            .await
    }

    pub async fn set_worktree_checkpoint(
        &self,
        worktree_id: &str,
        body: &Value,
    ) -> Result<Value, OrcaClientError> {
        let path = format!(
            "/api/v1/fabushi/worktrees/{}",
            percent_encode_rfc3986(worktree_id)
        );
        self.send_json(Method::PATCH, &path, Some(body)).await
    }

    pub async fn worktree_include_copy(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/worktrees/include-copy",
            Some(body),
        )
        .await
    }

    pub async fn worktree_ports(&self) -> Result<Value, OrcaClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/worktrees/ports", None::<&()>)
            .await
    }

    pub async fn worktree_cleanup(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/worktrees/cleanup",
            Some(body),
        )
        .await
    }

    pub async fn list_diff_annotations(
        &self,
        file_path: Option<&str>,
        include_resolved: bool,
    ) -> Result<Vec<DiffAnnotation>, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(fp) = file_path.filter(|s| !s.trim().is_empty()) {
            q.push(("file_path", fp.to_string()));
        }
        if include_resolved {
            q.push(("include_resolved", "true".to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/diff-annotations", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn diff_annotations_batch(
        &self,
        file_path: Option<&str>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(fp) = file_path.filter(|s| !s.trim().is_empty()) {
            q.push(("file_path", fp.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/diff-annotations/batch", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn add_diff_annotation(
        &self,
        body: &Value,
    ) -> Result<DiffAnnotation, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/diff-annotations", Some(body))
            .await
    }

    pub async fn vault_search(
        &self,
        query: &str,
        workspace_id: Option<&str>,
        agent_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = vec![("q", query.to_string())];
        if let Some(ws) = workspace_id.filter(|s| !s.trim().is_empty()) {
            q.push(("workspace_id", ws.to_string()));
        }
        if let Some(ag) = agent_id.filter(|s| !s.trim().is_empty()) {
            q.push(("agent_id", ag.to_string()));
        }
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/vault/search", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn vault_index(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/vault/index", Some(body))
            .await
    }

    pub async fn list_plugins(&self) -> Result<Value, OrcaClientError> {
        self.send_json(Method::GET, "/api/v1/fabushi/plugins", None::<&()>)
            .await
    }

    pub async fn plugin_action(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/plugins", Some(body))
            .await
    }

    pub async fn list_artifacts(
        &self,
        profile_id: Option<&str>,
        artifact_id: Option<&str>,
    ) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(pid) = profile_id.filter(|s| !s.trim().is_empty()) {
            q.push(("profile_id", pid.to_string()));
        }
        if let Some(aid) = artifact_id.filter(|s| !s.trim().is_empty()) {
            q.push(("artifact_id", aid.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/artifacts", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn publish_artifact(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/artifacts", Some(body))
            .await
    }

    pub async fn computer_guard(
        &self,
        req: &ComputerUseRequest,
        policy: Option<&ComputerUsePolicy>,
    ) -> Result<ComputerUseGuardDecision, OrcaClientError> {
        let body = match policy {
            Some(p) => json!({ "request": req, "policy": p }),
            None => serde_json::to_value(req)?,
        };
        self.send_json(Method::POST, "/api/v1/fabushi/ide/computer/guard", Some(&body))
            .await
    }

    pub async fn usage_roster(&self, now_ms: Option<i64>) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(ms) = now_ms {
            q.push(("now_ms", ms.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/ide/usage", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn hibernation_check(
        &self,
        body: &Value,
    ) -> Result<HibernationDecision, OrcaClientError> {
        self.send_json(
            Method::POST,
            "/api/v1/fabushi/ide/hibernation/check",
            Some(body),
        )
        .await
    }

    pub async fn e2ee_handshake(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::POST, "/api/v1/fabushi/ide/e2ee/handshake", Some(body))
            .await
    }

    pub async fn get_profile_state(&self, domain: Option<&str>) -> Result<Value, OrcaClientError> {
        let mut q = Vec::new();
        if let Some(d) = domain.filter(|s| !s.trim().is_empty()) {
            q.push(("domain", d.to_string()));
        }
        let path = build_query_path("/api/v1/fabushi/ide/profile-state", &q);
        self.send_json(Method::GET, &path, None::<&()>).await
    }

    pub async fn put_profile_state(&self, body: &Value) -> Result<Value, OrcaClientError> {
        self.send_json(Method::PUT, "/api/v1/fabushi/ide/profile-state", Some(body))
            .await
    }
}
