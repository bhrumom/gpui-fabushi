//! Desktop `PlatformImBridge` wiring local in-process `FabushiBotHost` instances directly to
//! Fabushi's built-in Community (online `/api/v1/community/*` + ATProto/PDS/AppView with
//! transparent offline `LocalCommunityRuntime` fallback) and live `CommunityWorkspace` updates.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use fabushi_harness::feed::goods_tools::{
    parse_goods_create_args, parse_goods_delete_args, parse_goods_list_args,
    parse_goods_update_args, validate_goods_image_url,
};
use fabushi_harness::scenes::tools::parse_scene_publish_args;
use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
use gpui_telegram_agent::hermes::toolsets::{BoxFuture, PlatformImBridge, PlatformImCaller};
use gpui_telegram_client::net::api_community::validate_and_normalize_actor_id;
use gpui_telegram_client::{
    CommunityRuntimeMode, TelegramBotSyncInput, TelegramClient, TelegramHumanSyncInput,
};
use gpui_telegram_community::identity::{bot_actor_id, can_user_act_as, human_actor_id};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_media::{
    SynthChord, SynthInstrument, SynthLyricLine, SynthNote, SynthTrackInput, SynthWaveformKind,
    synthesize_music_track_wav,
};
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
    BookChapter, BookPage, BookPayload, BookRichBlock, CatalogSortMode, ChordEvent, CoverArtwork,
    CreateCreationRequest, CreationKind, CreationPayload, CreationReviewStatus, CreationVisibility,
    GameCategory, GameEngineKind, GamePayload, GameSpec, InstrumentSpec, MAX_CREATION_GENRES,
    MAX_CREATION_TAGS, MIN_BOOK_READABLE_CHARS, MIN_CREATION_SUMMARY_CHARS, MusicPayload,
    MusicTrack, NoteEvent, SubmitReviewRequest, SyncedLyricLine, SynthWaveform, TriviaQuestion,
    UpdateCreationRequest, UserCreationDto,
};
use gpui_telegram_proto::fabushi_shop_contracts::{
    CreateShopGoodsRequest, FabushiShopGoodsStatus, ShopGoodsListQuery, UpdateShopGoodsRequest,
    format_price_cny,
};
use gpui_telegram_proto::message::MessageContent;
use gpui_telegram_proto::miniapp_contracts::MiniAppActionRequest;
use gpui_telegram_proto::user_vault::ArchiveLocalBotReplyRequest;
use parking_lot::RwLock;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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

    fn emit_creation_changed_event(&self, dto: &UserCreationDto, caller: &PlatformImCaller) {
        let actor_id = caller
            .bot_id
            .filter(|&b| b > 0)
            .map(bot_actor_id)
            .or_else(|| {
                caller
                    .user_id
                    .filter(|&u| u > 0)
                    .map(|u| human_actor_id(u as i64))
            });
        self.emit_event(
            "creation_changed",
            None,
            Some(dto.creation_id.clone()),
            None,
            actor_id,
            json!({
                "creation_id": dto.creation_id,
                "owner_user_id": dto.owner_user_id,
                "kind": dto.kind.as_str(),
                "title": dto.title,
                "review_status": dto.review_status.as_str(),
                "visibility": dto.visibility.as_str(),
                "cloud_revision": dto.cloud_revision,
                "via": "desktop_platform_im_bridge",
            }),
        );
    }

    fn emit_shop_goods_changed_event(
        &self,
        action: &str,
        goods_id: &str,
        caller: &PlatformImCaller,
    ) {
        let actor_id = caller
            .bot_id
            .filter(|&b| b > 0)
            .map(bot_actor_id)
            .or_else(|| {
                caller
                    .user_id
                    .filter(|&u| u > 0)
                    .map(|u| human_actor_id(u as i64))
            });
        self.emit_event(
            "shop_goods_changed",
            None,
            Some(goods_id.to_string()),
            None,
            actor_id,
            json!({
                "action": action,
                "goods_id": goods_id,
                "via": "desktop_platform_im_bridge",
            }),
        );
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
                    let skip_server_bot_reply =
                        b_arg(args, &["skip_server_bot_reply"]).unwrap_or(true);
                    let req = SendMessageHttpRequest {
                        chat_id,
                        text: (!text.is_empty()).then(|| text.to_string()),
                        content,
                        reply_to,
                        topic_id,
                        silent,
                        client_nonce: Some(self.client.next_client_nonce()),
                        skip_server_bot_reply,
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
                    .list_my_creations(kind, status, q)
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
                    .update_creation(creation_id, &req)
                    .await
                    .map_err(|e| e.to_string())?;
                self.emit_creation_changed_event(&dto, caller);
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
                    .submit_creation_for_review(creation_id, Some(&req))
                    .await
                    .map_err(|e| e.to_string())?;
                self.emit_creation_changed_event(&resp.creation, caller);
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
                let mut req = build_desktop_create_book_request(args, caller)?;
                self.enrich_desktop_creation_bot_attribution(&mut req, caller, args);
                let dto = self
                    .client
                    .create_creation(&req)
                    .await
                    .map_err(|e| e.to_string())?;
                self.emit_creation_changed_event(&dto, caller);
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
                let mut req = build_desktop_create_music_request(args, caller)?;
                self.enrich_desktop_creation_bot_attribution(&mut req, caller, args);
                let dto = self
                    .client
                    .create_creation(&req)
                    .await
                    .map_err(|e| e.to_string())?;
                self.emit_creation_changed_event(&dto, caller);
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
                let mut req = build_desktop_create_game_request(args, caller)?;
                self.enrich_desktop_creation_bot_attribution(&mut req, caller, args);
                let dto = self
                    .client
                    .create_creation(&req)
                    .await
                    .map_err(|e| e.to_string())?;
                self.emit_creation_changed_event(&dto, caller);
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
            "fabushi_goods_create" => self.execute_desktop_shop_create(args, caller).await,
            "fabushi_goods_update" => self.execute_desktop_shop_update(args, caller).await,
            "fabushi_goods_list" => self.execute_desktop_shop_list(args, caller).await,
            "fabushi_goods_delete" => self.execute_desktop_shop_delete(args, caller).await,
            other => Err(format!(
                "Unsupported PlatformIm tool '{other}' on desktop bridge"
            )),
        }
    }

    fn enrich_desktop_creation_bot_attribution(
        &self,
        req: &mut CreateCreationRequest,
        caller: &PlatformImCaller,
        args: &Value,
    ) {
        let snapshot = self.identities.read().clone();
        let resolved_bot_id = req
            .creator_bot_user_id
            .filter(|&b| b > 0)
            .or_else(|| caller.bot_id.filter(|&b| b > 0))
            .or_else(|| {
                caller
                    .bound_agent_id
                    .as_deref()
                    .and_then(|aid| snapshot.resolve_agent_bot_id(aid))
                    .filter(|&b| b > 0)
            });
        req.creator_bot_user_id = resolved_bot_id;
        req.creator_chat_id = req
            .creator_chat_id
            .filter(|&c| c > 0)
            .or_else(|| caller.chat_id.filter(|&c| c > 0));

        let explicit_author = s_arg(args, &["author", "artist", "developer", "author_display_name"])
            .is_some();
        if !explicit_author {
            if let Some(bid) = resolved_bot_id {
                if let Some(bot) = snapshot
                    .owned_bots
                    .iter()
                    .find(|b| b.bot_user_id == bid)
                {
                    let name = if !bot.display_name.trim().is_empty() {
                        bot.display_name.trim().to_string()
                    } else {
                        format!("@{}", bot.username.trim_start_matches('@'))
                    };
                    if !name.is_empty() {
                        req.author_display_name = name.clone();
                        match &mut req.payload {
                            CreationPayload::Book(bp) => bp.author = name,
                            CreationPayload::Music(mp) => mp.artist = name,
                            CreationPayload::Game(gp) => gp.developer = name,
                            CreationPayload::App(ap) => ap.developer_name = name,
                        }
                    }
                }
            }
        }
    }

    fn resolve_shop_seller_fields(
        &self,
        caller: &PlatformImCaller,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let snapshot = self.identities.read().clone();
        let candidate_bot_id = caller.bot_id.filter(|&b| b > 0).or_else(|| {
            caller
                .bound_agent_id
                .as_deref()
                .and_then(|aid| snapshot.resolve_agent_bot_id(aid))
                .filter(|&b| b > 0)
        });
        if let Some(bid) = candidate_bot_id {
            if let Some(bot) = snapshot
                .owned_bots
                .iter()
                .find(|b| b.bot_user_id == bid)
            {
                let name = if bot.display_name.trim().is_empty() {
                    Some(format!("@{}", bot.username.trim_start_matches('@')))
                } else {
                    Some(bot.display_name.clone())
                };
                return (Some("bot".to_string()), Some(bid.to_string()), name);
            }
            if bid != OFFICIAL_DEFAULT_BOT_USER_ID && snapshot.owned_bots.is_empty() {
                return (Some("bot".to_string()), Some(bid.to_string()), None);
            }
        }
        let human_name = snapshot
            .human
            .as_ref()
            .map(|h| h.display_name.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        (Some("human".to_string()), None, human_name)
    }

    async fn execute_desktop_shop_create(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let parsed = parse_goods_create_args(args)?;
        if self
            .client
            .token()
            .filter(|t| !t.trim().is_empty())
            .is_none()
        {
            return Err(
                "Sign in required to execute PlatformIm tool 'fabushi_goods_create' on desktop (no active session token)"
                    .to_string(),
            );
        }
        let (seller_kind, seller_bot_id, seller_name) = self.resolve_shop_seller_fields(caller);
        let status = FabushiShopGoodsStatus::from_str_lenient(&parsed.status)
            .unwrap_or(FabushiShopGoodsStatus::OnSale);
        let visibility = args
            .get("visibility")
            .and_then(|v| v.as_str())
            .and_then(gpui_telegram_proto::moderation_contracts::ContentVisibility::parse)
            .unwrap_or_default();
        let req = CreateShopGoodsRequest {
            seller_kind,
            seller_bot_id,
            seller_name,
            seller_avatar_url: None,
            title: parsed.title,
            description: parsed.description,
            price_cents: parsed.price_cents,
            currency: parsed.currency,
            stock: parsed.stock,
            status: Some(status),
            category: Some(parsed.category),
            cover_image_url: parsed.cover_image_url,
            images: parsed.image_urls,
            visibility,
        };
        let resp = self
            .client
            .fabushi_shop_create_goods_with_active_token(&req)
            .await?;
        self.emit_shop_goods_changed_event("created", &resp.goods.id, caller);
        Ok(json!({
            "success": true,
            "goods_id": resp.goods.id,
            "title": resp.goods.title,
            "price_cents": resp.goods.price_cents,
            "price_display": format_price_cny(resp.goods.price_cents, &resp.goods.currency),
            "currency": resp.goods.currency,
            "stock": resp.goods.stock,
            "status": resp.goods.status.as_str(),
            "category": resp.goods.category,
            "visibility": resp.goods.visibility.as_str(),
            "goods": resp.goods,
        }))
    }

    async fn execute_desktop_shop_update(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let parsed = parse_goods_update_args(args)?;
        if self
            .client
            .token()
            .filter(|t| !t.trim().is_empty())
            .is_none()
        {
            return Err(
                "Sign in required to execute PlatformIm tool 'fabushi_goods_update' on desktop (no active session token)"
                    .to_string(),
            );
        }
        let status = parsed
            .status
            .as_deref()
            .and_then(FabushiShopGoodsStatus::from_str_lenient);
        let visibility = args
            .get("visibility")
            .and_then(|v| v.as_str())
            .and_then(gpui_telegram_proto::moderation_contracts::ContentVisibility::parse);
        let req = UpdateShopGoodsRequest {
            title: parsed.title,
            description: parsed.description,
            price_cents: parsed.price_cents,
            currency: parsed.currency,
            stock: parsed.stock,
            status,
            category: parsed.category,
            cover_image_url: parsed.cover_image_url,
            images: parsed.image_urls,
            visibility,
        };
        let resp = self
            .client
            .fabushi_shop_update_goods_with_active_token(&parsed.goods_id, &req)
            .await?;
        self.emit_shop_goods_changed_event("updated", &resp.goods.id, caller);
        Ok(json!({
            "success": true,
            "goods_id": resp.goods.id,
            "title": resp.goods.title,
            "price_cents": resp.goods.price_cents,
            "price_display": format_price_cny(resp.goods.price_cents, &resp.goods.currency),
            "currency": resp.goods.currency,
            "stock": resp.goods.stock,
            "status": resp.goods.status.as_str(),
            "category": resp.goods.category,
            "goods": resp.goods,
        }))
    }

    async fn execute_desktop_shop_list(
        &self,
        args: &Value,
        _caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let parsed = parse_goods_list_args(args)?;
        if self
            .client
            .token()
            .filter(|t| !t.trim().is_empty())
            .is_none()
        {
            return Err(
                "Sign in required to execute PlatformIm tool 'fabushi_goods_list' on desktop (no active session token)"
                    .to_string(),
            );
        }
        let query = ShopGoodsListQuery {
            status: parsed.status,
            category: parsed.category,
            seller_actor_id: None,
            seller_bot_id: None,
            q: parsed.query,
            limit: Some(parsed.limit),
            offset: Some(parsed.offset),
        };
        let resp = self
            .client
            .fabushi_shop_list_goods_with_active_token(&query)
            .await?;
        Ok(json!({
            "success": true,
            "total": resp.total,
            "count": resp.goods.len(),
            "goods": resp.goods,
        }))
    }

    async fn execute_desktop_shop_delete(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let parsed = parse_goods_delete_args(args)?;
        if self
            .client
            .token()
            .filter(|t| !t.trim().is_empty())
            .is_none()
        {
            return Err(
                "Sign in required to execute PlatformIm tool 'fabushi_goods_delete' on desktop (no active session token)"
                    .to_string(),
            );
        }
        let resp = self
            .client
            .fabushi_shop_delete_goods_with_active_token(&parsed.goods_id)
            .await?;
        self.emit_shop_goods_changed_event("deleted", &resp.id, caller);
        Ok(json!({
            "success": true,
            "goods_id": resp.id,
            "deleted": resp.deleted,
        }))
    }

    async fn execute_desktop_publish_code_scene(
        &self,
        args: &Value,
        caller: &PlatformImCaller,
    ) -> Result<Value, String> {
        let parsed = parse_scene_publish_args(args)?;
        let Some(token) = self
            .client
            .token()
            .filter(|t| !t.trim().is_empty())
        else {
            return Err(
                "Sign in required to execute PlatformIm tool 'fabushi_scene_publish' on desktop (no active session token)"
                    .to_string(),
            );
        };
        let (author_kind, author_bot_id_str, _author_name) = self.resolve_shop_seller_fields(caller);
        let author_bot_id = author_bot_id_str
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&id| id > 0);
        let runtime_kind =
            gpui_telegram_proto::fabushi_scenes_contracts::CodeSceneRuntimeKind::parse_str(
                &parsed.runtime_kind,
            )
            .unwrap_or_default();
        let visibility = gpui_telegram_proto::moderation_contracts::ContentVisibility::parse(
            &parsed.visibility,
        )
        .unwrap_or(gpui_telegram_proto::moderation_contracts::ContentVisibility::Public);
        let req = gpui_telegram_proto::fabushi_scenes_contracts::CreateCodeSceneRequest {
            author_kind,
            author_bot_id,
            author_avatar_shape: None,
            author_avatar_url: None,
            title: parsed.title,
            subtitle: parsed.subtitle,
            description: parsed.description,
            slug: None,
            runtime_kind,
            aspect_ratio: parsed.aspect_ratio,
            duration_secs: parsed.duration_secs,
            tags: parsed.tags,
            controls_hint: parsed.controls_hint,
            tech_stack: parsed.tech_stack,
            html_bundle: parsed.html_bundle,
            video_url: parsed.video_url,
            cover_image_url: parsed.cover_image_url,
            source_repo_url: parsed.source_repo_url,
            visibility,
        };
        let resp = self
            .client
            .scenes()
            .publish_scene(&token, &req)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(ref tx) = self.event_tx {
            let _ = tx.send(DesktopCommunityBridgeEvent {
                event_kind: "code_scene_published".to_string(),
                community_id: None,
                post_id: Some(resp.scene.id.clone()),
                comment_id: None,
                actor_id: Some(resp.scene.author_actor_id.clone()),
                payload_json: serde_json::to_string(&resp.scene).unwrap_or_default(),
                timestamp_ms: Utc::now().timestamp_millis(),
            });
        }
        Ok(json!({
            "success": true,
            "scene_id": resp.scene.id,
            "slug": resp.scene.slug,
            "title": resp.scene.title,
            "visibility": resp.scene.visibility.as_str(),
            "moderation_status": resp.scene.moderation_status,
            "scene": resp.scene,
        }))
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
                | "fabushi_scene_publish"
                | "fabushi_goods_create"
                | "fabushi_goods_update"
                | "fabushi_goods_list"
                | "fabushi_goods_delete"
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

fn detect_creation_language(text: &str) -> String {
    if text
        .chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
    {
        "zh-CN".to_string()
    } else {
        "en-US".to_string()
    }
}

fn is_cjk_char(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

fn default_cover_for_creation_kind(kind: CreationKind) -> CoverArtwork {
    match kind {
        CreationKind::Book => CoverArtwork {
            gradient_start_hex: "#EA580C".into(),
            gradient_end_hex: "#431407".into(),
            accent_hex: "#FDBA74".into(),
            icon_emoji: "📖".into(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
        CreationKind::Music => CoverArtwork {
            gradient_start_hex: "#FA2D48".into(),
            gradient_end_hex: "#4C0519".into(),
            accent_hex: "#FDA4AF".into(),
            icon_emoji: "🎵".into(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
        CreationKind::Game => CoverArtwork {
            gradient_start_hex: "#6366F1".into(),
            gradient_end_hex: "#1E1B4B".into(),
            accent_hex: "#A5B4FC".into(),
            icon_emoji: "🎮".into(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
        CreationKind::App => CoverArtwork {
            gradient_start_hex: "#007AFF".into(),
            gradient_end_hex: "#0F172A".into(),
            accent_hex: "#60A5FA".into(),
            icon_emoji: "✨".into(),
            media_file_id: None,
            thumbnail_data_url: None,
        },
    }
}

fn parse_creation_cover(args: &Value, kind: CreationKind) -> Result<CoverArtwork, String> {
    let mut cover = args
        .get("cover")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value::<CoverArtwork>(v.clone()))
        .transpose()
        .map_err(|e| format!("Invalid 'cover': {e}"))?
        .unwrap_or_else(|| default_cover_for_creation_kind(kind));
    if let Some(raw_url) = s_arg(args, &["cover_image_url", "cover_url"]) {
        let validated = validate_goods_image_url(raw_url)
            .map_err(|e| format!("Invalid 'cover_image_url': {e}"))?;
        if let Some(rest) = validated.strip_prefix("/api/v1/media/") {
            if cover.media_file_id.is_none() {
                if let Some(media_id) = rest.split('/').next().filter(|s| !s.is_empty()) {
                    cover.media_file_id = Some(media_id.to_string());
                }
            }
        } else if cover.thumbnail_data_url.is_none() {
            cover.thumbnail_data_url = Some(validated);
        }
    }
    Ok(cover)
}

fn ensure_creation_summary(title: &str, raw_summary: Option<&str>, kind: CreationKind) -> String {
    if let Some(s) = raw_summary.map(str::trim).filter(|s| !s.is_empty()) {
        if s.chars().count() >= MIN_CREATION_SUMMARY_CHARS {
            return s.to_string();
        }
        let is_zh = detect_creation_language(&format!("{title} {s}")) == "zh-CN";
        return match (kind, is_zh) {
            (CreationKind::Book, true) => {
                format!("{s} —— 由 Fabushi 创作的《{title}》原创多章节电子书。")
            }
            (CreationKind::Book, false) => {
                format!("{s} — An original multi-chapter Fabushi book titled \"{title}\".")
            }
            (CreationKind::Music, true) => {
                format!("{s} —— 由 Fabushi 创作的《{title}》原创音乐作品。")
            }
            (CreationKind::Music, false) => {
                format!("{s} — An original Fabushi music composition titled \"{title}\".")
            }
            (_, true) => format!("{s} —— 由 Fabushi 创作的《{title}》原创作品。"),
            (_, false) => format!("{s} — An original Fabushi creation titled \"{title}\"."),
        };
    }
    let is_zh = detect_creation_language(title) == "zh-CN";
    match (kind, is_zh) {
        (CreationKind::Book, true) => {
            format!("《{title}》是一部由 Fabushi 创作的多章节原创电子书，支持在线阅读与进度同步。")
        }
        (CreationKind::Book, false) => {
            format!(
                "\"{title}\" is an original multi-chapter book crafted with Fabushi for immersive reading."
            )
        }
        (CreationKind::Music, true) => {
            format!("《{title}》是一首包含多轨旋律、和声编排与同步歌词的 Fabushi 原创音乐作品。")
        }
        (CreationKind::Music, false) => {
            format!(
                "\"{title}\" is an original Fabushi music work with multi-track melody, chords, and lyrics."
            )
        }
        (_, true) => format!("《{title}》是由 Fabushi 构建的原创互动作品。"),
        (_, false) => format!("\"{title}\" is an original interactive creation built with Fabushi."),
    }
}

fn split_paragraph_lines(raw: &str) -> Vec<String> {
    let double_split: Vec<String> = raw
        .split("\n\n")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if double_split.len() > 1 {
        return double_split;
    }
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn synthesize_chapter_body_paragraphs(
    chapter_title: &str,
    book_title: &str,
    summary: &str,
    author: &str,
    tags: &[String],
    language: &str,
) -> Vec<BookRichBlock> {
    let is_zh = language.to_ascii_lowercase().starts_with("zh")
        || detect_creation_language(&format!("{book_title} {chapter_title} {summary}")) == "zh-CN";
    let tag_phrase = tags
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("book"))
        .take(4)
        .collect::<Vec<_>>()
        .join(if is_zh { "、" } else { ", " });

    if is_zh {
        let theme_line = if tag_phrase.is_empty() {
            format!(
                "在《{book_title}》的「{chapter_title}」这一章里，{author}以细腻的笔触展开主线：{summary}"
            )
        } else {
            format!(
                "在《{book_title}》的「{chapter_title}」这一章里，{author}围绕「{tag_phrase}」等核心意象展开主线：{summary}"
            )
        };
        vec![
            BookRichBlock::Paragraph { text: theme_line },
            BookRichBlock::Paragraph {
                text: "随着情节层层推进，细节与伏笔在静谧的节奏中交织成型。读者既能感受到场景的温度，也能清晰看见人物抉择背后的深意与回响。".to_string(),
            },
        ]
    } else {
        let theme_line = if tag_phrase.is_empty() {
            format!(
                "In \"{chapter_title}\" of {book_title}, {author} opens the narrative thread: {summary}"
            )
        } else {
            format!(
                "In \"{chapter_title}\" of {book_title}, {author} weaves together themes of {tag_phrase}: {summary}"
            )
        };
        vec![
            BookRichBlock::Paragraph { text: theme_line },
            BookRichBlock::Paragraph {
                text: "As each scene unfolds, quiet details and turning points build momentum, drawing the reader deeper into the world and its central questions.".to_string(),
            },
        ]
    }
}

fn build_default_desktop_book_chapters(
    title: &str,
    summary: &str,
    author: &str,
    tags: &[String],
    language: &str,
) -> Vec<BookChapter> {
    let is_zh = language.to_ascii_lowercase().starts_with("zh")
        || detect_creation_language(&format!("{title} {summary}")) == "zh-CN";
    let tag_hint = tags
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("book"))
        .take(4)
        .collect::<Vec<_>>()
        .join(if is_zh { " · " } else { " · " });

    if is_zh {
        let ch1_title = format!("第一章：启程——{title}");
        let ch1_subtitle = if tag_hint.is_empty() {
            "序幕与世界观展开".to_string()
        } else {
            format!("主题线索：{tag_hint}")
        };
        vec![
            BookChapter {
                chapter_id: "ch-1".to_string(),
                chapter_number: 1,
                title: ch1_title.clone(),
                subtitle: Some(ch1_subtitle),
                pages: vec![BookPage {
                    page_number: 1,
                    blocks: vec![
                        BookRichBlock::Heading {
                            level: 1,
                            text: ch1_title,
                        },
                        BookRichBlock::Paragraph {
                            text: format!(
                                "故事从这里拉开帷幕。{summary} 在静谧而清晰的序章里，{author}带着读者推开第一扇门，细数沿途留下的线索与微光。"
                            ),
                        },
                        BookRichBlock::BlockQuote {
                            text: format!(
                                "每一段值得珍藏的阅读旅程，都始于翻开《{title}》第一页的那一刻。"
                            ),
                            attribution: Some(author.to_string()),
                        },
                        BookRichBlock::Paragraph {
                            text: "沿着人物的脚步缓缓前行，场景中的光影、对话与内心独白逐渐勾勒出完整的轮廓，为接下来的转折铺开丰厚的叙事底色。".to_string(),
                        },
                    ],
                }],
            },
            BookChapter {
                chapter_id: "ch-2".to_string(),
                chapter_number: 2,
                title: "第二章：回响与新章".to_string(),
                subtitle: Some("深入探索与核心主题".to_string()),
                pages: vec![BookPage {
                    page_number: 1,
                    blocks: vec![
                        BookRichBlock::Heading {
                            level: 1,
                            text: "第二章：回响与新章".to_string(),
                        },
                        BookRichBlock::Paragraph {
                            text: format!(
                                "当最初的疑问逐渐浮出水面，新的地平线也随之展开。《{title}》的核心脉络在这一章沉淀下来，让先前埋下的伏笔一一呼应。"
                            ),
                        },
                        BookRichBlock::Callout {
                            title: "Fabushi 创作手记".to_string(),
                            text: "本书由 Fabushi 创作生成，你可以在动态图书列表中随时续读、收藏，或继续扩充更多章节内容。".to_string(),
                        },
                    ],
                }],
            },
        ]
    } else {
        let ch1_title = format!("Chapter 1: Into {title}");
        let ch1_subtitle = if tag_hint.is_empty() {
            "Opening movements and setting".to_string()
        } else {
            format!("Key themes: {tag_hint}")
        };
        vec![
            BookChapter {
                chapter_id: "ch-1".to_string(),
                chapter_number: 1,
                title: ch1_title.clone(),
                subtitle: Some(ch1_subtitle),
                pages: vec![BookPage {
                    page_number: 1,
                    blocks: vec![
                        BookRichBlock::Heading {
                            level: 1,
                            text: ch1_title,
                        },
                        BookRichBlock::Paragraph {
                            text: format!(
                                "The story begins with a quiet spark. {summary} Through the opening pages, {author} sets the scene and reveals the first threads connecting every character."
                            ),
                        },
                        BookRichBlock::BlockQuote {
                            text: format!(
                                "Every memorable world begins with the first turning page of {title}."
                            ),
                            attribution: Some(author.to_string()),
                        },
                        BookRichBlock::Paragraph {
                            text: "Step by step, details come into sharp focus—conversations, observations, and unanswered questions that carry the narrative forward.".to_string(),
                        },
                    ],
                }],
            },
            BookChapter {
                chapter_id: "ch-2".to_string(),
                chapter_number: 2,
                title: "Chapter 2: Echoes on the Horizon".to_string(),
                subtitle: Some("Turning point and discovery".to_string()),
                pages: vec![BookPage {
                    page_number: 1,
                    blocks: vec![
                        BookRichBlock::Heading {
                            level: 1,
                            text: "Chapter 2: Echoes on the Horizon".to_string(),
                        },
                        BookRichBlock::Paragraph {
                            text: format!(
                                "As early mysteries begin to resolve, deeper currents rise beneath {title}, inviting readers onward into the next act."
                            ),
                        },
                        BookRichBlock::Callout {
                            title: "Fabushi Author Note".to_string(),
                            text: "Crafted with Fabushi. Open this book anytime from Moments to read, bookmark pages, or expand future chapters.".to_string(),
                        },
                    ],
                }],
            },
        ]
    }
}

fn count_book_readable_chars(chapters: &[BookChapter]) -> usize {
    let mut total = 0usize;
    for ch in chapters {
        for page in &ch.pages {
            for block in &page.blocks {
                let count_non_ws = |s: &str| s.chars().filter(|c| !c.is_whitespace()).count();
                match block {
                    BookRichBlock::Heading { text, .. } | BookRichBlock::Paragraph { text } => {
                        total += count_non_ws(text);
                    }
                    BookRichBlock::BlockQuote { text, attribution } => {
                        total += count_non_ws(text);
                        if let Some(attr) = attribution.as_deref() {
                            total += count_non_ws(attr);
                        }
                    }
                    BookRichBlock::Callout { title, text } => {
                        total += count_non_ws(title) + count_non_ws(text);
                    }
                    BookRichBlock::Illustration { caption, .. } => {
                        total += count_non_ws(caption);
                    }
                    BookRichBlock::Divider => {}
                }
            }
        }
    }
    total
}

fn compute_desktop_book_word_count(chapters: &[BookChapter]) -> (u32, u32) {
    let mut total_units = 0usize;
    let count_text_units = |text: &str| -> usize {
        let cjk = text.chars().filter(|&c| is_cjk_char(c)).count();
        let non_cjk: String = text
            .chars()
            .map(|c| if is_cjk_char(c) { ' ' } else { c })
            .collect();
        let latin_words = non_cjk
            .split_whitespace()
            .filter(|tok| tok.chars().any(|c| c.is_alphanumeric()))
            .count();
        cjk.saturating_add(latin_words)
    };
    for ch in chapters {
        for page in &ch.pages {
            for block in &page.blocks {
                match block {
                    BookRichBlock::Heading { text, .. } | BookRichBlock::Paragraph { text } => {
                        total_units = total_units.saturating_add(count_text_units(text));
                    }
                    BookRichBlock::BlockQuote { text, attribution } => {
                        total_units = total_units.saturating_add(count_text_units(text));
                        if let Some(attr) = attribution.as_deref() {
                            total_units = total_units.saturating_add(count_text_units(attr));
                        }
                    }
                    BookRichBlock::Callout { title, text } => {
                        total_units = total_units
                            .saturating_add(count_text_units(title))
                            .saturating_add(count_text_units(text));
                    }
                    BookRichBlock::Illustration { caption, .. } => {
                        total_units = total_units.saturating_add(count_text_units(caption));
                    }
                    BookRichBlock::Divider => {}
                }
            }
        }
    }
    let words = u32::try_from(total_units).unwrap_or(u32::MAX);
    let mins = (words / 220).max(1);
    (words, mins)
}

fn parse_desktop_book_chapters_or_default(
    raw_chapters: Option<&Value>,
    title: &str,
    summary: &str,
    author: &str,
    tags: &[String],
    language: &str,
) -> Result<Vec<BookChapter>, String> {
    let is_zh = language.to_ascii_lowercase().starts_with("zh")
        || detect_creation_language(&format!("{title} {summary}")) == "zh-CN";
    let mut chapters: Vec<BookChapter> = Vec::new();

    if let Some(val) = raw_chapters.filter(|v| !v.is_null()) {
        let arr = val
            .as_array()
            .ok_or_else(|| "'chapters' must be an array".to_string())?;
        for (idx, item) in arr.iter().enumerate() {
            let default_title = if is_zh {
                format!("第{}章", idx + 1)
            } else {
                format!("Chapter {}", idx + 1)
            };

            // Only accept a direct `BookChapter` struct if it actually carries non-empty `pages`
            // (otherwise serde's `#[serde(default)]` on `pages` would silently drop `paragraphs`/`content`).
            let has_explicit_pages = item
                .get("pages")
                .and_then(Value::as_array)
                .is_some_and(|pages| !pages.is_empty());
            if has_explicit_pages {
                if let Ok(mut parsed) = serde_json::from_value::<BookChapter>(item.clone()) {
                    if parsed.chapter_id.trim().is_empty() {
                        parsed.chapter_id = format!("ch-{}", idx + 1);
                    }
                    if parsed.chapter_number == 0 {
                        parsed.chapter_number = (idx + 1) as u32;
                    }
                    if parsed.title.trim().is_empty() {
                        parsed.title = default_title;
                    }
                    chapters.push(parsed);
                    continue;
                }
            }

            if let Some(raw_text) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let mut blocks = vec![BookRichBlock::Heading {
                    level: 1,
                    text: default_title.clone(),
                }];
                for para in split_paragraph_lines(raw_text) {
                    blocks.push(BookRichBlock::Paragraph { text: para });
                }
                chapters.push(BookChapter {
                    chapter_id: format!("ch-{}", idx + 1),
                    chapter_number: (idx + 1) as u32,
                    title: default_title,
                    subtitle: None,
                    pages: vec![BookPage {
                        page_number: 1,
                        blocks,
                    }],
                });
                continue;
            }

            let obj = item
                .as_object()
                .ok_or_else(|| format!("chapters[{idx}] must be an object or string"))?;
            let ch_title = obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or(default_title);
            let ch_id = obj
                .get("chapter_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("ch-{}", idx + 1));
            let ch_number = obj
                .get("chapter_number")
                .and_then(Value::as_u64)
                .filter(|&n| n >= 1)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or((idx + 1) as u32);
            let subtitle = obj
                .get("subtitle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let mut blocks: Vec<BookRichBlock> = vec![BookRichBlock::Heading {
                level: 1,
                text: ch_title.clone(),
            }];
            let mut body_paragraphs: Vec<String> = Vec::new();

            if let Some(paras) = obj.get("paragraphs").and_then(Value::as_array) {
                for p in paras {
                    let raw = p
                        .as_str()
                        .or_else(|| p.get("text").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(text) = raw {
                        body_paragraphs.push(text.to_string());
                    }
                }
            }

            if let Some(content) = obj
                .get("content")
                .or_else(|| obj.get("body"))
                .or_else(|| obj.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                for para in split_paragraph_lines(content) {
                    if !body_paragraphs.iter().any(|existing| existing == &para) {
                        body_paragraphs.push(para);
                    }
                }
            }

            if body_paragraphs.is_empty() {
                blocks.extend(synthesize_chapter_body_paragraphs(
                    &ch_title, title, summary, author, tags, language,
                ));
            } else {
                for text in body_paragraphs {
                    blocks.push(BookRichBlock::Paragraph { text });
                }
            }

            chapters.push(BookChapter {
                chapter_id: ch_id,
                chapter_number: ch_number,
                title: ch_title,
                subtitle,
                pages: vec![BookPage {
                    page_number: 1,
                    blocks,
                }],
            });
        }
    }

    if chapters.is_empty() {
        chapters = build_default_desktop_book_chapters(title, summary, author, tags, language);
    } else if count_book_readable_chars(&chapters) < MIN_BOOK_READABLE_CHARS {
        if let Some(last_ch) = chapters.last_mut() {
            let enrichment = synthesize_chapter_body_paragraphs(
                &last_ch.title,
                title,
                summary,
                author,
                tags,
                language,
            );
            if let Some(page) = last_ch.pages.last_mut() {
                page.blocks.extend(enrichment);
            } else {
                last_ch.pages.push(BookPage {
                    page_number: 1,
                    blocks: enrichment,
                });
            }
        }
    }

    Ok(chapters)
}

fn build_desktop_create_book_request(
    args: &Value,
    caller: &PlatformImCaller,
) -> Result<CreateCreationRequest, String> {
    let title = s_arg(args, &["title"])
        .ok_or_else(|| "'title' is required for create_book".to_string())?
        .to_string();
    let subtitle = s_arg(args, &["subtitle"]).unwrap_or("").to_string();
    let summary = ensure_creation_summary(&title, s_arg(args, &["summary"]), CreationKind::Book);
    let author = s_arg(args, &["author", "author_display_name"])
        .unwrap_or("Fabushi Author")
        .to_string();
    let language = s_arg(args, &["language"])
        .map(ToString::to_string)
        .unwrap_or_else(|| detect_creation_language(&format!("{title} {summary}")));
    let mut genres = parse_opt_string_vec(args, "genres")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec!["Originals".into()]);
    genres.truncate(MAX_CREATION_GENRES);
    let mut tags = parse_opt_string_vec(args, "tags")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec!["book".into()]);
    tags.truncate(MAX_CREATION_TAGS);
    let chapters = parse_desktop_book_chapters_or_default(
        args.get("chapters"),
        &title,
        &summary,
        &author,
        &tags,
        &language,
    )?;
    let (word_count, estimated_read_mins) = compute_desktop_book_word_count(&chapters);
    let cover = parse_creation_cover(args, CreationKind::Book)?;
    Ok(CreateCreationRequest {
        kind: CreationKind::Book,
        title,
        subtitle,
        summary: summary.clone(),
        author_display_name: author.clone(),
        language,
        genres,
        tags,
        cover,
        age_rating: "4+".to_string(),
        visibility: CreationVisibility::Private,
        creator_bot_user_id: caller.bot_id,
        creator_chat_id: caller.chat_id,
        payload: CreationPayload::Book(BookPayload {
            author,
            series_name: s_arg(args, &["series_name"]).map(ToString::to_string),
            series_index: i_arg(args, &["series_index"])
                .filter(|&n| n >= 1)
                .and_then(|n| u32::try_from(n).ok()),
            blurb: s_arg(args, &["blurb"])
                .map(ToString::to_string)
                .unwrap_or(summary),
            estimated_read_mins,
            word_count,
            chapters,
        }),
    })
}

fn map_desktop_synth_waveform(wf: SynthWaveform) -> SynthWaveformKind {
    match wf {
        SynthWaveform::Sine => SynthWaveformKind::Sine,
        SynthWaveform::Triangle => SynthWaveformKind::Triangle,
        SynthWaveform::Saw => SynthWaveformKind::Saw,
        SynthWaveform::Square => SynthWaveformKind::Square,
        SynthWaveform::Piano => SynthWaveformKind::Piano,
        SynthWaveform::Pad => SynthWaveformKind::Pad,
        SynthWaveform::Bass => SynthWaveformKind::Bass,
        SynthWaveform::Percussion => SynthWaveformKind::Percussion,
    }
}

fn resolve_music_key_profile(
    requested_key: Option<&str>,
    seed_byte: u8,
) -> (&'static str, u8, bool, [&'static str; 4]) {
    const KEY_TABLE: [(&str, u8, bool, [&str; 4]); 8] = [
        ("C major", 60, false, ["C", "Am", "F", "G"]),
        ("D major", 62, false, ["D", "Bm", "G", "A"]),
        ("Eb major", 63, false, ["Eb", "Cm", "Ab", "Bb"]),
        ("F major", 65, false, ["F", "Dm", "Bb", "C"]),
        ("G major", 67, false, ["G", "Em", "C", "D"]),
        ("A minor", 57, true, ["Am", "F", "C", "G"]),
        ("E minor", 64, true, ["Em", "C", "G", "D"]),
        ("D minor", 62, true, ["Dm", "Bb", "F", "C"]),
    ];
    if let Some(raw) = requested_key.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        for entry in KEY_TABLE {
            if entry.0.eq_ignore_ascii_case(raw) {
                return entry;
            }
        }
        if lower.starts_with("am") || lower.starts_with("a min") {
            return KEY_TABLE[5];
        }
        if lower.starts_with("em") || lower.starts_with("e min") {
            return KEY_TABLE[6];
        }
        if lower.starts_with("dm") || lower.starts_with("d min") {
            return KEY_TABLE[7];
        }
        if lower.starts_with("eb") || lower.starts_with("d#") {
            return KEY_TABLE[2];
        }
        if lower.starts_with('d') {
            return KEY_TABLE[1];
        }
        if lower.starts_with('f') {
            return KEY_TABLE[3];
        }
        if lower.starts_with('g') {
            return KEY_TABLE[4];
        }
        if lower.starts_with('c') {
            return KEY_TABLE[0];
        }
    }
    KEY_TABLE[(seed_byte as usize) % KEY_TABLE.len()]
}

fn default_music_instruments_for_genre(primary_genre: &str) -> Vec<InstrumentSpec> {
    let lower = primary_genre.to_ascii_lowercase();
    let lead_wf = if lower.contains("synth") || lower.contains("rock") || lower.contains("edm") {
        SynthWaveform::Saw
    } else if lower.contains("ambient") || lower.contains("chill") || lower.contains("lofi") {
        SynthWaveform::Triangle
    } else {
        SynthWaveform::Piano
    };
    let lead_name = match lead_wf {
        SynthWaveform::Saw => "Synth Lead",
        SynthWaveform::Triangle => "Warm Keys",
        _ => "Lead Piano",
    };
    vec![
        InstrumentSpec {
            channel: 0,
            name: lead_name.into(),
            waveform: lead_wf,
            gain: 0.80,
            pan: -0.1,
        },
        InstrumentSpec {
            channel: 1,
            name: "Warm Pad".into(),
            waveform: SynthWaveform::Pad,
            gain: 0.45,
            pan: 0.15,
        },
        InstrumentSpec {
            channel: 2,
            name: "Deep Bass".into(),
            waveform: SynthWaveform::Bass,
            gain: 0.62,
            pan: 0.0,
        },
    ]
}

fn synthesize_musical_arrangement(
    track_title: &str,
    summary: &str,
    bpm: u16,
    requested_key: Option<&str>,
    primary_genre: &str,
    language: &str,
    seed_salt: u64,
) -> (
    String,
    Vec<InstrumentSpec>,
    Vec<NoteEvent>,
    Vec<ChordEvent>,
    Vec<SyncedLyricLine>,
    u32,
) {
    let mut hasher = Sha256::new();
    hasher.update(track_title.as_bytes());
    hasher.update(b"|");
    hasher.update(summary.as_bytes());
    hasher.update(b"|");
    hasher.update(primary_genre.as_bytes());
    hasher.update(seed_salt.to_le_bytes());
    let digest = hasher.finalize();

    let (default_key, root_midi, is_minor, chords) =
        resolve_music_key_profile(requested_key, digest[0]);
    let resolved_key = requested_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_key)
        .to_string();

    let scale_offsets: [u8; 8] = if is_minor {
        [0, 2, 3, 5, 7, 8, 10, 12]
    } else {
        [0, 2, 4, 5, 7, 9, 11, 12]
    };
    let motif_idx = (digest[1] as usize) % 3;
    let degree_pattern: [usize; 16] = match motif_idx {
        0 => [0, 2, 4, 7, 5, 4, 2, 4, 0, 4, 5, 7, 5, 4, 2, 0],
        1 => [4, 2, 0, 2, 4, 5, 7, 5, 4, 2, 4, 0, 2, 4, 5, 4],
        _ => [0, 4, 5, 4, 2, 4, 7, 5, 4, 2, 0, 4, 5, 7, 4, 0],
    };

    let mut melody_notes = Vec::with_capacity(degree_pattern.len() + 8);
    for (idx, &deg) in degree_pattern.iter().enumerate() {
        let vel_jitter = (digest[2 + (idx % 16)] % 18) as u8;
        let midi = (root_midi + scale_offsets[deg]).min(120);
        melody_notes.push(NoteEvent {
            midi_note: midi,
            start_beat: idx as f32 * 0.75,
            duration_beats: 0.65,
            velocity: 86 + vel_jitter,
            channel: 0,
        });
    }
    let bass_steps: [u8; 4] = if is_minor { [0, 8, 3, 10] } else { [0, 9, 5, 7] };
    for bar in 0..4usize {
        let bass_midi = root_midi.saturating_sub(12);
        melody_notes.push(NoteEvent {
            midi_note: (bass_midi + bass_steps[bar] % 12).min(120),
            start_beat: (bar * 3) as f32,
            duration_beats: 2.5,
            velocity: 82,
            channel: 2,
        });
    }

    let chord_progression: Vec<ChordEvent> = chords
        .iter()
        .enumerate()
        .map(|(idx, sym)| ChordEvent {
            symbol: (*sym).to_string(),
            start_beat: (idx * 3) as f32,
            duration_beats: 3.0,
            velocity: 70,
            channel: Some(1),
        })
        .collect();

    let instruments = default_music_instruments_for_genre(primary_genre);

    let is_zh = language.to_ascii_lowercase().starts_with("zh")
        || detect_creation_language(track_title) == "zh-CN";
    let lyrics = if is_zh {
        vec![
            SyncedLyricLine {
                timestamp_ms: 0,
                text: format!("♪ {track_title} — 序奏缓缓响起"),
            },
            SyncedLyricLine {
                timestamp_ms: 2000,
                text: "星光与节拍在夜色里轻轻交汇".to_string(),
            },
            SyncedLyricLine {
                timestamp_ms: 4000,
                text: "旋律沿着云端回荡向远方".to_string(),
            },
            SyncedLyricLine {
                timestamp_ms: 6000,
                text: format!("在《{track_title}》的尾声留下一抹余韵"),
            },
        ]
    } else {
        vec![
            SyncedLyricLine {
                timestamp_ms: 0,
                text: format!("♪ {track_title} — opening notes drift in"),
            },
            SyncedLyricLine {
                timestamp_ms: 2000,
                text: "Warm chords shimmer across the midnight air".to_string(),
            },
            SyncedLyricLine {
                timestamp_ms: 4000,
                text: "Every beat carries a bright horizon forward".to_string(),
            },
            SyncedLyricLine {
                timestamp_ms: 6000,
                text: format!("Echoes of {track_title} linger in the quiet"),
            },
        ]
    };

    let duration_secs = ((12.5_f32 * 60.0 / f32::from(bpm.clamp(30, 300))).ceil() as u32).max(6);
    (
        resolved_key,
        instruments,
        melody_notes,
        chord_progression,
        lyrics,
        duration_secs,
    )
}

fn parse_lenient_lyrics_value(val: &Value) -> Vec<SyncedLyricLine> {
    if let Ok(lines) = serde_json::from_value::<Vec<SyncedLyricLine>>(val.clone()) {
        if !lines.is_empty() {
            return lines;
        }
    }
    if let Some(arr) = val.as_array() {
        let mut out = Vec::new();
        for (idx, item) in arr.iter().enumerate() {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.push(SyncedLyricLine {
                    timestamp_ms: (idx as u32).saturating_mul(2500),
                    text: s.to_string(),
                });
            } else if let Some(obj) = item.as_object() {
                if let Some(text) = obj
                    .get("text")
                    .or_else(|| obj.get("line"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let ts = obj
                        .get("timestamp_ms")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or_else(|| (idx as u32).saturating_mul(2500));
                    out.push(SyncedLyricLine {
                        timestamp_ms: ts,
                        text: text.to_string(),
                    });
                }
            }
        }
        return out;
    }
    if let Some(raw) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .enumerate()
            .map(|(idx, line)| SyncedLyricLine {
                timestamp_ms: (idx as u32).saturating_mul(2500),
                text: line.to_string(),
            })
            .collect();
    }
    Vec::new()
}

