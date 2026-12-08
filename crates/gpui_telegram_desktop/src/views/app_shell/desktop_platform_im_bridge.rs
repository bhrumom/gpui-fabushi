//! Desktop `PlatformImBridge` wiring local in-process `FabushiBotHost` instances directly to
//! Fabushi's built-in Community (online `/api/v1/community/*` + ATProto/PDS/AppView with
//! transparent offline `LocalCommunityRuntime` fallback) and live `CommunityWorkspace` updates.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
use gpui_telegram_agent::hermes::toolsets::{BoxFuture, PlatformImBridge, PlatformImCaller};
use gpui_telegram_client::net::api_community::validate_and_normalize_actor_id;
use gpui_telegram_client::{
    CommunityRuntimeMode, TelegramBotSyncInput, TelegramClient, TelegramHumanSyncInput,
};
use gpui_telegram_community::identity::{bot_actor_id, can_user_act_as, human_actor_id};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_proto::cards::GenerativeCard;
use gpui_telegram_proto::community_contracts::{
    ActorKind, CommentSort, CommunitySearchRequestDto, CommunitySearchSort, CommunitySearchTab,
    CreateCommentRequest, CreatePostRequest, FeedQueryParams, ModActionKind, ModActionRequest,
    PostFormat, VoteRequest,
};
use gpui_telegram_proto::contracts::{
    CreateChatRequest, CreatePollHttpRequest, EditMessageHttpRequest, ReactionHttpRequest,
    SendMessageHttpRequest,
};
use gpui_telegram_proto::creations::{
    BookChapter, BookPage, BookPayload, BookRichBlock, CatalogSortMode, CoverArtwork,
    CreateCreationRequest, CreationKind, CreationPayload, CreationReviewStatus, CreationVisibility,
    GameCategory, GameEngineKind, GamePayload, GameSpec, MusicPayload, MusicTrack,
    SubmitReviewRequest, TriviaQuestion, UpdateCreationRequest,
};
use gpui_telegram_proto::message::MessageContent;
use gpui_telegram_proto::miniapp_contracts::MiniAppActionRequest;
use gpui_telegram_proto::user_vault::ArchiveLocalBotReplyRequest;
use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

/// Live snapshot of the signed-in human and owned Fabushi/Telegram bots mirrored from `AppShell`.
#[derive(Debug, Clone, Default)]
pub struct DesktopCommunityIdentitySnapshot {
    pub human: Option<TelegramHumanSyncInput>,
    pub owned_bots: Vec<TelegramBotSyncInput>,
    pub bot_agent_ids: HashMap<String, i64>,
    pub bot_usernames: HashMap<String, i64>,
}

impl DesktopCommunityIdentitySnapshot {
    pub fn clear(&mut self) {
        self.human = None;
        self.owned_bots.clear();
        self.bot_agent_ids.clear();
        self.bot_usernames.clear();
    }

    pub fn owns_bot(&self, bot_user_id: i64) -> bool {
        self.owned_bots
            .iter()
            .any(|b| b.bot_user_id == bot_user_id)
    }

    pub fn resolve_agent_bot_id(&self, agent_id_or_username: &str) -> Option<i64> {
        let key = agent_id_or_username.trim();
        if key.is_empty() {
            return None;
        }
        let lower = key.to_ascii_lowercase();
        self.bot_agent_ids
            .get(&lower)
            .or_else(|| self.bot_usernames.get(&lower))
            .copied()
    }
}

/// Event emitted to `AppShell` when a local desktop bot mutates Fabushi Community state.
#[derive(Debug, Clone)]
pub struct DesktopCommunityBridgeEvent {
    pub event_kind: String,
    pub community_id: Option<String>,
    pub post_id: Option<String>,
    pub comment_id: Option<String>,
    pub actor_id: Option<String>,
    pub payload_json: String,
    pub timestamp_ms: i64,
}

#[derive(Debug, Clone)]
struct ResolvedDesktopActor {
    actor_id: String,
    owned_bot_id: Option<i64>,
    acted_as_note: Option<String>,
}

/// First-class `PlatformImBridge` for desktop in-process `FabushiBotHost` turns.
pub struct DesktopPlatformImBridge {
    client: Arc<TelegramClient>,
    identities: Arc<RwLock<DesktopCommunityIdentitySnapshot>>,
    event_tx: Option<UnboundedSender<DesktopCommunityBridgeEvent>>,
}

impl DesktopPlatformImBridge {
    pub fn new(
        client: Arc<TelegramClient>,
        identities: Arc<RwLock<DesktopCommunityIdentitySnapshot>>,
        event_tx: Option<UnboundedSender<DesktopCommunityBridgeEvent>>,
    ) -> Self {
        Self {
            client,
            identities,
            event_tx,
        }
    }

    fn emit_event(
        &self,
        event_kind: &str,
        community_id: Option<String>,
        post_id: Option<String>,
        comment_id: Option<String>,
        actor_id: Option<String>,
        payload: Value,
    ) {
        let Some(ref tx) = self.event_tx else {
            return;
        };
        let _ = tx.send(DesktopCommunityBridgeEvent {
            event_kind: event_kind.to_string(),
            community_id,
            post_id,
            comment_id,
            actor_id,
            payload_json: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
            timestamp_ms: Utc::now().timestamp_millis(),
        });
    }

    fn resolve_acting_actor(
        &self,
        caller: &PlatformImCaller,
        args: &Value,
        snapshot: &DesktopCommunityIdentitySnapshot,
    ) -> Result<ResolvedDesktopActor, String> {
        let facade = self.client.community();
        let bound_uid = facade.local_runtime().bound_user_id();
        let effective_uid = caller
            .user_id
            .filter(|&u| u > 0)
            .or(bound_uid.filter(|&u| u > 0))
            .or_else(|| {
                snapshot
                    .human
                    .as_ref()
                    .and_then(|h| (h.user_id > 0).then_some(h.user_id as u64))
            });

        // 1. Explicit `act_as_actor_id` must be strictly owner-verified (fail-closed).
        if let Some(raw_act_as) = s_arg(args, &["act_as_actor_id"]) {
            let clean = validate_and_normalize_actor_id(raw_act_as).map_err(|e| e.to_string())?;
            let Some(uid) = effective_uid else {
                return Err(format!(
                    "Forbidden: sign-in required to use act_as_actor_id '{clean}'"
                ));
            };
            let human_id = human_actor_id(uid as i64);
            if clean == human_id {
                return Ok(ResolvedDesktopActor {
                    actor_id: human_id,
                    owned_bot_id: None,
                    acted_as_note: None,
                });
            }
            if let Some(raw_bid) = clean.strip_prefix("b:") {
                if let Ok(bid) = raw_bid.parse::<i64>() {
                    let owned_in_snap = snapshot.owns_bot(bid);
                    let owned_in_local = facade
                        .local_runtime()
                        .store()
                        .get_actor(clean, None)
                        .ok()
                        .flatten()
                        .is_some_and(|a| can_user_act_as(uid as i64, &a));
                    if owned_in_snap || owned_in_local {
                        return Ok(ResolvedDesktopActor {
                            actor_id: clean.to_string(),
                            owned_bot_id: Some(bid),
                            acted_as_note: None,
                        });
                    }
                }
            }
            return Err(format!(
                "Forbidden: caller does not own requested act_as_actor_id '{clean}'"
            ));
        }

        // 2. Active bot executing the turn (`caller.bot_id` or `caller.bound_agent_id`).
        let candidate_bot_id = caller.bot_id.filter(|&b| b > 0).or_else(|| {
            caller
                .bound_agent_id
                .as_deref()
                .and_then(|aid| snapshot.resolve_agent_bot_id(aid))
                .filter(|&b| b > 0)
        });

        if let Some(bid) = candidate_bot_id {
            if bid == OFFICIAL_DEFAULT_BOT_USER_ID && !snapshot.owns_bot(bid) {
                let fallback_actor = effective_uid
                    .map(|u| human_actor_id(u as i64))
                    .unwrap_or_else(|| gpui_telegram_client::LOCAL_GUEST_ACTOR_ID.to_string());
                return Ok(ResolvedDesktopActor {
                    actor_id: fallback_actor.clone(),
                    owned_bot_id: None,
                    acted_as_note: Some(format!(
                        "Official assistant published under your Fabushi Community account ({fallback_actor})."
                    )),
                });
            }
            let actor_id = bot_actor_id(bid);
            // If snapshot already knows the user's bots, enforce ownership locally before dispatching.
            if let Some(uid) = effective_uid {
                if !snapshot.owned_bots.is_empty() && !snapshot.owns_bot(bid) {
                    let owned_in_local = facade
                        .local_runtime()
                        .store()
                        .get_actor(&actor_id, None)
                        .ok()
                        .flatten()
                        .is_some_and(|a| can_user_act_as(uid as i64, &a));
                    if !owned_in_local {
                        let fallback_actor = human_actor_id(uid as i64);
                        return Ok(ResolvedDesktopActor {
                            actor_id: fallback_actor.clone(),
                            owned_bot_id: None,
                            acted_as_note: Some(format!(
                                "Bot b:{bid} is not owned by user {uid}; acting under your account ({fallback_actor})."
                            )),
                        });
                    }
                }
            }
            return Ok(ResolvedDesktopActor {
                actor_id,
                owned_bot_id: Some(bid),
                acted_as_note: None,
            });
        }

        // 3. Human / browser copilot turn.
        let actor_id = effective_uid
            .map(|u| human_actor_id(u as i64))
            .unwrap_or_else(|| gpui_telegram_client::LOCAL_GUEST_ACTOR_ID.to_string());
        Ok(ResolvedDesktopActor {
            actor_id,
            owned_bot_id: None,
            acted_as_note: None,
        })
    }

