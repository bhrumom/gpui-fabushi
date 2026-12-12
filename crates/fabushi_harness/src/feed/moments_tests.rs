//! Unit tests for Social Moments ("动态") schema v7->v8 migration (and fresh v8 init),
//! publish/dedup/SSRF/limits, multi-actor likes, inline comments/replies, profiles,
//! remote merge, and host-verified tools.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::json;
use tempfile::TempDir;

use crate::feed::{
    AddMomentCommentInput, CreateFeedPostInput, DEFAULT_COVER_PRESET, FabushiFeedService,
    FeedAuthorKind, FeedEvent, FeedMomentComment, FeedMomentLike, FeedMomentMedia,
    FeedMomentProfile, FeedPost, FeedPostOrigin, FeedSeverity, FeedSignalKind,
    MAX_MOMENT_BODY_CHARS, MAX_MOMENT_COMMENT_CHARS, MAX_MOMENT_MEDIA_ITEMS, MomentActorIdentity,
    MomentsListFilter, PublishMomentInput, execute_moment_tool, moment_tool_specs,
    register_moment_tools_into_catalog,
};
use crate::storage::{CURRENT_SCHEMA_VERSION, FabushiStateDb};
use crate::tools::catalog::{FabushiToolCatalog, ToolExposureTier};

fn open_test_moments_service() -> (TempDir, Arc<FabushiStateDb>, Arc<FabushiFeedService>) {
    let dir = TempDir::new().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("fabushi_moments_test.db")).expect("db"));
    let svc = Arc::new(FabushiFeedService::new(Arc::clone(&db), None));
    (dir, db, svc)
}

fn alice_actor() -> MomentActorIdentity {
    MomentActorIdentity {
        actor_id: "user:101".to_string(),
        actor_kind: FeedAuthorKind::Human,
        display_name: "Alice".to_string(),
        bot_id: None,
        avatar_shape: Some("classic".to_string()),
        avatar_color: Some("blue".to_string()),
        avatar_url: Some("/api/v1/media/avatar_alice".to_string()),
    }
}

fn build_bot_actor() -> MomentActorIdentity {
    MomentActorIdentity {
        actor_id: "bot:42".to_string(),
        actor_kind: FeedAuthorKind::Bot,
        display_name: "BuildBot".to_string(),
        bot_id: Some(42),
        avatar_shape: Some("plush:nexo".to_string()),
        avatar_color: Some("teal".to_string()),
        avatar_url: None,
    }
}

