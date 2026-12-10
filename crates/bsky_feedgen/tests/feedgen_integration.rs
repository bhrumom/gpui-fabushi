//! Comprehensive integration tests for `bsky_feedgen` (`BSKY-F14`).

use std::collections::HashSet;
use std::net::SocketAddr;

use chrono::{Duration, Utc};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use atproto_core::cid::CidV1;
use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::lexicon::app_bsky::feed::{
    DescribeFeedGeneratorOutput, GetFeedSkeletonOutput, Interaction, SendInteractionsInput,
};
use atproto_core::lexicon::com_atproto::sync::{
    JetstreamCommit, JetstreamEvent, JetstreamEventKind,
};
use atproto_core::lexicon::fabushi_bot::{BOT_DECLARATION_COLLECTION, CREATION_ITEM_COLLECTION};
use atproto_core::syntax::{AtUri, Datetime, Did, DidDocument, Nsid, RecordKey, TidGenerator};
use atproto_pds::jwt::issue_service_auth_jwt;

use bsky_feedgen::{FeedGenConfig, FeedGenService};

struct TestFeedGenServer {
    _dir: TempDir,
    svc: FeedGenService,
    base_url: String,
    service_did: Did,
    publisher_did: Did,
    client: Client,
    tid_gen: TidGenerator,
}

async fn spawn_feedgen() -> TestFeedGenServer {
    let dir = TempDir::new().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");
    let service_did_str = "did:web:feedgen.local.test";
    let publisher_did_str = "did:plc:publisher11111111111111";

    let cfg = FeedGenConfig::for_testing(dir.path(), service_did_str, publisher_did_str, &base_url)
        .expect("cfg");
    let service_did = cfg.service_did.clone();
    let publisher_did = cfg.publisher_did.clone();
    let svc = FeedGenService::new(cfg).expect("feedgen service");
    let router = svc.router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    TestFeedGenServer {
        _dir: dir,
        svc,
        base_url,
        service_did,
        publisher_did,
        client: Client::new(),
        tid_gen: TidGenerator::new(),
    }
}

fn make_commit_event(
    did: &Did,
    collection: &str,
    rkey: &str,
    op: &str,
    record: Option<Value>,
    time_us: i64,
    tid_gen: &TidGenerator,
) -> (AtUri, CidV1, JetstreamEvent) {
    let uri = AtUri::parse(&format!("at://{}/{collection}/{rkey}", did.as_str())).unwrap();
    let cid = CidV1::cid_for_dag_cbor(format!("{uri}:{time_us}").as_bytes());
    let evt = JetstreamEvent {
        did: did.clone(),
        time_us,
        kind: JetstreamEventKind::Commit,
        commit: Some(JetstreamCommit {
            rev: tid_gen.next_tid(),
            operation: op.to_owned(),
            collection: Nsid::parse(collection).unwrap(),
            rkey: RecordKey::parse(rkey).unwrap(),
            record,
            cid: if op == "delete" { None } else { Some(cid) },
        }),
        identity: None,
        account: None,
    };
    (uri, cid, evt)
}

fn ingest_post(
    srv: &TestFeedGenServer,
    author: &Did,
    rkey: &str,
    text: &str,
    tags: &[&str],
    time_ms: i64,
    extra: Option<Value>,
) -> (AtUri, CidV1) {
    let created_at = Datetime::from_utc(
        chrono::DateTime::from_timestamp_millis(time_ms).unwrap_or_else(Utc::now),
    );
    let mut rec = json!({
        "$type": "app.bsky.feed.post",
        "text": text,
        "tags": tags,
        "createdAt": created_at.as_str(),
    });
    if let Some(Value::Object(map)) = extra {
        let obj = rec.as_object_mut().unwrap();
        for (k, v) in map {
            obj.insert(k, v);
        }
    }
    let (uri, cid, evt) = make_commit_event(
        author,
        "app.bsky.feed.post",
        rkey,
        "create",
        Some(rec),
        time_ms * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&evt).expect("ingest post");
    (uri, cid)
}