    async fn ensure_local_identities_ready(
        &self,
        resolved: &ResolvedDesktopActor,
        snapshot: &DesktopCommunityIdentitySnapshot,
    ) {
        let facade = self.client.community();
        if let Some(ref human) = snapshot.human {
            let _ = facade
                .sync_identities_local_only(human, &snapshot.owned_bots)
                .await;
            return;
        }
        // Cold-boot fallback when snapshot hasn't been populated yet but local runtime has a bound user.
        if let Some(bid) = resolved.owned_bot_id {
            if facade
                .local_runtime()
                .store()
                .get_actor(&resolved.actor_id, None)
                .ok()
                .flatten()
                .is_none()
            {
                let uid = facade.local_runtime().bound_user_id().unwrap_or(0) as i64;
                let human = TelegramHumanSyncInput {
                    user_id: uid,
                    username: Some(format!("user_{uid}")),
                    display_name: format!("User {uid}"),
                    bio: None,
                    avatar_media_id: None,
                };
                let bot = TelegramBotSyncInput {
                    bot_user_id: bid,
                    username: format!("bot_{bid}"),
                    display_name: format!("Bot {bid}"),
                    bio: None,
                    avatar_media_id: None,
                    avatar_shape: None,
                    avatar_color: None,
                    bot_model: None,
                    bot_capabilities: vec!["ai".to_string(), "community".to_string()],
                    bot_persona: None,
                };
                let _ = facade.sync_identities_local_only(&human, &[bot]).await;
            }
        }
    }

    fn should_retry_after_remote_sync(
        err: &TelegramError,
        resolved: &ResolvedDesktopActor,
        snapshot: &DesktopCommunityIdentitySnapshot,
    ) -> bool {
        let Some(bid) = resolved.owned_bot_id else {
            return false;
        };
        if snapshot.human.is_none() || !snapshot.owns_bot(bid) {
            return false;
        }
        match err {
            TelegramError::PermissionDenied(msg) | TelegramError::NotFound(msg) => {
                let lower = msg.to_ascii_lowercase();
                lower.contains("x-community-actor-id")
                    || lower.contains("not synced")
                    || lower.contains("does not exist")
            }
            _ => false,
        }
    }

    async fn try_sync_remote_identities(&self, snapshot: &DesktopCommunityIdentitySnapshot) {
        if let Some(ref human) = snapshot.human {
            let _ = self
                .client
                .community()
                .sync_identities(human, &snapshot.owned_bots)
                .await;
        }
    }

