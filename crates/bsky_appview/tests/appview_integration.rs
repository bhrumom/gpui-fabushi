//! Comprehensive end-to-end integration tests for `bsky_appview` (`BSKY-F11`..`BSKY-F13`).
//!
//! Exercises real SQLite WAL 21-collection indexing, Tantivy 0.22 BM25 search, `image 0.25`
//! thumbnail proxy, live in-process + HTTP `FeedGenService`, live `OzoneService`, and all 5
//! Bluesky safety gates over real HTTP connections.

mod support;

use chrono::Utc;
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::com_atproto::sync::{
    JetstreamCommit, JetstreamEvent, JetstreamEventKind,
};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEvent, ModEventLabel, OzoneSubject,
};
use atproto_core::repo::BlobRef;
use atproto_core::syntax::{Datetime, Did, Nsid, RecordKey, TidGenerator};
use bsky_appview::INDEXED_COLLECTIONS;
use bsky_feedgen::{FeedGenConfig, FeedGenService};
use bsky_ozone::{OzoneCaller, OzoneConfig, OzoneService};

use support::{
    TestActor, ingest_account, ingest_commit, ingest_delete, make_rgba8_png, register_actor,
    spawn_appview, spawn_router,
};

#[tokio::test]
async fn test_21_collection_plugin_indexer_counts_and_repo_rev() {
    assert_eq!(INDEXED_COLLECTIONS.len(), 21);

    let tmp = TempDir::new().unwrap();
    let secret = b"appview-test-secret-0123456789".to_vec();
    let (svc, base, _h) = spawn_appview(tmp.path(), "did:web:appview.local", Some(secret.clone())).await;
    let client = Client::new();
    let tid = TidGenerator::new();

    let alice = TestActor::new("did:plc:alice111111111111111111", "alice.test");
    let bob = TestActor::new("did:plc:bob22222222222222222222", "bob.test");
    register_actor(&svc, &alice);
    register_actor(&svc, &bob);
    ingest_account(&svc, &alice.did, true);

    let now = Datetime::now().to_string();

    // 1. app.bsky.actor.profile
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.actor.profile",
        "self",
        json!({
            "$type": "app.bsky.actor.profile",
            "displayName": "Alice Rust",
            "description": "Building ATProto in Rust",
            "createdAt": now
        }),
    );
    // 2. app.bsky.actor.status
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.actor.status",
        "self",
        json!({
            "$type": "app.bsky.actor.status",
            "status": "app.bsky.actor.status#live",
            "durationMinutes": 60,
            "createdAt": now
        }),
    );
    // 3. app.bsky.feed.post (root)
    let (post1_uri, post1_cid, _) = ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.post",
        "3k2postroot01",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Hello 21-collection world #rust",
            "tags": ["rust"],
            "createdAt": now
        }),
    );
    // Reply + Quote posts to exercise reply_count & quote_count
    let (_reply_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.post",
        "3k2reply00001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Replying to Alice!",
            "reply": {
                "root": { "uri": post1_uri, "cid": post1_cid.to_string() },
                "parent": { "uri": post1_uri, "cid": post1_cid.to_string() }
            },
            "createdAt": now
        }),
    );
    let (_quote_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.post",
        "3k2quote00001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Quoting Alice!",
            "embed": {
                "$type": "app.bsky.embed.record",
                "record": { "uri": post1_uri, "cid": post1_cid.to_string() }
            },
            "createdAt": now
        }),
    );
    // 4. app.bsky.feed.like
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.like",
        "3k2like000001",
        json!({
            "$type": "app.bsky.feed.like",
            "subject": { "uri": post1_uri, "cid": post1_cid.to_string() },
            "createdAt": now
        }),
    );
    // 5. app.bsky.feed.repost
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.repost",
        "3k2repost0001",
        json!({
            "$type": "app.bsky.feed.repost",
            "subject": { "uri": post1_uri, "cid": post1_cid.to_string() },
            "createdAt": now
        }),
    );
    // 6. app.bsky.feed.generator
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.generator",
        "rust-feed",
        json!({
            "$type": "app.bsky.feed.generator",
            "did": "did:web:fg.local",
            "displayName": "Rust Feed",
            "createdAt": now
        }),
    );
    // 7. app.bsky.feed.threadgate
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.threadgate",
        "3k2postroot01",
        json!({
            "$type": "app.bsky.feed.threadgate",
            "post": post1_uri,
            "allow": [{ "$type": "app.bsky.feed.threadgate#followerRule" }],
            "createdAt": now
        }),
    );
    // 8. app.bsky.feed.postgate
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.postgate",
        "3k2postroot01",
        json!({
            "$type": "app.bsky.feed.postgate",
            "post": post1_uri,
            "embeddingRules": [],
            "createdAt": now
        }),
    );
    // 9. app.bsky.graph.follow
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.graph.follow",
        "3k2follow0001",
        json!({
            "$type": "app.bsky.graph.follow",
            "subject": alice.did.as_str(),
            "createdAt": now
        }),
    );
    // 10. app.bsky.graph.block
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.graph.block",
        "3k2block00001",
        json!({
            "$type": "app.bsky.graph.block",
            "subject": "did:plc:carol333333333333333333",
            "createdAt": now
        }),
    );
    // 11. app.bsky.graph.list
    let (list_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.graph.list",
        "3k2list000001",
        json!({
            "$type": "app.bsky.graph.list",
            "purpose": "app.bsky.graph.defs#curatelist",
            "name": "Rust Devs",
            "createdAt": now
        }),
    );
    // 12. app.bsky.graph.listitem
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.graph.listitem",
        "3k2listitem01",
        json!({
            "$type": "app.bsky.graph.listitem",
            "subject": bob.did.as_str(),
            "list": list_uri,
            "createdAt": now
        }),
    );
    // 13. app.bsky.graph.listblock
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.graph.listblock",
        "3k2listblk001",
        json!({
            "$type": "app.bsky.graph.listblock",
            "subject": list_uri,
            "createdAt": now
        }),
    );
    // 14. app.bsky.graph.starterpack
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.graph.starterpack",
        "3k2sp00000001",
        json!({
            "$type": "app.bsky.graph.starterpack",
            "name": "Rust Starter Pack",
            "list": list_uri,
            "createdAt": now
        }),
    );
    // 15. app.bsky.graph.verification (register bob as a trusted verifier)
    svc.add_trusted_verifier(bob.did.clone());
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.graph.verification",
        "3k2verify0001",
        json!({
            "$type": "app.bsky.graph.verification",
            "subject": alice.did.as_str(),
            "handle": "alice.test",
            "displayName": "Alice Rust",
            "createdAt": now
        }),
    );
    // 16. app.bsky.labeler.service
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.labeler.service",
        "self",
        json!({
            "$type": "app.bsky.labeler.service",
            "policies": { "labelValues": ["bot", "spam"] },
            "createdAt": now
        }),
    );
    // 17. app.bsky.notification.declaration
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.notification.declaration",
        "self",
        json!({
            "$type": "app.bsky.notification.declaration",
            "allowSubscriptions": "followers"
        }),
    );
    // 18. chat.bsky.actor.declaration
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "chat.bsky.actor.declaration",
        "self",
        json!({
            "$type": "chat.bsky.actor.declaration",
            "allowIncoming": "all"
        }),
    );
    // 19. app.fabushi.bot.declaration
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.fabushi.bot.declaration",
        "self",
        json!({
            "$type": "app.fabushi.bot.declaration",
            "actorKind": "bot",
            "ownerDid": alice.did.as_str(),
            "botBadge": "Official AI",
            "botModel": "hermes-4",
            "autonomyMode": "reactive",
            "capabilities": ["search", "summarize"],
            "maxLoopHops": 5,
            "cooldownMs": 30000,
            "creationEndpoints": [],
            "createdAt": now
        }),
    );
    // 20. app.fabushi.creation.item
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.fabushi.creation.item",
        "3k2create0001",
        json!({
            "$type": "app.fabushi.creation.item",
            "kind": "book",
            "title": "Rust ATProto Handbook",
            "authorDid": bob.did.as_str(),
            "reviewStatus": "approved",
            "tags": ["rust"],
            "createdAt": now
        }),
    );
    // 21. app.bsky.actor.link
    let (_, _, last_alice_rev) = ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.actor.link",
        "3k2link000001",
        json!({
            "$type": "app.bsky.actor.link",
            "url": "https://rust-lang.org",
            "title": "Rust"
        }),
    );

    // Verify all 21 collections landed in SQLite tables
    assert_eq!(svc.store().count_table_rows("posts").unwrap(), 3);
    assert_eq!(svc.store().count_table_rows("likes").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("reposts").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("feed_generators").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("threadgates").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("postgates").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("actor_statuses").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("follows").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("blocks").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("lists").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("list_items").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("list_blocks").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("starter_packs").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("verifications").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("labeler_services").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("bot_declarations").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("creation_items").unwrap(), 1);
    assert_eq!(svc.store().count_table_rows("actor_links").unwrap(), 1);

    // Check hydrated profile counters, associated flags, verification, status, and Atproto-Repo-Rev header
    let resp = client
        .get(format!("{base}/xrpc/app.bsky.actor.getProfile?actor=alice.test"))
        .header("Authorization", format!("Bearer {}", alice.hs256_jwt(&secret)))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let rev_hdr = resp
        .headers()
        .get("atproto-repo-rev")
        .and_then(|v| v.to_str().ok())
        .expect("Atproto-Repo-Rev header");
    assert_eq!(rev_hdr, last_alice_rev.as_str());
    let profile: Value = resp.json().await.unwrap();
    assert_eq!(profile["postsCount"], 1);
    assert_eq!(profile["followersCount"], 1);
    assert_eq!(profile["associated"]["lists"], 1);
    assert_eq!(profile["associated"]["feedgens"], 1);
    assert_eq!(profile["associated"]["starterPacks"], 1);
    assert_eq!(profile["associated"]["labeler"], true);
    assert_eq!(profile["associated"]["chat"]["allowIncoming"], "all");
    assert_eq!(
        profile["associated"]["activitySubscription"]["allowSubscriptions"],
        "followers"
    );
    assert_eq!(profile["verification"]["verifiedStatus"], "valid");
    assert_eq!(profile["status"]["status"], "app.bsky.actor.status#live");

    // Check materialized post counters before delete
    let p1 = svc.store().get_post(&post1_uri).unwrap().unwrap();
    assert_eq!(p1.like_count, 1);
    assert_eq!(p1.repost_count, 1);
    assert_eq!(p1.reply_count, 1);
    assert_eq!(p1.quote_count, 1);

    // Delete like, repost, reply, quote, follow, listitem — THEN duplicate delete to prove ZERO underflow!
    for _ in 0..2 {
        ingest_delete(&svc, &tid, &bob.did, "app.bsky.feed.like", "3k2like000001");
        ingest_delete(&svc, &tid, &bob.did, "app.bsky.feed.repost", "3k2repost0001");
        ingest_delete(&svc, &tid, &bob.did, "app.bsky.feed.post", "3k2reply00001");
        ingest_delete(&svc, &tid, &bob.did, "app.bsky.feed.post", "3k2quote00001");
        ingest_delete(&svc, &tid, &bob.did, "app.bsky.graph.follow", "3k2follow0001");
        ingest_delete(&svc, &tid, &alice.did, "app.bsky.graph.listitem", "3k2listitem01");
    }

    let p1_after = svc.store().get_post(&post1_uri).unwrap().unwrap();
    assert_eq!(p1_after.like_count, 0);
    assert_eq!(p1_after.repost_count, 0);
    assert_eq!(p1_after.reply_count, 0);
    assert_eq!(p1_after.quote_count, 0);
    let alice_row = svc.store().get_actor(alice.did.as_str()).unwrap().unwrap();
    assert_eq!(alice_row.followers_count, 0);
    let list_row = svc.store().get_list(&list_uri).unwrap().unwrap();
    assert_eq!(list_row.list_item_count, 0);
}