fn ingest_like(srv: &TestFeedGenServer, actor: &Did, rkey: &str, subj_uri: &AtUri, subj_cid: CidV1, time_ms: i64) {
    let created_at = Datetime::from_utc(
        chrono::DateTime::from_timestamp_millis(time_ms).unwrap_or_else(Utc::now),
    );
    let (_, _, evt) = make_commit_event(
        actor,
        "app.bsky.feed.like",
        rkey,
        "create",
        Some(json!({
            "$type": "app.bsky.feed.like",
            "subject": { "uri": subj_uri.as_str(), "cid": subj_cid.to_string() },
            "createdAt": created_at.as_str()
        })),
        time_ms * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&evt).expect("ingest like");
}

#[tokio::test]
async fn feedgen_did_doc_and_describe_feed_generator() {
    let srv = spawn_feedgen().await;

    let did_resp = srv
        .client
        .get(format!("{}/.well-known/did.json", srv.base_url))
        .send()
        .await
        .expect("did.json");
    assert_eq!(did_resp.status(), StatusCode::OK);
    let doc: DidDocument = did_resp.json().await.expect("did doc");
    assert_eq!(doc.id, srv.service_did);
    assert_eq!(doc.feedgen_endpoint(), Some(srv.base_url.as_str()));

    let desc_resp = srv
        .client
        .get(format!(
            "{}/xrpc/app.bsky.feed.describeFeedGenerator",
            srv.base_url
        ))
        .send()
        .await
        .expect("describeFeedGenerator");
    assert_eq!(desc_resp.status(), StatusCode::OK);
    let desc: DescribeFeedGeneratorOutput = desc_resp.json().await.expect("desc json");
    assert_eq!(desc.did, srv.service_did);

    let rkeys: HashSet<String> = desc
        .feeds
        .iter()
        .filter_map(|f| f.uri.rkey().map(|r| r.as_str().to_owned()))
        .collect();
    assert!(rkeys.contains("discover"));
    assert!(rkeys.contains("popular-with-friends"));
    assert!(rkeys.contains("bot-showcase"));
}