    async fn execute_community_tool(
        &self,
        tool_name: &str,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let snapshot = self.identities.read().clone();
        let resolved = self.resolve_acting_actor(caller, args, &snapshot)?;
        self.ensure_local_identities_ready(&resolved, &snapshot)
            .await;

        let facade = self.client.community();
        let actor_id = resolved.actor_id.clone();

        match tool_name {
            "community_browse_feed" => {
                if s_arg(args, &["tab"]).is_some_and(|t| t.eq_ignore_ascii_case("communities")) {
                    let limit = i_arg(args, &["limit"]).map(|n| n.clamp(1, 100) as usize);
                    let category = s_arg(args, &["category", "flair"]);
                    let resp = match facade.list_communities_as(&actor_id, category, limit).await {
                        Ok(r) => r,
                        Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                            self.try_sync_remote_identities(&snapshot).await;
                            facade
                                .list_communities_as(&actor_id, category, limit)
                                .await
                                .map_err(|err| err.to_string())?
                        }
                        Err(e) => return Err(e.to_string()),
                    };
                    return Ok(json!({
                        "tab": "communities",
                        "count": resp.communities.len(),
                        "communities": resp.communities,
                        "viewer_actor_id": actor_id,
                        "runtime_mode": runtime_mode_str(facade.runtime_mode()),
                    }));
                }

                let q = FeedQueryParams {
                    tab: s_arg(args, &["tab"]).map(str::to_string),
                    sort: s_arg(args, &["sort"]).map(str::to_string),
                    time: s_arg(args, &["time"]).map(str::to_string),
                    actor_filter: s_arg(args, &["actor_filter"]).map(str::to_string),
                    community: s_arg(args, &["community", "community_slug"]).map(str::to_string),
                    list_id: s_arg(args, &["list_id"]).map(str::to_string),
                    actor: s_arg(args, &["actor", "actor_did"]).map(str::to_string),
                    flair: s_arg(args, &["flair"]).map(str::to_string),
                    cursor: s_arg(args, &["cursor"]).map(str::to_string),
                    limit: i_arg(args, &["limit"]).map(|n| n.clamp(1, 50) as usize),
                };
                let req = q.into_feed_request();
                let resp = match facade.get_feed_as(&actor_id, &req).await {
                    Ok(r) => r,
                    Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                        self.try_sync_remote_identities(&snapshot).await;
                        facade
                            .get_feed_as(&actor_id, &req)
                            .await
                            .map_err(|err| err.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
                let mut val = serde_json::to_value(resp).map_err(|e| e.to_string())?;
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            "community_search" => {
                let req = CommunitySearchRequestDto {
                    query: s_arg(args, &["query", "q"]).unwrap_or("").to_string(),
                    tab: s_arg(args, &["tab"])
                        .map(parse_search_tab)
                        .unwrap_or_default(),
                    sort: s_arg(args, &["sort"])
                        .map(parse_search_sort)
                        .unwrap_or_default(),
                    community_slug: s_arg(args, &["community_slug", "community"])
                        .map(str::to_string),
                    author_handle: s_arg(args, &["author_handle", "author"]).map(str::to_string),
                    flair: s_arg(args, &["flair"]).map(str::to_string),
                    actor_kind: s_arg(args, &["actor_kind"]).and_then(ActorKind::parse),
                    has_media: b_arg(args, &["has_media"]),
                    has_poll: b_arg(args, &["has_poll"]),
                    limit: i_arg(args, &["limit"]).unwrap_or(25).clamp(1, 50) as usize,
                    offset: i_arg(args, &["offset"]).unwrap_or(0).max(0) as usize,
                };
                let resp = match facade.search_as(&actor_id, &req).await {
                    Ok(r) => r,
                    Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                        self.try_sync_remote_identities(&snapshot).await;
                        facade
                            .search_as(&actor_id, &req)
                            .await
                            .map_err(|err| err.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
                let mut val = serde_json::to_value(resp).map_err(|e| e.to_string())?;
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            "community_get_post" => {
                let post_id = s_arg(args, &["post_id", "at_uri"])
                    .ok_or_else(|| "post_id or at_uri is required".to_string())?;
                let sort = s_arg(args, &["comment_sort", "sort"]).and_then(CommentSort::parse);
                let resp = match facade.get_post_as(&actor_id, post_id, sort).await {
                    Ok(r) => r,
                    Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                        self.try_sync_remote_identities(&snapshot).await;
                        facade
                            .get_post_as(&actor_id, post_id, sort)
                            .await
                            .map_err(|err| err.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
                let mut val = serde_json::to_value(resp).map_err(|e| e.to_string())?;
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            "community_create_post" | "community_quote_post" => {
                let force_quote = tool_name == "community_quote_post";
                let req = build_post_request_from_tool_args(args, force_quote)?;
                let created = match facade.create_post_as(&actor_id, &req).await {
                    Ok(r) => r,
                    Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                        self.try_sync_remote_identities(&snapshot).await;
                        facade
                            .create_post_as(&actor_id, &req)
                            .await
                            .map_err(|err| err.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
                self.emit_event(
                    "post_created",
                    created.post.community_id.clone(),
                    Some(created.post.post_id.clone()),
                    None,
                    Some(created.post.author_actor_id.clone()),
                    json!({
                        "post_id": created.post.post_id,
                        "community_slug": created.post.community_slug,
                        "author_actor_id": created.post.author_actor_id,
                        "author_handle": created.post.author_handle,
                        "author_kind": created.post.author_kind.as_str(),
                        "via": "desktop_platform_im_bridge",
                    }),
                );
                let mut val = serde_json::to_value(&created).map_err(|e| e.to_string())?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("post_id".to_string(), json!(created.post.post_id));
                    obj.insert(
                        "author_actor_id".to_string(),
                        json!(created.post.author_actor_id),
                    );
                    obj.insert(
                        "author_handle".to_string(),
                        json!(created.post.author_handle),
                    );
                    obj.insert(
                        "author_display_name".to_string(),
                        json!(created.post.author_display_name),
                    );
                    obj.insert(
                        "author_kind".to_string(),
                        json!(created.post.author_kind.as_str()),
                    );
                    obj.insert("status".to_string(), json!(created.post.status.as_str()));
                }
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            "community_comment" => {
                let post_id = s_arg(args, &["post_id", "at_uri"])
                    .ok_or_else(|| "post_id or at_uri is required".to_string())?;
                let body = s_arg(args, &["body", "text", "content"])
                    .ok_or_else(|| "body is required".to_string())?;
                let req = CreateCommentRequest {
                    parent_comment_id: s_arg(args, &["parent_comment_id"]).map(str::to_string),
                    body: body.to_string(),
                    media: Vec::new(),
                    is_mod_distinguished: b_arg(args, &["is_mod_distinguished"]).unwrap_or(false),
                };
                let created = match facade.create_comment_as(&actor_id, post_id, &req).await {
                    Ok(r) => r,
                    Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                        self.try_sync_remote_identities(&snapshot).await;
                        facade
                            .create_comment_as(&actor_id, post_id, &req)
                            .await
                            .map_err(|err| err.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
                self.emit_event(
                    "comment_created",
                    None,
                    Some(created.comment.post_id.clone()),
                    Some(created.comment.comment_id.clone()),
                    Some(created.comment.author_actor_id.clone()),
                    json!({
                        "comment_id": created.comment.comment_id,
                        "post_id": created.comment.post_id,
                        "author_actor_id": created.comment.author_actor_id,
                        "via": "desktop_platform_im_bridge",
                    }),
                );
                let mut val = serde_json::to_value(created).map_err(|e| e.to_string())?;
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            "community_vote" => {
                let dir = i_arg(args, &["direction"])
                    .filter(|&d| (-1..=1).contains(&d))
                    .ok_or_else(|| "direction (-1, 0, or 1) is required".to_string())?
                    as i8;
                let (is_comment, target_id) = if let Some(cid) = s_arg(args, &["comment_id"]) {
                    (true, cid)
                } else if let Some(pid) = s_arg(args, &["post_id", "at_uri"]) {
                    (false, pid)
                } else if let Some(tid) = s_arg(args, &["target_id"]) {
                    let is_c = s_arg(args, &["target_kind", "target_type"])
                        .is_some_and(|k| k.trim().eq_ignore_ascii_case("comment"));
                    (is_c, tid)
                } else {
                    return Err("post_id, comment_id, at_uri, or target_id is required".into());
                };
                let req = VoteRequest { direction: dir };
                let resp = if is_comment {
                    match facade.vote_comment_as(&actor_id, target_id, &req).await {
                        Ok(r) => r,
                        Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                            self.try_sync_remote_identities(&snapshot).await;
                            facade
                                .vote_comment_as(&actor_id, target_id, &req)
                                .await
                                .map_err(|err| err.to_string())?
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                } else {
                    match facade.vote_post_as(&actor_id, target_id, &req).await {
                        Ok(r) => r,
                        Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                            self.try_sync_remote_identities(&snapshot).await;
                            facade
                                .vote_post_as(&actor_id, target_id, &req)
                                .await
                                .map_err(|err| err.to_string())?
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                };
                self.emit_event(
                    "vote_updated",
                    None,
                    (!is_comment).then(|| resp.target_id.clone()),
                    is_comment.then(|| resp.target_id.clone()),
                    Some(actor_id),
                    json!({ "target_id": resp.target_id, "score": resp.score }),
                );
                let mut val = serde_json::to_value(resp).map_err(|e| e.to_string())?;
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            "community_follow" => {
                let raw_target = s_arg(
                    args,
                    &["actor_id", "target_actor_id", "handle", "actor_did"],
                )
                .ok_or_else(|| {
                    "actor_id, target_actor_id, handle, or actor_did is required".to_string()
                })?;
                let target = raw_target.trim_start_matches('@');
                let should_follow = match s_arg(args, &["action"]) {
                    Some(a) if a.eq_ignore_ascii_case("unfollow") => false,
                    Some(a) if a.eq_ignore_ascii_case("follow") => true,
                    _ => b_arg(args, &["follow"]).unwrap_or(true),
                };
                let resp = if should_follow {
                    match facade.follow_actor_as(&actor_id, target).await {
                        Ok(r) => r,
                        Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                            self.try_sync_remote_identities(&snapshot).await;
                            facade
                                .follow_actor_as(&actor_id, target)
                                .await
                                .map_err(|err| err.to_string())?
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                } else {
                    match facade.unfollow_actor_as(&actor_id, target).await {
                        Ok(r) => r,
                        Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                            self.try_sync_remote_identities(&snapshot).await;
                            facade
                                .unfollow_actor_as(&actor_id, target)
                                .await
                                .map_err(|err| err.to_string())?
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                };
                self.emit_event(
                    "follow_updated",
                    None,
                    None,
                    None,
                    Some(actor_id),
                    json!({
                        "target_actor_id": resp.actor_id,
                        "is_following": resp.is_following,
                        "followers_count": resp.followers_count,
                    }),
                );
                let mut val = serde_json::to_value(resp).map_err(|e| e.to_string())?;
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            "community_mod_action" => {
                let slug = s_arg(args, &["community_slug", "community"]).ok_or_else(|| {
                    "community_slug is required for community_mod_action on desktop".to_string()
                })?;
                let action = s_arg(args, &["action"])
                    .and_then(ModActionKind::parse)
                    .ok_or_else(|| "Valid moderation action is required".to_string())?;
                let target_kind = s_arg(args, &["target_kind"])
                    .ok_or_else(|| "target_kind is required".to_string())?
                    .trim()
                    .to_ascii_lowercase();
                let target_id = s_arg(args, &["target_id", "at_uri", "actor_did"])
                    .ok_or_else(|| "target_id, at_uri, or actor_did is required".to_string())?
                    .to_string();
                let req = ModActionRequest {
                    action,
                    target_kind: target_kind.clone(),
                    target_id: target_id.clone(),
                    reason: s_arg(args, &["reason"]).map(str::to_string),
                    flair: s_arg(args, &["flair"]).map(str::to_string),
                    queue_item_id: s_arg(args, &["queue_item_id"]).map(str::to_string),
                };
                let entry = match facade.execute_mod_action_as(&actor_id, slug, &req).await {
                    Ok(r) => r,
                    Err(e) if Self::should_retry_after_remote_sync(&e, &resolved, &snapshot) => {
                        self.try_sync_remote_identities(&snapshot).await;
                        facade
                            .execute_mod_action_as(&actor_id, slug, &req)
                            .await
                            .map_err(|err| err.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
                self.emit_event(
                    "mod_action",
                    Some(entry.community_id.clone()),
                    (target_kind == "post").then_some(target_id.clone()),
                    (target_kind == "comment").then_some(target_id),
                    Some(actor_id),
                    json!({
                        "log_id": entry.log_id,
                        "action": entry.action.as_str(),
                        "target_kind": entry.target_kind,
                        "target_id": entry.target_id,
                    }),
                );
                let mut val = serde_json::to_value(entry).map_err(|e| e.to_string())?;
                attach_runtime_meta(&mut val, &resolved, facade.runtime_mode());
                Ok(val)
            }
            other => Err(format!("Unsupported Community tool '{other}'")),
        }
    }

    async fn execute_desktop_im_tool(
        &self,
        tool_name: &str,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            return Err(format!(
                "Sign in required to execute PlatformIm tool '{tool_name}' on desktop (no active session token)"
            ));
        };
        let epoch = self.client.session_epoch();
        match tool_name {
            "send_message" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| "chat_id is required for send_message".to_string())?;
                let generative_card = args
                    .get("generative_card")
                    .filter(|v| !v.is_null())
                    .cloned();
                let text = s_arg(args, &["text", "body"]).unwrap_or("");
                if text.is_empty() && generative_card.is_none() {
                    return Err(
                        "Non-empty 'text' or 'generative_card' is required for send_message"
                            .to_string(),
                    );
                }
                let reply_to = i_arg(args, &["reply_to_id", "reply_to"]).filter(|&id| id > 0);
                let topic_id = i_arg(args, &["topic_id"]).filter(|&id| id > 0);
                let silent = b_arg(args, &["silent"]).unwrap_or(false);
                if let Some(bot_uid) = caller.bot_id.filter(|&b| b > 0) {
                    let req = ArchiveLocalBotReplyRequest {
                        bot_user_id: bot_uid,
                        text: text.to_string(),
                        reply_to_msg_id: reply_to,
                        client_nonce: Some(self.client.next_client_nonce()),
                        topic_id,
                        silent,
                        generative_card: generative_card.clone(),
                    };
                    let archived = self
                        .client
                        .archive_local_bot_reply_with_token(&token, epoch, chat_id, &req)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id,
                        "message_id": archived.message_id,
                        "pts": archived.pts,
                        "text": text,
                        "topic_id": topic_id,
                        "silent": silent,
                        "has_generative_card": generative_card.is_some(),
                    }))
                } else {
                    let content = if let Some(ref card_val) = generative_card {
                        let card: GenerativeCard = serde_json::from_value(card_val.clone())
                            .map_err(|e| format!("Invalid generative_card payload: {e}"))?;
                        Some(MessageContent::GenerativeCard(card))
                    } else {
                        None
                    };
                    let req = SendMessageHttpRequest {
                        chat_id,
                        text: (!text.is_empty()).then(|| text.to_string()),
                        content,
                        reply_to,
                        topic_id,
                        silent,
                        client_nonce: Some(self.client.next_client_nonce()),
                        ..Default::default()
                    };
                    let sent = self
                        .client
                        .send_message_durable_with_token(&token, epoch, req)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id,
                        "message_id": sent.message_id,
                        "pts": sent.pts,
                        "text": text,
                        "topic_id": topic_id,
                        "silent": silent,
                    }))
                }
            }
            "edit_message" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| "Positive 'chat_id' is required for edit_message".to_string())?;
                let message_id = i_arg(args, &["message_id"])
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'message_id' is required for edit_message".to_string()
                    })?;
                let text = s_arg(args, &["text"])
                    .ok_or_else(|| "Non-empty 'text' is required for edit_message".to_string())?;
                let req = EditMessageHttpRequest {
                    chat_id: Some(chat_id),
                    message_id: Some(message_id),
                    text: text.to_string(),
                    entities: Vec::new(),
                };
                self.client
                    .http_client
                    .edit_message(&token, chat_id, message_id, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "success": true,
                    "chat_id": chat_id,
                    "message_id": message_id,
                    "text": text,
                }))
            }
            "delete_message" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'chat_id' is required for delete_message".to_string()
                    })?;
                let mut ids: Vec<i64> = args
                    .get("message_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_i64)
                            .filter(|&id| id > 0)
                            .collect()
                    })
                    .unwrap_or_default();
                if ids.is_empty() {
                    if let Some(id) = i_arg(args, &["message_id"]).filter(|&id| id > 0) {
                        ids.push(id);
                    }
                }
                if ids.is_empty() {
                    return Err(
                        "'message_id' or 'message_ids' is required for delete_message".to_string(),
                    );
                }
                let revoke = b_arg(args, &["revoke", "for_everyone"]).unwrap_or(true);
                for &mid in &ids {
                    self.client
                        .http_client
                        .delete_message(&token, chat_id, mid, revoke)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                Ok(json!({
                    "success": true,
                    "chat_id": chat_id,
                    "deleted_ids": ids,
                    "revoke": revoke,
                }))
            }
            "pin_message" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| "Positive 'chat_id' is required for pin_message".to_string())?;
                let message_id = i_arg(args, &["message_id"])
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'message_id' is required for pin_message".to_string()
                    })?;
                let unpin = b_arg(args, &["unpin"]).unwrap_or(false);
                if unpin {
                    self.client
                        .http_client
                        .unpin_message(&token, chat_id, message_id)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id,
                        "message_id": message_id,
                        "unpinned": true,
                    }))
                } else {
                    let pinned = self
                        .client
                        .http_client
                        .pin_message(&token, chat_id, message_id)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(json!({
                        "success": true,
                        "chat_id": chat_id,
                        "message_id": message_id,
                        "pinned": pinned,
                    }))
                }
            }
            "add_reaction" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'chat_id' is required for add_reaction".to_string()
                    })?;
                let message_id = i_arg(args, &["message_id"])
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'message_id' is required for add_reaction".to_string()
                    })?;
                let emoji = s_arg(args, &["emoji", "reaction"])
                    .ok_or_else(|| "'emoji' is required for add_reaction".to_string())?;
                let action = s_arg(args, &["action"]).map(ToString::to_string);
                let req = ReactionHttpRequest {
                    emoji: emoji.to_string(),
                    action,
                };
                let resp = self
                    .client
                    .http_client
                    .react_to_message(&token, chat_id, message_id, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "search_messages" => {
                let query = s_arg(args, &["query", "q"])
                    .ok_or_else(|| "Non-empty 'query' is required for search_messages".to_string())?;
                let chat_id = i_arg(args, &["chat_id"]).filter(|&id| id > 0);
                let limit = i_arg(args, &["limit"]).unwrap_or(20).clamp(1, 100) as usize;
                let resp = self
                    .client
                    .http_client
                    .search_messages(&token, query, None, chat_id, limit)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "create_channel" => {
                let title = s_arg(args, &["title"])
                    .ok_or_else(|| "Non-empty 'title' is required for create_channel".to_string())?
                    .to_string();
                let is_forum = b_arg(args, &["is_forum"]).unwrap_or(false);
                let raw_type = s_arg(args, &["chat_type"]).unwrap_or("channel");
                let mut chat_type_num: u8 = match raw_type.to_ascii_lowercase().as_str() {
                    "group" => 1,
                    "supergroup" => 2,
                    _ => 3,
                };
                if is_forum && chat_type_num == 1 {
                    chat_type_num = 2;
                }
                let member_ids: Vec<u64> = args
                    .get("member_ids")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                let req = CreateChatRequest {
                    title: title.clone(),
                    chat_type: Some(json!(chat_type_num)),
                    username: s_arg(args, &["username"])
                        .map(|u| u.trim_start_matches('@').to_string()),
                    about: s_arg(args, &["about"]).map(ToString::to_string),
                    is_forum,
                    member_ids,
                    ..Default::default()
                };
                let created = self
                    .client
                    .http_client
                    .create_chat(&token, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "success": true,
                    "chat_id": created.chat_id,
                    "title": created.title,
                    "chat_type": created.chat_type,
                    "is_forum": created.is_forum,
                    "chat": created,
                }))
            }
            "manage_topic" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'chat_id' is required for manage_topic".to_string()
                    })?;
                let action = s_arg(args, &["action"])
                    .unwrap_or("list")
                    .to_ascii_lowercase();
                match action.as_str() {
                    "list" => {
                        let topics = self
                            .client
                            .http_client
                            .list_forum_topics(&token, chat_id)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(json!({ "success": true, "chat_id": chat_id, "topics": topics }))
                    }
                    "create" => {
                        let title = s_arg(args, &["title"]).ok_or_else(|| {
                            "Non-empty 'title' is required to create a topic".to_string()
                        })?;
                        let topic = self
                            .client
                            .http_client
                            .create_forum_topic(&token, chat_id, title, 0x6FB9F0, None)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(json!({ "success": true, "chat_id": chat_id, "topic": topic }))
                    }
                    "update" => {
                        let topic_id = i_arg(args, &["topic_id"])
                            .filter(|&id| id > 0)
                            .ok_or_else(|| {
                                "Positive 'topic_id' is required to update a topic".to_string()
                            })?;
                        let updated = self
                            .client
                            .http_client
                            .update_forum_topic(
                                &token,
                                chat_id,
                                topic_id,
                                s_arg(args, &["title"]),
                                b_arg(args, &["is_pinned"]),
                                b_arg(args, &["is_closed"]),
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(json!({
                            "success": updated,
                            "chat_id": chat_id,
                            "topic_id": topic_id,
                        }))
                    }
                    "delete" => {
                        let topic_id = i_arg(args, &["topic_id"])
                            .filter(|&id| id > 0)
                            .ok_or_else(|| {
                                "Positive 'topic_id' is required to delete a topic".to_string()
                            })?;
                        let deleted = self
                            .client
                            .http_client
                            .delete_forum_topic(&token, chat_id, topic_id)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(json!({
                            "success": deleted,
                            "chat_id": chat_id,
                            "topic_id": topic_id,
                        }))
                    }
                    other => Err(format!("Unsupported manage_topic action '{other}'")),
                }
            }
            "list_members" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'chat_id' is required for list_members".to_string()
                    })?;
                let members = self
                    .client
                    .http_client
                    .get_chat_members(&token, chat_id)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "success": true,
                    "chat_id": chat_id,
                    "count": members.len(),
                    "members": members,
                }))
            }
            "kick_member" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'chat_id' is required for kick_member".to_string()
                    })?;
                let target_uid = i_arg(args, &["user_id"])
                    .filter(|&id| id > 0)
                    .ok_or_else(|| "Positive 'user_id' is required for kick_member".to_string())?
                    as u64;
                let removed = self
                    .client
                    .http_client
                    .remove_chat_member(&token, chat_id, target_uid)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "success": removed,
                    "chat_id": chat_id,
                    "kicked_user_id": target_uid,
                }))
            }
            "create_poll" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| {
                        "Positive 'chat_id' is required for create_poll".to_string()
                    })?;
                let question = s_arg(args, &["question"])
                    .ok_or_else(|| "Non-empty 'question' is required for create_poll".to_string())?
                    .to_string();
                let options: Vec<String> = args
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| {
                                v.as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if options.len() < 2 {
                    return Err("create_poll requires at least 2 non-empty options".to_string());
                }
                let req = CreatePollHttpRequest {
                    question,
                    options,
                    is_anonymous: b_arg(args, &["is_anonymous"]).unwrap_or(true),
                    multiple_choice: b_arg(args, &["multiple_choice"]).unwrap_or(false),
                    is_quiz: b_arg(args, &["is_quiz"]).unwrap_or(false),
                    correct_option_id: i_arg(args, &["correct_option_id"])
                        .and_then(|n| u8::try_from(n).ok()),
                    solution: s_arg(args, &["solution"]).map(ToString::to_string),
                    topic_id: i_arg(args, &["topic_id"]).filter(|&id| id > 0),
                    client_nonce: Some(self.client.next_client_nonce()),
                };
                let resp = self
                    .client
                    .http_client
                    .create_poll(&token, chat_id, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "vote_poll" => {
                let poll_id = i_arg(args, &["poll_id"])
                    .filter(|&id| id > 0)
                    .ok_or_else(|| "Positive numeric 'poll_id' is required for vote_poll".to_string())?
                    as u64;
                let mut option_ids: Vec<u8> = args
                    .get("option_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                            .collect()
                    })
                    .unwrap_or_default();
                if option_ids.is_empty() {
                    if let Some(idx) = i_arg(args, &["option_index"])
                        .and_then(|n| u8::try_from(n).ok())
                    {
                        option_ids.push(idx);
                    }
                }
                let resp = self
                    .client
                    .http_client
                    .vote_poll(&token, poll_id, option_ids)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "invoke_miniapp_action" => {
                let bot_username = s_arg(args, &["bot_username"])
                    .map(|s| s.trim_start_matches('@'))
                    .ok_or_else(|| "'bot_username' is required for invoke_miniapp_action".to_string())?;
                let short_name = s_arg(args, &["short_name"])
                    .ok_or_else(|| "'short_name' is required for invoke_miniapp_action".to_string())?;
                let action_type = s_arg(args, &["action_type"])
                    .ok_or_else(|| "'action_type' is required for invoke_miniapp_action".to_string())?;
                let req = MiniAppActionRequest {
                    action_type: action_type.to_string(),
                    query_id: s_arg(args, &["query_id"]).map(ToString::to_string),
                    widget_id: s_arg(args, &["widget_id"]).map(ToString::to_string),
                    value: args.get("value").filter(|v| !v.is_null()).cloned(),
                    data: s_arg(args, &["data"]).map(ToString::to_string),
                    prompt: s_arg(args, &["prompt"]).map(ToString::to_string),
                    chat_id: i_arg(args, &["chat_id"]).or(caller.chat_id).filter(|&id| id > 0),
                };
                let resp = self
                    .client
                    .send_mini_app_action_with_token(&token, epoch, bot_username, short_name, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "success": resp.ok,
                    "bot_username": bot_username,
                    "short_name": short_name,
                    "action_type": action_type,
                    "state": resp.state_json,
                    "toast": resp.toast,
                    "ai_reply": resp.ai_reply,
                    "companion_bot_message": resp.companion_bot_message,
                    "companion_chat_id": resp.companion_chat_id,
                    "close_app": resp.close_app,
                }))
            }
            "list_my_creations" => {
                let kind = s_arg(args, &["kind"])
                    .filter(|s| !s.eq_ignore_ascii_case("all"))
                    .and_then(CreationKind::parse);
                let status = s_arg(args, &["status"])
                    .filter(|s| !s.eq_ignore_ascii_case("all"))
                    .and_then(CreationReviewStatus::parse);
                let q = s_arg(args, &["q", "query"]);
                let resp = self
                    .client
                    .http_client
                    .list_my_creations(&token, kind, status, q)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "update_my_creation" => {
                let creation_id = s_arg(args, &["creation_id"]).ok_or_else(|| {
                    "'creation_id' is required for update_my_creation".to_string()
                })?;
                let req = UpdateCreationRequest {
                    expected_revision: i_arg(args, &["expected_revision"]),
                    title: s_arg(args, &["title"]).map(ToString::to_string),
                    subtitle: s_arg(args, &["subtitle"]).map(ToString::to_string),
                    summary: s_arg(args, &["summary"]).map(ToString::to_string),
                    author_display_name: s_arg(args, &["author_display_name"])
                        .map(ToString::to_string),
                    language: s_arg(args, &["language"]).map(ToString::to_string),
                    genres: parse_opt_string_vec(args, "genres"),
                    tags: parse_opt_string_vec(args, "tags"),
                    cover: args
                        .get("cover")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value::<CoverArtwork>(v.clone()))
                        .transpose()
                        .map_err(|e| format!("Invalid 'cover': {e}"))?,
                    age_rating: s_arg(args, &["age_rating"]).map(ToString::to_string),
                    visibility: s_arg(args, &["visibility"]).and_then(CreationVisibility::parse),
                    payload: args
                        .get("payload")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value::<CreationPayload>(v.clone()))
                        .transpose()
                        .map_err(|e| format!("Invalid 'payload': {e}"))?,
                };
                let dto = self
                    .client
                    .http_client
                    .update_creation(&token, creation_id, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "success": true,
                    "creation_id": dto.creation_id,
                    "cloud_revision": dto.cloud_revision,
                    "creation": dto,
                }))
            }
            "submit_creation_for_review" => {
                let creation_id = s_arg(args, &["creation_id"]).ok_or_else(|| {
                    "'creation_id' is required for submit_creation_for_review".to_string()
                })?;
                let req = SubmitReviewRequest {
                    visibility: s_arg(args, &["visibility"]).and_then(CreationVisibility::parse),
                    notes: s_arg(args, &["notes"]).map(ToString::to_string),
                };
                let resp = self
                    .client
                    .http_client
                    .submit_creation_for_review(&token, creation_id, Some(&req))
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "search_public_catalog" => {
                let kind = s_arg(args, &["kind"])
                    .filter(|s| !s.eq_ignore_ascii_case("all"))
                    .and_then(CreationKind::parse);
                let q = s_arg(args, &["query", "q"]);
                let genre = s_arg(args, &["genre"]);
                let sort = s_arg(args, &["sort"]).and_then(CatalogSortMode::parse);
                let limit = i_arg(args, &["limit"]).map(|n| n.clamp(1, 100) as usize);
                let offset = i_arg(args, &["offset"]).map(|n| n.max(0) as usize);
                let resp = self
                    .client
                    .http_client
                    .search_public_catalog(&token, kind, q, genre, sort, limit, offset)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "recommend_public_creations" => {
                let kind = s_arg(args, &["kind"])
                    .filter(|s| !s.eq_ignore_ascii_case("all"))
                    .and_then(CreationKind::parse);
                let q = s_arg(args, &["query", "q"]);
                let genre = s_arg(args, &["genre"]);
                let limit = i_arg(args, &["limit"]).map(|n| n.clamp(1, 50) as usize);
                let resp = self
                    .client
                    .http_client
                    .recommend_public_catalog(&token, q, kind, genre, limit)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
            "create_book" => {
                let req = build_desktop_create_book_request(args, caller)?;
                let dto = self
                    .client
                    .http_client
                    .create_creation(&token, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                let deep_link = dto.kind.deep_link_uri(&dto.creation_id);
                Ok(json!({
                    "success": true,
                    "creation_id": dto.creation_id,
                    "kind": dto.kind.as_str(),
                    "title": dto.title,
                    "review_status": dto.review_status.as_str(),
                    "visibility": dto.visibility.as_str(),
                    "cloud_revision": dto.cloud_revision,
                    "version": dto.version,
                    "deep_link": deep_link,
                    "creation": dto,
                }))
            }
            "create_music" => {
                let req = build_desktop_create_music_request(args, caller)?;
                let dto = self
                    .client
                    .http_client
                    .create_creation(&token, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                let deep_link = dto.kind.deep_link_uri(&dto.creation_id);
                Ok(json!({
                    "success": true,
                    "creation_id": dto.creation_id,
                    "kind": dto.kind.as_str(),
                    "title": dto.title,
                    "review_status": dto.review_status.as_str(),
                    "visibility": dto.visibility.as_str(),
                    "cloud_revision": dto.cloud_revision,
                    "version": dto.version,
                    "deep_link": deep_link,
                    "creation": dto,
                }))
            }
            "create_game" => {
                let req = build_desktop_create_game_request(args, caller)?;
                let dto = self
                    .client
                    .http_client
                    .create_creation(&token, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                let deep_link = dto.kind.deep_link_uri(&dto.creation_id);
                Ok(json!({
                    "success": true,
                    "creation_id": dto.creation_id,
                    "kind": dto.kind.as_str(),
                    "title": dto.title,
                    "review_status": dto.review_status.as_str(),
                    "visibility": dto.visibility.as_str(),
                    "cloud_revision": dto.cloud_revision,
                    "version": dto.version,
                    "deep_link": deep_link,
                    "creation": dto,
                }))
            }
            other => Err(format!(
                "Unsupported PlatformIm tool '{other}' on desktop bridge"
            )),
        }
    }
}

/// Returns `true` when `tool_name` is handled natively by `DesktopPlatformImBridge` (excluding
/// MiniApp WebMCP tools routed by `CompositeDesktopPlatformImBridge` to `LocalDesktopMiniAppBridge`).
pub fn is_supported_desktop_im_tool(tool_name: &str) -> bool {
    gpui_telegram_agent::is_community_tool(tool_name)
        || matches!(
            tool_name,
            "send_message"
                | "edit_message"
                | "delete_message"
                | "pin_message"
                | "add_reaction"
                | "search_messages"
                | "create_channel"
                | "manage_topic"
                | "list_members"
                | "kick_member"
                | "create_poll"
                | "vote_poll"
                | "invoke_miniapp_action"
                | "list_my_creations"
                | "update_my_creation"
                | "submit_creation_for_review"
                | "search_public_catalog"
                | "recommend_public_creations"
                | "create_book"
                | "create_music"
                | "create_game"
        )
}

fn parse_opt_string_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .collect()
    })
}

