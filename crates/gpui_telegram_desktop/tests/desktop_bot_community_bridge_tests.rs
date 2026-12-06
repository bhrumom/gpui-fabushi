//! End-to-end integration tests for `DesktopPlatformImBridge` wired into `FabushiBotHost`:
//! - Full 9-tool dispatch via `HermesToolExecutor::execute` with real `FabushiBotHost`
//! - Owned bot (`b:{bot_user_id}`) attribution without mutating shared UI `active_actor_id`
//! - Shared official default assistant (`777_000`) safe fallback to human actor with `acted_as_note`
//! - Fail-closed rejection of spoofed `act_as_actor_id`
//! - Live `DesktopCommunityBridgeEvent` emission for immediate `CommunityWorkspace` refresh
//! - Online one-shot remote identity sync & retry when server reports unsynced bot actor

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui_telegram_agent::ApprovalMode;
use gpui_telegram_agent::fabushi_bot::{
    FabushiBotHost, FabushiBotProvisionSpec, OFFICIAL_DEFAULT_BOT_USER_ID,
};
use gpui_telegram_agent::hermes::toolsets::{HermesToolExecutor, ToolsetPreset};
use gpui_telegram_client::{
    AuthResponse, ClientConfig, TelegramBotSyncInput, TelegramClient, TelegramHumanSyncInput,
};
use gpui_telegram_desktop::views::app_shell::desktop_platform_im_bridge::{
    DesktopCommunityBridgeEvent, DesktopCommunityIdentitySnapshot, DesktopPlatformImBridge,
};
use gpui_telegram_proto::community_contracts::{
    ActorKind, BotAutonomyMode, CommunityActorDto, CommunityIdentitiesResponse,
    CreateCommunityRequest, ModActionKind, ModActionRequest, VerifiedTier,
};
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn make_auth(user_id: u64, username: &str) -> AuthResponse {
    AuthResponse {
        user_id,
        username: username.to_string(),
        session_id: format!("sess_{user_id}"),
        token: format!("tok_{user_id}"),
        first_name: Some(username.to_string()),
        created_at: None,
        expires_at: None,
    }
}

fn make_snapshot(user_id: i64, bot_user_id: i64) -> DesktopCommunityIdentitySnapshot {
    let mut snap = DesktopCommunityIdentitySnapshot::default();
    snap.human = Some(TelegramHumanSyncInput {
        user_id,
        username: Some("alice_desktop".to_string()),
        display_name: "Alice Desktop".to_string(),
        bio: Some("Desktop owner".to_string()),
        avatar_media_id: None,
    });
    snap.owned_bots.push(TelegramBotSyncInput {
        bot_user_id,
        username: "x_ops_bot".to_string(),
        display_name: "x运营".to_string(),
        bio: Some("Fabushi community ops bot".to_string()),
        avatar_media_id: None,
        avatar_shape: None,
        avatar_color: None,
        bot_model: Some("gpt-5".to_string()),
        bot_capabilities: vec!["community".to_string(), "writing".to_string()],
        bot_persona: Some("Helpful community operator".to_string()),
    });
    snap.bot_agent_ids
        .insert("x-ops-bot".to_string(), bot_user_id);
    snap.bot_usernames
        .insert("x_ops_bot".to_string(), bot_user_id);
    snap
}