fn parse_lenient_instruments_value(val: &Value) -> Vec<InstrumentSpec> {
    if let Ok(specs) = serde_json::from_value::<Vec<InstrumentSpec>>(val.clone()) {
        if !specs.is_empty() {
            return specs;
        }
    }
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        if let Some(name) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let waveform = SynthWaveform::parse(name).unwrap_or(match idx {
                0 => SynthWaveform::Piano,
                1 => SynthWaveform::Pad,
                _ => SynthWaveform::Bass,
            });
            out.push(InstrumentSpec {
                channel: (idx.min(15)) as u8,
                name: name.to_string(),
                waveform,
                gain: if idx == 0 { 0.80 } else { 0.55 },
                pan: 0.0,
            });
        } else if let Some(obj) = item.as_object() {
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Instrument")
                .to_string();
            let waveform = obj
                .get("waveform")
                .and_then(Value::as_str)
                .and_then(SynthWaveform::parse)
                .or_else(|| SynthWaveform::parse(&name))
                .unwrap_or(SynthWaveform::Piano);
            let channel = obj
                .get("channel")
                .and_then(Value::as_u64)
                .map(|c| c.min(15) as u8)
                .unwrap_or((idx.min(15)) as u8);
            let gain = obj
                .get("gain")
                .and_then(Value::as_f64)
                .map(|g| g as f32)
                .filter(|g| g.is_finite() && *g >= 0.0)
                .unwrap_or(0.8);
            let pan = obj
                .get("pan")
                .and_then(Value::as_f64)
                .map(|p| p as f32)
                .filter(|p| p.is_finite())
                .map(|p| p.clamp(-1.0, 1.0))
                .unwrap_or(0.0);
            out.push(InstrumentSpec {
                channel,
                name,
                waveform,
                gain,
                pan,
            });
        }
    }
    out
}