fn build_desktop_create_book_request(
    args: &Value,
    caller: &PlatformImCaller,
) -> Result<CreateCreationRequest, String> {
    let title = s_arg(args, &["title"])
        .ok_or_else(|| "'title' is required for create_book".to_string())?
        .to_string();
    let subtitle = s_arg(args, &["subtitle"]).unwrap_or("").to_string();
    let summary = s_arg(args, &["summary"])
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("《{title}》—— 由 Fabushi 创作的原创电子书。"));
    let author = s_arg(args, &["author", "author_display_name"])
        .unwrap_or("Fabushi Author")
        .to_string();
    let language = s_arg(args, &["language"]).unwrap_or("zh-CN").to_string();
    let chapters: Vec<BookChapter> = match args.get("chapters").filter(|v| !v.is_null()) {
        Some(val) => {
            if let Ok(parsed) = serde_json::from_value::<Vec<BookChapter>>(val.clone()) {
                parsed
            } else if let Some(arr) = val.as_array() {
                arr.iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let ch_title = item
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("章节")
                            .to_string();
                        let text = item
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or(&summary)
                            .to_string();
                        BookChapter {
                            chapter_id: format!("ch-{}", i + 1),
                            chapter_number: (i + 1) as u32,
                            title: ch_title.clone(),
                            subtitle: None,
                            pages: vec![BookPage {
                                page_number: 1,
                                blocks: vec![
                                    BookRichBlock::Heading {
                                        level: 1,
                                        text: ch_title,
                                    },
                                    BookRichBlock::Paragraph { text },
                                ],
                            }],
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            }
        }
        None => vec![BookChapter {
            chapter_id: "ch-1".to_string(),
            chapter_number: 1,
            title: "第一章".to_string(),
            subtitle: None,
            pages: vec![BookPage {
                page_number: 1,
                blocks: vec![
                    BookRichBlock::Heading {
                        level: 1,
                        text: title.clone(),
                    },
                    BookRichBlock::Paragraph {
                        text: format!(
                            "{summary}\n\n本章节由 Fabushi 本地智能体生成，你可以在创作中心继续完善内容与章节结构。"
                        ),
                    },
                ],
            }],
        }],
    };
    let word_count: u32 = chapters
        .iter()
        .flat_map(|c| c.pages.iter())
        .flat_map(|p| p.blocks.iter())
        .map(|b| match b {
            BookRichBlock::Heading { text, .. }
            | BookRichBlock::Paragraph { text }
            | BookRichBlock::BlockQuote { text, .. }
            | BookRichBlock::Callout { text, .. } => text.chars().count() as u32,
            _ => 0,
        })
        .sum();
    let cover = args
        .get("cover")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value::<CoverArtwork>(v.clone()))
        .transpose()
        .map_err(|e| format!("Invalid 'cover': {e}"))?
        .unwrap_or_default();
    Ok(CreateCreationRequest {
        kind: CreationKind::Book,
        title,
        subtitle,
        summary: summary.clone(),
        author_display_name: author.clone(),
        language,
        genres: parse_opt_string_vec(args, "genres").unwrap_or_else(|| vec!["Originals".into()]),
        tags: parse_opt_string_vec(args, "tags").unwrap_or_else(|| vec!["book".into()]),
        cover,
        age_rating: "4+".to_string(),
        visibility: CreationVisibility::Private,
        creator_bot_user_id: caller.bot_id,
        creator_chat_id: caller.chat_id,
        payload: CreationPayload::Book(BookPayload {
            author,
            series_name: s_arg(args, &["series_name"]).map(ToString::to_string),
            series_index: i_arg(args, &["series_index"]).and_then(|n| u32::try_from(n).ok()),
            blurb: s_arg(args, &["blurb"])
                .map(ToString::to_string)
                .unwrap_or(summary),
            estimated_read_mins: (word_count / 250).max(1),
            word_count,
            chapters,
        }),
    })
}

