use crate::client::TelegramClient;
use crate::net::http_client::HistoricalReaction;
use crate::net::{
    CreatePollHttpRequest, EditMessageHttpRequest, HistoricalMessage, HttpClientError,
    PollHttpResponse, ReactionHttpRequest, ReactionHttpResponse, ReadChatHttpRequest,
    ReadChatHttpResponse, RichSendMessageRequest, RichSendMessageResponse,
};
use crate::outbox::OutboxMessageRecord;
use fabushi_core::types::{ChatId, MessageId, PeerId, TopicId, UserId};
use fabushi_proto::message::{
    MessageContent, MessageEntity, MessageItem, ReactionCount, ReplyHeader,
};
use fabushi_proto::miniapp_contracts::{
    MiniAppCapabilitiesSyncPayload, MiniAppTakeoverEvent, MiniAppWebMcpResponse,
};
use fabushi_proto::sync::{
    SyncGetDifferenceRequest, SyncGetDifferenceResponse, TypingAction, TypingEvent,
};
use fabushi_proto::ws::{WsClientFrame, WsServerFrame};

impl TelegramClient {
    fn stage_provisional_message(&self, req: &RichSendMessageRequest, nonce: u64) {
        if req.scheduled_at_ms.is_some() {
            return;
        }
        let chat_id = ChatId(req.chat_id);
        let sender_id = UserId(self.current_user_id().unwrap_or(0));
        let content = req.content.clone().unwrap_or_else(|| {
            MessageContent::text_with_entities(
                req.text.clone().unwrap_or_default(),
                req.entities.clone(),
            )
        });
        let mut provisional = MessageItem::new(
            self.next_provisional_msg_id(),
            chat_id,
            sender_id,
            PeerId::Chat(chat_id),
            content,
        )
        .with_client_nonce(nonce);
        provisional.topic_id = req.topic_id.map(TopicId);
        provisional.grouped_id = req.grouped_id;
        provisional.media_spoiler = req.media_spoiler;
        provisional.invert_caption = req.invert_caption;
        provisional.ttl_seconds = req.ttl_seconds;
        provisional.reply_markup = req.reply_markup.clone();
        provisional.inline_keyboard = req.inline_keyboard.clone();
        if let Some(reply_id) = req.reply_to {
            let mut rh = ReplyHeader::new(MessageId(reply_id));
            if let Some(ref qt) = req.quote_text {
                rh = rh.with_quote(qt.clone());
            }
            provisional = provisional.with_reply_to(rh);
        }
        self.local_store.insert_message(provisional);
    }

