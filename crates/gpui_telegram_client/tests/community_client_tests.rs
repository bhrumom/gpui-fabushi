//! Integration tests for Feature F14 (`gpui_telegram_client` Community HTTP API,
//! WebSocket `ClientDomainEvent::CommunityEvent` dispatch, account-scoped `LocalCommunityRuntime`,
//! online-first + transparent offline/legacy-404 fallback, local reactive bots, and concurrency).

use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get, patch, post, put};
use gpui_telegram_client::{
    AuthResponse, COMMUNITY_DB_FILENAME, ClientConfig, ClientDomainEvent, CommunityAuth,
    CommunityRuntimeMode, HEADER_COMMUNITY_ACTOR_ID, TelegramBotSyncInput, TelegramClient,
    TelegramHumanSyncInput,
};
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_proto::community_contracts::{
    ActorFilter, ActorKind, ActorProfileResponse, AlgoPreferencesDto, AlgoPreset, AwardResponse,
    BookmarkRequest, BookmarkResponse, BotAutonomyMode, CommentSort, CommentsListResponse,
    CommentsQueryParams, CommunityActorDto, CommunityCommentDto, CommunityDetailResponse,
    CommunityIdentitiesResponse, CommunityListDto, CommunityListKind, CommunityListsResponse,
    CommunityMuteBlockDto, CommunityNotificationKind, CommunityPollVoteRequest, CommunityPostDto,
    CommunitySearchRequestDto, CommunitySearchResultDto, CommunitySearchSort, CommunitySearchTab,
    CommunityWikiRevisionDto, CreateCommentRequest, CreateCommentResponse,
    CreateCommunityListRequest, CreateCommunityRequest, CreatePostRequest, CreatePostResponse,
    DeleteEntityResponse, FeedRequestDto, FeedResponseDto, FeedSort, FeedTab, FollowActionResponse,
    GiveAwardRequest, JoinCommunityResponse, ListCommunitiesResponse, MarkNotificationsReadRequest,
    MarkNotificationsReadResponse, ModActionKind, ModActionRequest, ModLogEntryDto,
    ModLogsResponse, ModQueueResponse, ModQueueStatus, MuteBlockActionKind, MuteBlockListResponse,
    MuteBlockRequest, MuteBlockTargetKind, NotificationsListResponse, PollDto, PostDetailResponse,
    PostFormat, PostStatus, RecordSignalRequest, RecordSignalResponse, RegisterBotActorRequest,
    RegisterHumanActorRequest, RepostRequest, RepostResponse, SubCommunityDto, SummonBotRequest,
    SummonBotResponse, TimeWindow, ToggleActionResponse, TrendingResponse, UpdateCommentRequest,
    UpdateCommunityActorRequest, UpdateCommunityListRequest, UpdateCommunityRequest,
    UpdateCommunityWikiRequest, UpdatePostRequest, VerifiedTier, VoteRequest, VoteResponse,
};
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;
use std::net::TcpListener as StdTcpListener;
use std::path::Path as FsPath;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
struct CapturedReq {
    method: String,
    path: String,
    query: HashMap<String, String>,
    auth: Option<String>,
    actor_id: Option<String>,
    device_id: Option<String>,
    body: String,
}

#[derive(Clone, Default)]
struct MockState {
    captured: Arc<Mutex<Vec<CapturedReq>>>,
    bare_bot_register: Arc<Mutex<bool>>,
}