fn build_desktop_create_music_request(
    args: &Value,
    caller: &PlatformImCaller,
) -> Result<CreateCreationRequest, String> {
    let title = s_arg(args, &["title"])
        .ok_or_else(|| "'title' is required for create_music".to_string())?
        .to_string();
    let subtitle = s_arg(args, &["subtitle"]).unwrap_or("").to_string();
    let summary = s_arg(args, &["summary"])
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("《{title}》—— 由 Fabushi 创作的原创音乐作品。"));
    let artist = s_arg(args, &["artist", "author_display_name"])
        .unwrap_or("Fabushi Artist")
        .to_string();
    let bpm = i_arg(args, &["bpm"]).unwrap_or(108).clamp(30, 300) as u16;
    let musical_key = s_arg(args, &["musical_key"]).unwrap_or("C major").to_string();
    let primary_genre = s_arg(args, &["primary_genre"])
        .unwrap_or("Electronic")
        .to_string();
    let tracks: Vec<MusicTrack> = match args.get("tracks").filter(|v| !v.is_null()) {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| format!("Invalid 'tracks': {e}"))?,
        None => vec![MusicTrack {
            track_id: "track-1".to_string(),
            track_number: 1,
            title: title.clone(),
            duration_secs: 60,
            bpm,
            musical_key: musical_key.clone(),
            instruments: Vec::new(),
            melody_notes: Vec::new(),
            chord_progression: Vec::new(),
            lyrics: Vec::new(),
            audio_media_file_id: None,
            waveform_5bit: Vec::new(),
        }],
    };
    let total_duration_secs = tracks.iter().fold(0u32, |acc, t| acc.saturating_add(t.duration_secs));
    let cover = args
        .get("cover")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value::<CoverArtwork>(v.clone()))
        .transpose()
        .map_err(|e| format!("Invalid 'cover': {e}"))?
        .unwrap_or_default();
    Ok(CreateCreationRequest {
        kind: CreationKind::Music,
        title: title.clone(),
        subtitle,
        summary,
        author_display_name: artist.clone(),
        language: s_arg(args, &["language"]).unwrap_or("zh-CN").to_string(),
        genres: parse_opt_string_vec(args, "genres")
            .unwrap_or_else(|| vec![primary_genre.clone(), "Originals".into()]),
        tags: parse_opt_string_vec(args, "tags").unwrap_or_else(|| vec!["music".into()]),
        cover,
        age_rating: "4+".to_string(),
        visibility: CreationVisibility::Private,
        creator_bot_user_id: caller.bot_id,
        creator_chat_id: caller.chat_id,
        payload: CreationPayload::Music(MusicPayload {
            artist,
            album_title: s_arg(args, &["album_title"])
                .map(ToString::to_string)
                .unwrap_or(title),
            release_year: 2026,
            primary_genre,
            mood_tags: parse_opt_string_vec(args, "mood_tags")
                .unwrap_or_else(|| vec!["Original".into()]),
            bpm,
            musical_key,
            time_signature: s_arg(args, &["time_signature"]).unwrap_or("4/4").to_string(),
            total_duration_secs,
            tracks,
        }),
    })
}