#[tokio::test]
async fn test_tantivy_bm25_search_cjk_operators_injection_and_zero_ghost_delete() {
    let tmp = TempDir::new().unwrap();
    let (svc, base, _h) = spawn_appview(tmp.path(), "did:web:appview.local", None).await;
    let client = Client::new();
    let tid = TidGenerator::new();

    let alice = TestActor::new("did:plc:alice111111111111111111", "alice.test");
    let bot = TestActor::new("did:plc:botai222222222222222222", "hermes.bot.test");
    register_actor(&svc, &alice);
    register_actor(&svc, &bot);

    let now_dt = Datetime::now();
    let now = now_dt.to_string();
    ingest_commit(
        &svc,
        &tid,
        &bot.did,
        "app.fabushi.bot.declaration",
        "self",
        json!({
            "$type": "app.fabushi.bot.declaration",
            "actorKind": "bot",
            "ownerDid": alice.did.as_str(),
            "autonomyMode": "reactive",
            "capabilities": ["search"],
            "maxLoopHops": 5,
            "cooldownMs": 30000,
            "creationEndpoints": [],
            "createdAt": now
        }),
    );

    let img_blob = BlobRef::from_bytes(&make_rgba8_png(2, 2), "image/png").unwrap();
    let (cjk_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bot.did,
        "app.bsky.feed.post",
        "3k2cjk0000001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "星辰蓝天探索 Rust 全文检索引擎",
            "langs": ["zh-Hans"],
            "tags": ["bluesky", "rust"],
            "embed": {
                "$type": "app.bsky.embed.images",
                "images": [{ "image": img_blob, "alt": "star" }]
            },
            "createdAt": now
        }),
    );
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.post",
        "3k2eng0000002",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Pure Rust Tantivy BM25 search works great",
            "langs": ["en"],
            "createdAt": now
        }),
    );

    // 1. Empty q="" returns 400 InvalidRequest
    let empty_resp = client
        .get(format!("{base}/xrpc/app.bsky.feed.searchPosts?q="))
        .send()
        .await
        .unwrap();
    assert_eq!(empty_resp.status(), 400);

    // 2. CJK query matches
    let cjk_resp: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.searchPosts"))
        .query(&[("q", "星辰蓝天")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cjk_resp["posts"].as_array().unwrap().len(), 1);
    assert_eq!(cjk_resp["posts"][0]["uri"], cjk_uri);

    // 3. Inline operators: from:, lang:, has:media, kind:bot, since:, until:
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let op_query = format!(
        "星辰蓝天 from:hermes.bot.test lang:zh has:media kind:bot since:{today} until:{today}"
    );
    let op_resp: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.searchPosts"))
        .query(&[("q", op_query.as_str()), ("sort", "top")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(op_resp["posts"].as_array().unwrap().len(), 1);
    assert_eq!(op_resp["posts"][0]["uri"], cjk_uri);

    // 4. Adversarial Tantivy metacharacter injection MUST NOT 500
    let adv_resp = client
        .get(format!("{base}/xrpc/app.bsky.feed.searchPosts"))
        .query(&[("q", "+++ --- && || (( )) [[ ]] ^^ \"\" ~~ ** ?? :: \\\\ text:evil*")])
        .send()
        .await
        .unwrap();
    assert!(adv_resp.status() == 200 || adv_resp.status() == 400);

    // 5. Immediate delete leaves ZERO ghost hits
    ingest_delete(&svc, &tid, &bot.did, "app.bsky.feed.post", "3k2cjk0000001");
    let after_del: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.searchPosts"))
        .query(&[("q", "星辰蓝天")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_del["posts"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_image_proxy_rgba8_png_presets_and_path_security() {
    let tmp = TempDir::new().unwrap();
    let (svc, base, _h) = spawn_appview(tmp.path(), "did:web:appview.local", None).await;
    let client = Client::new();
    let tid = TidGenerator::new();

    let alice = TestActor::new("did:plc:alice111111111111111111", "alice.test");
    register_actor(&svc, &alice);

    // Transparent 1x1 RGBA8 PNG + 400x200 RGBA8 PNG
    let png_1x1 = make_rgba8_png(1, 1);
    let png_400 = make_rgba8_png(400, 200);
    let blob_1x1 = BlobRef::from_bytes(&png_1x1, "image/png").unwrap();
    let blob_400 = BlobRef::from_bytes(&png_400, "image/png").unwrap();
    svc.put_memory_blob(alice.did.clone(), blob_1x1.ref_cid.clone(), "image/png", png_1x1);
    svc.put_memory_blob(alice.did.clone(), blob_400.ref_cid.clone(), "image/png", png_400);

    let now = Datetime::now().to_string();
    let (post_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.post",
        "3k2imgpost001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Photo post",
            "embed": {
                "$type": "app.bsky.embed.images",
                "images": [{ "image": blob_1x1, "alt": "tiny rgba8 png" }]
            },
            "createdAt": now
        }),
    );

    // Verify hydrated embed.images[0].thumb URL works directly and decodes cleanly!
    let posts_resp: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", post_uri.as_str())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thumb_url = posts_resp["posts"][0]["embed"]["images"][0]["thumb"]
        .as_str()
        .expect("thumb url");
    let thumb_resp = client.get(thumb_url).send().await.unwrap();
    assert_eq!(thumb_resp.status(), 200);
    assert!(thumb_resp.headers()["content-type"].to_str().unwrap().starts_with("image/"));
    assert_eq!(thumb_resp.headers()["x-content-type-options"], "nosniff");
    let decoded = image::load_from_memory(&thumb_resp.bytes().await.unwrap()).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (1, 1));

    // Verify all 5 presets on 400x200 RGBA8 PNG
    for (preset, max_w, max_h) in [
        ("avatar", 256u32, 256u32),
        ("avatar_thumbnail", 128, 128),
        ("banner", 1500, 500),
        ("feed_thumbnail", 1000, 1000),
        ("feed_fullsize", 2000, 2000),
    ] {
        let r = client
            .get(format!("{base}/img/{preset}/{}/{}", alice.did, blob_400.ref_cid))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "preset {preset}");
        let img = image::load_from_memory(&r.bytes().await.unwrap()).unwrap();
        assert!(img.width() <= max_w && img.height() <= max_h);
    }

    // Invalid preset -> 400
    let bad_preset = client
        .get(format!("{base}/img/invalid_preset/{}/{}", alice.did, blob_1x1.ref_cid))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_preset.status(), 400);

    // Path traversal -> 400
    let traversal = client
        .get(format!("{base}/img/avatar/..%2Fetc/passwd"))
        .send()
        .await
        .unwrap();
    assert_eq!(traversal.status(), 400);

    // Invalid CID -> 400
    let bad_cid = client
        .get(format!("{base}/img/avatar/{}/not-a-valid-cid", alice.did))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_cid.status(), 400);

    // Missing blob -> 404
    let missing_cid = CidV1::cid_for_raw(b"never-uploaded");
    let missing = client
        .get(format!("{base}/img/avatar/{}/{missing_cid}", alice.did))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
}