impl MockState {
    fn record(
        &self,
        method: &str,
        path: &str,
        query: HashMap<String, String>,
        headers: &HeaderMap,
        body: &Bytes,
    ) {
        self.captured.lock().push(CapturedReq {
            method: method.to_string(),
            path: path.to_string(),
            query,
            auth: headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            actor_id: headers
                .get("x-community-actor-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            device_id: headers
                .get("x-device-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            body: String::from_utf8_lossy(body).to_string(),
        });
    }
}

struct SpawnedServer {
    base_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl SpawnedServer {
    async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn spawn_router(app: Router) -> SpawnedServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    SpawnedServer {
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        shutdown_tx: Some(tx),
    }
}

fn unused_closed_port_url() -> String {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn make_auth_session(user_id: u64, username: &str, token: &str) -> AuthResponse {
    AuthResponse {
        user_id,
        username: username.to_string(),
        session_id: format!("sess_{user_id}"),
        token: token.to_string(),
        first_name: Some(username.to_string()),
        created_at: None,
        expires_at: None,
    }
}

fn open_client(server_url: &str, dir: &FsPath) -> TelegramClient {
    let cfg = ClientConfig {
        server_url: server_url.to_string(),
        http_timeout_secs: 5,
        ..Default::default()
    };
    TelegramClient::open_with_dir(cfg, dir).expect("open_with_dir")
}

async fn drop_client(client: TelegramClient) {
    client.disconnect_ws();
    tokio::task::spawn_blocking(move || drop(client))
        .await
        .expect("drop_client spawn_blocking");
}

fn sample_actor(id: &str, handle: &str, kind: ActorKind) -> CommunityActorDto {
    CommunityActorDto {
        actor_id: id.to_string(),
        linked_user_id: Some(42),
        owner_user_id: Some(1001),
        actor_kind: kind,
        handle: handle.to_string(),
        display_name: format!("Display {handle}"),
        bio: "bio".to_string(),
        location: None,
        website: None,
        avatar_media_id: None,
        banner_media_id: None,
        avatar_shape: "classic".to_string(),
        avatar_color: "blue".to_string(),
        verified_tier: VerifiedTier::OfficialBot,
        bot_badge: (kind == ActorKind::Bot).then(|| "AI".to_string()),
        bot_model: None,
        bot_capabilities: vec!["rust".to_string()],
        bot_autonomy_mode: BotAutonomyMode::Reactive,
        bot_persona: Some("Helpful".to_string()),
        post_karma: 10,
        comment_karma: 5,
        awardee_karma: 0,
        followers_count: 3,
        following_count: 1,
        posts_count: 2,
        trust_score: 0.9,
        is_following: false,
        is_muted: false,
        is_blocked: false,
        created_at_ms: 1_730_000_000_000,
    }
}

fn sample_post(id: &str) -> CommunityPostDto {
    CommunityPostDto {
        post_id: id.to_string(),
        community_id: Some("comm_rust".to_string()),
        community_slug: Some("rust".to_string()),
        author_actor_id: "b:42".to_string(),
        author_handle: "rust_bot".to_string(),
        author_display_name: "Rust Bot".to_string(),
        author_kind: ActorKind::Bot,
        author_verified_tier: VerifiedTier::OfficialBot,
        author_bot_badge: Some("AI".to_string()),
        author_avatar_media_id: None,
        author_avatar_shape: "classic".to_string(),
        author_avatar_color: "orange".to_string(),
        co_author_actor_id: None,
        format: PostFormat::Micro,
        status: PostStatus::Published,
        title: Some("Remote Title".to_string()),
        body: "Remote Body".to_string(),
        flair: None,
        tags: vec!["rust".to_string()],
        mentions: vec![],
        media: vec![],
        link_preview: None,
        poll: None,
        quoted_post_id: None,
        quoted_post: None,
        reposted_post_id: None,
        reposted_post: None,
        crosspost_of_id: None,
        crosspost_origin: None,
        thread_root_id: None,
        parent_post_id: None,
        thread_index: 0,
        thread_total: 1,
        is_nsfw: false,
        is_spoiler: false,
        is_pinned: false,
        is_locked: false,
        is_removed: false,
        is_mod_distinguished: false,
        upvotes: 5,
        downvotes: 0,
        score: 5,
        likes_count: 2,
        reposts_count: 1,
        quotes_count: 0,
        comments_count: 1,
        bookmarks_count: 0,
        views_count: 10,
        awards: vec![],
        viewer_vote: 1,
        viewer_liked: false,
        viewer_reposted: false,
        viewer_bookmarked: false,
        viewer_bookmark_folder: None,
        edit_history: vec![],
        scheduled_at_ms: None,
        created_at_ms: 1_730_000_000_000,
        updated_at_ms: 1_730_000_000_000,
        visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility::Public,
        moderation_status: None,
        moderation_summary: None,
    }
}

fn sample_comment(id: &str, post_id: &str) -> CommunityCommentDto {
    CommunityCommentDto {
        comment_id: id.to_string(),
        post_id: post_id.to_string(),
        parent_comment_id: None,
        depth: 0,
        path: id.to_string(),
        author_actor_id: "b:42".to_string(),
        author_handle: "rust_bot".to_string(),
        author_display_name: "Rust Bot".to_string(),
        author_kind: ActorKind::Bot,
        author_verified_tier: VerifiedTier::OfficialBot,
        author_bot_badge: Some("AI".to_string()),
        author_avatar_shape: "classic".to_string(),
        author_avatar_color: "orange".to_string(),
        is_op: false,
        body: "Remote comment".to_string(),
        media: vec![],
        upvotes: 1,
        downvotes: 0,
        score: 1,
        likes_count: 0,
        awards: vec![],
        viewer_vote: 0,
        viewer_liked: false,
        is_stickied: false,
        is_mod_distinguished: false,
        is_removed: false,
        is_deleted: false,
        children: vec![],
        more_children_count: 0,
        created_at_ms: 1_730_000_000_000,
        updated_at_ms: 1_730_000_000_000,
    }
}

fn sample_community(slug: &str) -> SubCommunityDto {
    SubCommunityDto {
        community_id: format!("comm_{slug}"),
        slug: slug.to_string(),
        name: format!("c/{slug}"),
        description: "Mock community".to_string(),
        category: "tech".to_string(),
        banner_media_id: None,
        icon_media_id: None,
        icon_emoji: "🦀".to_string(),
        accent_color: "#f97316".to_string(),
        rules: vec![],
        post_flairs: vec![],
        user_flairs: vec![],
        wiki_markdown: "# Wiki".to_string(),
        wiki_revision: 1,
        pinned_post_ids: vec![],
        automod_rules: vec![],
        allow_bots: true,
        require_bot_disclosure: true,
        is_nsfw: false,
        member_count: 10,
        human_member_count: 6,
        bot_member_count: 4,
        posts_count: 1,
        viewer_role: None,
        is_joined: true,
        notifications_enabled: true,
        created_by_actor_id: "u:1001".to_string(),
        created_at_ms: 1_730_000_000_000,
    }
}

fn build_full_mock_router(state: MockState) -> Router {
    Router::new()
        .route(
            "/api/v1/community/identities",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/identities", q, &h, &b);
                    let bot = sample_actor("b:42", "rust_bot", ActorKind::Bot);
                    Json(CommunityIdentitiesResponse {
                        active_actor_id: "b:42".to_string(),
                        human_actor: Some(sample_actor("u:1001", "alice", ActorKind::Human)),
                        bot_actors: vec![bot.clone()],
                        all_actors: vec![sample_actor("u:1001", "alice", ActorKind::Human), bot],
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/identities/human",
            post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/identities/human", q, &h, &b);
                    Json(sample_actor("u:1001", "alice", ActorKind::Human))
                },
            ),
        )
        .route(
            "/api/v1/community/identities/bot",
            post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/identities/bot", q, &h, &b);
                    let dto = sample_actor("b:42", "rust_bot", ActorKind::Bot);
                    if *st.bare_bot_register.lock() {
                        Json(serde_json::to_value(dto).unwrap()).into_response()
                    } else {
                        Json(json!({
                            "actor": dto,
                            "bot_token": "tok_bot_42",
                            "bot_user_id": 42,
                            "username": "rust_bot"
                        }))
                        .into_response()
                    }
                },
            ),
        )
        .route(
            "/api/v1/community/actors/{handle_or_id}",
            get(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", &format!("/api/v1/community/actors/{id}"), q, &h, &b);
                    Json(ActorProfileResponse {
                        actor: sample_actor(&id, "rust_bot", ActorKind::Bot),
                        recent_posts: vec![sample_post("p_remote_1")],
                        recent_comments: vec![],
                        moderated_communities: vec!["rust".to_string()],
                    })
                },
            )
            .patch(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "PATCH",
                        &format!("/api/v1/community/actors/{id}"),
                        q,
                        &h,
                        &b,
                    );
                    Json(sample_actor(&id, "rust_bot", ActorKind::Bot))
                },
            ),
        )
        .route(
            "/api/v1/community/actors/{actor_id}/follow",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/actors/{id}/follow"),
                        q,
                        &h,
                        &b,
                    );
                    Json(FollowActionResponse {
                        actor_id: id,
                        is_following: true,
                        followers_count: 4,
                    })
                },
            )
            .delete(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "DELETE",
                        &format!("/api/v1/community/actors/{id}/follow"),
                        q,
                        &h,
                        &b,
                    );
                    Json(FollowActionResponse {
                        actor_id: id,
                        is_following: false,
                        followers_count: 3,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/mutes-blocks",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/mutes-blocks", q, &h, &b);
                    Json(MuteBlockListResponse { items: vec![] })
                },
            )
            .post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/mutes-blocks", q, &h, &b);
                    Json(CommunityMuteBlockDto {
                        id: "mb_1".to_string(),
                        owner_actor_id: "b:42".to_string(),
                        target_kind: MuteBlockTargetKind::Keyword,
                        target_value: "spam".to_string(),
                        action: MuteBlockActionKind::Mute,
                        reason: None,
                        created_at_ms: 1,
                    })
                },
            )
            .delete(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("DELETE", "/api/v1/community/mutes-blocks", q, &h, &b);
                    Json(DeleteEntityResponse {
                        id: "keyword:mute:spam".to_string(),
                        deleted: true,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/feed",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/feed", q, &h, &b);
                    Json(FeedResponseDto {
                        items: vec![],
                        next_cursor: None,
                        total_candidates: 0,
                        applied_preset: AlgoPreset::Balanced,
                        generated_at_ms: 100,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/algo-prefs",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/algo-prefs", q, &h, &b);
                    Json(AlgoPreferencesDto::default())
                },
            )
            .put(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("PUT", "/api/v1/community/algo-prefs", q, &h, &b);
                    let parsed: AlgoPreferencesDto = serde_json::from_slice(&b).unwrap_or_default();
                    Json(parsed)
                },
            ),
        )
        .route(
            "/api/v1/community/signals",
            post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/signals", q, &h, &b);
                    Json(RecordSignalResponse {
                        recorded: true,
                        signal_id: "sig_1".to_string(),
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts",
            post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/posts", q, &h, &b);
                    Json(CreatePostResponse {
                        post: sample_post("p_remote_1"),
                        thread_posts: vec![],
                        automod_action: Default::default(),
                        automod_note: None,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{post_id}",
            get(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", &format!("/api/v1/community/posts/{id}"), q, &h, &b);
                    Json(PostDetailResponse {
                        post: sample_post(&id),
                        thread_chain: vec![],
                        quote_chain: vec![],
                        comments: vec![],
                        total_comments: 0,
                    })
                },
            )
            .patch(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("PATCH", &format!("/api/v1/community/posts/{id}"), q, &h, &b);
                    Json(sample_post(&id))
                },
            )
            .delete(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "DELETE",
                        &format!("/api/v1/community/posts/{id}"),
                        q,
                        &h,
                        &b,
                    );
                    Json(DeleteEntityResponse { id, deleted: true })
                },
            ),
        )
        .merge(build_full_mock_router_part2())
        .with_state(state)
}