fn parse_lenient_melody_notes_value(val: &Value) -> Vec<NoteEvent> {
    if let Ok(notes) = serde_json::from_value::<Vec<NoteEvent>>(val.clone()) {
        if !notes.is_empty() {
            return notes
                .into_iter()
                .filter(|n| {
                    n.midi_note <= 127
                        && n.start_beat.is_finite()
                        && n.start_beat >= 0.0
                        && n.duration_beats.is_finite()
                        && n.duration_beats > 0.0
                })
                .collect();
        }
    }
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(midi_raw) = obj
            .get("midi_note")
            .or_else(|| obj.get("note"))
            .and_then(Value::as_u64)
            .filter(|&n| n <= 127)
        else {
            continue;
        };
        let start_beat = obj
            .get("start_beat")
            .and_then(Value::as_f64)
            .map(|b| b as f32)
            .filter(|b| b.is_finite() && *b >= 0.0)
            .unwrap_or(idx as f32 * 0.75);
        let duration_beats = obj
            .get("duration_beats")
            .and_then(Value::as_f64)
            .map(|b| b as f32)
            .filter(|b| b.is_finite() && *b > 0.0)
            .unwrap_or(0.65);
        let velocity = obj
            .get("velocity")
            .and_then(Value::as_u64)
            .map(|v| v.clamp(1, 127) as u8)
            .unwrap_or(96);
        let channel = obj
            .get("channel")
            .and_then(Value::as_u64)
            .map(|c| c.min(15) as u8)
            .unwrap_or(0);
        out.push(NoteEvent {
            midi_note: midi_raw as u8,
            start_beat,
            duration_beats,
            velocity,
            channel,
        });
    }
    out
}