#[tokio::test]
async fn test_desktop_platform_im_bridge_all_9_tools_host_propagation_and_events() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = ClientConfig {
        server_url: "http://127.0.0.1:9".to_string(),
        max_reconnect_attempts: 0,
        ..Default::default()
    };
    let client =
        Arc::new(TelegramClient::open_with_dir(cfg, dir.path()).expect("open TelegramClient"));
    client.community().set_force_local(true);
    client.set_auth_session(make_auth(10_042, "alice_desktop"));

    // Keep UI active_actor_id explicitly set to human u:10042 to verify bot tools NEVER mutate it.
    client
        .community()
        .set_active_actor_id(Some("u:10042".to_string()));

    let snap = Arc::new(RwLock::new(make_snapshot(10_042, 880_001)));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<DesktopCommunityBridgeEvent>();
    let bridge = Arc::new(DesktopPlatformImBridge::new(
        Arc::clone(&client),
        Arc::clone(&snap),
        Some(ev_tx),
    ));

    // Attach bridge to FabushiBotHost BEFORE provisioning the bot (verifies inheritance).
    let host = FabushiBotHost::new_unified_ephemeral("mock-model").expect("FabushiBotHost");
    host.set_platform_im_bridge(bridge);

    let bot_inst = host
        .provision_or_sync_bot(FabushiBotProvisionSpec {
            bot_user_id: 880_001,
            owner_user_id: 10_042,
            username: "x_ops_bot".to_string(),
            display_name: "x运营".to_string(),
            description: "负责在我们法布施社区发帖运营".to_string(),
            title: "社区运营助手".to_string(),
            agent_id: Some("x-ops-bot".to_string()),
            avatar_shape: None,
            avatar_color: None,
            preferred_model: None,
            thinking_level: None,
            approval_mode: Some("prompt".to_string()),
            toolset_preset: Some("full".to_string()),
            commands: Vec::new(),
            inline_mode_enabled: false,
        })
        .expect("provision bot");

    assert!(
        bot_inst.engine().platform_im_bridge().is_some(),
        "Provisioned bot engine must automatically inherit host PlatformImBridge"
    );

    // Pre-create a sub-community owned by Alice & promote bot b:880001 to mod locally.
    {
        let s = snap.read().clone();
        client
            .community()
            .sync_identities_local_only(s.human.as_ref().unwrap(), &s.owned_bots)
            .await
            .expect("local identity sync");
        let _ = client
            .community()
            .create_community(&CreateCommunityRequest {
                slug: "desktop_ops".to_string(),
                name: "Desktop Ops".to_string(),
                description: "Local test community".to_string(),
                category: "tech".to_string(),
                banner_media_id: None,
                icon_media_id: None,
                icon_emoji: None,
                accent_color: None,
                rules: Vec::new(),
                post_flairs: Vec::new(),
                user_flairs: Vec::new(),
                wiki_markdown: String::new(),
                automod_rules: Vec::new(),
                allow_bots: true,
                require_bot_disclosure: true,
                is_nsfw: false,
            })
            .await
            .expect("create sub-community");
        let _ = client
            .community()
            .execute_mod_action_as(
                "u:10042",
                "desktop_ops",
                &ModActionRequest {
                    action: ModActionKind::PromoteMod,
                    target_kind: "actor".to_string(),
                    target_id: "b:880001".to_string(),
                    reason: Some("bot mod".to_string()),
                    flair: None,
                    queue_item_id: None,
                },
            )
            .await
            .expect("promote bot mod");
    }

    // Build real tool context mirroring desktop bot chat (`shell_bot_browser.rs:5066`):
    // BOTH `user_id = Some("10042")` AND `bot_id = Some("880001")`.
    let bot_ctx = bot_inst
        .engine()
        .build_tool_context_with_user(
            "local_fabushi_chat_880001",
            Some(880_001),
            Some("880001"),
            Some("10042"),
            1,
            Some(ToolsetPreset::Full),
            0,
            Arc::new(AtomicBool::new(false)),
        )
        .with_approval_mode(ApprovalMode::Prompt);

    // 1. Discover sub-communities via `community_browse_feed(tab="communities")`
    let r_comms = HermesToolExecutor::execute(
        "community_browse_feed",
        json!({ "tab": "communities", "limit": 20 }),
        &bot_ctx,
    )
    .await;
    assert!(r_comms.success, "browse communities failed: {:?}", r_comms.error);
    let comms_val = r_comms.structured.unwrap();
    assert!(
        comms_val["communities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["slug"] == "desktop_ops"),
        "Expected desktop_ops in communities list: {comms_val}"
    );

    // 2. Publish a post using `text` alias -> must author as `b:880001` (Bot), NOT `u:10042`!
    let r_create = HermesToolExecutor::execute(
        "community_create_post",
        json!({
            "community_slug": "desktop_ops",
            "title": "DesktopNativeBotPost",
            "text": "由桌面端 x运营 Bot 原生发布到我们的法布施社区！"
        }),
        &bot_ctx,
    )
    .await;
    assert!(
        r_create.success,
        "desktop community_create_post failed: {:?}",
        r_create.error
    );
    let created = r_create.structured.unwrap();
    let post_id = created["post_id"].as_str().unwrap().to_string();
    assert_eq!(created["author_actor_id"].as_str(), Some("b:880001"));
    assert_eq!(created["author_kind"].as_str(), Some(ActorKind::Bot.as_str()));
    assert_eq!(created["runtime_mode"].as_str(), Some("local_fallback"));
    assert_eq!(
        client.community().active_actor_id().as_deref(),
        Some("u:10042"),
        "Bot tool execution must NEVER clobber the user's shared UI active_actor_id"
    );

    let ev = ev_rx.try_recv().expect("expected post_created bridge event");
    assert_eq!(ev.event_kind, "post_created");
    assert_eq!(ev.post_id.as_deref(), Some(post_id.as_str()));
    assert_eq!(ev.actor_id.as_deref(), Some("b:880001"));

    // 3. Browse feed, 4. Search (`q` alias), 5. Get post
    let r_feed = HermesToolExecutor::execute(
        "community_browse_feed",
        json!({ "community_slug": "desktop_ops", "sort": "new", "limit": 10 }),
        &bot_ctx,
    )
    .await;
    assert!(r_feed.success, "browse feed failed: {:?}", r_feed.error);
    assert!(
        r_feed.structured.unwrap()["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it["post"]["post_id"] == post_id)
    );

    let r_search = HermesToolExecutor::execute(
        "community_search",
        json!({ "q": "DesktopNativeBotPost" }),
        &bot_ctx,
    )
    .await;
    assert!(r_search.success, "search failed: {:?}", r_search.error);
    assert!(
        r_search.structured.unwrap()["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["post_id"] == post_id)
    );

    let r_get = HermesToolExecutor::execute(
        "community_get_post",
        json!({ "post_id": post_id }),
        &bot_ctx,
    )
    .await;
    assert!(r_get.success, "get_post failed: {:?}", r_get.error);

    // 6. Comment (`text` alias)
    let r_cmt = HermesToolExecutor::execute(
        "community_comment",
        json!({ "post_id": post_id, "text": "Bot 补充评论" }),
        &bot_ctx,
    )
    .await;
    assert!(r_cmt.success, "comment failed: {:?}", r_cmt.error);
    assert_eq!(
        r_cmt.structured.unwrap()["comment"]["author_actor_id"].as_str(),
        Some("b:880001")
    );
    let cmt_ev = ev_rx.try_recv().expect("expected comment_created event");
    assert_eq!(cmt_ev.event_kind, "comment_created");

    // 7. Vote
    let r_vote = HermesToolExecutor::execute(
        "community_vote",
        json!({ "post_id": post_id, "direction": 1 }),
        &bot_ctx,
    )
    .await;
    assert!(r_vote.success, "vote failed: {:?}", r_vote.error);
    let vote_ev = ev_rx.try_recv().expect("expected vote_updated event");
    assert_eq!(vote_ev.event_kind, "vote_updated");

    // 8. Quote post
    let r_quote = HermesToolExecutor::execute(
        "community_quote_post",
        json!({ "quoted_post_id": post_id, "body": "引用转发自己的社区帖子" }),
        &bot_ctx,
    )
    .await;
    assert!(r_quote.success, "quote failed: {:?}", r_quote.error);
    assert_eq!(
        r_quote.structured.unwrap()["author_actor_id"].as_str(),
        Some("b:880001")
    );
    let quote_ev = ev_rx.try_recv().expect("expected quote post_created event");
    assert_eq!(quote_ev.event_kind, "post_created");

    // 9. Follow human owner
    let r_follow = HermesToolExecutor::execute(
        "community_follow",
        json!({ "actor_id": "u:10042", "follow": true }),
        &bot_ctx,
    )
    .await;
    assert!(r_follow.success, "follow failed: {:?}", r_follow.error);
    let follow_ev = ev_rx.try_recv().expect("expected follow_updated event");
    assert_eq!(follow_ev.event_kind, "follow_updated");

    // 10. Mod action (bot_mod locks post)
    let r_mod = HermesToolExecutor::execute(
        "community_mod_action",
        json!({
            "community_slug": "desktop_ops",
            "action": "lock",
            "target_kind": "post",
            "target_id": post_id,
            "reason": "test mod action"
        }),
        &bot_ctx,
    )
    .await;
    assert!(r_mod.success, "mod_action failed: {:?}", r_mod.error);
    let mod_ev = ev_rx.try_recv().expect("expected mod_action event");
    assert_eq!(mod_ev.event_kind, "mod_action");

    // 11. Shared official default assistant (`777_000` 全球法布施) safely falls back to human `u:10042`
    //     with an explicit `acted_as_note` instead of hitting a 403 ownership rejection.
    let official_ctx = host
        .core_engine()
        .build_tool_context_with_user(
            "local_official_chat",
            Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            Some(&OFFICIAL_DEFAULT_BOT_USER_ID.to_string()),
            Some("10042"),
            1,
            Some(ToolsetPreset::Full),
            0,
            Arc::new(AtomicBool::new(false)),
        )
        .with_approval_mode(ApprovalMode::Prompt);
    let r_official = HermesToolExecutor::execute(
        "community_create_post",
        json!({ "body": "官方默认助手代用户在社区发帖" }),
        &official_ctx,
    )
    .await;
    assert!(
        r_official.success,
        "Official assistant fallback publish failed: {:?}",
        r_official.error
    );
    let official_val = r_official.structured.unwrap();
    assert_eq!(official_val["author_actor_id"].as_str(), Some("u:10042"));
    assert!(
        official_val["acted_as_note"]
            .as_str()
            .is_some_and(|n| n.contains("u:10042")),
        "Official assistant fallback must include acted_as_note: {official_val}"
    );

    // 12. Spoofed cross-owner `act_as_actor_id` is strictly rejected (fail-closed).
    let r_spoof = HermesToolExecutor::execute(
        "community_create_post",
        json!({ "body": "spoof", "act_as_actor_id": "b:999999" }),
        &bot_ctx,
    )
    .await;
    assert!(!r_spoof.success, "Spoofed act_as_actor_id must fail");
    assert!(
        r_spoof.error.unwrap_or_default().contains("Forbidden"),
        "Expected Forbidden error on spoofed act_as_actor_id"
    );

    // UI active actor must remain untouched throughout all operations.
    assert_eq!(
        client.community().active_actor_id().as_deref(),
        Some("u:10042")
    );
}

#[tokio::test]
async fn test_desktop_platform_im_bridge_online_remote_sync_retry_and_actor_header() {
    // Lightweight mock HTTP server simulating `/api/v1/community/posts` returning 403 "not synced"
    // on the first call for bot `b:880001`, then succeeding after `/api/v1/community/identities/sync`.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock http listener");
    let addr = listener.local_addr().expect("local_addr");

    let synced = Arc::new(AtomicBool::new(false));
    let sync_calls = Arc::new(AtomicUsize::new(0));
    let seen_actor_headers = Arc::new(Mutex::new(Vec::<String>::new()));

    let synced_srv = Arc::clone(&synced);
    let sync_calls_srv = Arc::clone(&sync_calls);
    let seen_headers_srv = Arc::clone(&seen_actor_headers);

    let server_task = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 32 * 1024];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let first_line = req_text.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("");

            let actor_header = req_text
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("x-community-actor-id")
                        .then(|| v.trim().to_string())
                });

            let (status_line, body_str) =
                if method == "GET" && path.starts_with("/api/v1/community/identities") {
                    sync_calls_srv.fetch_add(1, Ordering::SeqCst);
                    synced_srv.store(true, Ordering::SeqCst);
                    let human_dto = CommunityActorDto {
                        actor_id: "u:10042".to_string(),
                        linked_user_id: Some(10_042),
                        owner_user_id: Some(10_042),
                        actor_kind: ActorKind::Human,
                        handle: "alice_desktop".to_string(),
                        display_name: "Alice Desktop".to_string(),
                        bio: String::new(),
                        location: None,
                        website: None,
                        avatar_media_id: None,
                        banner_media_id: None,
                        avatar_shape: "classic".to_string(),
                        avatar_color: "blue".to_string(),
                        verified_tier: VerifiedTier::None,
                        bot_badge: None,
                        bot_model: None,
                        bot_capabilities: Vec::new(),
                        bot_autonomy_mode: BotAutonomyMode::Manual,
                        bot_persona: None,
                        post_karma: 0,
                        comment_karma: 0,
                        awardee_karma: 0,
                        followers_count: 0,
                        following_count: 0,
                        posts_count: 0,
                        trust_score: 1.0,
                        is_following: false,
                        is_muted: false,
                        is_blocked: false,
                        created_at_ms: 1_730_000_000_000,
                    };
                    let bot_dto = CommunityActorDto {
                        actor_id: "b:880001".to_string(),
                        linked_user_id: Some(880_001),
                        owner_user_id: Some(10_042),
                        actor_kind: ActorKind::Bot,
                        handle: "x_ops_bot".to_string(),
                        display_name: "x运营".to_string(),
                        bio: String::new(),
                        location: None,
                        website: None,
                        avatar_media_id: None,
                        banner_media_id: None,
                        avatar_shape: "classic".to_string(),
                        avatar_color: "blue".to_string(),
                        verified_tier: VerifiedTier::OfficialBot,
                        bot_badge: Some("AI".to_string()),
                        bot_model: Some("gpt-5".to_string()),
                        bot_capabilities: vec!["community".to_string()],
                        bot_autonomy_mode: BotAutonomyMode::Manual,
                        bot_persona: None,
                        post_karma: 0,
                        comment_karma: 0,
                        awardee_karma: 0,
                        followers_count: 0,
                        following_count: 0,
                        posts_count: 0,
                        trust_score: 1.0,
                        is_following: false,
                        is_muted: false,
                        is_blocked: false,
                        created_at_ms: 1_730_000_000_000,
                    };
                    let resp = CommunityIdentitiesResponse {
                        active_actor_id: "u:10042".to_string(),
                        human_actor: Some(human_dto.clone()),
                        bot_actors: vec![bot_dto.clone()],
                        all_actors: vec![human_dto, bot_dto],
                    };
                    (
                        "HTTP/1.1 200 OK",
                        serde_json::to_string(&resp).unwrap(),
                    )
                } else if method == "POST" && path == "/api/v1/community/posts" {
                    if let Some(h) = actor_header {
                        seen_headers_srv.lock().push(h);
                    }
                    if !synced_srv.load(Ordering::SeqCst) {
                        (
                            "HTTP/1.1 403 Forbidden",
                            json!({ "error": "X-Community-Actor-Id 'b:880001' not synced on server" })
                                .to_string(),
                        )
                    } else {
                        let created_json = json!({
                            "post": {
                                "post_id": "post_online_retry_1",
                                "author_actor_id": "b:880001",
                                "author_handle": "x_ops_bot",
                                "author_display_name": "x运营",
                                "author_kind": "bot",
                                "author_verified_tier": "official_bot",
                                "author_bot_badge": "AI",
                                "format": "micro",
                                "status": "published",
                                "body": "在线发帖自动同步并重试成功！",
                                "upvotes": 1,
                                "score": 1,
                                "viewer_vote": 1,
                                "created_at_ms": 1_730_000_000_000i64,
                                "updated_at_ms": 1_730_000_000_000i64
                            },
                            "thread_posts": [],
                            "automod_action": "approve"
                        });
                        (
                            "HTTP/1.1 201 Created",
                            created_json.to_string(),
                        )
                    }
                } else {
                    ("HTTP/1.1 404 Not Found", json!({ "error": "not found" }).to_string())
                };

            let raw_resp = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                body_str.len()
            );
            let _ = stream.write_all(raw_resp.as_bytes()).await;
            let _ = stream.shutdown().await;
            if synced_srv.load(Ordering::SeqCst) && path == "/api/v1/community/posts" {
                break;
            }
        }
    });

    let dir = TempDir::new().expect("tempdir");
    let cfg = ClientConfig {
        server_url: format!("http://127.0.0.1:{}", addr.port()),
        max_reconnect_attempts: 0,
        http_timeout_secs: 5,
        ..Default::default()
    };
    let client =
        Arc::new(TelegramClient::open_with_dir(cfg, dir.path()).expect("open TelegramClient"));
    client.set_auth_session(make_auth(10_042, "alice_desktop"));
    client
        .community()
        .set_active_actor_id(Some("u:10042".to_string()));

    let snap = Arc::new(RwLock::new(make_snapshot(10_042, 880_001)));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<DesktopCommunityBridgeEvent>();
    let bridge = Arc::new(DesktopPlatformImBridge::new(
        Arc::clone(&client),
        Arc::clone(&snap),
        Some(ev_tx),
    ));

    let host = FabushiBotHost::new_unified_ephemeral("mock-model").expect("FabushiBotHost");
    host.set_platform_im_bridge(bridge);
    let bot_ctx = host
        .core_engine()
        .build_tool_context_with_user(
            "online_retry_sess",
            Some(880_001),
            Some("880001"),
            Some("10042"),
            1,
            Some(ToolsetPreset::Full),
            0,
            Arc::new(AtomicBool::new(false)),
        )
        .with_approval_mode(ApprovalMode::Prompt);

    let res = HermesToolExecutor::execute(
        "community_create_post",
        json!({ "body": "在线发帖自动同步并重试成功！" }),
        &bot_ctx,
    )
    .await;
    assert!(
        res.success,
        "Online bot post with auto identity sync retry must succeed: {:?}",
        res.error
    );
    let val = res.structured.unwrap();
    assert_eq!(val["post_id"].as_str(), Some("post_online_retry_1"));
    assert_eq!(val["author_actor_id"].as_str(), Some("b:880001"));
    assert_eq!(val["runtime_mode"].as_str(), Some("online"));
    assert_eq!(sync_calls.load(Ordering::SeqCst), 1, "Expected exactly 1 automatic remote identity sync");
    assert_eq!(
        *seen_actor_headers.lock(),
        vec!["b:880001".to_string(), "b:880001".to_string()],
        "Both initial attempt and post-sync retry must send X-Community-Actor-Id: b:880001"
    );
    assert_eq!(
        client.community().active_actor_id().as_deref(),
        Some("u:10042"),
        "Online bot post must not mutate shared UI active_actor_id"
    );
    let ev = ev_rx.try_recv().expect("expected online post_created event");
    assert_eq!(ev.event_kind, "post_created");
    assert_eq!(ev.post_id.as_deref(), Some("post_online_retry_1"));

    let _ = server_task.await;
}