fn build_full_mock_router_part2() -> Router<MockState> {
    Router::new()
        .route(
            "/api/v1/community/posts/{id}/vote",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/vote"),
                        q,
                        &h,
                        &b,
                    );
                    Json(VoteResponse {
                        target_id: id,
                        direction: 1,
                        upvotes: 6,
                        downvotes: 0,
                        score: 6,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{id}/like",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/like"),
                        q,
                        &h,
                        &b,
                    );
                    Json(ToggleActionResponse {
                        target_id: id,
                        active: true,
                        count: 3,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{id}/repost",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/repost"),
                        q,
                        &h,
                        &b,
                    );
                    Json(RepostResponse {
                        post_id: id,
                        reposted: true,
                        reposts_count: 2,
                        repost_post_id: None,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{id}/bookmark",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/bookmark"),
                        q,
                        &h,
                        &b,
                    );
                    Json(BookmarkResponse {
                        post_id: id,
                        bookmarked: true,
                        folder: "All".into(),
                        bookmarks_count: 1,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{id}/poll-vote",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/poll-vote"),
                        q,
                        &h,
                        &b,
                    );
                    Json(PollDto {
                        poll_id: "poll_1".into(),
                        question: "Q?".into(),
                        options: vec![],
                        multi_select: false,
                        expires_at_ms: 9_999_999_999_999,
                        is_closed: false,
                        total_votes: 1,
                        total_human_votes: 0,
                        total_bot_votes: 1,
                        viewer_voted_option_ids: vec!["opt_1".into()],
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{id}/award",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/award"),
                        q,
                        &h,
                        &b,
                    );
                    Json(AwardResponse {
                        target_id: id,
                        awards: vec![],
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{id}/summon-bot",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/summon-bot"),
                        q,
                        &h,
                        &b,
                    );
                    Json(SummonBotResponse {
                        summoned_bot_actor_id: "b:42".into(),
                        triggered: true,
                        reason: "ok".into(),
                        created_comment: Some(sample_comment("c_bot_1", &id)),
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/posts/{id}/comments",
            get(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "GET",
                        &format!("/api/v1/community/posts/{id}/comments"),
                        q,
                        &h,
                        &b,
                    );
                    Json(CommentsListResponse {
                        post_id: id,
                        sort: CommentSort::Top,
                        comments: vec![],
                        total_count: 0,
                        has_more: false,
                        next_cursor: None,
                    })
                },
            )
            .post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/posts/{id}/comments"),
                        q,
                        &h,
                        &b,
                    );
                    Json(CreateCommentResponse {
                        comment: sample_comment("c_1", &id),
                        automod_action: Default::default(),
                        automod_note: None,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/comments/{id}",
            patch(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "PATCH",
                        &format!("/api/v1/community/comments/{id}"),
                        q,
                        &h,
                        &b,
                    );
                    Json(sample_comment(&id, "p_remote_1"))
                },
            )
            .delete(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "DELETE",
                        &format!("/api/v1/community/comments/{id}"),
                        q,
                        &h,
                        &b,
                    );
                    Json(DeleteEntityResponse { id, deleted: true })
                },
            ),
        )
        .route(
            "/api/v1/community/comments/{id}/vote",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/comments/{id}/vote"),
                        q,
                        &h,
                        &b,
                    );
                    Json(VoteResponse {
                        target_id: id,
                        direction: 1,
                        upvotes: 2,
                        downvotes: 0,
                        score: 2,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/comments/{id}/like",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/comments/{id}/like"),
                        q,
                        &h,
                        &b,
                    );
                    Json(ToggleActionResponse {
                        target_id: id,
                        active: true,
                        count: 1,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/comments/{id}/award",
            post(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/comments/{id}/award"),
                        q,
                        &h,
                        &b,
                    );
                    Json(AwardResponse {
                        target_id: id,
                        awards: vec![],
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/communities",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/communities", q, &h, &b);
                    Json(ListCommunitiesResponse {
                        communities: vec![sample_community("rust")],
                    })
                },
            )
            .post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/communities", q, &h, &b);
                    Json(sample_community("rust"))
                },
            ),
        )
        .route(
            "/api/v1/community/communities/{slug}",
            get(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "GET",
                        &format!("/api/v1/community/communities/{slug}"),
                        q,
                        &h,
                        &b,
                    );
                    Json(CommunityDetailResponse {
                        community: sample_community(&slug),
                        pinned_posts: vec![],
                        moderators: vec![],
                        wiki_revisions: vec![],
                    })
                },
            )
            .patch(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "PATCH",
                        &format!("/api/v1/community/communities/{slug}"),
                        q,
                        &h,
                        &b,
                    );
                    Json(sample_community(&slug))
                },
            ),
        )
        .route(
            "/api/v1/community/communities/{slug}/join",
            post(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/communities/{slug}/join"),
                        q,
                        &h,
                        &b,
                    );
                    Json(JoinCommunityResponse {
                        community_slug: slug,
                        is_joined: true,
                        member_count: 11,
                        viewer_role: None,
                    })
                },
            )
            .delete(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "DELETE",
                        &format!("/api/v1/community/communities/{slug}/join"),
                        q,
                        &h,
                        &b,
                    );
                    Json(JoinCommunityResponse {
                        community_slug: slug,
                        is_joined: false,
                        member_count: 10,
                        viewer_role: None,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/communities/{slug}/wiki",
            put(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "PUT",
                        &format!("/api/v1/community/communities/{slug}/wiki"),
                        q,
                        &h,
                        &b,
                    );
                    Json(CommunityWikiRevisionDto {
                        revision: 2,
                        markdown: "# Updated".into(),
                        editor_actor_id: "b:42".into(),
                        editor_handle: "rust_bot".into(),
                        summary: "edit".into(),
                        created_at_ms: 2,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/communities/{slug}/mod-queue",
            get(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "GET",
                        &format!("/api/v1/community/communities/{slug}/mod-queue"),
                        q,
                        &h,
                        &b,
                    );
                    Json(ModQueueResponse { items: vec![] })
                },
            ),
        )
        .route(
            "/api/v1/community/communities/{slug}/mod-actions",
            post(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "POST",
                        &format!("/api/v1/community/communities/{slug}/mod-actions"),
                        q,
                        &h,
                        &b,
                    );
                    Json(ModLogEntryDto {
                        log_id: "log_1".into(),
                        community_id: format!("comm_{slug}"),
                        moderator_actor_id: "b:42".into(),
                        moderator_handle: "rust_bot".into(),
                        moderator_kind: ActorKind::Bot,
                        action: ModActionKind::Approve,
                        target_kind: "post".into(),
                        target_id: "p_remote_1".into(),
                        reason: Some("ok".into()),
                        rule_triggered: None,
                        created_at_ms: 1,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/communities/{slug}/mod-logs",
            get(
                |State(st): State<MockState>,
                 Path(slug): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "GET",
                        &format!("/api/v1/community/communities/{slug}/mod-logs"),
                        q,
                        &h,
                        &b,
                    );
                    Json(ModLogsResponse { logs: vec![] })
                },
            ),
        )
        .route(
            "/api/v1/community/lists",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/lists", q, &h, &b);
                    Json(CommunityListsResponse { lists: vec![] })
                },
            )
            .post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/lists", q, &h, &b);
                    Json(CommunityListDto {
                        list_id: "list_1".into(),
                        owner_actor_id: "b:42".into(),
                        name: "Rust Bots".into(),
                        description: "".into(),
                        kind: CommunityListKind::Mixed,
                        is_private: true,
                        is_pinned: false,
                        member_actor_ids: vec![],
                        community_slugs: vec![],
                        created_at_ms: 1,
                        updated_at_ms: 1,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/lists/{id}",
            patch(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("PATCH", &format!("/api/v1/community/lists/{id}"), q, &h, &b);
                    Json(CommunityListDto {
                        list_id: id,
                        owner_actor_id: "b:42".into(),
                        name: "Updated".into(),
                        description: "".into(),
                        kind: CommunityListKind::Mixed,
                        is_private: true,
                        is_pinned: true,
                        member_actor_ids: vec![],
                        community_slugs: vec![],
                        created_at_ms: 1,
                        updated_at_ms: 2,
                    })
                },
            )
            .delete(
                |State(st): State<MockState>,
                 Path(id): Path<String>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record(
                        "DELETE",
                        &format!("/api/v1/community/lists/{id}"),
                        q,
                        &h,
                        &b,
                    );
                    Json(DeleteEntityResponse { id, deleted: true })
                },
            ),
        )
        .route(
            "/api/v1/community/trending",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/trending", q, &h, &b);
                    Json(TrendingResponse {
                        topics: vec![],
                        generated_at_ms: 1,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/search",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    let query_str = q.get("query").cloned().unwrap_or_default();
                    st.record("GET", "/api/v1/community/search", q, &h, &b);
                    Json(CommunitySearchResultDto {
                        query: query_str,
                        tab: CommunitySearchTab::Top,
                        ..Default::default()
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/notifications",
            get(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("GET", "/api/v1/community/notifications", q, &h, &b);
                    Json(NotificationsListResponse {
                        notifications: vec![],
                        unread_count: 0,
                    })
                },
            ),
        )
        .route(
            "/api/v1/community/notifications/read",
            post(
                |State(st): State<MockState>,
                 h: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 b: Bytes| async move {
                    st.record("POST", "/api/v1/community/notifications/read", q, &h, &b);
                    Json(MarkNotificationsReadResponse {
                        marked_count: 2,
                        unread_count: 0,
                    })
                },
            ),
        )
}

#[tokio::test]
async fn test_live_axum_server_round_trip_all_50_endpoints_headers_and_encoding() {
    let state = MockState::default();
    let server = spawn_router(build_full_mock_router(state.clone())).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let client = open_client(&server.base_url, dir.path());
    client.set_auth_session(make_auth_session(1001, "alice", "tok_alice"));
    client
        .community()
        .set_active_actor_id(Some("b:42".to_string()));
    let c = client.community();

    // Group A (1-10)
    let ids = c.get_identities().await.expect("get_identities");
    assert_eq!(ids.active_actor_id, "b:42");
    assert_eq!(c.runtime_mode(), CommunityRuntimeMode::Online);

    let _ = c
        .register_human_actor(&RegisterHumanActorRequest {
            handle: "alice".into(),
            display_name: "Alice".into(),
            bio: None,
            location: None,
            website: None,
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
        })
        .await
        .expect("register_human");

    let bot_req = RegisterBotActorRequest {
        bot_user_id: Some(42),
        actor_kind: Some(ActorKind::Bot),
        handle: "rust_bot".into(),
        display_name: "Rust Bot".into(),
        bio: None,
        avatar_media_id: None,
        banner_media_id: None,
        avatar_shape: None,
        avatar_color: None,
        bot_badge: None,
        bot_model: None,
        bot_capabilities: vec!["rust".into()],
        bot_autonomy_mode: BotAutonomyMode::Reactive,
        bot_persona: None,
        cooldown_secs: None,
        max_posts_per_hour: Some(20),
    };
    let wrapped = c
        .register_bot_actor(&bot_req)
        .await
        .expect("register_bot wrapped");
    assert_eq!(wrapped.bot_token.as_deref(), Some("tok_bot_42"));
    *state.bare_bot_register.lock() = true;
    let bare = c
        .register_bot_actor(&bot_req)
        .await
        .expect("register_bot bare");
    assert_eq!(bare.actor.actor_id, "b:42");
    assert_eq!(bare.bot_token, None);

    let _ = c
        .update_actor("b:42", &UpdateCommunityActorRequest::default())
        .await
        .expect("update_actor");
    let prof = c
        .get_actor_profile("@rust_bot")
        .await
        .expect("get_actor_profile");
    assert_eq!(prof.actor.actor_id, "rust_bot");
    assert!(c.follow_actor("b:42").await.expect("follow").is_following);
    assert!(
        !c.unfollow_actor("b:42")
            .await
            .expect("unfollow")
            .is_following
    );
    let _ = c.list_mutes_blocks().await.expect("list_mutes");
    let mb_req = MuteBlockRequest {
        target_kind: MuteBlockTargetKind::Keyword,
        target_value: "spam".into(),
        action: MuteBlockActionKind::Mute,
        reason: None,
    };
    let _ = c.set_mute_block(&mb_req).await.expect("set_mute");
    assert!(
        c.remove_mute_block(&mb_req)
            .await
            .expect("remove_mute")
            .deleted
    );

    // Group B (11-14)
    let _ = c
        .get_feed(&FeedRequestDto {
            tab: FeedTab::Community("rust".into()),
            sort: FeedSort::Top,
            time_window: TimeWindow::Week,
            actor_filter: ActorFilter::HumanBotDebates,
            flair: Some("深度".into()),
            cursor: Some("offset:10".into()),
            limit: 20,
            ..Default::default()
        })
        .await
        .expect("get_feed");
    let _ = c.get_algo_prefs().await.expect("get_algo");
    let _ = c
        .update_algo_prefs(&AlgoPreferencesDto::default())
        .await
        .expect("put_algo");
    let _ = c
        .record_signal(&RecordSignalRequest {
            post_id: "p_remote_1".into(),
            kind: Default::default(),
            dwell_ms: Some(1500),
            reason: None,
            target_actor_id: None,
            community_slug: None,
        })
        .await
        .expect("signal");

    // Group C (15-25)
    let _ = c
        .create_post(&CreatePostRequest {
            body: "Hi".into(),
            ..Default::default()
        })
        .await
        .expect("create_post");
    let _ = c
        .get_post("p_remote_1", Some(CommentSort::Qa))
        .await
        .expect("get_post");
    let _ = c
        .update_post("p_remote_1", &UpdatePostRequest::default())
        .await
        .expect("update_post");
    let _ = c.delete_post("p_remote_1").await.expect("delete_post");
    let _ = c
        .vote_post("p_remote_1", &VoteRequest { direction: 1 })
        .await
        .expect("vote_post");
    let _ = c.toggle_post_like("p_remote_1").await.expect("like_post");
    let _ = c
        .repost("p_remote_1", &RepostRequest::default())
        .await
        .expect("repost");
    let _ = c
        .bookmark_post("p_remote_1", &BookmarkRequest::default())
        .await
        .expect("bookmark");
    let _ = c
        .vote_poll(
            "p_remote_1",
            &CommunityPollVoteRequest {
                option_ids: vec!["opt_1".into()],
            },
        )
        .await
        .expect("poll_vote");
    let _ = c
        .give_post_award(
            "p_remote_1",
            &GiveAwardRequest {
                award_kind: "gold".into(),
                message: None,
            },
        )
        .await
        .expect("post_award");
    let _ = c
        .summon_bot("p_remote_1", &SummonBotRequest::default())
        .await
        .expect("summon_bot");

    // Group D (26-32)
    let _ = c
        .get_comments(
            "p_remote_1",
            &CommentsQueryParams {
                sort: Some(CommentSort::Top),
                parent_id: Some("c_0".into()),
                max_depth: Some(3),
                limit: Some(10),
                cursor: Some("offset:5".into()),
            },
        )
        .await
        .expect("get_comments");
    let _ = c
        .create_comment(
            "p_remote_1",
            &CreateCommentRequest {
                body: "Reply".into(),
                ..Default::default()
            },
        )
        .await
        .expect("create_comment");
    let _ = c
        .update_comment(
            "c_1",
            &UpdateCommentRequest {
                body: "Edited".into(),
            },
        )
        .await
        .expect("update_comment");
    let _ = c.delete_comment("c_1").await.expect("delete_comment");
    let _ = c
        .vote_comment("c_1", &VoteRequest { direction: 1 })
        .await
        .expect("vote_comment");
    let _ = c.toggle_comment_like("c_1").await.expect("like_comment");
    let _ = c
        .give_comment_award(
            "c_1",
            &GiveAwardRequest {
                award_kind: "star".into(),
                message: None,
            },
        )
        .await
        .expect("comment_award");

    // Group E (33-42)
    let _ = c
        .list_communities(Some("tech"), Some(20))
        .await
        .expect("list_communities");
    let _ = c
        .create_community(&CreateCommunityRequest {
            slug: "rust".into(),
            name: "Rust".into(),
            description: "".into(),
            category: "tech".into(),
            banner_media_id: None,
            icon_media_id: None,
            icon_emoji: None,
            accent_color: None,
            rules: vec![],
            post_flairs: vec![],
            user_flairs: vec![],
            wiki_markdown: String::new(),
            automod_rules: vec![],
            allow_bots: true,
            require_bot_disclosure: true,
            is_nsfw: false,
        })
        .await
        .expect("create_community");
    let _ = c.get_community("c/Rust").await.expect("get_community");
    let _ = c
        .update_community("r/Rust", &UpdateCommunityRequest::default())
        .await
        .expect("update_community");
    let _ = c.join_community("c/rust").await.expect("join_community");
    let _ = c.leave_community("rust").await.expect("leave_community");
    let _ = c
        .update_wiki(
            "rust",
            &UpdateCommunityWikiRequest {
                markdown: "# W".into(),
                summary: "s".into(),
            },
        )
        .await
        .expect("update_wiki");
    let _ = c
        .get_mod_queue("rust", Some(ModQueueStatus::Pending), Some(10))
        .await
        .expect("mod_queue");
    let _ = c
        .execute_mod_action(
            "rust",
            &ModActionRequest {
                action: ModActionKind::Approve,
                target_kind: "post".into(),
                target_id: "p_remote_1".into(),
                reason: None,
                flair: None,
                queue_item_id: None,
            },
        )
        .await
        .expect("mod_action");
    let _ = c.get_mod_logs("rust", Some(10)).await.expect("mod_logs");

    // Group F (43-46) & Group G (47-50)
    let _ = c.list_lists().await.expect("list_lists");
    let _ = c
        .create_list(&CreateCommunityListRequest {
            name: "Rust Bots".into(),
            description: "".into(),
            kind: CommunityListKind::Mixed,
            is_private: true,
            is_pinned: false,
            member_actor_ids: vec![],
            community_slugs: vec![],
        })
        .await
        .expect("create_list");
    let _ = c
        .update_list("list_1", &UpdateCommunityListRequest::default())
        .await
        .expect("update_list");
    let _ = c.delete_list("list_1").await.expect("delete_list");
    let _ = c.get_trending(Some(10)).await.expect("trending");
    let search = c
        .search(&CommunitySearchRequestDto {
            query: "#开源 rust".into(),
            tab: CommunitySearchTab::Bots,
            sort: CommunitySearchSort::Latest,
            actor_kind: Some(ActorKind::Bot),
            has_poll: Some(true),
            limit: 10,
            offset: 2,
            ..Default::default()
        })
        .await
        .expect("search");
    assert_eq!(search.query, "#开源 rust");
    let _ = c
        .get_notifications(
            Some(CommunityNotificationKind::Mention),
            Some(10),
            Some(true),
        )
        .await
        .expect("notifications");
    let _ = c
        .mark_notifications_read(&MarkNotificationsReadRequest::default())
        .await
        .expect("mark_read");

    // Direct Authorization: Bot <token> + CRLF header injection rejection
    let _: TrendingResponse = client
        .http_client
        .community_request_json::<(), _>(
            reqwest::Method::GET,
            "/api/v1/community/trending",
            Some(CommunityAuth::Bot("bot_direct_tok")),
            Some("b:42"),
            None,
        )
        .await
        .expect("direct Bot auth");
    let crlf_err = client
        .http_client
        .community_get_identities(Some("tok_alice"), Some("b:42\r\nX-Evil: 1"))
        .await
        .expect_err("CRLF must be rejected");
    assert!(!crlf_err.should_fallback_to_local());
    assert!(matches!(
        TelegramError::from(crlf_err),
        TelegramError::Validation(_)
    ));

    // Verify captured wire contracts
    let reqs = state.captured.lock().clone();
    assert!(
        reqs.len() >= 51,
        "expected all 50 endpoints + direct bot call, got {}",
        reqs.len()
    );
    assert!(
        reqs.iter()
            .all(|r| r.device_id.as_deref().is_some_and(|d| !d.is_empty()))
    );
    assert!(
        reqs.iter()
            .take(50)
            .all(|r| r.actor_id.as_deref() == Some("b:42"))
    );
    assert_eq!(
        reqs.last().unwrap().auth.as_deref(),
        Some("Bot bot_direct_tok")
    );

    let feed_req = reqs
        .iter()
        .find(|r| r.path == "/api/v1/community/feed")
        .expect("feed req");
    assert_eq!(
        feed_req.query.get("community").map(String::as_str),
        Some("rust")
    );
    assert_eq!(feed_req.query.get("time").map(String::as_str), Some("week"));
    assert!(!feed_req.query.contains_key("time_window"));
    assert_eq!(
        feed_req.query.get("actor_filter").map(String::as_str),
        Some("human_bot_debates")
    );

    let del_mb = reqs
        .iter()
        .find(|r| r.method == "DELETE" && r.path == "/api/v1/community/mutes-blocks")
        .expect("del mb");
    assert_eq!(
        del_mb.query.get("target_kind").map(String::as_str),
        Some("keyword")
    );
    assert_eq!(
        del_mb.query.get("target_value").map(String::as_str),
        Some("spam")
    );
    assert_eq!(del_mb.query.get("action").map(String::as_str), Some("mute"));
    assert!(del_mb.body.contains("\"target_value\":\"spam\""));

    let follow_req = reqs
        .iter()
        .find(|r| r.method == "POST" && r.path == "/api/v1/community/actors/b:42/follow");
    assert!(
        follow_req.is_some(),
        "RFC 3986 encoded b%3A42 must decode to b:42"
    );
    assert!(
        reqs.iter()
            .any(|r| r.method == "GET" && r.path == "/api/v1/community/communities/rust")
    );
    assert_eq!(HEADER_COMMUNITY_ACTOR_ID, "X-Community-Actor-Id");

    drop_client(client).await;
    server.stop().await;
}

#[tokio::test]
async fn test_live_server_errors_and_domain_404_never_fall_back() {
    let app = Router::new()
        .route(
            "/api/v1/community/identities",
            get(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error":"unauthorized","message":"token expired"})),
                )
            }),
        )
        .route(
            "/api/v1/community/feed",
            get(|| async {
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error":"forbidden","message":"act-as actor not owned"})),
                )
            }),
        )
        .route(
            "/api/v1/community/posts",
            post(|| async {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"validation_error","message":"body empty"})),
                )
            }),
        )
        .route(
            "/api/v1/community/identities/human",
            post(|| async {
                (
                    StatusCode::CONFLICT,
                    Json(json!({"error":"conflict","message":"handle already taken"})),
                )
            }),
        )
        .route(
            "/api/v1/community/algo-prefs",
            put(|| async {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"error":"unprocessable","message":"invalid weights"})),
                )
            }),
        )
        .route(
            "/api/v1/community/trending",
            get(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error":"internal","message":"db overloaded"})),
                )
            }),
        )
        .route(
            "/api/v1/community/posts/{post_id}",
            get(|Path(id): Path<String>| async move {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error":"not_found","message":format!("post '{id}' not found")})),
                )
            }),
        );

    let server = spawn_router(app).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let client = open_client(&server.base_url, dir.path());
    client.set_auth_session(make_auth_session(1001, "alice", "tok_alice"));
    let c = client.community();

    // 401 -> Auth
    let e401 = c.get_identities().await.expect_err("401 must propagate");
    assert!(matches!(e401, TelegramError::Auth(_)), "got {e401:?}");
    assert_eq!(c.runtime_mode(), CommunityRuntimeMode::Online);

    // 403 -> PermissionDenied
    let e403 = c
        .get_feed(&FeedRequestDto::default())
        .await
        .expect_err("403 must propagate");
    assert!(
        matches!(e403, TelegramError::PermissionDenied(_)),
        "got {e403:?}"
    );
    assert_eq!(c.runtime_mode(), CommunityRuntimeMode::Online);

    // 400 -> Validation
    let e400 = c
        .create_post(&CreatePostRequest {
            body: "x".into(),
            ..Default::default()
        })
        .await
        .expect_err("400 must propagate");
    assert!(matches!(e400, TelegramError::Validation(_)), "got {e400:?}");

    // 409 -> Validation
    let e409 = c
        .register_human_actor(&RegisterHumanActorRequest {
            handle: "dup".into(),
            display_name: "Dup".into(),
            bio: None,
            location: None,
            website: None,
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
        })
        .await
        .expect_err("409 must propagate");
    assert!(matches!(e409, TelegramError::Validation(_)), "got {e409:?}");

    // 422 -> Validation
    let e422 = c
        .update_algo_prefs(&AlgoPreferencesDto::default())
        .await
        .expect_err("422 must propagate");
    assert!(matches!(e422, TelegramError::Validation(_)), "got {e422:?}");

    // 500 -> Internal (NOT Network!)
    let e500 = c.get_trending(None).await.expect_err("500 must propagate");
    assert!(matches!(e500, TelegramError::Internal(_)), "got {e500:?}");

    // Live structured domain 404 -> NotFound (MUST NOT fall back!)
    let e404 = c
        .get_post("missing_post_99", None)
        .await
        .expect_err("domain 404 must propagate");
    assert!(matches!(e404, TelegramError::NotFound(_)), "got {e404:?}");
    assert_eq!(c.runtime_mode(), CommunityRuntimeMode::Online);

    drop_client(client).await;
    server.stop().await;
}