fn parse_lenient_chords_value(val: &Value) -> Vec<ChordEvent> {
    if let Ok(chords) = serde_json::from_value::<Vec<ChordEvent>>(val.clone()) {
        if !chords.is_empty() {
            return chords
                .into_iter()
                .filter(|c| {
                    !c.symbol.trim().is_empty()
                        && c.start_beat.is_finite()
                        && c.start_beat >= 0.0
                        && c.duration_beats.is_finite()
                        && c.duration_beats > 0.0
                })
                .collect();
        }
    }
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        if let Some(sym) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            out.push(ChordEvent {
                symbol: sym.to_string(),
                start_beat: (idx * 2) as f32,
                duration_beats: 2.0,
                velocity: 70,
                channel: Some(1),
            });
        } else if let Some(obj) = item.as_object() {
            let Some(sym) = obj
                .get("symbol")
                .or_else(|| obj.get("chord"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let start_beat = obj
                .get("start_beat")
                .and_then(Value::as_f64)
                .map(|b| b as f32)
                .filter(|b| b.is_finite() && *b >= 0.0)
                .unwrap_or((idx * 2) as f32);
            let duration_beats = obj
                .get("duration_beats")
                .and_then(Value::as_f64)
                .map(|b| b as f32)
                .filter(|b| b.is_finite() && *b > 0.0)
                .unwrap_or(2.0);
            let velocity = obj
                .get("velocity")
                .and_then(Value::as_u64)
                .map(|v| v.clamp(1, 127) as u8)
                .unwrap_or(68);
            let channel = obj
                .get("channel")
                .and_then(Value::as_u64)
                .map(|c| c.min(15) as u8)
                .or(Some(1));
            out.push(ChordEvent {
                symbol: sym.to_string(),
                start_beat,
                duration_beats,
                velocity,
                channel,
            });
        }
    }
    out
}