    pub fn send_message_durable(
        &self,
        mut req: RichSendMessageRequest,
    ) -> impl std::future::Future<
        Output = std::result::Result<RichSendMessageResponse, HttpClientError>,
    > + Send
    + '_ {
        let start_epoch = self.session_epoch();
        let start_token = self.token();
        async move {
            if !self.is_same_session_epoch(start_epoch) {
                return Err(HttpClientError::Unauthorized(
                    "Session changed before send".to_string(),
                ));
            }
            let nonce = req.client_nonce.unwrap_or_else(|| self.next_client_nonce());
            req.client_nonce = Some(nonce);
            self.stage_provisional_message(&req, nonce);
            match start_token.filter(|t| !t.trim().is_empty()) {
                Some(tok) => {
                    self.ensure_pinned_session(start_epoch, &tok)?;
                    self.outbox
                        .send_or_enqueue_direct_with_token(&tok, start_epoch, &req, nonce)
                        .await
                }
                None => self.outbox.send_or_enqueue_direct(&req, nonce).await,
            }
        }
    }

    pub async fn send_message_durable_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        mut req: RichSendMessageRequest,
    ) -> std::result::Result<RichSendMessageResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let nonce = req.client_nonce.unwrap_or_else(|| self.next_client_nonce());
        req.client_nonce = Some(nonce);
        self.stage_provisional_message(&req, nonce);
        self.outbox
            .send_or_enqueue_direct_with_token(token, expected_epoch, &req, nonce)
            .await
    }

    pub fn send_encrypted_dm<'a>(
        &'a self,
        chat_id: i64,
        recipient_user_id: u64,
        plaintext: &'a [u8],
    ) -> impl std::future::Future<
        Output = std::result::Result<RichSendMessageResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            let env = self
                .e2ee
                .encrypt_dm(recipient_user_id, plaintext)
                .await
                .map_err(|e| HttpClientError::Api {
                    status: 400,
                    message: e.to_string(),
                })?;
            let req = RichSendMessageRequest {
                chat_id,
                text: None,
                content: Some(MessageContent::Encrypted(env)),
                entities: Vec::new(),
                reply_to: None,
                quote_text: None,
                topic_id: None,
                client_nonce: Some(self.next_client_nonce()),
                forward_from_chat_id: None,
                forward_from_msg_id: None,
                silent: false,
                scheduled_at_ms: None,
                inline_keyboard: None,
                send_as_peer_id: None,
                skip_server_bot_reply: false,
                ..Default::default()
            };
            self.send_message_durable_with_token(&token, expected_epoch, req)
                .await
        }
    }

    pub fn send_encrypted_group<'a>(
        &'a self,
        chat_id: i64,
        member_user_ids: &'a [u64],
        plaintext: &'a [u8],
    ) -> impl std::future::Future<
        Output = std::result::Result<RichSendMessageResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            let (dist_opt, group_env) = self
                .e2ee
                .encrypt_group(chat_id, member_user_ids, plaintext)
                .await
                .map_err(|e| HttpClientError::Api {
                    status: 400,
                    message: e.to_string(),
                })?;
            if let Some(dist_env) = dist_opt {
                let dist_req = RichSendMessageRequest {
                    chat_id,
                    text: None,
                    content: Some(MessageContent::Encrypted(dist_env)),
                    entities: Vec::new(),
                    reply_to: None,
                    quote_text: None,
                    topic_id: None,
                    client_nonce: Some(self.next_client_nonce()),
                    forward_from_chat_id: None,
                    forward_from_msg_id: None,
                    silent: true,
                    scheduled_at_ms: None,
                    inline_keyboard: None,
                    send_as_peer_id: None,
                    skip_server_bot_reply: false,
                    ..Default::default()
                };
                self.send_message_durable_with_token(&token, expected_epoch, dist_req)
                    .await?;
            }
            let msg_req = RichSendMessageRequest {
                chat_id,
                text: None,
                content: Some(MessageContent::Encrypted(group_env)),
                entities: Vec::new(),
                reply_to: None,
                quote_text: None,
                topic_id: None,
                client_nonce: Some(self.next_client_nonce()),
                forward_from_chat_id: None,
                forward_from_msg_id: None,
                silent: false,
                scheduled_at_ms: None,
                inline_keyboard: None,
                send_as_peer_id: None,
                skip_server_bot_reply: false,
                ..Default::default()
            };
            self.send_message_durable_with_token(&token, expected_epoch, msg_req)
                .await
        }
    }

    pub fn send_text_message<'a>(
        &'a self,
        chat_id: i64,
        text: impl Into<String>,
        reply_to: Option<i64>,
    ) -> impl std::future::Future<
        Output = std::result::Result<RichSendMessageResponse, HttpClientError>,
    > + Send
    + 'a {
        let text_str = text.into();
        let req = RichSendMessageRequest {
            chat_id,
            text: Some(text_str.clone()),
            content: Some(MessageContent::plain_text(text_str)),
            entities: Vec::new(),
            reply_to,
            quote_text: None,
            topic_id: None,
            client_nonce: Some(self.next_client_nonce()),
            forward_from_chat_id: None,
            forward_from_msg_id: None,
            silent: false,
            scheduled_at_ms: None,
            inline_keyboard: None,
            send_as_peer_id: None,
            skip_server_bot_reply: false,
            ..Default::default()
        };
        self.send_message_durable(req)
    }

    pub fn subscribe_chat(&self, chat_id: i64) -> bool {
        self.send_ws_frame(WsClientFrame::SubscribeChat { chat_id })
    }

    pub fn unsubscribe_chat(&self, chat_id: i64) -> bool {
        self.send_ws_frame(WsClientFrame::UnsubscribeChat { chat_id })
    }

    pub fn send_webmcp_result(&self, resp: MiniAppWebMcpResponse) -> bool {
        self.send_ws_frame(WsClientFrame::MiniAppWebMcpResult(resp))
    }

    pub fn send_miniapp_capabilities_sync(
        &self,
        payload: MiniAppCapabilitiesSyncPayload,
    ) -> bool {
        self.send_ws_frame(WsClientFrame::MiniAppCapabilitiesSync(payload))
    }

    pub fn send_miniapp_takeover_state(&self, evt: MiniAppTakeoverEvent) -> bool {
        self.send_ws_frame(WsClientFrame::MiniAppTakeoverState(evt))
    }

    pub fn send_coding_host_event(
        &self,
        ev: fabushi_proto::CodingHostEvent,
    ) -> fabushi_core::error::Result<()> {
        if self.send_ws_frame(WsClientFrame::CodingHostEvent(ev)) {
            Ok(())
        } else {
            Err(fabushi_core::error::TelegramError::Network(
                "WebSocket outbound channel is not connected".to_string(),
            ))
        }
    }

    pub fn get_chat_messages(
        &self,
        chat_id: u64,
        limit: Option<usize>,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<HistoricalMessage>, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_chat_messages_for_session(&token, expected_epoch, chat_id, limit)
                .await
        }
    }

    pub async fn get_chat_messages_for_session(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: u64,
        limit: Option<usize>,
    ) -> std::result::Result<Vec<HistoricalMessage>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.get_chat_messages_in_topic_inner(token, expected_epoch, chat_id, limit, None)
            .await
    }

    pub fn get_chat_messages_in_topic(
        &self,
        chat_id: u64,
        limit: Option<usize>,
        topic_id: Option<i64>,
    ) -> impl std::future::Future<
        Output = std::result::Result<Vec<HistoricalMessage>, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.get_chat_messages_in_topic_for_session(
                &token,
                expected_epoch,
                chat_id,
                limit,
                topic_id,
            )
            .await
        }
    }

    pub async fn get_chat_messages_in_topic_for_session(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: u64,
        limit: Option<usize>,
        topic_id: Option<i64>,
    ) -> std::result::Result<Vec<HistoricalMessage>, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.get_chat_messages_in_topic_inner(token, expected_epoch, chat_id, limit, topic_id)
            .await
    }

    pub async fn get_chat_messages_in_topic_with_rich_for_session(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: u64,
        limit: Option<usize>,
        topic_id: Option<i64>,
    ) -> std::result::Result<
        (
            Vec<HistoricalMessage>,
            Option<Vec<crate::net::hermes_client::HermesRichMessageDto>>,
        ),
        HttpClientError,
    > {
        self.ensure_pinned_session(expected_epoch, token)?;
        let (mut msgs, rich) = self
            .http_client
            .get_chat_messages_in_topic_with_rich(token, chat_id, limit, topic_id)
            .await?;
        if self.ensure_pinned_session(expected_epoch, token).is_err() {
            return Ok((msgs, rich));
        }
        let cid = ChatId(chat_id as i64);
        for hm in &mut msgs {
            let mid = MessageId(hm.message_id as i64);
            if hm.has_authoritative_reactions() {
                let counts: Vec<ReactionCount> = hm
                    .reactions
                    .iter()
                    .map(|r| ReactionCount::new(r.emoji.clone(), r.count, r.chosen))
                    .collect();
                self.local_store.update_reactions(cid, mid, counts);
            } else if let Some(cached) = self.local_store.get_reactions(cid, mid) {
                hm.reactions = cached
                    .into_iter()
                    .map(|r| HistoricalReaction {
                        emoji: r.emoji,
                        count: r.count,
                        chosen: r.is_chosen_by_me,
                        user_ids: Vec::new(),
                    })
                    .collect();
                hm.reactions_authoritative = true;
            }
        }
        Ok((msgs, rich))
    }

    async fn get_chat_messages_in_topic_inner(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: u64,
        limit: Option<usize>,
        topic_id: Option<i64>,
    ) -> std::result::Result<Vec<HistoricalMessage>, HttpClientError> {
        let mut msgs = self
            .http_client
            .get_chat_messages_in_topic(token, chat_id, limit, topic_id)
            .await?;
        if self.ensure_pinned_session(expected_epoch, token).is_err() {
            return Ok(msgs);
        }
        let cid = ChatId(chat_id as i64);
        for hm in &mut msgs {
            let mid = MessageId(hm.message_id as i64);
            if hm.has_authoritative_reactions() {
                let counts: Vec<ReactionCount> = hm
                    .reactions
                    .iter()
                    .map(|r| ReactionCount::new(r.emoji.clone(), r.count, r.chosen))
                    .collect();
                self.local_store.update_reactions(cid, mid, counts);
            } else if let Some(cached) = self.local_store.get_reactions(cid, mid) {
                hm.reactions = cached
                    .into_iter()
                    .map(|r| HistoricalReaction {
                        emoji: r.emoji,
                        count: r.count,
                        chosen: r.is_chosen_by_me,
                        user_ids: Vec::new(),
                    })
                    .collect();
                hm.reactions_authoritative = true;
            }
        }
        Ok(msgs)
    }

    pub fn edit_message<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        text: impl Into<String>,
        entities: Vec<MessageEntity>,
    ) -> impl std::future::Future<Output = std::result::Result<(), HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        let text_str = text.into();
        async move {
            let (expected_epoch, token) = pinned?;
            self.edit_message_with_token(
                &token,
                expected_epoch,
                chat_id,
                message_id,
                text_str,
                entities,
            )
            .await
        }
    }

    pub async fn edit_message_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        message_id: i64,
        text: impl Into<String>,
        entities: Vec<MessageEntity>,
    ) -> std::result::Result<(), HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let req = EditMessageHttpRequest {
            chat_id: Some(chat_id),
            message_id: Some(message_id),
            text: text.into(),
            entities,
        };
        self.http_client
            .edit_message(token, chat_id, message_id, &req)
            .await
    }

    pub fn delete_message(
        &self,
        chat_id: i64,
        message_id: i64,
        revoke: bool,
    ) -> impl std::future::Future<Output = std::result::Result<(), HttpClientError>> + Send + '_
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.delete_message_with_token(&token, expected_epoch, chat_id, message_id, revoke)
                .await
        }
    }

    pub async fn delete_message_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        message_id: i64,
        revoke: bool,
    ) -> std::result::Result<(), HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client
            .delete_message(token, chat_id, message_id, revoke)
            .await?;
        if self.ensure_pinned_session(expected_epoch, token).is_ok() {
            self.local_store
                .delete_messages(ChatId(chat_id), &[MessageId(message_id)]);
        }
        Ok(())
    }

    pub fn react_to_message<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        emoji: impl Into<String>,
        action: Option<&'a str>,
    ) -> impl std::future::Future<
        Output = std::result::Result<ReactionHttpResponse, HttpClientError>,
    > + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        let emoji_str = emoji.into();
        async move {
            let (expected_epoch, token) = pinned?;
            self.react_to_message_with_token(
                &token,
                expected_epoch,
                chat_id,
                message_id,
                emoji_str,
                action,
            )
            .await
        }
    }

    pub async fn react_to_message_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        message_id: i64,
        emoji: impl Into<String>,
        action: Option<&str>,
    ) -> std::result::Result<ReactionHttpResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.react_to_message_inner(token, expected_epoch, chat_id, message_id, emoji, action)
            .await
    }

    async fn react_to_message_inner(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        message_id: i64,
        emoji: impl Into<String>,
        action: Option<&str>,
    ) -> std::result::Result<ReactionHttpResponse, HttpClientError> {
        let req = ReactionHttpRequest {
            emoji: emoji.into(),
            action: action.map(|s| s.to_string()),
        };
        let mut resp = self
            .http_client
            .react_to_message(token, chat_id, message_id, &req)
            .await?;
        if self.ensure_pinned_session(expected_epoch, token).is_err() {
            return Ok(resp);
        }
        if resp.has_authoritative_reactions() {
            self.local_store.update_reactions(
                ChatId(chat_id),
                MessageId(message_id),
                resp.reactions.clone(),
            );
        } else {
            let updated = self.local_store.apply_viewer_reaction_mutation(
                ChatId(chat_id),
                MessageId(message_id),
                &req.emoji,
                req.action.as_deref(),
            );
            resp.reactions = updated;
        }
        Ok(resp)
    }

    pub fn create_poll<'a>(
        &'a self,
        chat_id: i64,
        req: &'a CreatePollHttpRequest,
    ) -> impl std::future::Future<Output = std::result::Result<PollHttpResponse, HttpClientError>>
    + Send
    + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.create_poll_with_token(&token, expected_epoch, chat_id, req)
                .await
        }
    }

    pub async fn create_poll_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        req: &CreatePollHttpRequest,
    ) -> std::result::Result<PollHttpResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.create_poll(token, chat_id, req).await
    }

    pub fn vote_poll(
        &self,
        poll_id: u64,
        option_ids: Vec<u8>,
    ) -> impl std::future::Future<Output = std::result::Result<PollHttpResponse, HttpClientError>>
    + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.vote_poll_with_token(&token, expected_epoch, poll_id, option_ids)
                .await
        }
    }

    pub async fn vote_poll_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        poll_id: u64,
        option_ids: Vec<u8>,
    ) -> std::result::Result<PollHttpResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.vote_poll(token, poll_id, option_ids).await
    }

    pub fn close_poll(
        &self,
        poll_id: u64,
    ) -> impl std::future::Future<Output = std::result::Result<PollHttpResponse, HttpClientError>>
    + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.close_poll(&token, poll_id).await
        }
    }

    pub fn mark_chat_read(
        &self,
        chat_id: i64,
        max_id: i64,
        topic_id: Option<i64>,
    ) -> impl std::future::Future<
        Output = std::result::Result<ReadChatHttpResponse, HttpClientError>,
    > + Send
    + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.mark_chat_read_with_token(&token, expected_epoch, chat_id, max_id, topic_id)
                .await
        }
    }

    pub async fn mark_chat_read_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        chat_id: i64,
        max_id: i64,
        topic_id: Option<i64>,
    ) -> std::result::Result<ReadChatHttpResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        let req = ReadChatHttpRequest { max_id, topic_id };
        let resp = self
            .http_client
            .mark_chat_read(token, chat_id, &req)
            .await?;
        if self.ensure_pinned_session(expected_epoch, token).is_ok() {
            self.local_store.mark_read_inbox(
                ChatId(chat_id),
                MessageId(resp.read_inbox_max_id),
                Some(resp.unread_count),
            );
        }
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_proto::miniapp_contracts::{MiniAppResourceSpec, WebMcpToolDescriptor};

    #[test]
    fn test_miniapp_capabilities_sync_client_frame_serialization() {
        let payload = MiniAppCapabilitiesSyncPayload {
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            observed_origin: Some("https://connect.ombhrum.com".to_string()),
            iframe_origin: Some("https://fabushi.app".to_string()),
            tools: vec![WebMcpToolDescriptor::basic(
                "fabushi_send_dharma",
                "Send dharma sutra",
                serde_json::json!({
                    "type": "object",
                    "properties": { "sutra": { "type": "string" } }
                }),
                false,
            )],
            resources: vec![MiniAppResourceSpec {
                uri: "miniapp://fabushi/sutras".to_string(),
                name: "Sutras".to_string(),
                description: "Canonical sutra catalog".to_string(),
                mime_type: "application/json".to_string(),
                read_only: true,
                inline_preview: Some("金刚经".to_string()),
            }],
            state_summary: Some(serde_json::json!({ "active_tab": "home", "is_transferring": false })),
            manifest_version: Some(1),
        };

        let frame = WsClientFrame::MiniAppCapabilitiesSync(payload.clone());
        let json_str = serde_json::to_string(&frame).expect("serialize WsClientFrame");
        let parsed_val: serde_json::Value =
            serde_json::from_str(&json_str).expect("parse serialized json");
        assert_eq!(parsed_val["type"], "MiniAppCapabilitiesSync");
        assert_eq!(parsed_val["payload"]["bot_username"], "fabushi_bot");
        assert_eq!(parsed_val["payload"]["short_name"], "fabushi");
        assert_eq!(parsed_val["payload"]["iframe_origin"], "https://fabushi.app");
        assert_eq!(parsed_val["payload"]["tools"][0]["name"], "fabushi_send_dharma");
        assert_eq!(
            parsed_val["payload"]["resources"][0]["uri"],
            "miniapp://fabushi/sutras"
        );

        let decoded: WsClientFrame =
            serde_json::from_str(&json_str).expect("deserialize WsClientFrame");
        match decoded {
            WsClientFrame::MiniAppCapabilitiesSync(rt) => assert_eq!(rt, payload),
            other => panic!("unexpected frame variant: {other:?}"),
        }
    }
}