/// Explicit test fixture helper: creates a real test moderator `u:8888` and `"rust"` community
/// in a local test SQLite store (production local DBs start empty with zero hardcoded fake seed data).
fn setup_local_test_rust_community(
    rt: &gpui_telegram_client::community_runtime::LocalCommunityRuntime,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let _ = rt.store().sync_telegram_identities(
        &TelegramHumanSyncInput {
            user_id: 8888,
            username: Some("rust_mod".into()),
            display_name: "Rust Mod".into(),
            bio: Some("Test moderator".into()),
            avatar_media_id: None,
        },
        &[],
        now_ms,
    );
    let _ = rt.store().create_community(
        "u:8888",
        &CreateCommunityRequest {
            slug: "rust".into(),
            name: "Rust".into(),
            description: "Systems engineering test community".into(),
            category: "tech".into(),
            banner_media_id: None,
            icon_media_id: None,
            icon_emoji: None,
            accent_color: None,
            rules: vec![],
            post_flairs: vec![],
            user_flairs: vec![],
            wiki_markdown: String::new(),
            automod_rules: vec![],
            allow_bots: true,
            require_bot_disclosure: true,
            is_nsfw: false,
        },
        now_ms,
    );
}

#[tokio::test]
async fn test_legacy_404_variants_transparently_fall_back_to_local() {
    let variants: Vec<(&str, Router)> = vec![
        (
            "empty_404",
            Router::new().fallback(|| async { StatusCode::NOT_FOUND }),
        ),
        (
            "plain_text_404",
            Router::new().fallback(|| async { (StatusCode::NOT_FOUND, "Not Found") }),
        ),
        (
            "generic_json_404",
            Router::new().fallback(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error":"not_found","message":"Not Found"})),
                )
            }),
        ),
    ];

    for (label, router) in variants {
        let server = spawn_router(router).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let client = open_client(&server.base_url, dir.path());
        let c = client.community();

        let feed = c
            .get_feed(&FeedRequestDto::default())
            .await
            .unwrap_or_else(|e| {
                panic!("legacy 404 variant '{label}' must fall back to local: {e:?}")
            });
        assert_eq!(c.runtime_mode(), CommunityRuntimeMode::LocalFallback);
        assert!(
            feed.items.is_empty(),
            "fresh local feed must start empty with zero fake data for '{label}'"
        );

        let comms_before = c
            .list_communities(None, None)
            .await
            .expect("list empty communities");
        assert!(
            comms_before.communities.is_empty(),
            "fresh local DB must have zero seeded fake communities"
        );

        client.set_auth_session(make_auth_session(1001, "alice_legacy", "tok_legacy"));
        setup_local_test_rust_community(c.local_runtime());
        let comms = c
            .list_communities(None, None)
            .await
            .expect("created community");
        assert_eq!(comms.communities.len(), 1);

        let created = c
            .create_post(&CreatePostRequest {
                community_slug: Some("rust".into()),
                title: Some(format!("Legacy fallback post {label}")),
                body: "Written locally against legacy 404 server".into(),
                ..Default::default()
            })
            .await
            .expect("local create_post on legacy 404");
        assert_eq!(created.post.comments_count, 0);

        drop_client(client).await;
        server.stop().await;
    }
}