fn populate_desktop_track_waveform_and_duration(track: &mut MusicTrack) {
    if track.melody_notes.is_empty() && track.chord_progression.is_empty() {
        track.duration_secs = track.duration_secs.max(6);
        return;
    }
    if !track.waveform_5bit.is_empty() && track.duration_secs >= 3 {
        return;
    }
    let synth_input = SynthTrackInput {
        track_id: track.track_id.clone(),
        title: track.title.clone(),
        bpm: track.bpm.clamp(30, 300),
        sample_rate: 44_100,
        channels: 1,
        duration_secs_hint: (track.duration_secs >= 3)
            .then_some(track.duration_secs.clamp(3, 16) as f32),
        instruments: track
            .instruments
            .iter()
            .map(|inst| SynthInstrument {
                channel: inst.channel,
                name: inst.name.clone(),
                waveform: map_desktop_synth_waveform(inst.waveform),
                gain: inst.gain,
                pan: inst.pan,
                adsr: None,
            })
            .collect(),
        melody_notes: track
            .melody_notes
            .iter()
            .map(|n| SynthNote {
                midi_note: n.midi_note,
                start_beat: n.start_beat,
                duration_beats: n.duration_beats,
                velocity: n.velocity,
                channel: n.channel,
            })
            .collect(),
        chord_progression: track
            .chord_progression
            .iter()
            .map(|c| SynthChord {
                symbol: c.symbol.clone(),
                start_beat: c.start_beat,
                duration_beats: c.duration_beats,
                velocity: c.velocity,
                channel: c.channel,
            })
            .collect(),
        lyrics: track
            .lyrics
            .iter()
            .map(|l| SynthLyricLine {
                timestamp_ms: l.timestamp_ms,
                text: l.text.clone(),
            })
            .collect(),
    };
    if let Ok(synth) = synthesize_music_track_wav(&synth_input) {
        if track.waveform_5bit.is_empty() {
            track.waveform_5bit = synth.waveform_5bit;
        }
        let synth_secs = u32::try_from(synth.duration_ms.saturating_add(999) / 1000)
            .unwrap_or(u32::MAX)
            .max(3);
        if track.duration_secs < 3 {
            track.duration_secs = synth_secs;
        }
    } else {
        track.duration_secs = track.duration_secs.max(6);
    }
}