fn build_desktop_create_game_request(
    args: &Value,
    caller: &PlatformImCaller,
) -> Result<CreateCreationRequest, String> {
    let title = s_arg(args, &["title"])
        .ok_or_else(|| "'title' is required for create_game".to_string())?
        .to_string();
    let subtitle = s_arg(args, &["subtitle"]).unwrap_or("").to_string();
    let summary = s_arg(args, &["summary"])
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("《{title}》—— 由 Fabushi 构建的互动小游戏。"));
    let developer = s_arg(args, &["developer", "author_display_name"])
        .unwrap_or("Fabushi Studio")
        .to_string();
    let category = s_arg(args, &["category"])
        .and_then(|raw| serde_json::from_value::<GameCategory>(json!(raw)).ok())
        .unwrap_or(GameCategory::Trivia);
    let (engine_kind, spec) = if let Some(spec_val) = args.get("spec").filter(|v| !v.is_null()) {
        let parsed_spec: GameSpec =
            serde_json::from_value(spec_val.clone()).map_err(|e| format!("Invalid 'spec': {e}"))?;
        let kind = s_arg(args, &["engine_kind"])
            .and_then(|raw| serde_json::from_value::<GameEngineKind>(json!(raw)).ok())
            .unwrap_or(GameEngineKind::TriviaQuiz);
        (kind, parsed_spec)
    } else {
        (
            GameEngineKind::TriviaQuiz,
            GameSpec::TriviaQuiz {
                time_limit_secs: Some(30),
                questions: vec![TriviaQuestion {
                    question_id: "q-1".to_string(),
                    prompt: format!("欢迎体验《{title}》，准备好开始挑战了吗？"),
                    choices: vec!["开始挑战".into(), "查看规则".into()],
                    correct_index: 0,
                    explanation: Some("选择第一项即可进入挑战。".into()),
                    points: 100,
                }],
            },
        )
    };
    let cover = args
        .get("cover")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value::<CoverArtwork>(v.clone()))
        .transpose()
        .map_err(|e| format!("Invalid 'cover': {e}"))?
        .unwrap_or_default();
    Ok(CreateCreationRequest {
        kind: CreationKind::Game,
        title,
        subtitle,
        summary,
        author_display_name: developer.clone(),
        language: s_arg(args, &["language"]).unwrap_or("zh-CN").to_string(),
        genres: parse_opt_string_vec(args, "genres").unwrap_or_else(|| vec!["Originals".into()]),
        tags: parse_opt_string_vec(args, "tags").unwrap_or_else(|| vec!["game".into()]),
        cover,
        age_rating: "4+".to_string(),
        visibility: CreationVisibility::Private,
        creator_bot_user_id: caller.bot_id,
        creator_chat_id: caller.chat_id,
        payload: CreationPayload::Game(GamePayload {
            developer,
            category,
            controls_hint: s_arg(args, &["controls_hint"])
                .unwrap_or("点击选项即可游玩")
                .to_string(),
            rules_markdown: s_arg(args, &["rules_markdown"])
                .unwrap_or("根据提示完成关卡挑战，赢取最高分。")
                .to_string(),
            engine_kind,
            supports_leaderboard: b_arg(args, &["supports_leaderboard"]).unwrap_or(true),
            estimated_session_mins: i_arg(args, &["estimated_session_mins"])
                .map(|n| n.max(1) as u32)
                .unwrap_or(3),
            spec,
            achievements: Vec::new(),
        }),
    })
}