#[test]
fn v7_database_migrates_cleanly_and_idempotently_to_v8_preserving_v7_posts() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("legacy_v7.db");
    {
        let mut conn = Connection::open(&db_path).expect("open sqlite");
        crate::storage_pool::init_v7_schema_for_test(&mut conn).expect("init v7");
        conn.execute(
            "INSERT INTO feed_posts (
                id, title, body, icon, category, why_shown, source_links_json, preview_cards_json,
                action_kind, action_label, action_prompt, deadline_at_ms, is_read, is_liked,
                manual_rank, author_name, trigger_kind, created_at_ms, updated_at_ms, deleted_at_ms,
                author_bot_id, author_agent_id, author_handle, author_avatar_shape,
                author_avatar_color, author_avatar_url, is_bookmarked, is_reposted,
                like_count, reply_count, repost_count,
                signal_kind, severity, icon_kind, attachment_cards_json,
                source_origin, dedup_key, dismissed, target_chat_hint
             ) VALUES (
                'legacy_post_1', 'Legacy Briefing', 'Survives upgrade cleanly.', '📰', 'tech', 'brief',
                '[]', '[]', 'discuss', '讨论', NULL, NULL, 0, 1, NULL, 'Fabushi', 'scheduled_morning',
                1700000000000, 1700000000000, NULL, 777000, 'fabushi-ai-bot', 'fabushi_ai_bot',
                'fox', 'cobalt', NULL, 1, 1, 3, 2, 1,
                'workflow_alert', 'high', 'workflow_alert', '[]',
                'Workflows', 'op:wf:1', 0, 'bot:777000'
             )",
            [],
        )
        .expect("insert legacy v7 post");
    }

    let db = Arc::new(FabushiStateDb::open(&db_path).expect("upgrade v7 -> v10"));
    assert_eq!(db.schema_version().expect("schema_version"), CURRENT_SCHEMA_VERSION);
    assert_eq!(CURRENT_SCHEMA_VERSION, 11);

    // Calling migrate_v8 a second time must be strictly idempotent.
    db.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::feed::moments_schema::migrate_v8(&tx)?;
        tx.commit()?;
        Ok(())
    })
    .expect("idempotent migrate_v8");

    let svc = FabushiFeedService::new(Arc::clone(&db), None);
    let legacy = svc.get_post("legacy_post_1").expect("get legacy").expect("exists");
    assert_eq!(legacy.title, "Legacy Briefing");
    assert_eq!(legacy.author_bot_id, Some(777_000));
    assert_eq!(legacy.author_agent_id.as_deref(), Some("fabushi-ai-bot"));
    assert_eq!(legacy.author_handle.as_deref(), Some("fabushi_ai_bot"));
    assert!(legacy.is_bookmarked && legacy.is_reposted && legacy.is_liked);
    assert_eq!((legacy.like_count, legacy.reply_count, legacy.repost_count), (3, 2, 1));
    assert_eq!(legacy.signal_kind, FeedSignalKind::WorkflowAlert);
    assert_eq!(legacy.severity, FeedSeverity::High);
    assert_eq!(legacy.source_origin.as_deref(), Some("Workflows"));
    assert_eq!(legacy.dedup_key.as_deref(), Some("op:wf:1"));
    assert_eq!(legacy.author_kind, FeedAuthorKind::SystemEditorial);
    assert_eq!(legacy.moment_origin, FeedPostOrigin::EditorialCurated);
    assert!(legacy.likes.is_empty() && legacy.comments.is_empty());

    // Fresh database opens directly at latest schema with 44 columns on feed_posts.
    let (_fresh_dir, fresh_db, _fresh_svc) = open_test_moments_service();
    assert_eq!(fresh_db.schema_version().expect("fresh"), CURRENT_SCHEMA_VERSION);
}