fn build_desktop_create_music_request(
    args: &Value,
    caller: &PlatformImCaller,
) -> Result<CreateCreationRequest, String> {
    let title = s_arg(args, &["title"])
        .ok_or_else(|| "'title' is required for create_music".to_string())?
        .to_string();
    let subtitle = s_arg(args, &["subtitle"]).unwrap_or("").to_string();
    let summary = ensure_creation_summary(&title, s_arg(args, &["summary"]), CreationKind::Music);
    let artist = s_arg(args, &["artist", "author_display_name", "author"])
        .unwrap_or("Fabushi Artist")
        .to_string();
    let language = s_arg(args, &["language"])
        .map(ToString::to_string)
        .unwrap_or_else(|| detect_creation_language(&format!("{title} {summary}")));
    let bpm = i_arg(args, &["bpm"]).unwrap_or(108).clamp(30, 300) as u16;
    let requested_key = s_arg(args, &["musical_key", "key"]);
    let primary_genre = s_arg(args, &["primary_genre", "genre"])
        .unwrap_or("Electronic")
        .to_string();
    let album_title = s_arg(args, &["album_title", "album"])
        .map(ToString::to_string)
        .unwrap_or_else(|| title.clone());
    let release_year = i_arg(args, &["release_year", "year"])
        .and_then(|y| u16::try_from(y.clamp(1900, 2100)).ok())
        .unwrap_or_else(|| {
            Utc::now()
                .format("%Y")
                .to_string()
                .parse::<u16>()
                .unwrap_or(2026)
        });
    let mood_tags = parse_opt_string_vec(args, "mood_tags")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec!["Atmospheric".into(), "Original".into()]);
    let time_signature = s_arg(args, &["time_signature"]).unwrap_or("4/4").to_string();
    let top_level_lyrics = args
        .get("lyrics")
        .filter(|v| !v.is_null())
        .map(parse_lenient_lyrics_value)
        .unwrap_or_default();
    let base_salt = caller
        .user_id
        .unwrap_or(0)
        .wrapping_add(caller.bot_id.unwrap_or(0) as u64)
        .wrapping_add(47);

    let mut tracks: Vec<MusicTrack> = Vec::new();
    let mut resolved_album_key = requested_key.map(ToString::to_string);

    if let Some(tracks_val) = args.get("tracks").filter(|v| !v.is_null()) {
        let arr = tracks_val
            .as_array()
            .ok_or_else(|| "Invalid 'tracks': must be an array".to_string())?;
        for (idx, item) in arr.iter().enumerate() {
            let obj = item
                .as_object()
                .ok_or_else(|| format!("Invalid 'tracks[{idx}]': must be an object"))?;
            let track_id = obj
                .get("track_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("trk_{}", idx + 1));
            let track_number = obj
                .get("track_number")
                .and_then(Value::as_u64)
                .filter(|&n| n >= 1)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or((idx + 1) as u32);
            let track_title = obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    if arr.len() == 1 {
                        title.clone()
                    } else {
                        format!("{title} — Track {}", idx + 1)
                    }
                });
            let track_bpm = obj
                .get("bpm")
                .and_then(Value::as_i64)
                .map(|n| n.clamp(30, 300) as u16)
                .unwrap_or(bpm);
            let track_key_opt = obj
                .get("musical_key")
                .or_else(|| obj.get("key"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(requested_key);
            let mut duration_secs = obj
                .get("duration_secs")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0);
            let mut instruments = obj
                .get("instruments")
                .filter(|v| !v.is_null())
                .map(parse_lenient_instruments_value)
                .unwrap_or_default();
            let mut melody_notes = obj
                .get("melody_notes")
                .filter(|v| !v.is_null())
                .map(parse_lenient_melody_notes_value)
                .unwrap_or_default();
            let mut chord_progression = obj
                .get("chord_progression")
                .filter(|v| !v.is_null())
                .map(parse_lenient_chords_value)
                .unwrap_or_default();
            let mut lyrics = obj
                .get("lyrics")
                .filter(|v| !v.is_null())
                .map(parse_lenient_lyrics_value)
                .unwrap_or_default();
            if lyrics.is_empty() && idx == 0 && !top_level_lyrics.is_empty() {
                lyrics = top_level_lyrics.clone();
            }
            let audio_media_file_id = obj
                .get("audio_media_file_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let waveform_5bit: Vec<u8> = obj
                .get("waveform_5bit")
                .and_then(Value::as_array)
                .map(|wf| {
                    wf.iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                        .collect()
                })
                .unwrap_or_default();

            let track_key = if melody_notes.is_empty() && chord_progression.is_empty() {
                let (gen_key, gen_inst, gen_notes, gen_chords, gen_lyrics, gen_dur) =
                    synthesize_musical_arrangement(
                        &track_title,
                        &summary,
                        track_bpm,
                        track_key_opt,
                        &primary_genre,
                        &language,
                        base_salt.wrapping_add((idx as u64 + 1).wrapping_mul(131)),
                    );
                if instruments.is_empty() {
                    instruments = gen_inst;
                }
                melody_notes = gen_notes;
                chord_progression = gen_chords;
                if lyrics.is_empty() {
                    lyrics = gen_lyrics;
                }
                if duration_secs < 3 {
                    duration_secs = gen_dur;
                }
                gen_key
            } else {
                if instruments.is_empty() {
                    instruments = default_music_instruments_for_genre(&primary_genre);
                }
                track_key_opt.unwrap_or("C major").to_string()
            };

            if resolved_album_key.is_none() {
                resolved_album_key = Some(track_key.clone());
            }

            let mut track = MusicTrack {
                track_id,
                track_number,
                title: track_title,
                duration_secs,
                bpm: track_bpm,
                musical_key: track_key,
                instruments,
                melody_notes,
                chord_progression,
                lyrics,
                audio_media_file_id,
                waveform_5bit,
            };
            populate_desktop_track_waveform_and_duration(&mut track);
            tracks.push(track);
        }
    }

    if tracks.is_empty() {
        let (gen_key, instruments, melody_notes, chord_progression, gen_lyrics, duration_secs) =
            synthesize_musical_arrangement(
                &title,
                &summary,
                bpm,
                requested_key,
                &primary_genre,
                &language,
                base_salt,
            );
        if resolved_album_key.is_none() {
            resolved_album_key = Some(gen_key.clone());
        }
        let lyrics = if top_level_lyrics.is_empty() {
            gen_lyrics
        } else {
            top_level_lyrics
        };
        let mut track = MusicTrack {
            track_id: "trk_1".to_string(),
            track_number: 1,
            title: title.clone(),
            duration_secs,
            bpm,
            musical_key: gen_key,
            instruments,
            melody_notes,
            chord_progression,
            lyrics,
            audio_media_file_id: None,
            waveform_5bit: Vec::new(),
        };
        populate_desktop_track_waveform_and_duration(&mut track);
        tracks.push(track);
    }

    let musical_key = resolved_album_key.unwrap_or_else(|| "C major".to_string());
    let total_duration_secs = tracks
        .iter()
        .fold(0u32, |acc, t| acc.saturating_add(t.duration_secs));
    let cover = parse_creation_cover(args, CreationKind::Music)?;
    let mut genres = parse_opt_string_vec(args, "genres")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec![primary_genre.clone(), "Originals".into()]);
    genres.truncate(MAX_CREATION_GENRES);
    let mut tags = parse_opt_string_vec(args, "tags")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec!["music".into()]);
    tags.truncate(MAX_CREATION_TAGS);

    Ok(CreateCreationRequest {
        kind: CreationKind::Music,
        title,
        subtitle,
        summary,
        author_display_name: artist.clone(),
        language,
        genres,
        tags,
        cover,
        age_rating: "4+".to_string(),
        visibility: CreationVisibility::Private,
        creator_bot_user_id: caller.bot_id,
        creator_chat_id: caller.chat_id,
        payload: CreationPayload::Music(MusicPayload {
            artist,
            album_title,
            release_year,
            primary_genre,
            mood_tags,
            bpm,
            musical_key,
            time_signature,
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

    fn create_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.execute_desktop_shop_create(args, &caller).await })
    }

    fn update_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.execute_desktop_shop_update(args, &caller).await })
    }

    fn list_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.execute_desktop_shop_list(args, &caller).await })
    }

    fn delete_shop_goods<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.execute_desktop_shop_delete(args, &caller).await })
    }

    fn publish_code_scene<'a>(
        &'a self,
        args: &'a Value,
        caller: PlatformImCaller,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.execute_desktop_publish_code_scene(args, &caller).await })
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
    use gpui_telegram_proto::creations::validate_creation_for_review;

    fn dto_from_create_req(req: CreateCreationRequest) -> UserCreationDto {
        UserCreationDto {
            creation_id: "cr_test_1".to_string(),
            owner_user_id: 100_001,
            creator_bot_user_id: req.creator_bot_user_id,
            creator_chat_id: req.creator_chat_id,
            kind: req.kind,
            title: req.title,
            subtitle: req.subtitle,
            summary: req.summary,
            author_display_name: req.author_display_name,
            language: req.language,
            genres: req.genres,
            tags: req.tags,
            cover: req.cover,
            age_rating: req.age_rating,
            payload: req.payload,
            version: 1,
            cloud_revision: 1,
            review_status: CreationReviewStatus::Draft,
            visibility: req.visibility,
            has_live_published_version: false,
            published_version: None,
            rejection_reason: None,
            review_notes: None,
            submitted_at_ms: None,
            reviewed_at_ms: None,
            published_at_ms: None,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
            deleted_at_ms: None,
            rating_avg: 0.0,
            rating_count: 0,
            engagement_count: 0,
            save_or_install_count: 0,
            moderation_model: None,
            moderation_verdict: None,
        }
    }

    #[test]
    fn supported_desktop_im_tools_cover_im_creations_shop_and_community() {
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
            "fabushi_goods_create",
            "fabushi_goods_update",
            "fabushi_goods_list",
            "fabushi_goods_delete",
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
            &json!({
                "title": "Fabushi Guide",
                "summary": "A practical guide to local-first Fabushi bots.",
                "tags": ["rust", "agents"]
            }),
            &caller,
        )
        .expect("book req");
        assert_eq!(book.kind, CreationKind::Book);
        assert_eq!(book.creator_bot_user_id, Some(600_001));
        match &book.payload {
            CreationPayload::Book(p) => {
                assert!(p.chapters.len() >= 2);
                assert!(p.word_count >= 50);
                assert!(p.estimated_read_mins >= 1);
                assert!(count_book_readable_chars(&p.chapters) >= MIN_BOOK_READABLE_CHARS);
            }
            other => panic!("expected Book payload, got {other:?}"),
        }
        validate_creation_for_review(&dto_from_create_req(book))
            .expect("synthesized default book must pass review validation");

        let music = build_desktop_create_music_request(
            &json!({
                "title": "Midnight Pulse",
                "bpm": 120,
                "album_title": "Neon Horizons",
                "release_year": 2025,
                "primary_genre": "Synthwave",
                "mood_tags": ["Dreamy", "Driving"],
                "artist": "Fabushi Synth",
                "cover_image_url": "https://cdn.example.com/covers/midnight.png"
            }),
            &caller,
        )
        .expect("music req");
        assert_eq!(music.kind, CreationKind::Music);
        assert_eq!(
            music.cover.thumbnail_data_url.as_deref(),
            Some("https://cdn.example.com/covers/midnight.png")
        );
        match &music.payload {
            CreationPayload::Music(p) => {
                assert_eq!(p.bpm, 120);
                assert_eq!(p.artist, "Fabushi Synth");
                assert_eq!(p.album_title, "Neon Horizons");
                assert_eq!(p.release_year, 2025);
                assert_eq!(p.primary_genre, "Synthwave");
                assert_eq!(p.mood_tags, vec!["Dreamy", "Driving"]);
                assert_eq!(p.tracks.len(), 1);
                let t = &p.tracks[0];
                assert!(!t.instruments.is_empty());
                assert!(!t.melody_notes.is_empty());
                assert!(!t.chord_progression.is_empty());
                assert!(!t.waveform_5bit.is_empty());
                assert!(t.duration_secs >= 3);
                assert_eq!(p.total_duration_secs, t.duration_secs);
            }
            other => panic!("expected Music payload, got {other:?}"),
        }
        validate_creation_for_review(&dto_from_create_req(music))
            .expect("synthesized music must pass review validation");

        let game = build_desktop_create_game_request(
            &json!({ "title": "Trivia Quest" }),
            &caller,
        )
        .expect("game req");
        assert_eq!(game.kind, CreationKind::Game);
        assert!(matches!(game.payload, CreationPayload::Game(_)));
    }

    #[test]
    fn desktop_create_book_preserves_paragraphs_and_content_and_enriches_sparse_chapters() {
        let caller = PlatformImCaller {
            user_id: Some(100_001),
            chat_id: Some(500),
            bot_id: None,
            bound_agent_id: None,
            session_id: "s-book".to_string(),
        };

        let req = build_desktop_create_book_request(
            &json!({
                "title": "星河漫记",
                "author": "林晚",
                "chapters": [
                    {
                        "chapter_id": "ch_custom_1",
                        "chapter_number": 1,
                        "title": "第一章：启航",
                        "paragraphs": [
                            "夜幕低垂，远方星港的航标灯在薄雾里逐一点亮，飞船的引擎发出低沉而平稳的轰鸣。",
                            "船长合上手中的星图日志，望着舷窗外缓缓旋转的淡蓝色星云，决定沿着古老航道驶向未知星域。"
                        ]
                    },
                    {
                        "title": "第二章：回声",
                        "content": "深空频道突然传回一段清晰的脉冲信号。\n\n船员们围在全息终端前，逐行破译来自百年前观测站的珍贵记录。"
                    }
                ]
            }),
            &caller,
        )
        .expect("book with paragraphs + content");

        let CreationPayload::Book(book) = &req.payload else {
            panic!("expected Book payload");
        };
        assert_eq!(book.chapters.len(), 2);
        let ch1_texts: Vec<&str> = book.chapters[0].pages[0]
            .blocks
            .iter()
            .filter_map(|b| match b {
                BookRichBlock::Paragraph { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ch1_texts.len(), 2);
        assert!(ch1_texts[0].contains("星港的航标灯"));
        assert!(ch1_texts[1].contains("古老航道"));

        let ch2_texts: Vec<&str> = book.chapters[1].pages[0]
            .blocks
            .iter()
            .filter_map(|b| match b {
                BookRichBlock::Paragraph { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ch2_texts.len(), 2);
        assert!(ch2_texts[0].contains("脉冲信号"));
        assert!(ch2_texts[1].contains("百年前观测站"));
        assert!(book.word_count >= 90);
        validate_creation_for_review(&dto_from_create_req(req))
            .expect("book with paragraphs & content must pass review validation");

        // Sparse chapter must be enriched to cleanly exceed MIN_BOOK_READABLE_CHARS = 50.
        let sparse = build_desktop_create_book_request(
            &json!({
                "title": "微光",
                "chapters": [{ "title": "序", "content": "短句。" }]
            }),
            &caller,
        )
        .expect("sparse book");
        let CreationPayload::Book(ref sparse_payload) = sparse.payload else {
            panic!("expected Book payload");
        };
        assert!(count_book_readable_chars(&sparse_payload.chapters) >= MIN_BOOK_READABLE_CHARS);
        validate_creation_for_review(&dto_from_create_req(sparse))
            .expect("enriched sparse book must pass review validation");
    }

    #[test]
    fn desktop_create_music_parses_lenient_tracks_and_synthesizes_playable_notes() {
        let caller = PlatformImCaller {
            user_id: Some(100_001),
            chat_id: Some(500),
            bot_id: Some(600_001),
            bound_agent_id: None,
            session_id: "s-music".to_string(),
        };

        let req = build_desktop_create_music_request(
            &json!({
                "title": "雨夜微风",
                "artist": "Fabushi Band",
                "album_title": "城市夜景 EP",
                "release_year": 2026,
                "primary_genre": "Lo-Fi",
                "mood_tags": ["Chill", "Rainy"],
                "bpm": 92,
                "musical_key": "A minor",
                "cover_image_url": "/api/v1/media/med_cover_01",
                "tracks": [
                    { "title": "第一幕：雨滴", "lyrics": ["细雨敲打玻璃窗", "路灯倒映着远方"] },
                    { "title": "第二幕：晴晓", "bpm": 104 }
                ]
            }),
            &caller,
        )
        .expect("lenient tracks must parse cleanly");

        assert_eq!(req.cover.media_file_id.as_deref(), Some("med_cover_01"));
        let CreationPayload::Music(ref payload) = req.payload else {
            panic!("expected Music payload");
        };
        assert_eq!(payload.tracks.len(), 2);
        assert_eq!(payload.tracks[0].track_id, "trk_1");
        assert_eq!(payload.tracks[0].track_number, 1);
        assert_eq!(payload.tracks[0].lyrics.len(), 2);
        assert_eq!(payload.tracks[0].lyrics[0].text, "细雨敲打玻璃窗");
        assert_eq!(payload.tracks[1].track_id, "trk_2");
        assert_eq!(payload.tracks[1].bpm, 104);
        for track in &payload.tracks {
            assert!(!track.instruments.is_empty());
            assert!(!track.melody_notes.is_empty());
            assert!(!track.chord_progression.is_empty());
            assert!(!track.waveform_5bit.is_empty());
            assert!(track.duration_secs >= 3);
        }
        assert_eq!(
            payload.total_duration_secs,
            payload.tracks[0].duration_secs + payload.tracks[1].duration_secs
        );
        validate_creation_for_review(&dto_from_create_req(req))
            .expect("lenient multi-track music must pass review validation");

        // SSRF cover_image_url must be rejected fail-closed.
        let ssrf = build_desktop_create_music_request(
            &json!({
                "title": "Bad Cover",
                "cover_image_url": "http://127.0.0.1/secret.png"
            }),
            &caller,
        );
        assert!(ssrf.is_err(), "SSRF cover_image_url must be rejected");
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
                .execute_im_tool("list_members", &json!({ "chat_id": 10 }), caller.clone())
                .await
                .expect_err("unauthenticated call must fail with actionable sign-in error");
            assert!(
                err.contains("Sign in required"),
                "expected sign-in error, got: {err}"
            );

            // Shop goods trait methods validate args and require active session token.
            let bad_ssrf = bridge
                .create_shop_goods(
                    &json!({
                        "title": "Test Item",
                        "price_yuan": "19.90",
                        "cover_image_url": "http://169.254.169.254/latest/meta-data/"
                    }),
                    caller.clone(),
                )
                .await
                .expect_err("SSRF image URL must be rejected before HTTP call");
            assert!(bad_ssrf.contains("rejected"), "got: {bad_ssrf}");

            let shop_unauth = bridge
                .create_shop_goods(
                    &json!({ "title": "Coffee Beans", "price_yuan": "38.00", "stock": 5 }),
                    caller.clone(),
                )
                .await
                .expect_err("unauthenticated shop create must fail");
            assert!(
                shop_unauth.contains("Sign in required"),
                "expected sign-in error, got: {shop_unauth}"
            );

            let list_unauth = bridge
                .list_shop_goods(&json!({ "status": "on_sale" }), caller)
                .await
                .expect_err("unauthenticated shop list must fail");
            assert!(
                list_unauth.contains("Sign in required"),
                "expected sign-in error, got: {list_unauth}"
            );
        });
    }
}