#[tokio::test]
async fn feedgen_discover_gravity_mmr_diversity_interactions_and_cursor_pagination() {
    let srv = spawn_feedgen().await;
    let now_ms = Utc::now().timestamp_millis();

    let alice = Did::parse("did:plc:alice22222222222222222").unwrap();
    let bob = Did::parse("did:plc:bob2222222222222222222").unwrap();
    let carol = Did::parse("did:plc:carol22222222222222222").unwrap();
    let viewer = Did::parse("did:plc:viewer2222222222222222").unwrap();
    let viewer_key = SigningKey::generate(KeyCurve::K256).unwrap();
    srv.svc
        .register_verifying_key(viewer.clone(), viewer_key.verifying_key());

    // Alice posts 4 times (to verify MMR no_consecutive_same_author & author diversity!).
    let mut alice_posts = Vec::new();
    for i in 0..4 {
        let (uri, cid) = ingest_post(
            &srv,
            &alice,
            &format!("3k2a{i}"),
            &format!("Alice Rust systems post number {i} #rust"),
            &["rust"],
            now_ms - (i as i64) * 60_000,
            None,
        );
        alice_posts.push((uri, cid));
    }

    // Bob posts 2 times, Carol posts 2 times.
    let (bob_uri, bob_cid) = ingest_post(
        &srv,
        &bob,
        "3k2b0",
        "Bob writes about astronomy and telescopes #space",
        &["space"],
        now_ms - 120_000,
        None,
    );
    let (_bob_uri2, _) = ingest_post(
        &srv,
        &bob,
        "3k2b1",
        "Bob deep space photography guide #space",
        &["space"],
        now_ms - 180_000,
        None,
    );
    let (carol_uri, carol_cid) = ingest_post(
        &srv,
        &carol,
        "3k2c0",
        "Carol builds distributed consensus engines #systems",
        &["systems"],
        now_ms - 240_000,
        None,
    );
    let (_carol_uri2, _) = ingest_post(
        &srv,
        &carol,
        "3k2c1",
        "Carol compares Raft and Paxos protocols #systems",
        &["systems"],
        now_ms - 300_000,
        None,
    );

    // Give Alice post 0 and Bob post 0 strong engagement.
    for idx in 0..5 {
        let liker = Did::parse(&format!("did:plc:liker{idx:019}")).unwrap();
        ingest_like(&srv, &liker, &format!("3k2la{idx}"), &alice_posts[0].0, alice_posts[0].1, now_ms);
        ingest_like(&srv, &liker, &format!("3k2lb{idx}"), &bob_uri, bob_cid, now_ms);
    }
    let _ = carol_cid;

    let discover_uri = format!(
        "at://{}/app.bsky.feed.generator/discover",
        srv.publisher_did.as_str()
    );
    let encoded_feed: String =
        url::form_urlencoded::byte_serialize(discover_uri.as_bytes()).collect();

    // Verify deterministic zero-overlap cursor pagination across pages of size 3!
    let mut all_uris = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut url = format!(
            "{}/xrpc/app.bsky.feed.getFeedSkeleton?feed={encoded_feed}&limit=3",
            srv.base_url
        );
        if let Some(c) = &cursor {
            url.push_str(&format!(
                "&cursor={}",
                url::form_urlencoded::byte_serialize(c.as_bytes()).collect::<String>()
            ));
        }
        let resp = srv.client.get(&url).send().await.expect("discover page");
        assert_eq!(resp.status(), StatusCode::OK);
        let out: GetFeedSkeletonOutput = resp.json().await.expect("skeleton");
        for item in &out.feed {
            assert!(
                !all_uris.contains(&item.post),
                "pagination must have zero overlap across pages"
            );
            all_uris.push(item.post.clone());
        }
        cursor = out.cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(all_uris.len(), 8);

    // Verify MMR prevented consecutive identical authors at the top of the feed!
    let top4_authors: Vec<String> = all_uris[..4]
        .iter()
        .map(|u| u.authority().as_str().to_owned())
        .collect();
    for pair in top4_authors.windows(2) {
        assert_ne!(
            pair[0], pair[1],
            "MMR diversity should avoid consecutive same-author posts when other authors exist: {top4_authors:?}"
        );
    }

    // Test sendInteractions: #requestLess on top post + #requestMore on Carol's post!
    let top_before = all_uris[0].clone();
    let send_jwt = issue_service_auth_jwt(
        &viewer,
        &format!("{}#bsky_fg", srv.service_did),
        Some("app.bsky.feed.sendInteractions"),
        None,
        &viewer_key,
    )
    .unwrap();
    let inter_resp = srv
        .client
        .post(format!(
            "{}/xrpc/app.bsky.feed.sendInteractions",
            srv.base_url
        ))
        .header("Authorization", format!("Bearer {send_jwt}"))
        .json(&SendInteractionsInput {
            interactions: vec![
                Interaction {
                    item: Some(top_before.clone()),
                    event: Some("app.bsky.feed.defs#requestLess".to_owned()),
                    feed_context: None,
                    req_id: None,
                },
                Interaction {
                    item: Some(top_before.clone()),
                    event: Some("app.bsky.feed.defs#interactionSeen".to_owned()),
                    feed_context: None,
                    req_id: None,
                },
                Interaction {
                    item: Some(carol_uri.clone()),
                    event: Some("app.bsky.feed.defs#requestMore".to_owned()),
                    feed_context: None,
                    req_id: None,
                },
            ],
        })
        .send()
        .await
        .expect("sendInteractions");
    assert_eq!(inter_resp.status(), StatusCode::OK);

    // Fetch discover as authenticated viewer and verify Carol's post jumped to #1 and top_before dropped!
    let skel_jwt = issue_service_auth_jwt(
        &viewer,
        &format!("{}#bsky_fg", srv.service_did),
        Some("app.bsky.feed.getFeedSkeleton"),
        None,
        &viewer_key,
    )
    .unwrap();
    let after_resp = srv
        .client
        .get(format!(
            "{}/xrpc/app.bsky.feed.getFeedSkeleton?feed={encoded_feed}&limit=8",
            srv.base_url
        ))
        .header("Authorization", format!("Bearer {skel_jwt}"))
        .send()
        .await
        .expect("discover after interactions");
    assert_eq!(after_resp.status(), StatusCode::OK);
    let after_out: GetFeedSkeletonOutput = after_resp.json().await.expect("after json");
    let pos_carol = after_out
        .feed
        .iter()
        .position(|p| p.post == carol_uri)
        .unwrap();
    let pos_demoted = after_out
        .feed
        .iter()
        .position(|p| p.post == top_before)
        .unwrap();
    assert_eq!(pos_carol, 0, "#requestMore should boost Carol's post to #1");
    assert!(
        pos_demoted > pos_carol,
        "#requestLess + seen fatigue must demote previously top post"
    );
}