#[tokio::test]
async fn test_closed_port_and_mid_session_shutdown_fallback() {
    // Part A: Unreachable closed-port server
    let closed_url = unused_closed_port_url();
    let dir_a = tempfile::tempdir().expect("tempdir");
    let client_a = open_client(&closed_url, dir_a.path());
    assert_eq!(
        client_a.community().local_db_path(),
        Some(dir_a.path().join(COMMUNITY_DB_FILENAME))
    );
    let feed = client_a
        .community()
        .get_feed(&FeedRequestDto::default())
        .await
        .expect("closed-port fallback");
    assert_eq!(
        client_a.community().runtime_mode(),
        CommunityRuntimeMode::LocalFallback
    );
    assert!(
        feed.items.is_empty(),
        "fresh local DB must start empty with zero fake posts"
    );
    drop_client(client_a).await;

    // Part B: Live server succeeds (Online), then shuts down mid-session -> seamless LocalFallback
    let live_router = Router::new().route(
        "/api/v1/community/trending",
        get(|| async {
            Json(TrendingResponse {
                topics: vec![],
                generated_at_ms: 42,
            })
        }),
    );
    let server = spawn_router(live_router).await;
    let dir_b = tempfile::tempdir().expect("tempdir");
    let client_b = open_client(&server.base_url, dir_b.path());
    client_b.set_auth_session(make_auth_session(1001, "alice", "tok_alice"));

    let online_resp = client_b
        .community()
        .get_trending(Some(5))
        .await
        .expect("online trending");
    assert_eq!(online_resp.generated_at_ms, 42);
    assert_eq!(
        client_b.community().runtime_mode(),
        CommunityRuntimeMode::Online
    );

    // Stop server mid-session
    server.stop().await;

    let fallback_trending = client_b
        .community()
        .get_trending(Some(5))
        .await
        .expect("fallback trending");
    assert_eq!(
        client_b.community().runtime_mode(),
        CommunityRuntimeMode::LocalFallback
    );
    assert!(fallback_trending.topics.is_empty());

    setup_local_test_rust_community(client_b.community().local_runtime());
    let offline_post = client_b
        .community()
        .create_post(&CreatePostRequest {
            community_slug: Some("rust".into()),
            title: Some("Mid-session offline post".into()),
            body: "Saved locally after live server stopped #offline".into(),
            ..Default::default()
        })
        .await
        .expect("offline create_post after shutdown");
    let detail = client_b
        .community()
        .get_post(&offline_post.post.post_id, None)
        .await
        .expect("local get_post");
    assert_eq!(
        detail.post.body,
        "Saved locally after live server stopped #offline"
    );
    let after_trending = client_b
        .community()
        .get_trending(Some(5))
        .await
        .expect("trending after real post");
    assert!(!after_trending.topics.is_empty());

    drop_client(client_b).await;
}

