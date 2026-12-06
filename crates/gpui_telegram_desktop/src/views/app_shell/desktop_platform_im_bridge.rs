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
use gpui_telegram_proto::community_contracts::{
    ActorKind, CommentSort, CommunitySearchRequestDto, CommunitySearchSort, CommunitySearchTab,
    CreateCommentRequest, CreatePostRequest, FeedQueryParams, ModActionKind, ModActionRequest,
    PostFormat, VoteRequest,
};
use gpui_telegram_proto::contracts::SendMessageHttpRequest;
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
        let Some(token) = self.client.token() else {
            return Err(format!(
                "Sign in required to execute PlatformIm tool '{tool_name}' on desktop"
            ));
        };
        let epoch = self.client.session_epoch();
        match tool_name {
            "send_message" => {
                let chat_id = i_arg(args, &["chat_id"])
                    .or(caller.chat_id)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| "chat_id is required for send_message".to_string())?;
                let text = s_arg(args, &["text", "body"])
                    .ok_or_else(|| "Non-empty 'text' is required for send_message".to_string())?;
                let reply_to = i_arg(args, &["reply_to_id"]).filter(|&id| id > 0);
                if let Some(bot_uid) = caller.bot_id.filter(|&b| b > 0) {
                    let req = ArchiveLocalBotReplyRequest {
                        bot_user_id: bot_uid,
                        text: text.to_string(),
                        reply_to_msg_id: reply_to,
                        client_nonce: Some(self.client.next_client_nonce()),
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
                    }))
                } else {
                    let req = SendMessageHttpRequest {
                        chat_id,
                        text: Some(text.to_string()),
                        reply_to,
                        topic_id: i_arg(args, &["topic_id"]),
                        silent: b_arg(args, &["silent"]).unwrap_or(false),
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
                    }))
                }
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
            other => Err(format!(
                "PlatformIm tool '{other}' is only available on server-hosted bots; desktop bots support all 9 community_* tools, send_message, and search_messages."
            )),
        }
    }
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