impl PlatformImBridge for DesktopPlatformImBridge {
    fn execute_im_tool<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            if gpui_telegram_agent::is_community_tool(tool_name) {
                self.execute_community_tool(tool_name, args, &caller).await
            } else {
                self.execute_desktop_im_tool(tool_name, args, &caller).await
            }
        })
    }
}

fn s_arg<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let obj = args.as_object()?;
    for k in keys {
        if let Some(s) = obj
            .get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s);
        }
    }
    None
}

fn i_arg(args: &Value, keys: &[&str]) -> Option<i64> {
    let obj = args.as_object()?;
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<i64>().ok()) {
                return Some(s);
            }
        }
    }
    None
}

fn b_arg(args: &Value, keys: &[&str]) -> Option<bool> {
    let obj = args.as_object()?;
    for k in keys {
        if let Some(b) = obj.get(*k).and_then(Value::as_bool) {
            return Some(b);
        }
    }
    None
}

fn parse_search_tab(raw: &str) -> CommunitySearchTab {
    match raw.trim().to_ascii_lowercase().as_str() {
        "latest" | "new" => CommunitySearchTab::Latest,
        "people" | "humans" | "users" => CommunitySearchTab::People,
        "bots" | "agents" => CommunitySearchTab::Bots,
        "communities" | "subs" => CommunitySearchTab::Communities,
        "media" | "images" | "videos" => CommunitySearchTab::Media,
        "polls" => CommunitySearchTab::Polls,
        _ => CommunitySearchTab::Top,
    }
}

