use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;
use crate::net::m2_dtos::*;
use gpui_telegram_proto::contracts::{GifResultDto, PollHttpResponse, StickerSetDto};
use reqwest::Method;
use serde_json::{Value, json};

fn append_query_param(out: &mut String, key: &str, value: &str) {
    if out.contains('?') {
        out.push('&');
    } else {
        out.push('?');
    }
    out.push_str(key);
    out.push('=');
    out.push_str(&percent_encode_rfc3986(value));
}

impl HttpClient {
    /// Builds the self-hosted Bot WebSocket Gateway URL (`ws(s)://<host>/api/v1/bots/ws?token=...`).
    pub fn bot_ws_url(&self, bot_token: &str) -> String {
        let clean = self.base_url.trim().trim_end_matches('/');
        let ws_base = if let Some(rest) = clean.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = clean.strip_prefix("http://") {
            format!("ws://{rest}")
        } else if clean.starts_with("wss://") || clean.starts_with("ws://") {
            clean.to_string()
        } else {
            format!("ws://{clean}")
        };
        format!(
            "{}/api/v1/bots/ws?token={}",
            ws_base,
            percent_encode_rfc3986(bot_token)
        )
    }

    // ------------------------------------------------------------------------
    // A. Scheduled Messages (TD-F27)
    // ------------------------------------------------------------------------

    pub async fn list_scheduled_messages(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<Vec<ScheduledMessageDto>, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/scheduled");
        self.request_vec_or_field(
            Method::GET,
            &path,
            Some(token),
            &["scheduled", "messages", "items"],
        )
        .await
    }

    pub async fn edit_scheduled_message(
        &self,
        token: &str,
        chat_id: i64,
        scheduled_id: i64,
        req: &EditScheduledMessageRequest,
    ) -> Result<ScheduledMessageDto, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/scheduled/{scheduled_id}");
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn delete_scheduled_message(
        &self,
        token: &str,
        chat_id: i64,
        scheduled_id: i64,
    ) -> Result<(), HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/scheduled/{scheduled_id}");
        self.request_empty(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn send_scheduled_now(
        &self,
        token: &str,
        chat_id: i64,
        scheduled_id: i64,
    ) -> Result<ExtendedSendMessageResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/scheduled/{scheduled_id}/send-now");
        let empty = json!({});
        self.request_json(Method::POST, &path, Some(token), Some(&empty))
            .await
    }

    // ------------------------------------------------------------------------
    // B. Scoped Deletion (TD-F23)
    // ------------------------------------------------------------------------