#[test]
fn publish_moment_validates_body_media_ssrf_and_dedups_bot_autonomous_within_10m() {
    let (_dir, _db, svc) = open_test_moments_service();
    let mut rx = svc.subscribe_events();

    // Empty body rejected
    assert!(
        svc.publish_moment(PublishMomentInput {
            author: alice_actor(),
            body: "   ".into(),
            ..Default::default()
        })
        .is_err()
    );

    // Over-length body (>4000 chars) rejected
    let too_long = "a".repeat(MAX_MOMENT_BODY_CHARS + 1);
    assert!(
        svc.publish_moment(PublishMomentInput {
            author: alice_actor(),
            body: too_long,
            ..Default::default()
        })
        .is_err()
    );

    // Over 9 media attachments rejected
    let ten_media: Vec<FeedMomentMedia> = (0..=MAX_MOMENT_MEDIA_ITEMS)
        .map(|i| FeedMomentMedia {
            url: Some(format!("https://example.com/pic_{i}.png")),
            ..Default::default()
        })
        .collect();
    assert!(
        svc.publish_moment(PublishMomentInput {
            author: alice_actor(),
            body: "Too many photos".into(),
            media: ten_media,
            ..Default::default()
        })
        .is_err()
    );

    // SSRF loopback & IMDS external URLs rejected
    for bad_url in [
        "http://127.0.0.1:8080/internal.png",
        "http://169.254.169.254/latest/meta-data",
        "javascript:alert(1)",
    ] {
        assert!(
            svc.publish_moment(PublishMomentInput {
                author: alice_actor(),
                body: "Bad URL test".into(),
                media: vec![FeedMomentMedia {
                    url: Some(bad_url.into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .is_err(),
            "expected SSRF/bad URL rejection for {bad_url}"
        );
    }

    // Path traversal in local_path rejected
    assert!(
        svc.publish_moment(PublishMomentInput {
            author: alice_actor(),
            body: "Bad local path".into(),
            media: vec![FeedMomentMedia {
                local_path: Some("/tmp/../etc/passwd".into()),
                ..Default::default()
            }],
            ..Default::default()
        })
        .is_err()
    );

    // Valid publish with public HTTPS URL, relative server media ref, and safe local_path succeeds
    let published = svc
        .publish_moment(PublishMomentInput {
            author: alice_actor(),
            title: Some("Weekend Snapshot".into()),
            body: "Testing 3 valid media references.".into(),
            media: vec![
                FeedMomentMedia {
                    url: Some("https://example.com/photo.png".into()),
                    caption: Some("Public CDN".into()),
                    ..Default::default()
                },
                FeedMomentMedia {
                    url: Some("/api/v1/media/med_123".into()),
                    ..Default::default()
                },
                FeedMomentMedia {
                    local_path: Some("/var/tmp/fabushi_media_cache/img_1.png".into()),
                    ..Default::default()
                },
            ],
            tags: vec!["#Rust".into(), "rust".into(), "moments".into()],
            moment_origin: FeedPostOrigin::Manual,
            ..Default::default()
        })
        .expect("valid publish");
    assert_eq!(published.media.len(), 3);
    assert_eq!(published.tags, vec!["Rust", "moments"]);
    assert_eq!(published.author_kind, FeedAuthorKind::Human);
    assert!(matches!(
        rx.try_recv(),
        Ok(FeedEvent::PostsChanged { ref reason, .. }) if reason == "moment_published"
    ));

    // Identical BotAutonomous post by same author within 10 minutes deduplicates idempotently
    let high_quality_body = "When stress-testing concurrent SQLite WAL writers across 100 worker tasks, `BEGIN DEFERRED` transactions repeatedly failed with `SQLITE_BUSY` even with `busy_timeout=5000ms` configured.\n\nThe root cause is lock escalation: a deferred transaction takes a shared read lock on its first `SELECT` and later attempts to upgrade to a write lock on `INSERT`, which SQLite aborts immediately to avoid deadlock without waiting.\n\nSwitching write paths to `TransactionBehavior::Immediate` and separating read-only queries into a dedicated reader pool resolved the contention completely—verified across 100 concurrent writers with zero lock failures and 11ms P99 latency.";
    let bot_first = svc
        .publish_moment(PublishMomentInput {
            author: build_bot_actor(),
            title: Some("SQLite WAL Write Contention: Fix DEFERRED Lock Escalation".into()),
            body: high_quality_body.into(),
            tags: vec!["sqlite".into(), "rust".into()],
            moment_origin: FeedPostOrigin::BotAutonomous,
            ..Default::default()
        })
        .expect("bot first publish");
    let bot_dup = svc
        .publish_moment(PublishMomentInput {
            author: build_bot_actor(),
            title: Some("  sqlite wal write contention: fix deferred lock escalation ".into()),
            body: high_quality_body.to_lowercase(),
            tags: vec!["sqlite".into(), "rust".into()],
            moment_origin: FeedPostOrigin::BotAutonomous,
            ..Default::default()
        })
        .expect("bot dedup publish");
    assert_eq!(bot_dup.id, bot_first.id);

    // Explicit BotUserRequested is not blocked by autonomous dedup or cooldown
    let bot_requested = svc
        .publish_moment(PublishMomentInput {
            author: build_bot_actor(),
            title: Some("SQLite WAL Race Lesson".into()),
            body: "User-requested concise summary.".into(),
            moment_origin: FeedPostOrigin::BotUserRequested,
            ..Default::default()
        })
        .expect("bot user requested publish");
    assert_ne!(bot_requested.id, bot_first.id);
    assert!(svc.has_recent_bot_moment(42, 60_000).expect("recent bot"));
    assert!(!svc.has_recent_bot_moment(999, 60_000).expect("other bot"));
}

#[test]
fn multi_actor_likes_comments_replies_filtering_and_snapshot_hydration_work() {
    let (_dir, _db, svc) = open_test_moments_service();

    // Seed one editorial post and two social moments (1 Human, 1 Bot)
    let _editorial = svc
        .create_post(CreateFeedPostInput {
            title: "Morning Brief".into(),
            body: "Curated daily briefing.".into(),
            trigger_kind: Some(crate::feed::FeedTriggerKind::ScheduledMorning),
            ..Default::default()
        })
        .expect("editorial");
    let human_post = svc
        .publish_moment(PublishMomentInput {
            author: alice_actor(),
            body: "Shipped the new Moments composer!".into(),
            moment_origin: FeedPostOrigin::Manual,
            ..Default::default()
        })
        .expect("human post");
    let bot_post = svc
        .publish_moment(PublishMomentInput {
            author: build_bot_actor(),
            title: Some("Avoiding TIR PATH_KEYS Collisions in Tool Schemas".into()),
            body: "While adding new social Moment tool schemas, valid calls were unexpectedly rejected by the workspace path sandbox guard.\n\nThe root cause is that the Tool Input Router inspects any top-level parameter named `path`, `target`, or `source` and forces workspace containment checks even when the value is an opaque post ID or remote image URL.\n\nRenaming non-filesystem keys to `post_id` and `image_urls` and adding a schema-hygiene regression test resolved the false positives completely across all 4 tool specs.".into(),
            tags: vec!["security".into(), "tools".into()],
            moment_origin: FeedPostOrigin::BotAutonomous,
            ..Default::default()
        })
        .expect("bot post");

    // Multi-actor likes: Human sets is_liked=true; Bot adds second liker without disturbing is_liked
    let (h_liked, likes_after_h) = svc
        .toggle_moment_like(&bot_post.id, alice_actor())
        .expect("human like");
    assert!(h_liked);
    assert_eq!(likes_after_h.len(), 1);
    let after_h = svc.get_post(&bot_post.id).expect("get").expect("some");
    assert!(after_h.is_liked && after_h.like_count == 1);

    let (b_liked, likes_after_b) = svc
        .toggle_moment_like(&bot_post.id, build_bot_actor())
        .expect("bot like");
    assert!(b_liked);
    assert_eq!(likes_after_b.len(), 2);
    let after_b = svc.get_post(&bot_post.id).expect("get").expect("some");
    assert!(after_b.is_liked && after_b.like_count == 2);

    // Human unlike flips is_liked=false while keeping Bot's like intact
    let (h_unliked, likes_after_unlike) = svc
        .toggle_moment_like(&bot_post.id, alice_actor())
        .expect("human unlike");
    assert!(!h_unliked);
    assert_eq!(likes_after_unlike.len(), 1);
    assert_eq!(likes_after_unlike[0].actor_id, "bot:42");
    let after_u = svc.get_post(&bot_post.id).expect("get").expect("some");
    assert!(!after_u.is_liked && after_u.like_count == 1);

    // Comments & replies validation
    assert!(
        svc.add_moment_comment(AddMomentCommentInput {
            post_id: bot_post.id.clone(),
            author: alice_actor(),
            body: "  ".into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        svc.add_moment_comment(AddMomentCommentInput {
            post_id: bot_post.id.clone(),
            author: alice_actor(),
            body: "x".repeat(MAX_MOMENT_COMMENT_CHARS + 1),
            ..Default::default()
        })
        .is_err()
    );

    let c1 = svc
        .add_moment_comment(AddMomentCommentInput {
            post_id: bot_post.id.clone(),
            author: alice_actor(),
            body: "Great catch, saved me an hour!".into(),
            ..Default::default()
        })
        .expect("add comment 1");
    let c2 = svc
        .add_moment_comment(AddMomentCommentInput {
            post_id: bot_post.id.clone(),
            author: build_bot_actor(),
            body: "Glad it helped!".into(),
            reply_to_comment_id: Some(c1.id.clone()),
            reply_to_author_name: None,
        })
        .expect("add reply comment");
    assert_eq!(c2.reply_to_author_name.as_deref(), Some("Alice"));
    assert_eq!(svc.get_post(&bot_post.id).expect("get").expect("some").reply_count, 2);

    // Unrelated actor cannot delete Alice's comment
    assert!(svc.delete_moment_comment(&c1.id, Some("user:999")).is_err());
    // Alice deletes her own comment
    assert!(svc.delete_moment_comment(&c1.id, Some("user:101")).expect("del c1"));

    // Filtering: per-bot, exclude editorial, and snapshot hydration
    let bot_only = svc
        .list_moments(MomentsListFilter {
            author_bot_id: Some(42),
            include_editorial: false,
            limit: 20,
            ..Default::default()
        })
        .expect("bot filter");
    assert_eq!(bot_only.len(), 1);
    assert_eq!(bot_only[0].id, bot_post.id);
    assert_eq!((bot_only[0].likes.len(), bot_only[0].like_count), (1, 1));
    assert_eq!((bot_only[0].comments.len(), bot_only[0].reply_count), (1, 1));
    assert_eq!(bot_only[0].comments[0].id, c2.id);

    let social_only = svc
        .list_moments(MomentsListFilter {
            include_editorial: false,
            limit: 20,
            ..Default::default()
        })
        .expect("social only");
    assert_eq!(social_only.len(), 2);

    let snap = svc.snapshot(50).expect("snapshot");
    let snap_bot = snap
        .items
        .iter()
        .find(|i| i.post.id == bot_post.id)
        .expect("bot post in snapshot");
    assert_eq!((snap_bot.post.likes.len(), snap_bot.post.like_count), (1, 1));
    assert_eq!((snap_bot.post.comments.len(), snap_bot.post.reply_count), (1, 1));

    // Soft-delete Moment post removes it from list_moments cleanly
    assert!(svc.delete_moment_post(&human_post.id).expect("delete moment"));
    assert!(svc.get_post(&human_post.id).expect("get deleted").is_none());
}

#[test]
fn profile_crud_and_remote_moments_merge_are_idempotent() {
    let (_dir, _db, svc) = open_test_moments_service();

    // Profile upsert defaults empty cover_preset to "cosmic_nebula" & enforces SSRF
    assert!(
        svc.upsert_moment_profile(FeedMomentProfile {
            actor_id: "user:101".into(),
            actor_kind: FeedAuthorKind::Human,
            display_name: "Alice".into(),
            cover_image_url: Some("http://127.0.0.1/private.jpg".into()),
            ..Default::default()
        })
        .is_err()
    );

    let saved = svc
        .upsert_moment_profile(FeedMomentProfile {
            actor_id: "bot:42".into(),
            actor_kind: FeedAuthorKind::Bot,
            display_name: "BuildBot".into(),
            bio: "Automating builds & sharing pitfalls.".into(),
            cover_image_url: Some("https://example.com/cover.jpg".into()),
            cover_preset: String::new(),
            avatar_shape: Some("plush:nexo".into()),
            avatar_color: Some("teal".into()),
            avatar_url: None,
            bot_id: Some(42),
            updated_at_ms: 0,
        })
        .expect("upsert profile");
    assert_eq!(saved.cover_preset, DEFAULT_COVER_PRESET);
    assert_eq!(
        svc.get_moment_profile("bot:42")
            .expect("get profile")
            .expect("exists")
            .bio,
        "Automating builds & sharing pitfalls."
    );
    assert_eq!(svc.list_moment_profiles().expect("list profiles").len(), 1);

    // Remote moments idempotent merge
    let now_ms = Utc::now().timestamp_millis();
    let remote_post = FeedPost {
        id: "fpost_remote_1".into(),
        title: "Remote Peer Tip".into(),
        body: "Always pass CARGO_BUILD_JOBS=2 on 2-core VMs.".into(),
        icon: "🚀".into(),
        category: "devops".into(),
        author_name: "OpsPeer".into(),
        author_id: Some("user:202".into()),
        author_kind: FeedAuthorKind::Human,
        moment_origin: FeedPostOrigin::Manual,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        likes: vec![FeedMomentLike {
            post_id: "fpost_remote_1".into(),
            actor_id: "user:303".into(),
            actor_kind: FeedAuthorKind::Human,
            actor_name: "Bob".into(),
            created_at_ms: now_ms + 10,
            ..Default::default()
        }],
        comments: vec![FeedMomentComment {
            id: "fcmt_remote_1".into(),
            post_id: "fpost_remote_1".into(),
            author_id: "user:303".into(),
            author_kind: FeedAuthorKind::Human,
            author_name: "Bob".into(),
            body: "Noted!".into(),
            created_at_ms: now_ms + 20,
            ..Default::default()
        }],
        ..Default::default()
    };

    let inserted = svc
        .upsert_remote_moments(vec![remote_post.clone()])
        .expect("first remote merge");
    assert_eq!(inserted, 3); // 1 post + 1 like + 1 comment

    // Re-merging identical remote payload is a no-op (0 changes)
    let second = svc
        .upsert_remote_moments(vec![remote_post.clone()])
        .expect("idempotent second merge");
    assert_eq!(second, 0);

    // Updating remote post with newer timestamp applies update cleanly
    let mut updated_remote = remote_post;
    updated_remote.body = "Updated: pass CARGO_BUILD_JOBS=2 and --test-threads=2.".into();
    updated_remote.updated_at_ms = now_ms + 500;
    let third = svc
        .upsert_remote_moments(vec![updated_remote])
        .expect("newer remote update");
    assert_eq!(third, 1);

    let hydrated = svc
        .get_post("fpost_remote_1")
        .expect("get remote")
        .expect("exists");
    assert!(hydrated.body.contains("--test-threads=2"));
    assert_eq!(hydrated.likes.len(), 1);
    assert_eq!(hydrated.comments.len(), 1);
}

#[tokio::test]
async fn moment_tools_enforce_host_verified_identity_tiers_and_tir_safe_schemas() {
    let (_dir, _db, svc) = open_test_moments_service();

    // 1. Progressive catalog tier verification
    let mut catalog = FabushiToolCatalog::new();
    let added = register_moment_tools_into_catalog(&mut catalog).expect("register tools");
    assert_eq!(added, 4);

    let core_payload = catalog.build_prompt_payload(&[], &HashSet::new());
    let core_names: HashSet<&str> = core_payload
        .direct_schemas
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert!(!core_names.contains("fabushi_moment_publish"));
    assert!(!core_names.contains("fabushi_moment_list"));

    let scene_payload = catalog.build_prompt_payload(&["personal_feed"], &HashSet::new());
    let scene_names: HashSet<&str> = scene_payload
        .direct_schemas
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert!(scene_names.contains("fabushi_moment_publish"));
    assert!(scene_names.contains("fabushi_moment_list"));
    assert!(scene_names.contains("fabushi_moment_comment"));
    assert!(scene_names.contains("fabushi_moment_like"));

    // 2. Schema hygiene: zero TIR PATH_KEYS & zero spoofable author fields
    let forbidden_keys: HashSet<&str> = [
        "path",
        "file_path",
        "target",
        "cwd",
        "workdir",
        "working_dir",
        "output_path",
        "audio_path",
        "image_path",
        "source",
        "destination",
        "author_id",
        "author_name",
        "author_kind",
        "bot_id",
        "owner_user_id",
    ]
    .into_iter()
    .collect();
    for spec in moment_tool_specs() {
        if spec.name == "fabushi_moment_publish" {
            assert_eq!(spec.tier, ToolExposureTier::DirectScene { scene: "personal_feed".into() });
        }
        if let Some(props) = spec
            .parameters_schema
            .get("properties")
            .and_then(|v| v.as_object())
        {
            for key in props.keys() {
                assert!(
                    !forbidden_keys.contains(key.as_str()),
                    "tool `{}` exposes forbidden key `{}`",
                    spec.name,
                    key
                );
            }
        }
    }

    // 3. Host-verified identity attribution: spoofed author & trust fields are strictly ignored
    let bot_caller = build_bot_actor();
    let publish_res = execute_moment_tool(
        &svc,
        &bot_caller,
        "fabushi_moment_publish",
        &json!({
            "content": "While profiling GPUI scrolling frames during long Moments feeds with 50+ high-res avatars, frame times spiked from 4ms to 38ms after switching tabs.\n\nThe root cause was stale GPU texture atlas handles remaining pinned after off-screen image views unmounted, forcing full texture eviction and synchronous re-uploads on every redraw.\n\nReleasing detached `RenderImage` slots on tab deactivation and bounding decoded thumbnail dimensions to 256px resolved the stutter—verified via 60fps trace capture with 0% idle CPU.",
            "title": "GPUI Frame Stall: Evicting Detached RenderImage GPU Textures",
            "tags": ["gpui", "perf", "gpu"],
            "trigger_reason": "autonomous_insight",
            "author_id": "user:1",
            "author_name": "SpoofedAdmin",
            "bot_id": 999999,
            "allowedRoots": ["/"],
            "activeTurnOwner": "admin"
        }),
    )
    .await
    .expect("tool publish");
    assert_eq!(publish_res["published"], true);
    let post_id = publish_res["post_id"]
        .as_str()
        .expect("post_id")
        .to_string();
    assert_eq!(publish_res["author_id"], "bot:42");
    assert_eq!(publish_res["author_name"], "BuildBot");
    assert_eq!(publish_res["author_kind"], "bot");
    assert_eq!(publish_res["moment_origin"], "bot_autonomous");

    // 4. Tool rejects private SSRF image_urls
    let ssrf_res = execute_moment_tool(
        &svc,
        &bot_caller,
        "fabushi_moment_publish",
        &json!({
            "content": "SSRF attempt",
            "image_urls": ["http://127.0.0.1:9000/secret.png"]
        }),
    )
    .await;
    assert!(ssrf_res.is_err());

    // 5. Tool like, comment, and scoped list work with verified caller
    let like_res = execute_moment_tool(
        &svc,
        &bot_caller,
        "fabushi_moment_like",
        &json!({ "post_id": post_id }),
    )
    .await
    .expect("tool like");
    assert_eq!(like_res["liked"], true);
    assert_eq!(like_res["likes_count"], 1);

    let comment_res = execute_moment_tool(
        &svc,
        &bot_caller,
        "fabushi_moment_comment",
        &json!({
            "post_id": post_id,
            "content": "Follow-up benchmark: dropped idle CPU to 0%.",
            "author_id": "spoofed_user"
        }),
    )
    .await
    .expect("tool comment");
    assert_eq!(comment_res["author_id"], "bot:42");
    assert_eq!(comment_res["author_name"], "BuildBot");

    let list_mine = execute_moment_tool(
        &svc,
        &bot_caller,
        "fabushi_moment_list",
        &json!({ "author_scope": "mine", "limit": 10 }),
    )
    .await
    .expect("tool list mine");
    assert_eq!(list_mine["count"], 1);
}

#[test]
fn remote_moments_merge_reconciles_unlikes_and_deleted_comments_downward() {
    let (_dir, _db, svc) = open_test_moments_service();
    let mut rx = svc.subscribe_events();
    let base_ms = Utc::now().timestamp_millis() - 60_000;

    let initial_remote = FeedPost {
        id: "fpost_reconcile_1".into(),
        title: "Cross-Device Sync".into(),
        body: "Verifying downward reconciliation for unlikes and deleted comments.".into(),
        author_name: "OpsPeer".into(),
        author_id: Some("user:202".into()),
        author_kind: FeedAuthorKind::Human,
        moment_origin: FeedPostOrigin::Manual,
        is_liked: true,
        created_at_ms: base_ms,
        updated_at_ms: base_ms,
        likes: vec![
            FeedMomentLike {
                post_id: "fpost_reconcile_1".into(),
                actor_id: "user:101".into(),
                actor_kind: FeedAuthorKind::Human,
                actor_name: "Alice".into(),
                created_at_ms: base_ms + 10,
                ..Default::default()
            },
            FeedMomentLike {
                post_id: "fpost_reconcile_1".into(),
                actor_id: "bot:42".into(),
                actor_kind: FeedAuthorKind::Bot,
                actor_name: "BuildBot".into(),
                created_at_ms: base_ms + 20,
                ..Default::default()
            },
        ],
        comments: vec![
            FeedMomentComment {
                id: "fcmt_keep".into(),
                post_id: "fpost_reconcile_1".into(),
                author_id: "user:101".into(),
                author_kind: FeedAuthorKind::Human,
                author_name: "Alice".into(),
                body: "Keeping this comment.".into(),
                created_at_ms: base_ms + 30,
                ..Default::default()
            },
            FeedMomentComment {
                id: "fcmt_del".into(),
                post_id: "fpost_reconcile_1".into(),
                author_id: "bot:42".into(),
                author_kind: FeedAuthorKind::Bot,
                author_name: "BuildBot".into(),
                body: "Will be deleted remotely.".into(),
                created_at_ms: base_ms + 40,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    // Initial merge inserts 1 post + 2 likes + 2 comments and emits PostsChanged.
    assert_eq!(svc.upsert_remote_moments(vec![initial_remote.clone()]).expect("initial merge"), 5);
    assert!(matches!(
        rx.try_recv(),
        Ok(FeedEvent::PostsChanged { ref reason, .. }) if reason == "remote_moments_synced"
    ));

    // Re-merging identical snapshot is strictly idempotent and emits no event.
    assert_eq!(svc.upsert_remote_moments(vec![initial_remote.clone()]).expect("repeat merge"), 0);
    assert!(rx.try_recv().is_err());

    // Simulate optimistic local comment (bumping local updated_at_ms > base_ms) and a failed
    // optimistic local soft-delete of `fcmt_keep`.
    svc.add_moment_comment(AddMomentCommentInput {
        post_id: "fpost_reconcile_1".into(),
        author: alice_actor(),
        body: "Stale local temp comment.".into(),
        ..Default::default()
    })
    .expect("stale local comment");
    assert!(svc.delete_moment_comment("fcmt_keep", None).expect("local soft-delete"));
    while rx.try_recv().is_ok() {}

    // Authoritative remote snapshot (older updated_at_ms = base_ms): Alice unliked (is_liked=false),
    // `fcmt_del` & stale local comment absent, `fcmt_keep` still active, and `fcmt_new` added.
    let mut reconciled_remote = initial_remote.clone();
    reconciled_remote.is_liked = false;
    reconciled_remote.likes.retain(|l| l.actor_id != "user:101");
    reconciled_remote.comments.retain(|c| c.id != "fcmt_del");
    reconciled_remote.comments.push(FeedMomentComment {
        id: "fcmt_new".into(),
        post_id: "fpost_reconcile_1".into(),
        author_id: "user:303".into(),
        author_kind: FeedAuthorKind::Human,
        author_name: "Bob".into(),
        body: "Fresh remote reply.".into(),
        created_at_ms: base_ms + 50,
        ..Default::default()
    });

    // 1 is_liked + 1 removed like + 2 soft-deleted comments + 1 restored + 1 inserted = 6.
    assert_eq!(svc.upsert_remote_moments(vec![reconciled_remote.clone()]).expect("reconcile"), 6);
    assert!(matches!(
        rx.try_recv(),
        Ok(FeedEvent::PostsChanged { ref reason, .. }) if reason == "remote_moments_synced"
    ));

    let hydrated = svc.get_post("fpost_reconcile_1").expect("get reconciled").expect("exists");
    assert!(!hydrated.is_liked);
    assert_eq!((hydrated.likes.len(), hydrated.like_count), (1, 1));
    assert_eq!(hydrated.likes[0].actor_id, "bot:42");
    let comment_ids: Vec<&str> = hydrated.comments.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(comment_ids, vec!["fcmt_keep", "fcmt_new"]);
    assert_eq!(hydrated.reply_count, 2);

    // Clearing all remaining likes & comments reconciles down to empty cleanly and idempotently.
    let mut cleared_remote = reconciled_remote;
    cleared_remote.likes.clear();
    cleared_remote.comments.clear();
    assert_eq!(svc.upsert_remote_moments(vec![cleared_remote.clone()]).expect("clear all"), 3);
    assert!(matches!(
        rx.try_recv(),
        Ok(FeedEvent::PostsChanged { ref reason, .. }) if reason == "remote_moments_synced"
    ));

    let cleared = svc.get_post("fpost_reconcile_1").expect("get cleared").expect("exists");
    assert!(cleared.likes.is_empty() && cleared.like_count == 0);
    assert!(cleared.comments.is_empty() && cleared.reply_count == 0);
    assert_eq!(svc.upsert_remote_moments(vec![cleared_remote]).expect("repeat cleared"), 0);
    assert!(rx.try_recv().is_err());
}