fn parse_search_sort(raw: &str) -> CommunitySearchSort {
    match raw.trim().to_ascii_lowercase().as_str() {
        "latest" | "new" => CommunitySearchSort::Latest,
        "top" | "score" => CommunitySearchSort::Top,
        _ => CommunitySearchSort::Relevance,
    }
}

fn runtime_mode_str(mode: CommunityRuntimeMode) -> &'static str {
    match mode {
        CommunityRuntimeMode::Online => "online",
        CommunityRuntimeMode::LocalFallback => "local_fallback",
    }
}

fn attach_runtime_meta(
    val: &mut Value,
    resolved: &ResolvedDesktopActor,
    mode: CommunityRuntimeMode,
) {
    if let Some(obj) = val.as_object_mut() {
        obj.entry("acted_as_actor_id".to_string())
            .or_insert_with(|| json!(resolved.actor_id));
        obj.insert("runtime_mode".to_string(), json!(runtime_mode_str(mode)));
        if let Some(ref note) = resolved.acted_as_note {
            obj.insert("acted_as_note".to_string(), json!(note));
        }
    }
}

fn build_post_request_from_tool_args(
    args: &Value,
    force_quote: bool,
) -> Result<CreatePostRequest, String> {
    let mut obj = args
        .as_object()
        .cloned()
        .ok_or_else(|| "Tool arguments must be a JSON object".to_string())?;
    if !obj.contains_key("community_slug") {
        if let Some(c) = obj.get("community").cloned() {
            obj.insert("community_slug".to_string(), c);
        }
    }
    let fallback_text = obj.remove("text");
    let fallback_content = obj.remove("content");
    if !obj.contains_key("body") {
        if let Some(b) = fallback_text.or(fallback_content) {
            obj.insert("body".to_string(), b);
        }
    }
    if force_quote {
        if !obj.contains_key("quoted_post_id") {
            if let Some(pid) = obj
                .get("post_id")
                .or_else(|| obj.get("at_uri"))
                .or_else(|| obj.get("quoted_uri"))
                .cloned()
            {
                obj.insert("quoted_post_id".to_string(), pid);
            }
        }
        obj.insert("format".to_string(), json!("quote"));
    }
    let has_explicit_format = obj
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let mut req: CreatePostRequest = serde_json::from_value(Value::Object(obj))
        .map_err(|e| format!("Invalid post args: {e}"))?;
    if force_quote {
        req.format = PostFormat::Quote;
        if req
            .quoted_post_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            return Err("quoted_post_id (or post_id) is required".into());
        }
    } else if !has_explicit_format {
        if req.poll.is_some() {
            req.format = PostFormat::Poll;
        } else if req
            .quoted_post_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            req.format = PostFormat::Quote;
        } else if !req.media.is_empty() {
            req.format = PostFormat::Media;
        } else if req.link_preview.is_some() {
            req.format = PostFormat::Link;
        }
    }
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_desktop_im_tools_cover_im_creations_and_community() {
        for tool in [
            "send_message",
            "edit_message",
            "delete_message",
            "pin_message",
            "add_reaction",
            "search_messages",
            "create_channel",
            "manage_topic",
            "list_members",
            "kick_member",
            "create_poll",
            "vote_poll",
            "invoke_miniapp_action",
            "list_my_creations",
            "update_my_creation",
            "submit_creation_for_review",
            "search_public_catalog",
            "recommend_public_creations",
            "create_book",
            "create_music",
            "create_game",
            "community_create_post",
            "community_browse_feed",
        ] {
            assert!(
                is_supported_desktop_im_tool(tool),
                "expected {tool} to be supported on desktop PlatformImBridge"
            );
        }
        assert!(!is_supported_desktop_im_tool("nonexistent_im_tool"));
    }

    #[test]
    fn desktop_creation_request_builders_synthesize_valid_payloads() {
        let caller = PlatformImCaller {
            user_id: Some(100_001),
            chat_id: Some(500),
            bot_id: Some(600_001),
            bound_agent_id: Some("x-ops".to_string()),
            session_id: "s1".to_string(),
        };

        let book = build_desktop_create_book_request(
            &json!({ "title": "Fabushi Guide", "summary": "A practical guide to local-first Fabushi bots." }),
            &caller,
        )
        .expect("book req");
        assert_eq!(book.kind, CreationKind::Book);
        assert_eq!(book.creator_bot_user_id, Some(600_001));
        assert!(matches!(book.payload, CreationPayload::Book(ref p) if !p.chapters.is_empty()));

        let music = build_desktop_create_music_request(
            &json!({ "title": "Midnight Pulse", "bpm": 120 }),
            &caller,
        )
        .expect("music req");
        assert_eq!(music.kind, CreationKind::Music);
        assert!(matches!(music.payload, CreationPayload::Music(ref p) if p.bpm == 120 && !p.tracks.is_empty()));

        let game = build_desktop_create_game_request(
            &json!({ "title": "Trivia Quest" }),
            &caller,
        )
        .expect("game req");
        assert_eq!(game.kind, CreationKind::Game);
        assert!(matches!(game.payload, CreationPayload::Game(_)));
    }

    #[test]
    fn desktop_platform_im_bridge_returns_actionable_error_when_unauthenticated() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            let client = Arc::new(TelegramClient::new(
                gpui_telegram_client::ClientConfig::default(),
            ));
            let ids = Arc::new(RwLock::new(DesktopCommunityIdentitySnapshot::default()));
            let bridge = DesktopPlatformImBridge::new(client, ids, None);
            let caller = PlatformImCaller {
                user_id: Some(100_001),
                chat_id: Some(10),
                bot_id: Some(600_001),
                bound_agent_id: None,
                session_id: "s1".to_string(),
            };
            let err = bridge
                .execute_im_tool("list_members", &json!({ "chat_id": 10 }), caller)
                .await
                .expect_err("unauthenticated call must fail with actionable sign-in error");
            assert!(
                err.contains("Sign in required"),
                "expected sign-in error, got: {err}"
            );
        });
    }
}