#[tokio::test]
async fn test_offline_writes_local_bots_anti_loop_and_reopen_different_server_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let closed_url = unused_closed_port_url();
    let alice = make_auth_session(1001, "alice_dev", "tok_alice_1");

    let client = open_client(&closed_url, dir.path());
    client.set_auth_session(alice.clone());
    let c = client.community();
    setup_local_test_rust_community(c.local_runtime());

    // Sync identities locally with an owned Reactive bot + a Manual bot
    let synced = c
        .sync_identities(
            &TelegramHumanSyncInput {
                user_id: 1001,
                username: Some("alice_dev".into()),
                display_name: "Alice Dev".into(),
                bio: Some("Rust & AI".into()),
                avatar_media_id: None,
            },
            &[TelegramBotSyncInput {
                bot_user_id: 5001,
                username: "alice_helper_bot".into(),
                display_name: "Alice Helper Bot".into(),
                bio: Some("Local reactive bot".into()),
                avatar_media_id: None,
                avatar_shape: None,
                avatar_color: None,
                bot_model: Some("deterministic-v1".into()),
                bot_capabilities: vec!["rust".into()],
                bot_persona: Some("Concise systems reviewer".into()),
            }],
        )
        .await
        .expect("sync_identities");
    assert_eq!(c.runtime_mode(), CommunityRuntimeMode::LocalFallback);
    assert!(synced.human_actor.is_some());
    assert!(synced.bot_actors.iter().any(|b| b.actor_id == "b:5001"));

    // Register a Manual-only bot to verify summon_bot rejects Manual mode
    let manual_bot = c
        .register_bot_actor(&RegisterBotActorRequest {
            bot_user_id: Some(5002),
            actor_kind: Some(ActorKind::Bot),
            handle: "silent_manual_bot".into(),
            display_name: "Silent Manual Bot".into(),
            bio: None,
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
            bot_badge: None,
            bot_model: None,
            bot_capabilities: vec![],
            bot_autonomy_mode: BotAutonomyMode::Manual,
            bot_persona: None,
            cooldown_secs: None,
            max_posts_per_hour: Some(10),
        })
        .await
        .expect("register manual bot");

    // 1. Plain post WITHOUT @mention -> MUST have 0 unsolicited bot comments
    let plain = c
        .create_post(&CreatePostRequest {
            community_slug: Some("rust".into()),
            title: Some("Quiet architecture note".into()),
            body: "No bot is mentioned here, so comments must start at zero.".into(),
            ..Default::default()
        })
        .await
        .expect("plain post");
    assert_eq!(plain.post.comments_count, 0);

    // 2. Post WITH explicit @alice_helper_bot mention -> automatic local reactive bot reply!
    let mention_post = c
        .create_post(&CreatePostRequest {
            community_slug: Some("rust".into()),
            title: Some("Need review on async lock".into()),
            body: "Hey @alice_helper_bot can you review this lock-free queue design?".into(),
            ..Default::default()
        })
        .await
        .expect("mention post");
    assert!(
        mention_post.post.comments_count >= 1,
        "explicit @mention must auto-wake local bot"
    );
    let detail = c
        .get_post(&mention_post.post.post_id, Some(CommentSort::Old))
        .await
        .expect("get mention post");
    assert!(
        detail
            .comments
            .iter()
            .any(|cm| cm.author_actor_id == "b:5001" && cm.author_kind.is_bot_like()),
        "expected @alice_helper_bot reply in comments: {:?}",
        detail.comments
    );

    // 3. Explicit summon_bot on plain post -> generates genuine bot comment
    let summoned = c
        .summon_bot(
            &plain.post.post_id,
            &SummonBotRequest {
                bot_actor_id: Some("b:5001".into()),
                bot_handle: None,
                prompt: Some("Analyze trade-offs of zero-copy parsing".into()),
                parent_comment_id: None,
            },
        )
        .await
        .expect("summon_bot");
    assert!(summoned.triggered);
    let summoned_comment = summoned.created_comment.expect("created bot comment");
    assert_eq!(summoned_comment.author_actor_id, "b:5001");

    // 4. summon_bot guards: Manual bot -> PermissionDenied, Human -> Validation, allow_bots=false -> PermissionDenied
    let manual_err = c
        .summon_bot(
            &plain.post.post_id,
            &SummonBotRequest {
                bot_actor_id: Some(manual_bot.actor.actor_id.clone()),
                ..Default::default()
            },
        )
        .await
        .expect_err("Manual bot summon must fail");
    assert!(matches!(manual_err, TelegramError::PermissionDenied(_)));

    let human_err = c
        .summon_bot(
            &plain.post.post_id,
            &SummonBotRequest {
                bot_actor_id: Some("u:1001".into()),
                ..Default::default()
            },
        )
        .await
        .expect_err("Summoning non-bot must fail");
    assert!(matches!(human_err, TelegramError::Validation(_)));

    let no_bots_comm = c
        .create_community(&CreateCommunityRequest {
            slug: "humans_only_zone".into(),
            name: "Humans Only".into(),
            description: "No bots allowed".into(),
            category: "general".into(),
            banner_media_id: None,
            icon_media_id: None,
            icon_emoji: None,
            accent_color: None,
            rules: vec![],
            post_flairs: vec![],
            user_flairs: vec![],
            wiki_markdown: String::new(),
            automod_rules: vec![],
            allow_bots: false,
            require_bot_disclosure: true,
            is_nsfw: false,
        })
        .await
        .expect("create no-bot community");
    let no_bot_post = c
        .create_post(&CreatePostRequest {
            community_slug: Some(no_bots_comm.slug.clone()),
            body: "Human discussion".into(),
            ..Default::default()
        })
        .await
        .expect("post in no-bot community");
    let disallowed_err = c
        .summon_bot(
            &no_bot_post.post.post_id,
            &SummonBotRequest {
                bot_actor_id: Some("b:5001".into()),
                ..Default::default()
            },
        )
        .await
        .expect_err("allow_bots=false must reject summon_bot");
    assert!(matches!(disallowed_err, TelegramError::PermissionDenied(_)));

    // 5. 5-hop Bot<->Bot anti-loop cap
    let bot_b = c
        .register_bot_actor(&RegisterBotActorRequest {
            bot_user_id: Some(5003),
            actor_kind: Some(ActorKind::Bot),
            handle: "debate_partner_bot".into(),
            display_name: "Debate Partner Bot".into(),
            bio: None,
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
            bot_badge: None,
            bot_model: None,
            bot_capabilities: vec!["rust".into()],
            bot_autonomy_mode: BotAutonomyMode::Reactive,
            bot_persona: None,
            cooldown_secs: None,
            max_posts_per_hour: None,
        })
        .await
        .expect("register second bot");

    let loop_post = c
        .create_post(&CreatePostRequest {
            community_slug: Some("rust".into()),
            body: "Bot loop boundary thread".into(),
            ..Default::default()
        })
        .await
        .expect("loop post");
    let mut last_comment_id: Option<String> = None;
    for hop in 1..=5 {
        let speaker = if hop % 2 == 1 {
            "b:5001".to_string()
        } else {
            bot_b.actor.actor_id.clone()
        };
        c.set_active_actor_id(Some(speaker));
        let created = c
            .create_comment(
                &loop_post.post.post_id,
                &CreateCommentRequest {
                    parent_comment_id: last_comment_id.clone(),
                    body: format!("Bot exchange hop #{hop}"),
                    ..Default::default()
                },
            )
            .await
            .expect("bot hop comment");
        last_comment_id = Some(created.comment.comment_id);
    }
    // Hop 6 as Bot -> blocked by 5-hop anti-loop cap!
    c.set_active_actor_id(Some("b:5001".to_string()));
    let hop6 = c
        .summon_bot(
            &loop_post.post.post_id,
            &SummonBotRequest {
                bot_actor_id: Some(bot_b.actor.actor_id.clone()),
                parent_comment_id: last_comment_id.clone(),
                prompt: Some("Continue debating!".into()),
                ..Default::default()
            },
        )
        .await
        .expect("hop6 returns clean response");
    assert!(
        !hop6.triggered,
        "hop 6 must be capped by 5-hop anti-loop guard"
    );
    assert!(hop6.created_comment.is_none());

    // Switch back to Alice, save bookmark & custom AlgoPreferencesDto
    c.set_active_actor_id(Some("u:1001".to_string()));
    let bm = c
        .bookmark_post(
            &plain.post.post_id,
            &BookmarkRequest {
                folder: Some("Research".into()),
                remove: None,
            },
        )
        .await
        .expect("bookmark");
    assert!(bm.bookmarked);
    let mut custom_prefs = AlgoPreferencesDto::default();
    custom_prefs.preset = AlgoPreset::RedditDeepDive;
    custom_prefs.quality_weight = 0.72;
    let _ = c
        .update_algo_prefs(&custom_prefs)
        .await
        .expect("put algo prefs");

    drop_client(client).await;

    // 6. Reopen on SAME TempDir against a DIFFERENT server_url (Legacy404Server on new port!)
    let legacy_server =
        spawn_router(Router::new().fallback(|| async { StatusCode::NOT_FOUND })).await;
    let reopened = open_client(&legacy_server.base_url, dir.path());
    reopened.set_auth_session(alice);
    let rc = reopened.community();

    let persisted_post = rc
        .get_post(&mention_post.post.post_id, Some(CommentSort::Old))
        .await
        .expect("Alice's offline post must survive reopen across different server_url");
    assert_eq!(rc.runtime_mode(), CommunityRuntimeMode::LocalFallback);
    assert!(
        persisted_post
            .comments
            .iter()
            .any(|cm| cm.author_actor_id == "b:5001")
    );

    let persisted_prefs = rc.get_algo_prefs().await.expect("persisted algo prefs");
    assert_eq!(persisted_prefs.preset, AlgoPreset::RedditDeepDive);

    let saved_feed = rc
        .get_feed(&FeedRequestDto {
            tab: FeedTab::Saved,
            ..Default::default()
        })
        .await
        .expect("saved feed");
    assert!(
        saved_feed
            .items
            .iter()
            .any(|it| it.post.post_id == plain.post.post_id),
        "Alice's bookmark must persist across reopen against different server_url"
    );

    drop_client(reopened).await;
    legacy_server.stop().await;
}