#[tokio::test]
async fn test_full_app_bsky_xrpc_and_live_feedgen_hydration() {
    let tmp = TempDir::new().unwrap();
    let secret = b"shared-pds-jwt-secret-abcdef123456".to_vec();
    let (svc, base, _h) =
        spawn_appview(tmp.path(), "did:web:appview.local", Some(secret.clone())).await;

    // 1. Attach live in-process Ozone + live in-process FeedGen AND spawn a separate HTTP FeedGen
    let ozone_cfg =
        OzoneConfig::for_testing(tmp.path(), "did:web:ozone.local", "http://ozone.local").unwrap();
    let ozone = OzoneService::new(ozone_cfg).unwrap();
    svc.attach_ozone(ozone.clone());

    let fg_inproc_cfg = FeedGenConfig::for_testing(
        tmp.path(),
        "did:web:fg-inproc.local",
        "did:plc:alice111111111111111111",
        "http://fg-inproc.local",
    )
    .unwrap();
    let fg_inproc = FeedGenService::new(fg_inproc_cfg).unwrap();
    svc.attach_feedgen(fg_inproc.clone());

    let fg_http_dir = tmp.path().join("fg_http");
    std::fs::create_dir_all(&fg_http_dir).unwrap();
    let mut fg_http_cfg = FeedGenConfig::for_testing(
        &fg_http_dir,
        "did:web:fg-http.local",
        "did:plc:alice111111111111111111",
        "http://127.0.0.1:0",
    )
    .unwrap();
    fg_http_cfg.jwt_secret = Some(secret.clone());
    let fg_http = FeedGenService::new(fg_http_cfg).unwrap();
    let (fg_http_url, _fg_h) = spawn_router(fg_http.router()).await;
    let mut fg_http_doc = fg_http.did_document();
    fg_http_doc.service[0].service_endpoint = fg_http_url.clone();
    svc.register_did_document(fg_http_doc);

    let client = Client::new();
    let tid = TidGenerator::new();

    let alice = TestActor::new("did:plc:alice111111111111111111", "alice.test");
    let bob = TestActor::new("did:plc:bob22222222222222222222", "bob.test");
    let carol = TestActor::new("did:plc:carol333333333333333333", "carol.test");
    register_actor(&svc, &alice);
    register_actor(&svc, &bob);
    register_actor(&svc, &carol);
    fg_http.register_verifying_key(svc.config().service_did.clone(), svc.config().signing_key.verifying_key());

    // Helper that mirrors a commit into AppView + both FeedGens
    let now = Datetime::now().to_string();
    let mirror = |did: &Did, coll: &str, rkey: &str, rec: Value| -> (String, CidV1) {
        let (uri, cid, rev) = ingest_commit(&svc, &tid, did, coll, rkey, rec.clone());
        let ev = JetstreamEvent {
            did: did.clone(),
            time_us: Utc::now().timestamp_micros(),
            kind: JetstreamEventKind::Commit,
            commit: Some(JetstreamCommit {
                rev,
                operation: "create".to_owned(),
                collection: Nsid::parse(coll).unwrap(),
                rkey: RecordKey::parse(rkey).unwrap(),
                record: Some(rec),
                cid: Some(cid.clone()),
            }),
            identity: None,
            account: None,
        };
        fg_inproc.ingest_jetstream_event(&ev).unwrap();
        fg_http.ingest_jetstream_event(&ev).unwrap();
        (uri, cid)
    };

    // Profiles, follows, posts, list, starter pack, feed generators
    let (p1_uri, p1_cid) = mirror(
        &alice.did,
        "app.bsky.feed.post",
        "3k2p000000001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Welcome to Bluesky Rust #rustlang",
            "tags": ["rustlang"],
            "createdAt": now
        }),
    );
    let (p2_uri, p2_cid) = mirror(
        &bob.did,
        "app.bsky.feed.post",
        "3k2p000000002",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Second post with hashtag #rustlang",
            "tags": ["rustlang"],
            "createdAt": now
        }),
    );
    mirror(
        &alice.did,
        "app.bsky.actor.profile",
        "self",
        json!({
            "$type": "app.bsky.actor.profile",
            "displayName": "Alice",
            "pinnedPost": { "uri": p1_uri, "cid": p1_cid.to_string() },
            "createdAt": now
        }),
    );
    mirror(
        &alice.did,
        "app.bsky.graph.follow",
        "3k2f000000001",
        json!({ "$type": "app.bsky.graph.follow", "subject": bob.did.as_str(), "createdAt": now }),
    );
    mirror(
        &bob.did,
        "app.bsky.graph.follow",
        "3k2f000000002",
        json!({ "$type": "app.bsky.graph.follow", "subject": carol.did.as_str(), "createdAt": now }),
    );
    mirror(
        &carol.did,
        "app.bsky.feed.like",
        "3k2l000000001",
        json!({
            "$type": "app.bsky.feed.like",
            "subject": { "uri": p1_uri, "cid": p1_cid.to_string() },
            "createdAt": now
        }),
    );
    let (http_fg_uri, _) = mirror(
        &alice.did,
        "app.bsky.feed.generator",
        "discover",
        json!({
            "$type": "app.bsky.feed.generator",
            "did": "did:web:fg-http.local",
            "displayName": "HTTP Discover Feed",
            "acceptsInteractions": true,
            "createdAt": now
        }),
    );
    let (list_uri, _) = mirror(
        &alice.did,
        "app.bsky.graph.list",
        "3k2list000001",
        json!({
            "$type": "app.bsky.graph.list",
            "purpose": "app.bsky.graph.defs#curatelist",
            "name": "Core Devs",
            "createdAt": now
        }),
    );
    mirror(
        &alice.did,
        "app.bsky.graph.listitem",
        "3k2li00000001",
        json!({ "$type": "app.bsky.graph.listitem", "subject": bob.did.as_str(), "list": list_uri, "createdAt": now }),
    );
    let (sp_uri, _) = mirror(
        &alice.did,
        "app.bsky.graph.starterpack",
        "3k2sp00000001",
        json!({
            "$type": "app.bsky.graph.starterpack",
            "name": "Builders Pack",
            "list": list_uri,
            "feeds": [{ "uri": http_fg_uri }],
            "createdAt": now
        }),
    );

    // Discovery & health & 501 fallback
    let did_doc: Value = client
        .get(format!("{base}/.well-known/did.json"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(did_doc["id"], "did:web:appview.local");
    assert_eq!(
        client.get(format!("{base}/xrpc/_health")).send().await.unwrap().status(),
        200
    );
    assert_eq!(
        client.get(format!("{base}/xrpc/com.example.nonexistent")).send().await.unwrap().status(),
        501
    );

    // Auth tests on getTimeline (401 unauth, 401 bad bearer, 200 ES256K service JWT, 400 limit=-1)
    assert_eq!(
        client.get(format!("{base}/xrpc/app.bsky.feed.getTimeline")).send().await.unwrap().status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/xrpc/app.bsky.feed.getTimeline"))
            .header("Authorization", "Bearer not.a.valid.jwt")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let alice_svc_jwt = alice.service_jwt("did:web:appview.local#bsky_appview", Some("app.bsky.feed.getTimeline"));
    let tl_resp: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getTimeline?limit=10"))
        .header("Authorization", format!("Bearer {alice_svc_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tl_resp["feed"].as_array().unwrap().len(), 2);

    let alice_hs_jwt = alice.hs256_jwt(&secret);
    let bob_hs_jwt = bob.hs256_jwt(&secret);
    assert_eq!(
        client
            .get(format!("{base}/xrpc/app.bsky.feed.getTimeline?limit=-1"))
            .header("Authorization", format!("Bearer {alice_hs_jwt}"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // getAuthorFeed includePins + filters + bounds on getPosts (>25), getPostThread (>1000), getRelationships (>30)
    let af: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getAuthorFeed?actor=alice.test&includePins=true"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(af["feed"][0]["reason"]["$type"], "app.bsky.feed.defs#reasonPin");

    assert_eq!(
        client
            .get(format!("{base}/xrpc/app.bsky.feed.getPostThread"))
            .query(&[("uri", p1_uri.as_str()), ("depth", "1001")])
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let too_many_uris: Vec<(&str, &str)> = (0..26).map(|_| ("uris", p1_uri.as_str())).collect();
    assert_eq!(
        client
            .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
            .query(&too_many_uris)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let too_many_others: Vec<(&str, &str)> = (0..31).map(|_| ("others", "bob.test")).collect();
    let mut rel_q = vec![("actor", "alice.test")];
    rel_q.extend(too_many_others);
    assert_eq!(
        client
            .get(format!("{base}/xrpc/app.bsky.graph.getRelationships"))
            .query(&rel_q)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Live HTTP FeedGen hydration (`getFeed`) + in-process FeedGen (`bot-showcase`) + `sendInteractions`
    let http_feed: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getFeed"))
        .query(&[("feed", http_fg_uri.as_str()), ("limit", "10")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(http_feed["feed"].as_array().unwrap().len() >= 2);

    let inproc_feed_uri = format!("at://{}/app.bsky.feed.generator/discover", alice.did);
    // In-process feedgen built-in via `bot-showcase`
    let bot_showcase_uri = format!("at://{}/app.bsky.feed.generator/bot-showcase", alice.did);
    let suggested: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getSuggestedFeeds"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(suggested["feeds"].as_array().unwrap().len() >= 2);
    let _ = (inproc_feed_uri, bot_showcase_uri);

    let interact_resp = client
        .post(format!("{base}/xrpc/app.bsky.feed.sendInteractions"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .json(&json!({
            "interactions": [{
                "item": p1_uri,
                "event": "app.bsky.feed.defs#interactionLike"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(interact_resp.status(), 200);

    // Graph: getKnownFollowers, getList, getListFeed, getStarterPack, searchActorsTypeahead clamp
    let known: Value = client
        .get(format!("{base}/xrpc/app.bsky.graph.getKnownFollowers?actor=carol.test"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(known["followers"].as_array().unwrap().len(), 1);
    assert_eq!(known["followers"][0]["did"], bob.did.as_str());

    let lf: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getListFeed"))
        .query(&[("list", list_uri.as_str())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lf["feed"].as_array().unwrap().len(), 1);
    assert_eq!(lf["feed"][0]["post"]["uri"], p2_uri);

    let sp_view: Value = client
        .get(format!("{base}/xrpc/app.bsky.graph.getStarterPack"))
        .query(&[("starterPack", sp_uri.as_str())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sp_view["starterPack"]["list"]["uri"], list_uri);
    assert_eq!(sp_view["starterPack"]["feeds"][0]["uri"], http_fg_uri);

    let ta: Value = client
        .get(format!("{base}/xrpc/app.bsky.actor.searchActorsTypeahead?q=al&limit=500"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ta["actors"][0]["did"], alice.did.as_str());

    // Notifications: unread -> grouped -> invalid updateSeen (400) -> valid updateSeen zeroes unread!
    let unread1: Value = client
        .get(format!("{base}/xrpc/app.bsky.notification.getUnreadCount"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(unread1["count"].as_u64().unwrap() >= 1);

    let grouped: Value = client
        .get(format!("{base}/xrpc/app.bsky.notification.getGroupedNotifications"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!grouped["notifications"].as_array().unwrap().is_empty());

    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.notification.updateSeen"))
            .header("Authorization", format!("Bearer {alice_hs_jwt}"))
            .json(&json!({ "seenAt": "not-a-timestamp" }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let whole_sec_seen = Utc::now().format("%Y-%m-%dT%H:%M:%S.000Z").to_string();
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.notification.updateSeen"))
            .header("Authorization", format!("Bearer {alice_hs_jwt}"))
            .json(&json!({ "seenAt": whole_sec_seen }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let unread_whole_sec: Value = client
        .get(format!("{base}/xrpc/app.bsky.notification.getUnreadCount"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unread_whole_sec["count"], 0);
    let future_seen = Datetime::from_utc(Utc::now() + chrono::Duration::seconds(5)).to_string();
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.notification.updateSeen"))
            .header("Authorization", format!("Bearer {alice_hs_jwt}"))
            .json(&json!({ "seenAt": future_seen }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let unread2: Value = client
        .get(format!("{base}/xrpc/app.bsky.notification.getUnreadCount"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unread2["count"], 0);

    // Bookmarks (viewer-isolated + deleted post renders #notFoundPost)
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.bookmark.createBookmark"))
            .header("Authorization", format!("Bearer {alice_hs_jwt}"))
            .json(&json!({ "uri": p2_uri, "cid": p2_cid.to_string() }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let bob_bm: Value = client
        .get(format!("{base}/xrpc/app.bsky.bookmark.getBookmarks"))
        .header("Authorization", format!("Bearer {bob_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_bm["bookmarks"].as_array().unwrap().len(), 0);

    ingest_delete(&svc, &tid, &bob.did, "app.bsky.feed.post", "3k2p000000002");
    let alice_bm: Value = client
        .get(format!("{base}/xrpc/app.bsky.bookmark.getBookmarks"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        alice_bm["bookmarks"][0]["item"]["$type"],
        "app.bsky.feed.defs#notFoundPost"
    );

    // Drafts (viewer-isolated + cross-user delete -> 403)
    let created_draft: Value = client
        .post(format!("{base}/xrpc/app.bsky.draft.createDraft"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .json(&json!({ "draft": { "posts": [{ "text": "My private draft" }] } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let draft_id = created_draft["id"].as_str().unwrap().to_owned();
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.draft.deleteDraft"))
            .header("Authorization", format!("Bearer {bob_hs_jwt}"))
            .json(&json!({ "id": draft_id }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.draft.updateDraft"))
            .header("Authorization", format!("Bearer {alice_hs_jwt}"))
            .json(&json!({ "draft": { "id": draft_id, "draft": { "posts": [{ "text": "Updated draft" }] } } }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let drafts: Value = client
        .get(format!("{base}/xrpc/app.bsky.draft.getDrafts"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(drafts["drafts"][0]["draft"]["posts"][0]["text"], "Updated draft");

    // Labeler getServices, Unspecced trends/topics/config, Video upload/jobStatus/uploadLimits
    let lbl_svcs: Value = client
        .get(format!(
            "{base}/xrpc/app.bsky.labeler.getServices?dids=did:web:ozone.local&detailed=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        lbl_svcs["views"][0]["$type"],
        "app.bsky.labeler.defs#labelerViewDetailed"
    );

    let trends: Value = client
        .get(format!("{base}/xrpc/app.bsky.unspecced.getTrends"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trends["trends"][0]["topic"], "rustlang");

    let topics: Value = client
        .get(format!("{base}/xrpc/app.bsky.unspecced.getTrendingTopics"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(topics["topics"][0]["topic"], "rustlang");

    let cfg: Value = client
        .get(format!("{base}/xrpc/app.bsky.unspecced.getConfig"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(cfg.get("checkEmailConfirmed").is_some());

    let upload_resp: Value = client
        .post(format!("{base}/xrpc/app.bsky.video.uploadVideo"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .header("Content-Type", "video/mp4")
        .body(vec![0u8, 1, 2, 3, 4, 5, 6, 7])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_id = upload_resp["jobStatus"]["jobId"].as_str().unwrap();
    assert_eq!(upload_resp["jobStatus"]["state"], "JOB_STATE_COMPLETED");

    let job_status: Value = client
        .get(format!("{base}/xrpc/app.bsky.video.getJobStatus?jobId={job_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(job_status["jobStatus"]["jobId"], job_id);

    let limits: Value = client
        .get(format!("{base}/xrpc/app.bsky.video.getUploadLimits"))
        .header("Authorization", format!("Bearer {alice_hs_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(limits["canUpload"], true);
}

#[tokio::test]
async fn test_all_five_safety_gates_threadgate_postgate_block_mute_labelers() {
    let tmp = TempDir::new().unwrap();
    let secret = b"safety-gates-test-secret-01234567".to_vec();
    let (svc, base, _h) =
        spawn_appview(tmp.path(), "did:web:appview.local", Some(secret.clone())).await;

    let ozone_cfg =
        OzoneConfig::for_testing(tmp.path(), "did:web:ozone.local", "http://ozone.local").unwrap();
    let ozone = OzoneService::new(ozone_cfg).unwrap();
    svc.attach_ozone(ozone.clone());

    let client = Client::new();
    let tid = TidGenerator::new();

    let alice = TestActor::new("did:plc:alice111111111111111111", "alice.test");
    let bob = TestActor::new("did:plc:bob22222222222222222222", "bob.test");
    let carol = TestActor::new("did:plc:carol333333333333333333", "carol.test");
    let dave = TestActor::new("did:plc:dave4444444444444444444", "dave.test");
    register_actor(&svc, &alice);
    register_actor(&svc, &bob);
    register_actor(&svc, &carol);
    register_actor(&svc, &dave);

    let alice_jwt = alice.hs256_jwt(&secret);
    let bob_jwt = bob.hs256_jwt(&secret);
    let carol_jwt = carol.hs256_jwt(&secret);
    let now = Datetime::now().to_string();

    // =========================================================================
    // GATE 1: Threadgate (rkey-bound, allow rules, hiddenReplies, mismatched rkey ignored)
    // =========================================================================
    let (tg_root_uri, tg_root_cid, _) = ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.post",
        "3k2tgroot0001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Threadgated root post",
            "createdAt": now
        }),
    );
    // Bob follows Alice; Carol does NOT follow Alice.
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.graph.follow",
        "3k2fbob000001",
        json!({ "$type": "app.bsky.graph.follow", "subject": alice.did.as_str(), "createdAt": now }),
    );
    // Both Bob (allowed follower) & Carol (unauthorized) & Alice (self) reply directly on PDS
    let (bob_reply_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.post",
        "3k2repbob0001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Bob allowed reply",
            "reply": {
                "root": { "uri": tg_root_uri, "cid": tg_root_cid.to_string() },
                "parent": { "uri": tg_root_uri, "cid": tg_root_cid.to_string() }
            },
            "createdAt": now
        }),
    );
    let (bob_hidden_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.post",
        "3k2rephid0002",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Bob hidden reply",
            "reply": {
                "root": { "uri": tg_root_uri, "cid": tg_root_cid.to_string() },
                "parent": { "uri": tg_root_uri, "cid": tg_root_cid.to_string() }
            },
            "createdAt": now
        }),
    );
    ingest_commit(
        &svc,
        &tid,
        &carol.did,
        "app.bsky.feed.post",
        "3k2repcarol01",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Carol unauthorized reply",
            "reply": {
                "root": { "uri": tg_root_uri, "cid": tg_root_cid.to_string() },
                "parent": { "uri": tg_root_uri, "cid": tg_root_cid.to_string() }
            },
            "createdAt": now
        }),
    );
    // Apply matching rkey threadgate (followerRule + hiddenReplies=[bob_hidden_uri])
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.threadgate",
        "3k2tgroot0001",
        json!({
            "$type": "app.bsky.feed.threadgate",
            "post": tg_root_uri,
            "allow": [{ "$type": "app.bsky.feed.threadgate#followerRule" }],
            "hiddenReplies": [bob_hidden_uri],
            "createdAt": now
        }),
    );
    // Verify Carol sees replyDisabled=true, Bob sees false, Alice sees false, and ONLY bob_reply_uri survives!
    let thread_for_carol: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPostThread"))
        .query(&[("uri", tg_root_uri.as_str())])
        .header("Authorization", format!("Bearer {carol_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(thread_for_carol["thread"]["post"]["viewer"]["replyDisabled"], true);
    let replies = thread_for_carol["thread"]["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["post"]["uri"], bob_reply_uri);

    let thread_for_bob: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPostThread"))
        .query(&[("uri", tg_root_uri.as_str())])
        .header("Authorization", format!("Bearer {bob_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(thread_for_bob["thread"]["post"]["viewer"]["replyDisabled"], false);

    // Mismatched rkey threadgate on another post MUST be ignored!
    let (open_post_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.post",
        "3k2openpost01",
        json!({ "$type": "app.bsky.feed.post", "text": "Open post", "createdAt": now }),
    );
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.threadgate",
        "3k2wrongrkey9",
        json!({
            "$type": "app.bsky.feed.threadgate",
            "post": open_post_uri,
            "allow": [],
            "createdAt": now
        }),
    );
    let open_posts: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", open_post_uri.as_str())])
        .header("Authorization", format!("Bearer {carol_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(open_posts["posts"][0]["viewer"]["replyDisabled"], false);

    // =========================================================================
    // GATE 2: Postgate (#disableRule -> embeddingDisabled & detachedEmbeddingUris -> #viewDetached)
    // =========================================================================
    let (pg_target_uri, pg_target_cid, _) = ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.post",
        "3k2pgtarget01",
        json!({ "$type": "app.bsky.feed.post", "text": "No quotes please", "createdAt": now }),
    );
    let (quoting_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.post",
        "3k2quoting001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Quoting Alice",
            "embed": {
                "$type": "app.bsky.embed.record",
                "record": { "uri": pg_target_uri, "cid": pg_target_cid.to_string() }
            },
            "createdAt": now
        }),
    );
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.postgate",
        "3k2pgtarget01",
        json!({
            "$type": "app.bsky.feed.postgate",
            "post": pg_target_uri,
            "detachedEmbeddingUris": [quoting_uri],
            "embeddingRules": [{ "$type": "app.bsky.feed.postgate#disableRule" }],
            "createdAt": now
        }),
    );
    let pg_for_bob: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", pg_target_uri.as_str()), ("uris", quoting_uri.as_str())])
        .header("Authorization", format!("Bearer {bob_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pg_for_bob["posts"][0]["viewer"]["embeddingDisabled"], true);
    assert_eq!(
        pg_for_bob["posts"][1]["embed"]["record"]["$type"],
        "app.bsky.embed.record#viewDetached"
    );
    assert_eq!(pg_for_bob["posts"][1]["embed"]["record"]["detached"], true);

    // Author Alice still has embeddingDisabled == false
    let pg_for_alice: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", pg_target_uri.as_str())])
        .header("Authorization", format!("Bearer {alice_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pg_for_alice["posts"][0]["viewer"]["embeddingDisabled"], false);

    // =========================================================================
    // GATE 3: Bi-directional Direct Block & #modlist ListBlock
    // =========================================================================
    let (dave_post_uri, dave_post_cid, _) = ingest_commit(
        &svc,
        &tid,
        &dave.did,
        "app.bsky.feed.post",
        "3k2davepost01",
        json!({ "$type": "app.bsky.feed.post", "text": "Dave post", "createdAt": now }),
    );
    let (carol_quote_dave, _, _) = ingest_commit(
        &svc,
        &tid,
        &carol.did,
        "app.bsky.feed.post",
        "3k2carolqd001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Carol quoting Dave",
            "embed": {
                "$type": "app.bsky.embed.record",
                "record": { "uri": dave_post_uri, "cid": dave_post_cid.to_string() }
            },
            "createdAt": now
        }),
    );
    // Create a #modlist containing Dave, and Alice subscribes to it via listblock
    let (modlist_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.graph.list",
        "3k2modlist001",
        json!({
            "$type": "app.bsky.graph.list",
            "purpose": "app.bsky.graph.defs#modlist",
            "name": "Bad Actors",
            "createdAt": now
        }),
    );
    ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.graph.listitem",
        "3k2modli00001",
        json!({ "$type": "app.bsky.graph.listitem", "subject": dave.did.as_str(), "list": modlist_uri, "createdAt": now }),
    );
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.graph.listblock",
        "3k2modlb00001",
        json!({ "$type": "app.bsky.graph.listblock", "subject": modlist_uri, "createdAt": now }),
    );

    // Alice sees #blockedPost for Dave's thread AND #viewBlocked in Carol's quote of Dave!
    let dave_thread_for_alice: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPostThread"))
        .query(&[("uri", dave_post_uri.as_str())])
        .header("Authorization", format!("Bearer {alice_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dave_thread_for_alice["thread"]["$type"], "app.bsky.feed.defs#blockedPost");

    let carol_q_for_alice: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", carol_quote_dave.as_str())])
        .header("Authorization", format!("Bearer {alice_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        carol_q_for_alice["posts"][0]["embed"]["record"]["$type"],
        "app.bsky.embed.record#viewBlocked"
    );

    // =========================================================================
    // GATE 4: Unilateral Mutes (Actor + onlyReposts + List + Thread)
    // =========================================================================
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.graph.follow",
        "3k2falicebob1",
        json!({ "$type": "app.bsky.graph.follow", "subject": bob.did.as_str(), "createdAt": now }),
    );
    let (bob_rp_uri, _, _) = ingest_commit(
        &svc,
        &tid,
        &bob.did,
        "app.bsky.feed.repost",
        "3k2bobrp00001",
        json!({
            "$type": "app.bsky.feed.repost",
            "subject": { "uri": open_post_uri, "cid": CidV1::cid_for_raw(b"x").to_string() },
            "createdAt": now
        }),
    );
    let _ = bob_rp_uri;
    // Alice mutes ONLY Bob's reposts: Bob's repost disappears from Alice's timeline, normal posts stay!
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.graph.muteActor"))
            .header("Authorization", format!("Bearer {alice_jwt}"))
            .json(&json!({ "actor": bob.did.as_str(), "onlyReposts": true }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let alice_tl_rp: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getTimeline"))
        .header("Authorization", format!("Bearer {alice_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !alice_tl_rp["feed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.get("reason").and_then(|r| r.get("$type"))
                == Some(&json!("app.bsky.feed.defs#reasonRepost")))
    );
    // Unilateral check: Alice fully mutes Bob -> Bob still sees Alice's posts in Bob's timeline!
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.graph.muteActor"))
            .header("Authorization", format!("Bearer {alice_jwt}"))
            .json(&json!({ "actor": bob.did.as_str() }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let bob_tl: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getTimeline"))
        .header("Authorization", format!("Bearer {bob_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        bob_tl["feed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["post"]["author"]["did"] == alice.did.as_str())
    );
    // Thread mute sets viewer.threadMuted = true
    assert_eq!(
        client
            .post(format!("{base}/xrpc/app.bsky.graph.muteThread"))
            .header("Authorization", format!("Bearer {alice_jwt}"))
            .json(&json!({ "root": open_post_uri }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let muted_post: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", open_post_uri.as_str())])
        .header("Authorization", format!("Bearer {alice_jwt}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(muted_post["posts"][0]["viewer"]["threadMuted"], true);

    // =========================================================================
    // GATE 5: RFC-9651 atproto-accept-labelers, ;redact Takedowns & Self-Label Sanitization
    // =========================================================================
    // Post with forged self-label !takedown + valid self-label nudity
    let (self_lbl_uri, self_lbl_cid, _) = ingest_commit(
        &svc,
        &tid,
        &carol.did,
        "app.bsky.feed.post",
        "3k2selflbl001",
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Post attempting forged self !takedown",
            "labels": {
                "$type": "com.atproto.label.defs#selfLabels",
                "values": [{ "val": "!takedown" }, { "val": "nudity" }]
            },
            "createdAt": now
        }),
    );
    // Emit Ozone signed label "spam" on self_lbl_uri AND "!takedown" on a separate post
    let admin = OzoneCaller::admin(Did::parse("did:web:ozone.local").unwrap());
    ozone
        .emit_event(
            &admin,
            &EmitEventInput {
                event: ModEvent::Label(ModEventLabel {
                    comment: Some("test spam label".to_owned()),
                    create_label_vals: vec!["spam".to_owned()],
                    negate_label_vals: vec![],
                    duration_in_hours: None,
                }),
                subject: OzoneSubject::StrongRef(atproto_core::StrongRef {
                    uri: atproto_core::AtUri::parse(&self_lbl_uri).unwrap(),
                    cid: self_lbl_cid,
                }),
                subject_blob_cids: None,
                created_by: Did::parse("did:web:ozone.local").unwrap(),
                mod_tool: None,
                external_id: None,
            },
        )
        .unwrap();

    // 5a. Forged self !takedown MUST be stripped and NOT redact the post; default Ozone adds "spam"
    let default_lbl_resp = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", self_lbl_uri.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(default_lbl_resp.status(), 200);
    assert_eq!(
        default_lbl_resp.headers()["atproto-content-labelers"],
        "did:web:ozone.local;redact"
    );
    let default_body: Value = default_lbl_resp.json().await.unwrap();
    assert_eq!(default_body["posts"].as_array().unwrap().len(), 1);
    let vals: Vec<&str> = default_body["posts"][0]["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["val"].as_str().unwrap())
        .collect();
    assert!(vals.contains(&"nudity"));
    assert!(vals.contains(&"spam"));
    assert!(!vals.contains(&"!takedown"));

    // 5b. Empty atproto-accept-labelers: "" returns 200 with ZERO third-party labels!
    let empty_hdr_resp: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .header("atproto-accept-labelers", "")
        .query(&[("uris", self_lbl_uri.as_str())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let empty_vals: Vec<&str> = empty_hdr_resp["posts"][0]["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["val"].as_str().unwrap())
        .collect();
    assert!(!empty_vals.contains(&"spam"));
    assert!(empty_vals.contains(&"nudity"));

    // 5c. Malformed atproto-accept-labelers syntax -> 400 InvalidRequest
    for bad in [";;;bad===", "not-a-valid-did;;;====", "did:web:ozone.local;redact=yes"] {
        let r = client
            .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
            .header("atproto-accept-labelers", bad)
            .query(&[("uris", self_lbl_uri.as_str())])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "bad header '{bad}' must return 400");
    }

    // 5d. Signed !takedown from Ozone with duplicate DID union (did, did;redact) redacts post!
    let (td_uri, td_cid, _) = ingest_commit(
        &svc,
        &tid,
        &carol.did,
        "app.bsky.feed.post",
        "3k2takedown01",
        json!({ "$type": "app.bsky.feed.post", "text": "Takedown target", "createdAt": now }),
    );
    ozone
        .emit_event(
            &admin,
            &EmitEventInput {
                event: ModEvent::Label(ModEventLabel {
                    comment: Some("takedown".to_owned()),
                    create_label_vals: vec!["!takedown".to_owned()],
                    negate_label_vals: vec![],
                    duration_in_hours: None,
                }),
                subject: OzoneSubject::StrongRef(atproto_core::StrongRef {
                    uri: atproto_core::AtUri::parse(&td_uri).unwrap(),
                    cid: td_cid,
                }),
                subject_blob_cids: None,
                created_by: Did::parse("did:web:ozone.local").unwrap(),
                mod_tool: None,
                external_id: None,
            },
        )
        .unwrap();

    // Duplicate DID union: `did:web:ozone.local, did:web:ozone.local;redact` -> redact=true wins!
    let redacted_resp = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .header(
            "atproto-accept-labelers",
            "did:web:ozone.local, did:web:ozone.local;redact",
        )
        .query(&[("uris", td_uri.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(
        redacted_resp.headers()["atproto-content-labelers"],
        "did:web:ozone.local;redact"
    );
    let redacted_json: Value = redacted_resp.json().await.unwrap();
    assert_eq!(redacted_json["posts"].as_array().unwrap().len(), 0);

    // And getPostThread renders #notFoundPost for the redacted post!
    let redacted_thread: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPostThread"))
        .header("atproto-accept-labelers", "did:web:ozone.local;redact=?1")
        .query(&[("uri", td_uri.as_str())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        redacted_thread["thread"]["$type"],
        "app.bsky.feed.defs#notFoundPost"
    );
}

#[tokio::test]
async fn test_end_to_end_pds_relay_jetstream_appview_feedgen_ozone() {
    use std::sync::Arc;
    use std::time::Duration;

    use atproto_core::lexicon::com_atproto::server::CreateAccountInput;
    use atproto_core::syntax::Handle;
    use atproto_pds::{PdsConfig, PdsService};
    use atproto_relay::{RelayConfig, RelayService};

    let tmp = TempDir::new().unwrap();
    let pds_dir = tmp.path().join("pds");
    let relay_dir = tmp.path().join("relay");
    let appview_dir = tmp.path().join("appview");
    let ozone_dir = tmp.path().join("ozone");
    let fg_dir = tmp.path().join("feedgen");
    for d in [&pds_dir, &relay_dir, &appview_dir, &ozone_dir, &fg_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    // 1. Boot real PDS + Relay + Ozone
    let pds = PdsService::new(PdsConfig::for_testing(&pds_dir, "pds.test")).unwrap();
    let relay = RelayService::new(RelayConfig::for_testing(relay_dir.join("relay.sqlite"))).unwrap();
    let ozone = OzoneService::new(
        OzoneConfig::for_testing(&ozone_dir, "did:web:ozone.test", "http://ozone.test").unwrap(),
    )
    .unwrap();

    // 2. Provision Alice (human) and Hermes (AI Bot) on the real PDS BEFORE starting feedgen
    //    so we know Alice's real DID for FeedGen's publisher DID.
    let mut pds_rx = pds.subscribe_events();
    let alice_acct = pds
        .create_account(CreateAccountInput {
            email: Some("alice@pds.test".to_owned()),
            handle: Handle::parse("alice.pds.test").unwrap(),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("alice-strong-password-123".to_owned()),
            recovery_key: None,
            plc_op: None,
        })
        .unwrap();
    let bot_acct = pds
        .create_account(CreateAccountInput {
            email: Some("hermes@pds.test".to_owned()),
            handle: Handle::parse("hermes.pds.test").unwrap(),
            did: None,
            invite_code: None,
            verification_code: None,
            verification_phone: None,
            password: Some("bot-strong-password-456".to_owned()),
            recovery_key: None,
            plc_op: None,
        })
        .unwrap();

    // 3. Boot FeedGen + AppView wired to real PDS blobs, PDS verifying keys, Ozone, and FeedGen
    let feedgen = FeedGenService::new(
        FeedGenConfig::for_testing(
            &fg_dir,
            "did:web:fg.test",
            alice_acct.did.as_str(),
            "http://fg.test",
        )
        .unwrap(),
    )
    .unwrap();
    let pds_secret = pds.config().jwt_secret.as_bytes().to_vec();
    let (appview, base, _av_handle) =
        spawn_appview(&appview_dir, "did:web:appview.test", Some(pds_secret)).await;
    appview.attach_pds_blobs(pds.clone());
    appview.attach_ozone(ozone.clone());
    appview.attach_feedgen(feedgen.clone());
    let pds_for_keys = pds.clone();
    appview.set_auth_resolver(Arc::new(move |did: &Did| {
        pds_for_keys.get_account_verifying_key(did).ok()
    }));

    // 4. Spawn live background Jetstream consumers FIRST, then pump PDS firehose -> Relay Sync 1.1!
    let _av_consumer = appview.spawn_jetstream_consumer(relay.subscribe_jetstream());
    let _fg_consumer = feedgen.spawn_jetstream_consumer(relay.subscribe_jetstream());
    let relay_pump = relay.clone();
    let _pds_to_relay = tokio::spawn(async move {
        while let Ok(evt) = pds_rx.recv().await {
            let _ = relay_pump
                .ingest_local_event("pds.test", &evt.message, evt.did_doc.as_ref())
                .await;
        }
    });

    // 5. Upload a real 64x32 RGBA8 PNG blob on PDS and write real signed MST repo records!
    let alice_auth = pds.authenticate_access_token(&alice_acct.access_jwt).unwrap();
    let uploaded = pds
        .upload_blob(&alice_auth, "image/png", &make_rgba8_png(64, 32))
        .unwrap();
    let now = Datetime::now().to_string();

    pds.create_record_internal(
        &bot_acct.did,
        &Nsid::parse("app.bsky.actor.profile").unwrap(),
        Some(RecordKey::parse("self").unwrap()),
        json!({
            "$type": "app.bsky.actor.profile",
            "displayName": "Hermes AI Bot",
            "labels": {
                "$type": "com.atproto.label.defs#selfLabels",
                "values": [{ "val": "bot" }]
            },
            "createdAt": now
        }),
        Some(false),
    )
    .unwrap();
    pds.create_record_internal(
        &bot_acct.did,
        &Nsid::parse("app.fabushi.bot.declaration").unwrap(),
        Some(RecordKey::parse("self").unwrap()),
        json!({
            "$type": "app.fabushi.bot.declaration",
            "actorKind": "bot",
            "ownerDid": alice_acct.did.as_str(),
            "botBadge": "Official AI",
            "botModel": "hermes-4",
            "autonomyMode": "reactive",
            "capabilities": ["search", "curate_feed"],
            "maxLoopHops": 5,
            "cooldownMs": 30000,
            "creationEndpoints": [],
            "createdAt": now
        }),
        Some(false),
    )
    .unwrap();

    let alice_post = pds
        .create_record_internal(
            &alice_acct.did,
            &Nsid::parse("app.bsky.feed.post").unwrap(),
            None,
            json!({
                "$type": "app.bsky.feed.post",
                "text": "Live PDS -> Relay -> Jetstream -> AppView photo! #e2e",
                "tags": ["e2e"],
                "embed": {
                    "$type": "app.bsky.embed.images",
                    "images": [{ "image": uploaded.blob, "alt": "pds blob photo" }]
                },
                "createdAt": now
            }),
            Some(false),
        )
        .unwrap();

    let bot_post = pds
        .create_record_internal(
            &bot_acct.did,
            &Nsid::parse("app.bsky.feed.post").unwrap(),
            None,
            json!({
                "$type": "app.bsky.feed.post",
                "text": "First-class AI bot live over Jetstream #e2e",
                "tags": ["e2e"],
                "createdAt": now
            }),
            Some(false),
        )
        .unwrap();

    let fg_rec = pds
        .create_record_internal(
            &alice_acct.did,
            &Nsid::parse("app.bsky.feed.generator").unwrap(),
            Some(RecordKey::parse("discover").unwrap()),
            json!({
                "$type": "app.bsky.feed.generator",
                "did": "did:web:fg.test",
                "displayName": "Live Discover",
                "acceptsInteractions": true,
                "createdAt": now
            }),
            Some(false),
        )
        .unwrap();

    // 6. Wait (bounded <= 3s) for Relay Sync 1.1 -> Jetstream -> AppView + FeedGen indexing
    let mut synced = false;
    for _ in 0..120 {
        let have_alice = appview.store().get_post(alice_post.uri.as_str()).unwrap().is_some();
        let have_bot = appview.store().get_post(bot_post.uri.as_str()).unwrap().is_some();
        let have_fg = appview.store().get_feed_generator(fg_rec.uri.as_str()).unwrap().is_some();
        let have_decl = appview.store().get_bot_declaration(bot_acct.did.as_str()).unwrap().is_some();
        if have_alice && have_bot && have_fg && have_decl {
            synced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(synced, "PDS -> Relay Sync 1.1 -> Jetstream -> AppView pipeline did not converge");

    let client = Client::new();

    // 7. Verify real PDS blob proxy via AppView `/img/feed_thumbnail/{did}/{cid}`
    let alice_posts_resp: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", alice_post.uri.as_str())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let thumb_url = alice_posts_resp["posts"][0]["embed"]["images"][0]["thumb"]
        .as_str()
        .expect("hydrated thumb url");
    let thumb_http = client.get(thumb_url).send().await.unwrap();
    assert_eq!(thumb_http.status(), 200);
    let thumb_img = image::load_from_memory(&thumb_http.bytes().await.unwrap()).unwrap();
    assert_eq!((thumb_img.width(), thumb_img.height()), (64, 32));

    // 8. Verify Tantivy `kind:bot` search + `app.fabushi.bot.getDeclaration`
    let bot_search: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.searchPosts"))
        .query(&[("q", "Jetstream kind:bot")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bot_search["posts"].as_array().unwrap().len(), 1);
    assert_eq!(bot_search["posts"][0]["uri"], bot_post.uri.as_str());

    let decl_json: Value = client
        .get(format!("{base}/xrpc/app.fabushi.bot.getDeclaration"))
        .query(&[("actor", "hermes.pds.test")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(decl_json["declaration"]["did"], bot_acct.did.as_str());
    assert_eq!(decl_json["declaration"]["declaration"]["botModel"], "hermes-4");

    // 9. Verify real PDS `getServiceAuth` ES256K JWT -> AppView `getFeed` -> FeedGen `discover`
    let svc_auth = pds
        .get_service_auth(
            &alice_auth,
            "did:web:appview.test#bsky_appview",
            None,
            Some("app.bsky.feed.getFeed"),
        )
        .unwrap();
    let feed_http = client
        .get(format!("{base}/xrpc/app.bsky.feed.getFeed"))
        .header("Authorization", format!("Bearer {}", svc_auth.token))
        .query(&[("feed", fg_rec.uri.as_str()), ("limit", "10")])
        .send()
        .await
        .unwrap();
    assert_eq!(feed_http.status(), 200);
    assert!(feed_http.headers().get("atproto-repo-rev").is_some());
    let feed_body: Value = feed_http.json().await.unwrap();
    assert!(feed_body["feed"].as_array().unwrap().len() >= 2);

    // 10. Verify live Ozone signed label (`ai-generated`) hydration + `!takedown` redaction
    let ozone_admin = OzoneCaller::admin(Did::parse("did:web:ozone.test").unwrap());
    ozone
        .emit_event(
            &ozone_admin,
            &EmitEventInput {
                event: ModEvent::Label(ModEventLabel {
                    comment: Some("ai tag".to_owned()),
                    create_label_vals: vec!["ai-generated".to_owned()],
                    negate_label_vals: vec![],
                    duration_in_hours: None,
                }),
                subject: OzoneSubject::StrongRef(atproto_core::StrongRef {
                    uri: bot_post.uri.clone(),
                    cid: bot_post.cid.clone(),
                }),
                subject_blob_cids: None,
                created_by: Did::parse("did:web:ozone.test").unwrap(),
                mod_tool: None,
                external_id: None,
            },
        )
        .unwrap();
    let labeled_resp = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", bot_post.uri.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(
        labeled_resp.headers()["atproto-content-labelers"],
        "did:web:ozone.test;redact"
    );
    let labeled_json: Value = labeled_resp.json().await.unwrap();
    assert!(
        labeled_json["posts"][0]["labels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["val"] == "ai-generated")
    );

    ozone
        .emit_event(
            &ozone_admin,
            &EmitEventInput {
                event: ModEvent::Label(ModEventLabel {
                    comment: Some("takedown".to_owned()),
                    create_label_vals: vec!["!takedown".to_owned()],
                    negate_label_vals: vec![],
                    duration_in_hours: None,
                }),
                subject: OzoneSubject::StrongRef(atproto_core::StrongRef {
                    uri: bot_post.uri.clone(),
                    cid: bot_post.cid.clone(),
                }),
                subject_blob_cids: None,
                created_by: Did::parse("did:web:ozone.test").unwrap(),
                mod_tool: None,
                external_id: None,
            },
        )
        .unwrap();
    let redacted: Value = client
        .get(format!("{base}/xrpc/app.bsky.feed.getPosts"))
        .query(&[("uris", bot_post.uri.as_str())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(redacted["posts"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn t5_p2_3_remote_feedgen_never_receives_raw_hs256_token_and_ssrf_blocked() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use axum::Json;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;
    use atproto_core::syntax::{DidDocument, ServiceEndpoint};

    let tmp = TempDir::new().unwrap();
    let secret = b"appview-p23-secret-0123456789".to_vec();
    let (svc, base, _h) =
        spawn_appview(tmp.path(), "did:web:appview-p23.test", Some(secret.clone())).await;
    let client = Client::new();
    let tid = TidGenerator::new();
    let alice = TestActor::new("did:plc:alicep23111111111111111", "alice.p23.test");
    register_actor(&svc, &alice);
    ingest_account(&svc, &alice.did, true);

    let captured_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let cap_clone = Arc::clone(&captured_auth);
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let mock_fg_router = axum::Router::new().route(
        "/xrpc/app.bsky.feed.getFeedSkeleton",
        get(move |headers: HeaderMap| {
            let cap = Arc::clone(&cap_clone);
            let hc = Arc::clone(&hits_clone);
            async move {
                hc.fetch_add(1, Ordering::SeqCst);
                let val = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                *cap.lock().unwrap() = val;
                (StatusCode::OK, Json(json!({ "feed": [] })))
            }
        }),
    );
    let (fg_base, fg_handle) = spawn_router(mock_fg_router).await;

    let remote_fg_did = Did::parse("did:web:remote-fg.test").unwrap();
    svc.register_did_document(DidDocument {
        context: vec!["https://www.w3.org/ns/did/v1".to_owned()],
        id: remote_fg_did.clone(),
        also_known_as: vec![],
        verification_method: vec![],
        service: vec![ServiceEndpoint {
            id: "#bsky_fg".to_owned(),
            service_type: "BskyFeedGenerator".to_owned(),
            service_endpoint: fg_base.clone(),
        }],
    });
    let feed_uri = format!("at://{}/app.bsky.feed.generator/remote1", alice.did.as_str());
    ingest_commit(
        &svc,
        &tid,
        &alice.did,
        "app.bsky.feed.generator",
        "remote1",
        json!({
            "$type": "app.bsky.feed.generator",
            "did": remote_fg_did.as_str(),
            "displayName": "Remote Feed",
            "createdAt": Datetime::now().to_string()
        }),
    );

    // 1. In dev_mode=true, remote HTTP FeedGen receives an ES256K service-auth JWT, NEVER the user's HS256 token!
    let user_hs256 = alice.hs256_jwt(&secret);
    let resp = client
        .get(format!("{base}/xrpc/app.bsky.feed.getFeed"))
        .query(&[("feed", feed_uri.as_str())])
        .header("Authorization", format!("Bearer {user_hs256}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let got_auth = captured_auth
        .lock()
        .unwrap()
        .clone()
        .expect("remote feedgen should receive service-auth JWT");
    assert_ne!(
        got_auth,
        format!("Bearer {user_hs256}"),
        "Raw user HS256 token MUST NEVER be forwarded to remote FeedGen"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 2. When dev_mode=false, http://127.0.0.1 remote FeedGen endpoint is SSRF-blocked (0 extra hits)!
    svc.set_dev_mode(false);
    let resp_prod = client
        .get(format!("{base}/xrpc/app.bsky.feed.getFeed"))
        .query(&[("feed", feed_uri.as_str())])
        .header("Authorization", format!("Bearer {user_hs256}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_prod.status(), 400);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "SSRF-blocked remote FeedGen must receive 0 additional hits"
    );

    fg_handle.abort();
}

#[tokio::test]
async fn t5_r2_appview_strict_lxm_rejects_wildcard_and_mismatch() {
    let dir = TempDir::new().unwrap();
    let secret = b"appview-r2-lxm-secret".to_vec();
    let (svc, base, _av_handle) =
        spawn_appview(dir.path(), "did:web:appview-r2.test", Some(secret)).await;
    let alice = TestActor::new("did:plc:r2av1111111111111111111", "alice.r2.test");
    let alice_vk = alice.key.verifying_key();
    let alice_did = alice.did.clone();
    svc.set_auth_resolver(std::sync::Arc::new(move |did: &Did| {
        if *did == alice_did {
            Some(alice_vk.clone())
        } else {
            None
        }
    }));

    let client = Client::new();
    let aud = "did:web:appview-r2.test#bsky_appview";
    let wildcard_jwt =
        atproto_pds::jwt::issue_service_auth_jwt(&alice.did, aud, None, None, &alice.key).unwrap();
    let wrong_lxm_jwt = alice.service_jwt(aud, Some("app.bsky.actor.getProfile"));
    let exact_lxm_jwt = alice.service_jwt(aud, Some("app.bsky.feed.getTimeline"));

    let r_wild = client
        .get(format!("{base}/xrpc/app.bsky.feed.getTimeline"))
        .header("Authorization", format!("Bearer {wildcard_jwt}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_wild.status(),
        401,
        "Wildcard (lxm=None) ES256K JWT MUST be rejected 401 on AppView getTimeline"
    );

    let r_wrong = client
        .get(format!("{base}/xrpc/app.bsky.feed.getTimeline"))
        .header("Authorization", format!("Bearer {wrong_lxm_jwt}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_wrong.status(),
        401,
        "Mismatched lxm ES256K JWT MUST be rejected 401 on AppView getTimeline"
    );

    let r_ok = client
        .get(format!("{base}/xrpc/app.bsky.feed.getTimeline"))
        .header("Authorization", format!("Bearer {exact_lxm_jwt}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r_ok.status(),
        200,
        "Exact matching lxm ES256K JWT should succeed 200 on AppView getTimeline"
    );
}