#[tokio::test]
async fn feedgen_popular_with_friends_strict_service_auth_and_one_hop_follows() {
    let srv = spawn_feedgen().await;
    let now_ms = Utc::now().timestamp_millis();

    let viewer = Did::parse("did:plc:pwfviewer1111111111111").unwrap();
    let friend = Did::parse("did:plc:pwffriend1111111111111").unwrap();
    let stranger = Did::parse("did:plc:pwfstrang1111111111111").unwrap();
    let author = Did::parse("did:plc:pwfauthor1111111111111").unwrap();

    let viewer_key = SigningKey::generate(KeyCurve::K256).unwrap();
    srv.svc
        .register_verifying_key(viewer.clone(), viewer_key.verifying_key());

    // Viewer follows friend (NOT stranger).
    let created_at = Datetime::now();
    let (_, _, follow_evt) = make_commit_event(
        &viewer,
        "app.bsky.graph.follow",
        "3k2fol1",
        "create",
        Some(json!({
            "$type": "app.bsky.graph.follow",
            "subject": friend.as_str(),
            "createdAt": created_at.as_str()
        })),
        now_ms * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&follow_evt).unwrap();

    let (liked_by_friend_uri, liked_by_friend_cid) = ingest_post(
        &srv,
        &author,
        "3k2p1",
        "Great post liked by my friend",
        &[],
        now_ms - 60_000,
        None,
    );
    let (stranger_only_uri, stranger_only_cid) = ingest_post(
        &srv,
        &stranger,
        "3k2p2",
        "Post only liked by stranger",
        &[],
        now_ms - 30_000,
        None,
    );
    let (stale_friend_uri, stale_friend_cid) = ingest_post(
        &srv,
        &author,
        "3k2p3",
        "Old post liked by friend 25h ago",
        &[],
        now_ms - Duration::hours(25).num_milliseconds(),
        None,
    );
    ingest_like(&srv, &friend, "3k2lf1", &liked_by_friend_uri, liked_by_friend_cid, now_ms);
    ingest_like(
        &srv,
        &friend,
        "3k2lf2",
        &stale_friend_uri,
        stale_friend_cid,
        now_ms - Duration::hours(25).num_milliseconds(),
    );
    ingest_like(&srv, &stranger, "3k2ls1", &stranger_only_uri, stranger_only_cid, now_ms);

    let pwf_uri = format!(
        "at://{}/app.bsky.feed.generator/popular-with-friends",
        srv.publisher_did.as_str()
    );
    let encoded: String = url::form_urlencoded::byte_serialize(pwf_uri.as_bytes()).collect();
    let url = format!("{}/xrpc/app.bsky.feed.getFeedSkeleton?feed={encoded}", srv.base_url);

    // 1. Unauthenticated -> 401 AuthRequired.
    let unauth = srv.client.get(&url).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Tampered JWT -> 401 InvalidToken.
    let valid_jwt = issue_service_auth_jwt(
        &viewer,
        &format!("{}#bsky_fg", srv.service_did),
        Some("app.bsky.feed.getFeedSkeleton"),
        None,
        &viewer_key,
    )
    .unwrap();
    let tampered = format!("{valid_jwt}tampered");
    let tamp_resp = srv
        .client
        .get(&url)
        .header("Authorization", format!("Bearer {tampered}"))
        .send()
        .await
        .unwrap();
    assert_eq!(tamp_resp.status(), StatusCode::UNAUTHORIZED);

    // 3. Wrong lxm -> 401.
    let wrong_lxm = issue_service_auth_jwt(
        &viewer,
        &format!("{}#bsky_fg", srv.service_did),
        Some("app.bsky.actor.getProfile"),
        None,
        &viewer_key,
    )
    .unwrap();
    let lxm_resp = srv
        .client
        .get(&url)
        .header("Authorization", format!("Bearer {wrong_lxm}"))
        .send()
        .await
        .unwrap();
    assert_eq!(lxm_resp.status(), StatusCode::UNAUTHORIZED);

    // 4. Wrong aud -> 401.
    let wrong_aud = issue_service_auth_jwt(
        &viewer,
        "did:web:other.service.test#bsky_fg",
        Some("app.bsky.feed.getFeedSkeleton"),
        None,
        &viewer_key,
    )
    .unwrap();
    let aud_resp = srv
        .client
        .get(&url)
        .header("Authorization", format!("Bearer {wrong_aud}"))
        .send()
        .await
        .unwrap();
    assert_eq!(aud_resp.status(), StatusCode::UNAUTHORIZED);

    // 5. Valid ES256K Service Auth JWT -> 200 containing friend-liked post and excluding stranger-only post!
    let ok_resp = srv
        .client
        .get(&url)
        .header("Authorization", format!("Bearer {valid_jwt}"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let out: GetFeedSkeletonOutput = ok_resp.json().await.unwrap();
    assert_eq!(out.feed.len(), 1);
    assert_eq!(out.feed[0].post, liked_by_friend_uri);
}

#[tokio::test]
async fn feedgen_bot_showcase_topic_dynamic_custom_feeds_and_bounds() {
    let srv = spawn_feedgen().await;
    let now_ms = Utc::now().timestamp_millis();

    let bot_declared = Did::parse("did:plc:botdecl1111111111111111").unwrap();
    let bot_labeled = Did::parse("did:plc:botlabl1111111111111111").unwrap();
    let human = Did::parse("did:plc:human111111111111111111").unwrap();

    // Register bot_declared via Jetstream app.fabushi.bot.declaration.
    let (_, _, decl_evt) = make_commit_event(
        &bot_declared,
        BOT_DECLARATION_COLLECTION,
        "self",
        "create",
        Some(json!({
            "$type": BOT_DECLARATION_COLLECTION,
            "actorKind": "bot",
            "ownerDid": human.as_str(),
            "botModel": "hermes-v2",
            "autonomyMode": "reactive",
            "capabilities": ["curate", "create"],
            "maxLoopHops": 5,
            "cooldownMs": 30000,
            "creationEndpoints": [],
            "createdAt": Datetime::now().as_str()
        })),
        now_ms * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&decl_evt).unwrap();

    // Register bot_labeled via app.bsky.actor.profile with "bot" self-label.
    let (_, _, prof_evt) = make_commit_event(
        &bot_labeled,
        "app.bsky.actor.profile",
        "self",
        "create",
        Some(json!({
            "$type": "app.bsky.actor.profile",
            "displayName": "Labeled Bot",
            "labels": {
                "$type": "com.atproto.label.defs#selfLabels",
                "values": [{ "val": "bot" }]
            }
        })),
        now_ms * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&prof_evt).unwrap();

    // Publish an AI-bot creation item + human cross-post referencing it.
    let (creation_uri, creation_cid, crea_evt) = make_commit_event(
        &human,
        CREATION_ITEM_COLLECTION,
        "3k2crea1",
        "create",
        Some(json!({
            "$type": CREATION_ITEM_COLLECTION,
            "kind": "game",
            "title": "Starfall Tactics",
            "authorDid": human.as_str(),
            "botDid": bot_declared.as_str(),
            "reviewStatus": "approved",
            "tags": ["cyberpunk"],
            "createdAt": Datetime::now().as_str()
        })),
        now_ms * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&crea_evt).unwrap();

    let (bot_post_1, _) = ingest_post(
        &srv,
        &bot_declared,
        "3k2bp1",
        "Autonomous bot summary on #cyberpunk worlds",
        &["cyberpunk"],
        now_ms - 10_000,
        None,
    );
    let (bot_post_2, _) = ingest_post(
        &srv,
        &bot_labeled,
        "3k2bp2",
        "Self-labeled bot posting about #rustlang",
        &["rustlang"],
        now_ms - 20_000,
        None,
    );
    let (creation_cross_post, _) = ingest_post(
        &srv,
        &human,
        "3k2hc1",
        "Just published my new bot-assisted game #cyberpunk!",
        &["cyberpunk"],
        now_ms - 5_000,
        Some(json!({
            "embed": {
                "$type": "app.bsky.embed.record",
                "record": {
                    "uri": creation_uri.as_str(),
                    "cid": creation_cid.to_string()
                }
            }
        })),
    );
    let (human_only_post, _) = ingest_post(
        &srv,
        &human,
        "3k2hp1",
        "Regular human lunch update about sandwiches #rustlang",
        &["rustlang"],
        now_ms - 1_000,
        None,
    );

    // 1. bot-showcase includes bot_post_1, bot_post_2, and creation_cross_post, EXCLUDES human_only_post!
    let showcase_uri = AtUri::parse(&format!(
        "at://{}/app.bsky.feed.generator/bot-showcase",
        srv.publisher_did.as_str()
    ))
    .unwrap();
    let showcase = srv
        .svc
        .get_feed_skeleton_direct(&showcase_uri, None, 20, None)
        .unwrap();
    let showcase_set: HashSet<AtUri> = showcase.feed.iter().map(|p| p.post.clone()).collect();
    assert!(showcase_set.contains(&bot_post_1));
    assert!(showcase_set.contains(&bot_post_2));
    assert!(showcase_set.contains(&creation_cross_post));
    assert!(!showcase_set.contains(&human_only_post));

    // 2. Built-in topic-<slug> feed matches #rustlang with deterministic <ts>::<cid> pagination.
    let topic_uri = AtUri::parse(&format!(
        "at://{}/app.bsky.feed.generator/topic-rustlang",
        srv.publisher_did.as_str()
    ))
    .unwrap();
    let p1 = srv
        .svc
        .get_feed_skeleton_direct(&topic_uri, None, 1, None)
        .unwrap();
    assert_eq!(p1.feed.len(), 1);
    assert_eq!(p1.feed[0].post, human_only_post);
    assert!(p1.cursor.as_deref().unwrap().contains("::"));
    let p2 = srv
        .svc
        .get_feed_skeleton_direct(&topic_uri, None, 1, p1.cursor.as_deref())
        .unwrap();
    assert_eq!(p2.feed.len(), 1);
    assert_eq!(p2.feed[0].post, bot_post_2);
    assert!(p2.cursor.is_none());

    // 3. Dynamic Custom Feed via Jetstream app.bsky.feed.generator create -> queryable immediately -> delete -> 400 UnknownFeed!
    let (custom_feed_uri, _, gen_create_evt) = make_commit_event(
        &bot_declared,
        "app.bsky.feed.generator",
        "algo-cyberpunk",
        "create",
        Some(json!({
            "$type": "app.bsky.feed.generator",
            "did": srv.service_did.as_str(),
            "displayName": "Cyberpunk Signal",
            "description": "Curated #cyberpunk posts",
            "acceptsInteractions": true,
            "createdAt": Datetime::now().as_str()
        })),
        (now_ms + 1_000) * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&gen_create_evt).unwrap();

    // Immediately advertised in describeFeedGenerator!
    let desc = srv.svc.describe_feed_generator();
    assert!(desc.feeds.iter().any(|f| f.uri == custom_feed_uri));

    // Immediately serves matching posts in getFeedSkeleton!
    let custom_out = srv
        .svc
        .get_feed_skeleton_direct(&custom_feed_uri, None, 20, None)
        .unwrap();
    let custom_set: HashSet<AtUri> = custom_out.feed.iter().map(|p| p.post.clone()).collect();
    assert!(custom_set.contains(&bot_post_1));
    assert!(custom_set.contains(&creation_cross_post));
    assert!(!custom_set.contains(&human_only_post));

    // Delete via Jetstream -> immediately 400 UnknownFeed!
    let (_, _, gen_del_evt) = make_commit_event(
        &bot_declared,
        "app.bsky.feed.generator",
        "algo-cyberpunk",
        "delete",
        None,
        (now_ms + 2_000) * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&gen_del_evt).unwrap();

    let encoded_deleted: String =
        url::form_urlencoded::byte_serialize(custom_feed_uri.as_str().as_bytes()).collect();
    let del_resp = srv
        .client
        .get(format!(
            "{}/xrpc/app.bsky.feed.getFeedSkeleton?feed={encoded_deleted}",
            srv.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::BAD_REQUEST);
    let del_err: Value = del_resp.json().await.unwrap();
    assert_eq!(del_err["error"], "UnknownFeed");

    // 4. Bounds checks: limit=0, limit=101, bad cursor, wrong collection -> 400!
    let discover_enc: String = url::form_urlencoded::byte_serialize(
        format!(
            "at://{}/app.bsky.feed.generator/discover",
            srv.publisher_did.as_str()
        )
        .as_bytes(),
    )
    .collect();
    for bad_query in [
        format!("feed={discover_enc}&limit=0"),
        format!("feed={discover_enc}&limit=101"),
        format!("feed={discover_enc}&cursor=corrupt-cursor-value"),
        format!(
            "feed={}",
            url::form_urlencoded::byte_serialize(bot_post_1.as_str().as_bytes()).collect::<String>()
        ),
    ] {
        let r = srv
            .client
            .get(format!(
                "{}/xrpc/app.bsky.feed.getFeedSkeleton?{bad_query}",
                srv.base_url
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::BAD_REQUEST,
            "query '{bad_query}' must return 400"
        );
    }

    // 5. Tampered Bearer token on discover MUST return 401 (never silently ignored),
    //    and unauthenticated sendInteractions MUST return 401!
    let bad_bearer_discover = srv
        .client
        .get(format!(
            "{}/xrpc/app.bsky.feed.getFeedSkeleton?feed={discover_enc}",
            srv.base_url
        ))
        .header("Authorization", "Bearer not.a.valid.jwt")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_bearer_discover.status(), StatusCode::UNAUTHORIZED);

    let unauth_inter = srv
        .client
        .post(format!(
            "{}/xrpc/app.bsky.feed.sendInteractions",
            srv.base_url
        ))
        .json(&SendInteractionsInput {
            interactions: vec![],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_inter.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn viewer_profile_snapshot_jetstream_updates_and_negative_repulsion() {
    let srv = spawn_feedgen().await;
    let now_ms = Utc::now().timestamp_millis();
    let viewer = Did::parse("did:plc:viewerprofile01").unwrap();
    let author_rust = Did::parse("did:plc:authorrust0001").unwrap();
    let author_spam = Did::parse("did:plc:authorspam0001").unwrap();

    let (rust_uri, rust_cid) = ingest_post(
        &srv,
        &author_rust,
        "3k9rust1",
        "Zero-copy SQLite WAL storage engine design #rust #databases",
        &["rust", "databases"],
        now_ms - 60_000,
        None,
    );
    let (spam_uri, _spam_cid) = ingest_post(
        &srv,
        &author_spam,
        "3k9spam1",
        "Operational debug retry timeout status log loop switch #opsdebug",
        &["opsdebug"],
        now_ms - 30_000,
        None,
    );

    // Cold-start snapshot has no interest vector yet.
    let cold = srv.svc.get_viewer_profile_snapshot(&viewer).unwrap();
    assert!(!cold.has_interest_vector);
    assert!(cold.positive_interactions.is_empty());
    assert!(cold.negative_interactions.is_empty());

    // Jetstream Like on rust_uri updates viewer_interest_vectors immediately!
    let (_, _, like_evt) = make_commit_event(
        &viewer,
        "app.bsky.feed.like",
        "3k9like1",
        "create",
        Some(json!({
            "$type": "app.bsky.feed.like",
            "subject": {
                "uri": rust_uri.as_str(),
                "cid": rust_cid.to_string()
            },
            "createdAt": Datetime::now().as_str()
        })),
        (now_ms - 10_000) * 1_000,
        &srv.tid_gen,
    );
    srv.svc.ingest_jetstream_event(&like_evt).unwrap();

    let vec_after_like = srv
        .svc
        .store()
        .get_viewer_interest_vector(&viewer)
        .unwrap();
    let rust_emb = srv
        .svc
        .store()
        .get_post_embedding(rust_uri.as_str())
        .unwrap()
        .unwrap();
    let spam_emb = srv
        .svc
        .store()
        .get_post_embedding(spam_uri.as_str())
        .unwrap()
        .unwrap();
    assert!(
        bsky_feedgen::cosine_similarity_64(&vec_after_like, &rust_emb) > 0.9,
        "Jetstream like must pull viewer interest vector toward liked post"
    );

    // Explicit sendInteractions: requestMore on rust + requestLess on spam (signed-EMA repulsion)
    let sim_spam_before = bsky_feedgen::cosine_similarity_64(&vec_after_like, &spam_emb);
    srv.svc
        .send_interactions_direct(
            &viewer,
            &SendInteractionsInput {
                interactions: vec![
                    Interaction {
                        item: Some(rust_uri.clone()),
                        event: Some("app.bsky.feed.defs#requestMore".to_owned()),
                        feed_context: None,
                        req_id: None,
                    },
                    Interaction {
                        item: Some(spam_uri.clone()),
                        event: Some("app.bsky.feed.defs#requestLess".to_owned()),
                        feed_context: None,
                        req_id: None,
                    },
                ],
            },
        )
        .unwrap();

    let vec_after_neg = srv
        .svc
        .store()
        .get_viewer_interest_vector(&viewer)
        .unwrap();
    let sim_spam_after = bsky_feedgen::cosine_similarity_64(&vec_after_neg, &spam_emb);
    assert!(
        sim_spam_after < sim_spam_before - 0.25,
        "requestLess must repel viewer interest vector away from disliked item: before={sim_spam_before}, after={sim_spam_after}"
    );
    assert!(
        bsky_feedgen::cosine_similarity_64(&vec_after_neg, &rust_emb) > 0.65,
        "positive rust interest must stay strong after negative repulsion"
    );

    // Profile snapshot exposes positive + negative interactions, tags, authors, and vector presence.
    let snap = srv.svc.get_viewer_profile_snapshot(&viewer).unwrap();
    assert!(snap.has_interest_vector);
    assert!(snap.interest_vector_updated_at_ms.is_some());
    assert!(
        snap.positive_interactions
            .iter()
            .any(|i| i.item_uri == rust_uri.as_str() && i.net_delta > 0.0)
    );
    assert!(
        snap.negative_interactions
            .iter()
            .any(|i| i.item_uri == spam_uri.as_str() && i.net_delta < 0.0 && i.negative_count >= 1)
    );
    assert!(snap.positive_tags.iter().any(|(t, w)| t == "rust" && *w > 0.0));
    assert!(snap.negative_tags.iter().any(|(t, w)| t == "opsdebug" && *w < 0.0));
    assert!(
        snap.positive_authors
            .iter()
            .any(|(a, w)| a == author_rust.as_str() && *w > 0.0)
    );
    assert!(
        snap.negative_authors
            .iter()
            .any(|(a, w)| a == author_spam.as_str() && *w < 0.0)
    );
}