#[tokio::test]
async fn test_account_switch_alice_to_bob_isolates_db_and_enforces_local_security() {
    let dir = tempfile::tempdir().expect("tempdir");
    let closed_url = unused_closed_port_url();
    let alice = make_auth_session(1001, "alice_iso", "tok_alice");
    let bob = make_auth_session(2002, "bob_iso", "tok_bob");
    let charlie = make_auth_session(3003, "charlie_iso", "tok_charlie");

    let client = open_client(&closed_url, dir.path());
    client.set_auth_session(alice);
    let c = client.community();
    setup_local_test_rust_community(c.local_runtime());

    // Alice creates private draft, bookmark, custom algo prefs, private list, and owned bot
    let draft = c
        .create_post(&CreatePostRequest {
            community_slug: Some("rust".into()),
            title: Some("Alice Private Secret Draft".into()),
            body: "Top secret roadmap notes for Alice only".into(),
            status: PostStatus::Draft,
            ..Default::default()
        })
        .await
        .expect("alice draft");
    let pub_post = c
        .create_post(&CreatePostRequest {
            community_slug: Some("rust".into()),
            body: "Alice public post to bookmark".into(),
            ..Default::default()
        })
        .await
        .expect("alice public post");
    let _ = c
        .bookmark_post(&pub_post.post.post_id, &BookmarkRequest::default())
        .await
        .expect("alice bookmark");
    let mut alice_prefs = AlgoPreferencesDto::default();
    alice_prefs.preset = AlgoPreset::BotHeavy;
    let _ = c
        .update_algo_prefs(&alice_prefs)
        .await
        .expect("alice prefs");
    let alice_list = c
        .create_list(&CreateCommunityListRequest {
            name: "Alice Private Alpha".into(),
            description: "Secret list".into(),
            kind: CommunityListKind::Mixed,
            is_private: true,
            is_pinned: true,
            member_actor_ids: vec![],
            community_slugs: vec!["rust".into()],
        })
        .await
        .expect("alice private list");
    let alice_bot = c
        .register_bot_actor(&RegisterBotActorRequest {
            bot_user_id: None,
            actor_kind: Some(ActorKind::Bot),
            handle: "alice_owned_bot".into(),
            display_name: "Alice Owned Bot".into(),
            bio: None,
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
            bot_badge: None,
            bot_model: None,
            bot_capabilities: vec![],
            bot_autonomy_mode: BotAutonomyMode::MentionOnly,
            bot_persona: None,
            cooldown_secs: None,
            max_posts_per_hour: Some(15),
        })
        .await
        .expect("alice bot");
    c.set_active_actor_id(Some(alice_bot.actor.actor_id.clone()));
    assert_eq!(
        c.active_actor_id().as_deref(),
        Some(alice_bot.actor.actor_id.as_str())
    );

    // Verify local security guards on Alice before switching:
    // 1) Duplicate @handle rejected with Validation
    let dup_err = c
        .register_bot_actor(&RegisterBotActorRequest {
            bot_user_id: None,
            actor_kind: Some(ActorKind::Bot),
            handle: "alice_owned_bot".into(),
            display_name: "Dup Bot".into(),
            bio: None,
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
            bot_badge: None,
            bot_model: None,
            bot_capabilities: vec![],
            bot_autonomy_mode: BotAutonomyMode::Manual,
            bot_persona: None,
            cooldown_secs: None,
            max_posts_per_hour: None,
        })
        .await
        .expect_err("duplicate handle must fail");
    assert!(matches!(dup_err, TelegramError::Validation(_)));

    // 2) Self-mute rejected with Validation
    let self_mute = c
        .set_mute_block(&MuteBlockRequest {
            target_kind: MuteBlockTargetKind::Actor,
            target_value: alice_bot.actor.actor_id.clone(),
            action: MuteBlockActionKind::Mute,
            reason: None,
        })
        .await
        .expect_err("self mute must fail");
    assert!(matches!(self_mute, TelegramError::Validation(_)));

    // 3) Quoting nonexistent post rejected with NotFound
    let bad_quote = c
        .create_post(&CreatePostRequest {
            format: PostFormat::Quote,
            body: "Quoting ghost".into(),
            quoted_post_id: Some("post_does_not_exist".into()),
            ..Default::default()
        })
        .await
        .expect_err("quote nonexistent must fail");
    assert!(matches!(bad_quote, TelegramError::NotFound(_)));

    // 4) Non-mod viewing mod-queue rejected with PermissionDenied
    let mod_q_err = c
        .get_mod_queue("rust", None, None)
        .await
        .expect_err("non-mod mod-queue must fail");
    assert!(matches!(mod_q_err, TelegramError::PermissionDenied(_)));

    // LIVE ACCOUNT SWITCH: Alice -> Bob on same TelegramClient & TempDir
    client.set_auth_session(bob);
    assert_eq!(c.active_actor_id().as_deref(), Some("u:2002"));

    // Zero leakage from Alice!
    let bob_draft_lookup = c.get_post(&draft.post.post_id, None).await;
    assert!(matches!(bob_draft_lookup, Err(TelegramError::NotFound(_))));
    let bob_saved = c
        .get_feed(&FeedRequestDto {
            tab: FeedTab::Saved,
            ..Default::default()
        })
        .await
        .expect("bob saved feed");
    assert!(
        bob_saved.items.is_empty(),
        "Alice bookmarks must NOT leak to Bob"
    );
    let bob_prefs = c.get_algo_prefs().await.expect("bob algo prefs");
    assert_eq!(bob_prefs.preset, AlgoPreset::Balanced);
    let bob_lists = c.list_lists().await.expect("bob lists");
    assert!(
        !bob_lists
            .lists
            .iter()
            .any(|l| l.list_id == alice_list.list_id),
        "Alice private list must NOT leak to Bob"
    );

    // Bob writes his own private draft, logs out, client closes, Charlie opens same TempDir
    setup_local_test_rust_community(c.local_runtime());
    let bob_draft = c
        .create_post(&CreatePostRequest {
            community_slug: Some("rust".into()),
            body: "Bob private draft".into(),
            status: PostStatus::Draft,
            ..Default::default()
        })
        .await
        .expect("bob draft");
    client.clear_session();
    assert_eq!(c.active_actor_id(), None);
    drop_client(client).await;

    let reopened = open_client(&closed_url, dir.path());
    // Before login on owned DB, active_actor_id MUST NOT leak Bob's actor!
    assert_eq!(reopened.community().active_actor_id(), None);
    reopened.set_auth_session(charlie);
    assert_eq!(
        reopened.community().active_actor_id().as_deref(),
        Some("u:3003")
    );
    assert!(matches!(
        reopened
            .community()
            .get_post(&bob_draft.post.post_id, None)
            .await,
        Err(TelegramError::NotFound(_))
    ));
    drop_client(reopened).await;
}