    pub async fn delete_messages_scoped(
        &self,
        token: &str,
        req: &DeleteMessagesScopedRequest,
    ) -> Result<DeleteMessagesScopedResponse, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/messages/delete",
            Some(token),
            Some(req),
        )
        .await
    }

    // ------------------------------------------------------------------------
    // C. Join Requests (TD-F49)
    // ------------------------------------------------------------------------

    pub async fn list_join_requests(
        &self,
        token: &str,
        chat_id: i64,
        status: Option<&str>,
    ) -> Result<Vec<JoinRequestDto>, HttpClientError> {
        let mut path = format!("/api/v1/chats/{chat_id}/join-requests");
        if let Some(st) = status.map(str::trim).filter(|s| !s.is_empty()) {
            append_query_param(&mut path, "status", st);
        }
        self.request_vec_or_field(
            Method::GET,
            &path,
            Some(token),
            &["join_requests", "requests", "items"],
        )
        .await
    }

    pub async fn approve_join_request(
        &self,
        token: &str,
        chat_id: i64,
        user_id: u64,
    ) -> Result<JoinRequestActionResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/join-requests/{user_id}/approve");
        let empty = json!({});
        let mut resp: JoinRequestActionResponse = self
            .request_json(Method::POST, &path, Some(token), Some(&empty))
            .await?;
        if resp.chat_id == 0 {
            resp.chat_id = chat_id;
        }
        if resp.user_id == 0 {
            resp.user_id = user_id;
        }
        Ok(resp)
    }

    pub async fn decline_join_request(
        &self,
        token: &str,
        chat_id: i64,
        user_id: u64,
    ) -> Result<JoinRequestActionResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/join-requests/{user_id}/decline");
        let empty = json!({});
        let mut resp: JoinRequestActionResponse = self
            .request_json(Method::POST, &path, Some(token), Some(&empty))
            .await?;
        if resp.chat_id == 0 {
            resp.chat_id = chat_id;
        }
        if resp.user_id == 0 {
            resp.user_id = user_id;
        }
        Ok(resp)
    }

    // ------------------------------------------------------------------------
    // D. Chat Permissions, Member Restrictions, Admin Rights, Settings & Ownership
    // ------------------------------------------------------------------------

    pub async fn update_chat_permissions(
        &self,
        token: &str,
        chat_id: i64,
        req: &UpdateChatPermissionsRequest,
    ) -> Result<ChatPermissionsResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/permissions");
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn restrict_chat_member(
        &self,
        token: &str,
        chat_id: i64,
        user_id: u64,
        req: &RestrictChatMemberRequest,
    ) -> Result<MemberUpdateResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/members/{user_id}");
        let mut resp: MemberUpdateResponse = self
            .request_json(Method::PUT, &path, Some(token), Some(req))
            .await?;
        if resp.chat_id == 0 {
            resp.chat_id = chat_id;
        }
        if resp.user_id == 0 {
            resp.user_id = user_id;
        }
        Ok(resp)
    }

    pub async fn update_chat_member_rights(
        &self,
        token: &str,
        chat_id: i64,
        user_id: u64,
        req: &UpdateChatMemberRightsRequest,
    ) -> Result<MemberUpdateResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/members/{user_id}");
        let mut resp: MemberUpdateResponse = self
            .request_json(Method::PUT, &path, Some(token), Some(req))
            .await?;
        if resp.chat_id == 0 {
            resp.chat_id = chat_id;
        }
        if resp.user_id == 0 {
            resp.user_id = user_id;
        }
        Ok(resp)
    }

    pub async fn update_chat_settings_extended(
        &self,
        token: &str,
        chat_id: i64,
        req: &UpdateChatSettingsExtendedRequest,
    ) -> Result<ChatSettingsExtendedResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}");
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn transfer_chat_ownership(
        &self,
        token: &str,
        chat_id: i64,
        req: &TransferChatOwnershipRequest,
    ) -> Result<TransferChatOwnershipResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/transfer-ownership");
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn get_channel_post_comments(
        &self,
        token: &str,
        chat_id: i64,
        message_id: i64,
        limit: Option<usize>,
    ) -> Result<ChannelPostCommentsResponse, HttpClientError> {
        let mut path = format!("/api/v1/chats/{chat_id}/messages/{message_id}/comments");
        if let Some(l) = limit {
            append_query_param(&mut path, "limit", &l.clamp(1, 100).to_string());
        }
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    // ------------------------------------------------------------------------
    // E. Admin Log & Channel Boosts (TD-F52)
    // ------------------------------------------------------------------------

    pub async fn get_chat_admin_log(
        &self,
        token: &str,
        chat_id: i64,
        query: &AdminLogQuery,
    ) -> Result<AdminLogResponse, HttpClientError> {
        let mut path = format!("/api/v1/chats/{chat_id}/admin-log");
        if let Some(q) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            append_query_param(&mut path, "q", q);
        }
        if let Some(admin_id) = query.admin_id {
            append_query_param(&mut path, "admin_id", &admin_id.to_string());
        }
        if let Some(action) = query
            .action
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            append_query_param(&mut path, "action", action);
        }
        if let Some(limit) = query.limit {
            append_query_param(&mut path, "limit", &limit.clamp(1, 100).to_string());
        }
        if let Some(before_id) = query.before_id {
            append_query_param(&mut path, "before_id", &before_id.to_string());
        }
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn get_chat_boosts(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<ChatBoostsResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/boosts");
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn boost_chat(
        &self,
        token: &str,
        chat_id: i64,
        slot: u32,
    ) -> Result<ChatBoostsResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/boosts");
        let body = json!({ "slot": slot, "slot_id": slot });
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    // ------------------------------------------------------------------------
    // F. Extended Send/Forward, Todo, Extended Polls, Saved Tags, Unread, Reports, Translate
    // ------------------------------------------------------------------------

    pub async fn send_message_extended(
        &self,
        token: &str,
        req: &ExtendedSendMessageRequest,
    ) -> Result<ExtendedSendMessageResponse, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/messages/send",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn forward_messages(
        &self,
        token: &str,
        req: &ForwardMessagesRequest,
    ) -> Result<Vec<ExtendedSendMessageResponse>, HttpClientError> {
        let val: Value = self
            .request_json(
                Method::POST,
                "/api/v1/messages/forward",
                Some(token),
                Some(req),
            )
            .await?;
        if val.is_array() {
            return Ok(serde_json::from_value(val)?);
        }
        if let Some(obj) = val.as_object() {
            for field in ["messages", "forwarded", "items"] {
                if let Some(arr) = obj.get(field) {
                    return Ok(serde_json::from_value(arr.clone())?);
                }
            }
        }
        Ok(serde_json::from_value(val)?)
    }

    pub async fn toggle_todo_item(
        &self,
        token: &str,
        chat_id: i64,
        message_id: i64,
        item_id: &str,
        completed: bool,
    ) -> Result<TodoMutationResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/messages/{message_id}/todo/toggle");
        let body = json!({ "item_id": item_id, "completed": completed });
        let mut resp: TodoMutationResponse = self
            .request_json(Method::POST, &path, Some(token), Some(&body))
            .await?;
        if resp.chat_id == 0 {
            resp.chat_id = chat_id;
        }
        if resp.message_id == 0 {
            resp.message_id = message_id;
        }
        Ok(resp)
    }

    pub async fn append_todo_items(
        &self,
        token: &str,
        chat_id: i64,
        message_id: i64,
        items: &[NewTodoItemInput],
    ) -> Result<TodoMutationResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/messages/{message_id}/todo/append");
        let body = json!({ "items": items });
        let mut resp: TodoMutationResponse = self
            .request_json(Method::POST, &path, Some(token), Some(&body))
            .await?;
        if resp.chat_id == 0 {
            resp.chat_id = chat_id;
        }
        if resp.message_id == 0 {
            resp.message_id = message_id;
        }
        Ok(resp)
    }

    pub async fn get_poll_voters(
        &self,
        token: &str,
        poll_id: u64,
        option_id: Option<u8>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Result<PollVotersResponse, HttpClientError> {
        let mut path = format!("/api/v1/polls/{poll_id}/voters");
        if let Some(opt) = option_id {
            append_query_param(&mut path, "option_id", &opt.to_string());
        }
        if let Some(l) = limit {
            append_query_param(&mut path, "limit", &l.clamp(1, 100).to_string());
        }
        if let Some(off) = offset {
            append_query_param(&mut path, "offset", &off.to_string());
        }
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn retract_poll_vote(
        &self,
        token: &str,
        poll_id: u64,
    ) -> Result<PollHttpResponse, HttpClientError> {
        let path = format!("/api/v1/polls/{poll_id}/vote");
        let body = json!({ "option_ids": Vec::<u8>::new() });
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn create_poll_extended(
        &self,
        token: &str,
        chat_id: i64,
        req: &CreatePollExtendedRequest,
    ) -> Result<PollCreateExtendedResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/polls");
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn list_saved_tags(&self, token: &str) -> Result<Vec<SavedTagDto>, HttpClientError> {
        self.request_vec_or_field(
            Method::GET,
            "/api/v1/saved/tags",
            Some(token),
            &["tags", "items"],
        )
        .await
    }

    pub async fn add_saved_tag(
        &self,
        token: &str,
        req: &AddSavedTagRequest,
    ) -> Result<SavedTagDto, HttpClientError> {
        self.request_json(Method::POST, "/api/v1/saved/tags", Some(token), Some(req))
            .await
    }

    pub async fn delete_saved_tag(
        &self,
        token: &str,
        tag: &str,
        message_id: Option<i64>,
    ) -> Result<(), HttpClientError> {
        let mut path = format!("/api/v1/saved/tags/{}", percent_encode_rfc3986(tag));
        if let Some(mid) = message_id {
            append_query_param(&mut path, "message_id", &mid.to_string());
        }
        self.request_empty(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn mark_chat_unread(
        &self,
        token: &str,
        chat_id: i64,
        unread: bool,
    ) -> Result<MarkUnreadResponse, HttpClientError> {
        let path = format!("/api/v1/chats/{chat_id}/mark-unread");
        let body = json!({ "unread": unread });
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn submit_report(
        &self,
        token: &str,
        req: &SubmitReportRequest,
    ) -> Result<SubmitReportResponse, HttpClientError> {
        self.request_json(Method::POST, "/api/v1/reports", Some(token), Some(req))
            .await
    }

    pub async fn translate_message(
        &self,
        token: &str,
        req: &TranslateMessageRequest,
    ) -> Result<TranslateMessageResponse, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/messages/translate",
            Some(token),
            Some(req),
        )
        .await
    }

    // ------------------------------------------------------------------------
    // G. OpenGraph Preview, Instant View, Stickers/GIFs Upload, Shared Media, Search
    // ------------------------------------------------------------------------

    pub async fn fetch_webpage_preview(
        &self,
        token: &str,
        url: &str,
    ) -> Result<WebPagePreviewDto, HttpClientError> {
        let body = json!({ "url": url });
        self.request_json(
            Method::POST,
            "/api/v1/media/webpage-preview",
            Some(token),
            Some(&body),
        )
        .await
    }

    pub async fn fetch_instant_view(
        &self,
        token: &str,
        url: &str,
    ) -> Result<InstantViewPageDto, HttpClientError> {
        let path = format!("/api/v1/iv/fetch?url={}", percent_encode_rfc3986(url));
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn create_sticker_set(
        &self,
        token: &str,
        req: &CreateStickerSetRequest,
    ) -> Result<StickerSetDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/stickers/sets",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn upload_gif(
        &self,
        token: &str,
        req: &UploadGifRequest,
    ) -> Result<GifResultDto, HttpClientError> {
        self.request_json(Method::POST, "/api/v1/gifs", Some(token), Some(req))
            .await
    }

    pub async fn list_shared_media(
        &self,
        token: &str,
        chat_id: i64,
        query: &SharedMediaQuery,
    ) -> Result<SharedMediaPageDto, HttpClientError> {
        let mut path = format!("/api/v1/chats/{chat_id}/shared_media");
        if !query.media_type.trim().is_empty() {
            append_query_param(&mut path, "media_type", query.media_type.trim());
        }
        if let Some(limit) = query.limit {
            append_query_param(&mut path, "limit", &limit.clamp(1, 100).to_string());
        }
        if let Some(offset_id) = query.offset_id {
            append_query_param(&mut path, "offset_id", &offset_id.to_string());
        }
        if let Some(topic_id) = query.topic_id {
            append_query_param(&mut path, "topic_id", &topic_id.to_string());
        }
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn search_unified_extended(
        &self,
        token: &str,
        query: &UnifiedSearchQuery,
    ) -> Result<UnifiedSearchResponseDto, HttpClientError> {
        let mut path = String::from("/api/v1/search/messages");
        let effective_q = if !query.q.trim().is_empty() {
            query.q.trim().to_string()
        } else if let Some(tag) = query
            .hashtag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if tag.starts_with('#') {
                tag.to_string()
            } else {
                format!("#{tag}")
            }
        } else {
            String::new()
        };
        append_query_param(&mut path, "q", &effective_q);
        if let Some(cat) = query
            .category
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            append_query_param(&mut path, "category", cat);
        }
        if let Some(chat_id) = query.chat_id {
            append_query_param(&mut path, "chat_id", &chat_id.to_string());
        }
        if let Some(sender_id) = query.sender_id {
            append_query_param(&mut path, "sender_id", &sender_id.to_string());
        }
        if let Some(from_date) = query.from_date {
            append_query_param(&mut path, "from_date", &from_date.to_string());
        }
        if let Some(to_date) = query.to_date {
            append_query_param(&mut path, "to_date", &to_date.to_string());
        }
        if let Some(mt) = query
            .media_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            append_query_param(&mut path, "media_type", mt);
        }
        if let Some(tag) = query
            .hashtag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            append_query_param(&mut path, "hashtag", tag);
        }
        if query.include_public {
            append_query_param(&mut path, "include_public", "true");
        }
        if let Some(limit) = query.limit {
            append_query_param(&mut path, "limit", &limit.clamp(1, 100).to_string());
        }
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    // ------------------------------------------------------------------------
    // H. Stories Reply, Secret Chats, Group Calls SFU (TD-F54, TD-F55, TD-F57)
    // ------------------------------------------------------------------------

    pub async fn reply_to_story(
        &self,
        token: &str,
        story_id: &str,
        text: &str,
    ) -> Result<StoryReplyResponse, HttpClientError> {
        let path = format!("/api/v1/stories/{}/reply", percent_encode_rfc3986(story_id));
        let body = json!({ "text": text });
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn init_secret_chat(
        &self,
        token: &str,
        req: &InitSecretChatRequest,
    ) -> Result<SecretChatDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/secret-chats/init",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn accept_secret_chat(
        &self,
        token: &str,
        req: &AcceptSecretChatRequest,
    ) -> Result<SecretChatDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/secret-chats/accept",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn rekey_secret_chat(
        &self,
        token: &str,
        req: &RekeySecretChatRequest,
    ) -> Result<SecretChatDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/secret-chats/rekey",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn destroy_secret_chat(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<SecretChatDto, HttpClientError> {
        let body = json!({ "chat_id": chat_id });
        self.request_json(
            Method::POST,
            "/api/v1/secret-chats/destroy",
            Some(token),
            Some(&body),
        )
        .await
    }

    pub async fn get_secret_chat(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<SecretChatDto, HttpClientError> {
        let path = format!("/api/v1/secret-chats/{chat_id}");
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn create_group_call(
        &self,
        token: &str,
        req: &CreateGroupCallRequest,
    ) -> Result<GroupCallStateDto, HttpClientError> {
        let body = json!({
            "chat_id": req.chat_id,
            "title": req.title,
            "join_muted": req.join_muted,
            "muted": req.join_muted,
        });
        self.request_json(
            Method::POST,
            "/api/v1/calls/group/create",
            Some(token),
            Some(&body),
        )
        .await
    }

    pub async fn join_group_call(
        &self,
        token: &str,
        req: &JoinGroupCallRequest,
    ) -> Result<GroupCallStateDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/calls/group/join",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn leave_group_call(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<GroupCallStateDto, HttpClientError> {
        let body = json!({ "chat_id": chat_id });
        self.request_json(
            Method::POST,
            "/api/v1/calls/group/leave",
            Some(token),
            Some(&body),
        )
        .await
    }

    pub async fn mute_group_call_participant(
        &self,
        token: &str,
        req: &MuteGroupCallParticipantRequest,
    ) -> Result<GroupCallStateDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/calls/group/mute",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn raise_hand_group_call(
        &self,
        token: &str,
        chat_id: i64,
        hand_raised: bool,
    ) -> Result<GroupCallStateDto, HttpClientError> {
        let body = json!({ "chat_id": chat_id, "hand_raised": hand_raised, "raised": hand_raised });
        self.request_json(
            Method::POST,
            "/api/v1/calls/group/raise-hand",
            Some(token),
            Some(&body),
        )
        .await
    }

    pub async fn screen_share_group_call(
        &self,
        token: &str,
        chat_id: i64,
        active: bool,
    ) -> Result<GroupCallStateDto, HttpClientError> {
        let body = json!({ "chat_id": chat_id, "active": active, "enabled": active });
        self.request_json(
            Method::POST,
            "/api/v1/calls/group/screen-share",
            Some(token),
            Some(&body),
        )
        .await
    }

    pub async fn get_group_call(
        &self,
        token: &str,
        chat_id: i64,
    ) -> Result<Option<GroupCallStateDto>, HttpClientError> {
        let path = format!("/api/v1/calls/group/{chat_id}");
        match self
            .request_json::<(), GroupCallStateDto>(Method::GET, &path, Some(token), None)
            .await
        {
            Ok(state) => Ok(Some(state)),
            Err(HttpClientError::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------------------
    // I. Bot Management & General Inline Query (TD-F63, TD-F64, TD-F69, TD-F71)
    // ------------------------------------------------------------------------

    pub async fn rotate_bot_token(
        &self,
        token: &str,
        bot_id: i64,
    ) -> Result<RotateBotTokenResponse, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/rotate-token");
        let empty = json!({});
        self.request_json(Method::POST, &path, Some(token), Some(&empty))
            .await
    }

    pub async fn get_bot_localized_info(
        &self,
        token: &str,
        bot_id: i64,
        language_code: Option<&str>,
    ) -> Result<Vec<BotLocalizedInfoDto>, HttpClientError> {
        let mut path = format!("/api/v1/bots/{bot_id}/localized-info");
        if let Some(lang) = language_code.map(str::trim).filter(|s| !s.is_empty()) {
            append_query_param(&mut path, "language_code", lang);
        }
        self.request_vec_or_field(
            Method::GET,
            &path,
            Some(token),
            &["entries", "localized_info", "items"],
        )
        .await
    }

    pub async fn update_bot_localized_info(
        &self,
        token: &str,
        bot_id: i64,
        req: &UpdateBotLocalizedInfoRequest,
    ) -> Result<BotLocalizedInfoDto, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/localized-info");
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn list_bot_media_previews(
        &self,
        token: &str,
        bot_id: i64,
        language_code: Option<&str>,
    ) -> Result<Vec<BotMediaPreviewDto>, HttpClientError> {
        let mut path = format!("/api/v1/bots/{bot_id}/media-previews");
        if let Some(lang) = language_code.map(str::trim).filter(|s| !s.is_empty()) {
            append_query_param(&mut path, "language_code", lang);
        }
        self.request_vec_or_field(Method::GET, &path, Some(token), &["previews", "items"])
            .await
    }

    pub async fn add_bot_media_preview(
        &self,
        token: &str,
        bot_id: i64,
        req: &AddBotMediaPreviewRequest,
    ) -> Result<BotMediaPreviewDto, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/media-previews");
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn delete_bot_media_preview(
        &self,
        token: &str,
        bot_id: i64,
        preview_id: &str,
    ) -> Result<(), HttpClientError> {
        let path = format!(
            "/api/v1/bots/{bot_id}/media-previews/{}",
            percent_encode_rfc3986(preview_id)
        );
        self.request_empty(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn transfer_bot_ownership(
        &self,
        token: &str,
        bot_id: i64,
        req: &TransferBotOwnershipRequest,
    ) -> Result<TransferBotOwnershipResponse, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/transfer-ownership");
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn update_bot_privacy_mode(
        &self,
        token: &str,
        bot_id: i64,
        can_read_all_group_messages: bool,
    ) -> Result<BotPrivacyModeResponse, HttpClientError> {
        let path = format!("/api/v1/bots/{bot_id}/privacy-mode");
        let body = json!({ "can_read_all_group_messages": can_read_all_group_messages });
        self.request_json(Method::PUT, &path, Some(token), Some(&body))
            .await
    }

    pub async fn query_inline_bot(
        &self,
        token: &str,
        req: &InlineBotQueryRequest,
    ) -> Result<InlineBotQueryResponseDto, HttpClientError> {
        let mut path = String::from("/api/v1/bots/inline-query");
        append_query_param(&mut path, "bot_username", req.bot_username.trim());
        append_query_param(&mut path, "query", &req.query);
        if let Some(chat_id) = req.chat_id {
            append_query_param(&mut path, "chat_id", &chat_id.to_string());
        }
        if let Some(offset) = req
            .offset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            append_query_param(&mut path, "offset", offset);
        }
        if let Some(limit) = req.limit {
            append_query_param(&mut path, "limit", &limit.clamp(1, 50).to_string());
        }
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn report_chosen_inline_result(
        &self,
        token: &str,
        req: &ChosenInlineResultReportRequest,
    ) -> Result<ChosenInlineResultAckResponse, HttpClientError> {
        let mut resp: ChosenInlineResultAckResponse = self
            .request_json(
                Method::POST,
                "/api/v1/bots/inline-query/chosen",
                Some(token),
                Some(req),
            )
            .await?;
        if resp.result_id.is_empty() {
            resp.result_id = req.result_id.clone();
        }
        Ok(resp)
    }
}
