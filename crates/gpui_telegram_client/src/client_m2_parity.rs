use crate::client::TelegramClient;
use crate::net::m2_dtos::*;
use crate::net::HttpClientError;
use gpui_telegram_core::types::{ChatId, MessageId};
use gpui_telegram_proto::contracts::{GifResultDto, PollHttpResponse, StickerSetDto};
use std::future::Future;

impl TelegramClient {
    /// Builds the self-hosted Bot WebSocket Gateway URL for a given bot token.
    pub fn bot_ws_url(&self, bot_token: &str) -> String {
        self.http_client.bot_ws_url(bot_token)
    }

    // ------------------------------------------------------------------------
    // A. Scheduled Messages (TD-F27)
    // ------------------------------------------------------------------------

    pub fn list_scheduled_messages(
        &self,
        chat_id: i64,
    ) -> impl Future<Output = Result<Vec<ScheduledMessageDto>, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .list_scheduled_messages(&token, chat_id)
                .await
        }
    }

    pub fn edit_scheduled_message<'a>(
        &'a self,
        chat_id: i64,
        scheduled_id: i64,
        req: &'a EditScheduledMessageRequest,
    ) -> impl Future<Output = Result<ScheduledMessageDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .edit_scheduled_message(&token, chat_id, scheduled_id, req)
                .await
        }
    }

    pub fn delete_scheduled_message(
        &self,
        chat_id: i64,
        scheduled_id: i64,
    ) -> impl Future<Output = Result<(), HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .delete_scheduled_message(&token, chat_id, scheduled_id)
                .await
        }
    }

    pub fn send_scheduled_now(
        &self,
        chat_id: i64,
        scheduled_id: i64,
    ) -> impl Future<Output = Result<ExtendedSendMessageResponse, HttpClientError>> + Send + '_
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .send_scheduled_now(&token, chat_id, scheduled_id)
                .await
        }
    }

    // ------------------------------------------------------------------------
    // B. Scoped Deletion (TD-F23)
    // ------------------------------------------------------------------------

    pub fn delete_messages_scoped<'a>(
        &'a self,
        req: &'a DeleteMessagesScopedRequest,
    ) -> impl Future<Output = Result<DeleteMessagesScopedResponse, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            let resp = self
                .http_client
                .delete_messages_scoped(&token, req)
                .await?;
            if self.ensure_pinned_session(expected_epoch, &token).is_ok() {
                let ids: Vec<MessageId> = if !resp.deleted_ids.is_empty() {
                    resp.deleted_ids.iter().copied().map(MessageId).collect()
                } else {
                    req.message_ids.iter().copied().map(MessageId).collect()
                };
                self.local_store.delete_messages(ChatId(req.chat_id), &ids);
            }
            Ok(resp)
        }
    }

    // ------------------------------------------------------------------------
    // C. Join Requests (TD-F49)
    // ------------------------------------------------------------------------

    pub fn list_join_requests<'a>(
        &'a self,
        chat_id: i64,
        status: Option<&'a str>,
    ) -> impl Future<Output = Result<Vec<JoinRequestDto>, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .list_join_requests(&token, chat_id, status)
                .await
        }
    }

    pub fn approve_join_request(
        &self,
        chat_id: i64,
        user_id: u64,
    ) -> impl Future<Output = Result<JoinRequestActionResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .approve_join_request(&token, chat_id, user_id)
                .await
        }
    }

    pub fn decline_join_request(
        &self,
        chat_id: i64,
        user_id: u64,
    ) -> impl Future<Output = Result<JoinRequestActionResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .decline_join_request(&token, chat_id, user_id)
                .await
        }
    }

    // ------------------------------------------------------------------------
    // D. Chat Permissions, Member Restrictions, Admin Rights, Settings & Ownership
    // ------------------------------------------------------------------------

    pub fn update_chat_permissions<'a>(
        &'a self,
        chat_id: i64,
        req: &'a UpdateChatPermissionsRequest,
    ) -> impl Future<Output = Result<ChatPermissionsResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .update_chat_permissions(&token, chat_id, req)
                .await
        }
    }

    pub fn restrict_chat_member<'a>(
        &'a self,
        chat_id: i64,
        user_id: u64,
        req: &'a RestrictChatMemberRequest,
    ) -> impl Future<Output = Result<MemberUpdateResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .restrict_chat_member(&token, chat_id, user_id, req)
                .await
        }
    }

    pub fn update_chat_member_rights<'a>(
        &'a self,
        chat_id: i64,
        user_id: u64,
        req: &'a UpdateChatMemberRightsRequest,
    ) -> impl Future<Output = Result<MemberUpdateResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .update_chat_member_rights(&token, chat_id, user_id, req)
                .await
        }
    }

    pub fn update_chat_settings_extended<'a>(
        &'a self,
        chat_id: i64,
        req: &'a UpdateChatSettingsExtendedRequest,
    ) -> impl Future<Output = Result<ChatSettingsExtendedResponse, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .update_chat_settings_extended(&token, chat_id, req)
                .await
        }
    }

    pub fn transfer_chat_ownership<'a>(
        &'a self,
        chat_id: i64,
        req: &'a TransferChatOwnershipRequest,
    ) -> impl Future<Output = Result<TransferChatOwnershipResponse, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .transfer_chat_ownership(&token, chat_id, req)
                .await
        }
    }

    pub fn get_channel_post_comments(
        &self,
        chat_id: i64,
        message_id: i64,
        limit: Option<usize>,
    ) -> impl Future<Output = Result<ChannelPostCommentsResponse, HttpClientError>> + Send + '_
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .get_channel_post_comments(&token, chat_id, message_id, limit)
                .await
        }
    }

    // ------------------------------------------------------------------------
    // E. Admin Log & Channel Boosts (TD-F52)
    // ------------------------------------------------------------------------

    pub fn get_chat_admin_log<'a>(
        &'a self,
        chat_id: i64,
        query: &'a AdminLogQuery,
    ) -> impl Future<Output = Result<AdminLogResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .get_chat_admin_log(&token, chat_id, query)
                .await
        }
    }

    pub fn get_chat_boosts(
        &self,
        chat_id: i64,
    ) -> impl Future<Output = Result<ChatBoostsResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.get_chat_boosts(&token, chat_id).await
        }
    }

    pub fn boost_chat(
        &self,
        chat_id: i64,
        slot: u32,
    ) -> impl Future<Output = Result<ChatBoostsResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.boost_chat(&token, chat_id, slot).await
        }
    }

    // ------------------------------------------------------------------------
    // F. Extended Send/Forward, Todo, Extended Polls, Saved Tags, Unread, Reports, Translate
    // ------------------------------------------------------------------------

    pub fn send_message_extended<'a>(
        &'a self,
        req: &'a ExtendedSendMessageRequest,
    ) -> impl Future<Output = Result<ExtendedSendMessageResponse, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.send_message_extended(&token, req).await
        }
    }

    pub fn forward_messages<'a>(
        &'a self,
        req: &'a ForwardMessagesRequest,
    ) -> impl Future<Output = Result<Vec<ExtendedSendMessageResponse>, HttpClientError>> + Send + 'a
    {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.forward_messages(&token, req).await
        }
    }

    pub fn toggle_todo_item<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        item_id: &'a str,
        completed: bool,
    ) -> impl Future<Output = Result<TodoMutationResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            let resp = self
                .http_client
                .toggle_todo_item(&token, chat_id, message_id, item_id, completed)
                .await?;
            if self.ensure_pinned_session(expected_epoch, &token).is_ok() {
                self.local_store.update_todo(
                    ChatId(chat_id),
                    MessageId(message_id),
                    resp.todo.clone(),
                );
            }
            Ok(resp)
        }
    }

    pub fn append_todo_items<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        items: &'a [NewTodoItemInput],
    ) -> impl Future<Output = Result<TodoMutationResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            let resp = self
                .http_client
                .append_todo_items(&token, chat_id, message_id, items)
                .await?;
            if self.ensure_pinned_session(expected_epoch, &token).is_ok() {
                self.local_store.update_todo(
                    ChatId(chat_id),
                    MessageId(message_id),
                    resp.todo.clone(),
                );
            }
            Ok(resp)
        }
    }

    pub fn get_poll_voters(
        &self,
        poll_id: u64,
        option_id: Option<u8>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> impl Future<Output = Result<PollVotersResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .get_poll_voters(&token, poll_id, option_id, limit, offset)
                .await
        }
    }

    pub fn retract_poll_vote(
        &self,
        poll_id: u64,
    ) -> impl Future<Output = Result<PollHttpResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.retract_poll_vote(&token, poll_id).await
        }
    }

    pub fn create_poll_extended<'a>(
        &'a self,
        chat_id: i64,
        req: &'a CreatePollExtendedRequest,
    ) -> impl Future<Output = Result<PollCreateExtendedResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .create_poll_extended(&token, chat_id, req)
                .await
        }
    }

    pub fn list_saved_tags(
        &self,
    ) -> impl Future<Output = Result<Vec<SavedTagDto>, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.list_saved_tags(&token).await
        }
    }

    pub fn add_saved_tag<'a>(
        &'a self,
        req: &'a AddSavedTagRequest,
    ) -> impl Future<Output = Result<SavedTagDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.add_saved_tag(&token, req).await
        }
    }

    pub fn delete_saved_tag<'a>(
        &'a self,
        tag: &'a str,
        message_id: Option<i64>,
    ) -> impl Future<Output = Result<(), HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .delete_saved_tag(&token, tag, message_id)
                .await
        }
    }

    pub fn mark_chat_unread(
        &self,
        chat_id: i64,
        unread: bool,
    ) -> impl Future<Output = Result<MarkUnreadResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            let resp = self
                .http_client
                .mark_chat_unread(&token, chat_id, unread)
                .await?;
            if self.ensure_pinned_session(expected_epoch, &token).is_ok() {
                let effective_unread = if resp.marked_unread {
                    resp.unread_count.max(1)
                } else {
                    resp.unread_count
                };
                self.local_store
                    .set_chat_unread_count(ChatId(chat_id), effective_unread);
            }
            Ok(resp)
        }
    }

    pub fn submit_report<'a>(
        &'a self,
        req: &'a SubmitReportRequest,
    ) -> impl Future<Output = Result<SubmitReportResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.submit_report(&token, req).await
        }
    }

    pub fn translate_message<'a>(
        &'a self,
        req: &'a TranslateMessageRequest,
    ) -> impl Future<Output = Result<TranslateMessageResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.translate_message(&token, req).await
        }
    }

    // ------------------------------------------------------------------------
    // G. OpenGraph Preview, Instant View, Stickers/GIFs Upload, Shared Media, Search
    // ------------------------------------------------------------------------

    pub fn fetch_webpage_preview<'a>(
        &'a self,
        url: &'a str,
    ) -> impl Future<Output = Result<WebPagePreviewDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.fetch_webpage_preview(&token, url).await
        }
    }

    pub fn fetch_instant_view<'a>(
        &'a self,
        url: &'a str,
    ) -> impl Future<Output = Result<InstantViewPageDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.fetch_instant_view(&token, url).await
        }
    }

    pub fn create_sticker_set<'a>(
        &'a self,
        req: &'a CreateStickerSetRequest,
    ) -> impl Future<Output = Result<StickerSetDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.create_sticker_set(&token, req).await
        }
    }

    pub fn upload_gif<'a>(
        &'a self,
        req: &'a UploadGifRequest,
    ) -> impl Future<Output = Result<GifResultDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.upload_gif(&token, req).await
        }
    }

    pub fn list_shared_media<'a>(
        &'a self,
        chat_id: i64,
        query: &'a SharedMediaQuery,
    ) -> impl Future<Output = Result<SharedMediaPageDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .list_shared_media(&token, chat_id, query)
                .await
        }
    }

    pub fn search_unified_extended<'a>(
        &'a self,
        query: &'a UnifiedSearchQuery,
    ) -> impl Future<Output = Result<UnifiedSearchResponseDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .search_unified_extended(&token, query)
                .await
        }
    }

    // ------------------------------------------------------------------------
    // H. Stories Reply, Secret Chats, Group Calls SFU (TD-F54, TD-F55, TD-F57)
    // ------------------------------------------------------------------------

    pub fn reply_to_story<'a>(
        &'a self,
        story_id: &'a str,
        text: &'a str,
    ) -> impl Future<Output = Result<StoryReplyResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.reply_to_story_with_token(&token, expected_epoch, story_id, text)
                .await
        }
    }

    pub async fn reply_to_story_with_token(
        &self,
        token: &str,
        expected_epoch: u64,
        story_id: &str,
        text: &str,
    ) -> Result<StoryReplyResponse, HttpClientError> {
        self.ensure_pinned_session(expected_epoch, token)?;
        self.http_client.reply_to_story(token, story_id, text).await
    }

    pub fn init_secret_chat<'a>(
        &'a self,
        req: &'a InitSecretChatRequest,
    ) -> impl Future<Output = Result<SecretChatDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.init_secret_chat(&token, req).await
        }
    }

    pub fn accept_secret_chat<'a>(
        &'a self,
        req: &'a AcceptSecretChatRequest,
    ) -> impl Future<Output = Result<SecretChatDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.accept_secret_chat(&token, req).await
        }
    }

    pub fn rekey_secret_chat<'a>(
        &'a self,
        req: &'a RekeySecretChatRequest,
    ) -> impl Future<Output = Result<SecretChatDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.rekey_secret_chat(&token, req).await
        }
    }

    pub fn destroy_secret_chat(
        &self,
        chat_id: i64,
    ) -> impl Future<Output = Result<SecretChatDto, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            let resp = self
                .http_client
                .destroy_secret_chat(&token, chat_id)
                .await?;
            if self.ensure_pinned_session(expected_epoch, &token).is_ok() {
                self.local_store.remove_chat(ChatId(chat_id));
            }
            Ok(resp)
        }
    }

    pub fn get_secret_chat(
        &self,
        chat_id: i64,
    ) -> impl Future<Output = Result<SecretChatDto, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.get_secret_chat(&token, chat_id).await
        }
    }

    pub fn create_group_call<'a>(
        &'a self,
        req: &'a CreateGroupCallRequest,
    ) -> impl Future<Output = Result<GroupCallStateDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.create_group_call(&token, req).await
        }
    }

    pub fn join_group_call<'a>(
        &'a self,
        req: &'a JoinGroupCallRequest,
    ) -> impl Future<Output = Result<GroupCallStateDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.join_group_call(&token, req).await
        }
    }

    pub fn leave_group_call(
        &self,
        chat_id: i64,
    ) -> impl Future<Output = Result<GroupCallStateDto, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.leave_group_call(&token, chat_id).await
        }
    }

    pub fn mute_group_call_participant<'a>(
        &'a self,
        req: &'a MuteGroupCallParticipantRequest,
    ) -> impl Future<Output = Result<GroupCallStateDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .mute_group_call_participant(&token, req)
                .await
        }
    }

    pub fn raise_hand_group_call(
        &self,
        chat_id: i64,
        hand_raised: bool,
    ) -> impl Future<Output = Result<GroupCallStateDto, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .raise_hand_group_call(&token, chat_id, hand_raised)
                .await
        }
    }

    pub fn screen_share_group_call(
        &self,
        chat_id: i64,
        active: bool,
    ) -> impl Future<Output = Result<GroupCallStateDto, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .screen_share_group_call(&token, chat_id, active)
                .await
        }
    }

    pub fn get_group_call(
        &self,
        chat_id: i64,
    ) -> impl Future<Output = Result<Option<GroupCallStateDto>, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.get_group_call(&token, chat_id).await
        }
    }

    // ------------------------------------------------------------------------
    // I. Bot Management & General Inline Query (TD-F63, TD-F64, TD-F69, TD-F71)
    // ------------------------------------------------------------------------

    pub fn rotate_bot_token(
        &self,
        bot_id: i64,
    ) -> impl Future<Output = Result<RotateBotTokenResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.rotate_bot_token(&token, bot_id).await
        }
    }

    pub fn get_bot_localized_info<'a>(
        &'a self,
        bot_id: i64,
        language_code: Option<&'a str>,
    ) -> impl Future<Output = Result<Vec<BotLocalizedInfoDto>, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .get_bot_localized_info(&token, bot_id, language_code)
                .await
        }
    }

    pub fn update_bot_localized_info<'a>(
        &'a self,
        bot_id: i64,
        req: &'a UpdateBotLocalizedInfoRequest,
    ) -> impl Future<Output = Result<BotLocalizedInfoDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .update_bot_localized_info(&token, bot_id, req)
                .await
        }
    }

    pub fn list_bot_media_previews<'a>(
        &'a self,
        bot_id: i64,
        language_code: Option<&'a str>,
    ) -> impl Future<Output = Result<Vec<BotMediaPreviewDto>, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .list_bot_media_previews(&token, bot_id, language_code)
                .await
        }
    }

    pub fn add_bot_media_preview<'a>(
        &'a self,
        bot_id: i64,
        req: &'a AddBotMediaPreviewRequest,
    ) -> impl Future<Output = Result<BotMediaPreviewDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .add_bot_media_preview(&token, bot_id, req)
                .await
        }
    }

    pub fn delete_bot_media_preview<'a>(
        &'a self,
        bot_id: i64,
        preview_id: &'a str,
    ) -> impl Future<Output = Result<(), HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .delete_bot_media_preview(&token, bot_id, preview_id)
                .await
        }
    }

    pub fn transfer_bot_ownership<'a>(
        &'a self,
        bot_id: i64,
        req: &'a TransferBotOwnershipRequest,
    ) -> impl Future<Output = Result<TransferBotOwnershipResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .transfer_bot_ownership(&token, bot_id, req)
                .await
        }
    }

    pub fn update_bot_privacy_mode(
        &self,
        bot_id: i64,
        can_read_all_group_messages: bool,
    ) -> impl Future<Output = Result<BotPrivacyModeResponse, HttpClientError>> + Send + '_ {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .update_bot_privacy_mode(&token, bot_id, can_read_all_group_messages)
                .await
        }
    }

    pub fn query_inline_bot<'a>(
        &'a self,
        req: &'a InlineBotQueryRequest,
    ) -> impl Future<Output = Result<InlineBotQueryResponseDto, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client.query_inline_bot(&token, req).await
        }
    }

    pub fn report_chosen_inline_result<'a>(
        &'a self,
        req: &'a ChosenInlineResultReportRequest,
    ) -> impl Future<Output = Result<ChosenInlineResultAckResponse, HttpClientError>> + Send + 'a {
        let pinned = self.snapshot_pinned_session();
        async move {
            let (expected_epoch, token) = pinned?;
            self.ensure_pinned_session(expected_epoch, &token)?;
            self.http_client
                .report_chosen_inline_result(&token, req)
                .await
        }
    }
}