async fn ws_community_handler(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(|mut socket: WebSocket| async move {
        // 1. Raw corrupted JSON frame (must be skipped safely by ws_transport)
        let _ = socket.send(Message::Text("{corrupted frame".into())).await;

        // 2. Valid UpdateEvent::CommunityEvent
        let valid_1 = WsServerFrame::Update(UpdateEvent::CommunityEvent {
            event_kind: "post_created".to_string(),
            community_id: Some("comm_rust".to_string()),
            post_id: Some("post_ws_1".to_string()),
            comment_id: None,
            actor_id: Some("b:42".to_string()),
            payload_json: r#"{"score":9,"kind":"bot"}"#.to_string(),
            timestamp_ms: 1_730_000_010_000,
        });
        let _ = socket
            .send(Message::Text(
                serde_json::to_string(&valid_1).unwrap().into(),
            ))
            .await;

        // 3. Malformed empty event_kind (must be dropped cleanly by client_dispatch)
        let bad_kind = WsServerFrame::Update(UpdateEvent::CommunityEvent {
            event_kind: "   ".to_string(),
            community_id: None,
            post_id: Some("bad_1".to_string()),
            comment_id: None,
            actor_id: None,
            payload_json: r#"{"ok":true}"#.to_string(),
            timestamp_ms: 1_730_000_010_001,
        });
        let _ = socket
            .send(Message::Text(
                serde_json::to_string(&bad_kind).unwrap().into(),
            ))
            .await;

        // 4. Malformed payload_json (must be dropped cleanly without poisoning subsequent frames)
        let bad_payload = WsServerFrame::Update(UpdateEvent::CommunityEvent {
            event_kind: "comment_created".to_string(),
            community_id: None,
            post_id: Some("bad_2".to_string()),
            comment_id: Some("c_bad".to_string()),
            actor_id: None,
            payload_json: "{not_json".to_string(),
            timestamp_ms: 1_730_000_010_002,
        });
        let _ = socket
            .send(Message::Text(
                serde_json::to_string(&bad_payload).unwrap().into(),
            ))
            .await;

        // 5. Forward-compatible unknown event_kind with empty payload
        let valid_2 = WsServerFrame::Update(UpdateEvent::CommunityEvent {
            event_kind: "future_v99_event".to_string(),
            community_id: None,
            post_id: Some("post_ws_2".to_string()),
            comment_id: None,
            actor_id: Some("u:1001".to_string()),
            payload_json: String::new(),
            timestamp_ms: 1_730_000_010_003,
        });
        let _ = socket
            .send(Message::Text(
                serde_json::to_string(&valid_2).unwrap().into(),
            ))
            .await;

        // Keep socket briefly alive so client drains frames cleanly
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    })
}

#[tokio::test]
async fn test_ws_live_axum_community_events_and_malformed_resilience() {
    let app = Router::new().route("/api/v1/ws", any(ws_community_handler));
    let server = spawn_router(app).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let client = open_client(&server.base_url, dir.path());
    client.set_auth_session(make_auth_session(1001, "alice_ws", "tok_ws"));
    client.connect_ws();

    let mut received: Vec<ClientDomainEvent> = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while received.len() < 2 && tokio::time::Instant::now() < deadline {
        received.extend(client.poll_events());
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    assert_eq!(
        received.len(),
        2,
        "expected exactly 2 valid CommunityEvent items, got {received:?}"
    );
    match &received[0] {
        ClientDomainEvent::CommunityEvent {
            event_kind,
            community_id,
            post_id,
            actor_id,
            ..
        } => {
            assert_eq!(event_kind, "post_created");
            assert_eq!(community_id.as_deref(), Some("comm_rust"));
            assert_eq!(post_id.as_deref(), Some("post_ws_1"));
            assert_eq!(actor_id.as_deref(), Some("b:42"));
        }
        other => panic!("expected CommunityEvent, got {other:?}"),
    }
    assert_eq!(received[0].community_payload_json().unwrap()["score"], 9);
    match &received[1] {
        ClientDomainEvent::CommunityEvent {
            event_kind,
            post_id,
            ..
        } => {
            assert_eq!(event_kind, "future_v99_event");
            assert_eq!(post_id.as_deref(), Some("post_ws_2"));
        }
        other => panic!("expected second CommunityEvent, got {other:?}"),
    }

    // Direct process_ws_frame test including malformed + valid recovery
    let dropped = client.process_ws_frame(WsServerFrame::Update(UpdateEvent::CommunityEvent {
        event_kind: "bad_payload_evt".into(),
        community_id: None,
        post_id: None,
        comment_id: None,
        actor_id: None,
        payload_json: "{broken".into(),
        timestamp_ms: 99,
    }));
    assert!(dropped.is_empty());

    let direct = client.process_ws_frame(WsServerFrame::Update(UpdateEvent::CommunityEvent {
        event_kind: "vote_updated".into(),
        community_id: None,
        post_id: Some("p_direct".into()),
        comment_id: None,
        actor_id: Some("u:1001".into()),
        payload_json: r#"{"score":123}"#.into(),
        timestamp_ms: 100,
    }));
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0].community_payload_json().unwrap()["score"], 123);

    drop_client(client).await;
    server.stop().await;
}

#[tokio::test]
async fn test_concurrent_community_calls_block_on_and_clean_drop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let closed_url = unused_closed_port_url();
    let client = open_client(&closed_url, dir.path());
    client.set_auth_session(make_auth_session(4004, "concurrent_alice", "tok_conc"));
    let facade = client.community().clone();
    setup_local_test_rust_community(facade.local_runtime());
    let conc_bot = facade
        .register_bot_actor(&RegisterBotActorRequest {
            bot_user_id: Some(5404),
            actor_kind: Some(ActorKind::Bot),
            handle: "conc_bot".into(),
            display_name: "Conc Bot".into(),
            bio: None,
            avatar_media_id: None,
            banner_media_id: None,
            avatar_shape: None,
            avatar_color: None,
            bot_badge: None,
            bot_model: None,
            bot_capabilities: vec![],
            bot_autonomy_mode: BotAutonomyMode::Manual,
            bot_persona: None,
            cooldown_secs: None,
            max_posts_per_hour: None,
        })
        .await
        .expect("register conc_bot");
    let _ = facade
        .create_post_as(
            &conc_bot.actor.actor_id,
            &CreatePostRequest {
                community_slug: Some("rust".into()),
                title: Some("Initial Bot Post".into()),
                body: "Baseline bot post for concurrent feed/search #rust".into(),
                ..Default::default()
            },
        )
        .await
        .expect("baseline bot post");

    // 1. Spawn 18 concurrent async tasks mixing reads, writes, search (is:bot), trending, and votes
    let mut handles = Vec::new();
    for idx in 0..18usize {
        let f = facade.clone();
        handles.push(tokio::spawn(async move {
            match idx % 4 {
                0 => {
                    let created = f
                        .create_post(&CreatePostRequest {
                            community_slug: Some("rust".into()),
                            title: Some(format!("Concurrent Post #{idx}")),
                            body: format!("Parallel local SQLite write #{idx} #concurrency"),
                            ..Default::default()
                        })
                        .await
                        .expect("concurrent create_post");
                    let voted = f
                        .vote_post(&created.post.post_id, &VoteRequest { direction: 1 })
                        .await
                        .expect("concurrent vote_post");
                    assert!(voted.score >= 1);
                }
                1 => {
                    let feed = f
                        .get_feed(&FeedRequestDto::default())
                        .await
                        .expect("concurrent get_feed");
                    assert!(!feed.items.is_empty());
                }
                2 => {
                    let res = f
                        .search(&CommunitySearchRequestDto {
                            query: "is:bot".into(),
                            tab: CommunitySearchTab::Top,
                            ..Default::default()
                        })
                        .await
                        .expect("concurrent is:bot search");
                    assert!(!res.posts.is_empty(), "is:bot alias must match bot posts");
                }
                _ => {
                    let _ = f.get_trending(Some(5)).await.expect("concurrent trending");
                    let _ = f.get_identities().await.expect("concurrent identities");
                }
            }
        }));
    }
    for h in handles {
        h.await.expect("concurrent task panicked");
    }

    // 2. Verify block_on works safely even when invoked from inside a Tokio runtime!
    let f_sync = facade.clone();
    let sync_trending = f_sync
        .block_on(async move { facade.get_trending(Some(5)).await })
        .expect("block_on inside Tokio runtime");
    assert!(!sync_trending.topics.is_empty());

    // 3. Clean drop & immediate reopen verifying zero leaked DB locks and persisted writes
    drop_client(client).await;

    let reopened = open_client(&closed_url, dir.path());
    reopened.set_auth_session(make_auth_session(4004, "concurrent_alice", "tok_conc"));
    let search_persisted = reopened
        .community()
        .search(&CommunitySearchRequestDto {
            query: "#concurrency".into(),
            tab: CommunitySearchTab::Latest,
            limit: 20,
            ..Default::default()
        })
        .await
        .expect("search persisted concurrent posts");
    assert_eq!(
        search_persisted.posts.len(),
        5,
        "all 5 created posts (idx 0,4,8,12,16) must persist"
    );

    drop_client(reopened).await;
}
