//! Integration tests for Jetstream `WS /subscribe`: exact + prefix glob `wantedCollections`,
//! `wantedDids`, `#account`/`#identity` bypass, microsecond cursor backfill & future live-tail,
//! zstd compression (`compress=true`, `Socket-Encoding: zstd`, custom dictionary), `requireHello`,
//! dynamic `options_update`, and `maxMessageSizeBytes`.

use std::net::SocketAddr;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use atproto_core::cbor::{AtBytes, from_atproto_json, to_drisl_cbor};
use atproto_core::cid::CidV1;
use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::lexicon::com_atproto::sync::{
    AccountEvent, CommitEvent, IdentityEvent, JetstreamEvent, JetstreamEventKind, RepoOp,
    SubscribeReposMessage,
};
use atproto_core::mst::MstTree;
use atproto_core::repo::{CarV1Writer, CommitV3};
use atproto_core::syntax::{
    Datetime, Did, DidDocument, Handle, ServiceEndpoint, Tid, VerificationMethod,
};
use atproto_relay::{RelayConfig, RelayService, decompress_jetstream_payload};

async fn spawn_relay(cfg: RelayConfig) -> (SocketAddr, RelayService, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let relay = RelayService::new(cfg).expect("init relay");
    let app = relay.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, relay, handle)
}

struct TestActor {
    did: Did,
    key: SigningKey,
    tree: MstTree,
    last_us: u64,
}

impl TestActor {
    fn new(relay: &RelayService, did_str: &str, host: &str) -> Self {
        let did = Did::parse(did_str).unwrap();
        let key = SigningKey::generate(KeyCurve::K256).unwrap();
        let doc = DidDocument {
            context: vec!["https://www.w3.org/ns/did/v1".to_owned()],
            id: did.clone(),
            also_known_as: vec!["at://actor.test".to_owned()],
            verification_method: vec![VerificationMethod {
                id: format!("{did}#atproto"),
                key_type: "Multikey".to_owned(),
                controller: did.as_str().to_owned(),
                public_key_multibase: Some(key.verifying_key().to_multikey()),
            }],
            service: vec![ServiceEndpoint {
                id: "#atproto_pds".to_owned(),
                service_type: "AtprotoPersonalDataServer".to_owned(),
                service_endpoint: format!("http://{host}"),
            }],
        };
        relay.register_did_document(doc);
        Self {
            did,
            key,
            tree: MstTree::new(),
            last_us: chrono::Utc::now().timestamp_micros() as u64,
        }
    }

    async fn emit_create(&mut self, relay: &RelayService, host: &str, collection: &str, rkey: &str, val: Value) {
        let drisl = from_atproto_json(&val).unwrap();
        let rec_bytes = to_drisl_cbor(&drisl).unwrap();
        let rec_cid = CidV1::cid_for_dag_cbor(&rec_bytes);

        let prev_data = self.tree.root_cid().unwrap();
        let mut next_tree = self.tree.clone();
        let path = format!("{collection}/{rkey}");
        next_tree.put(path.as_bytes(), rec_cid).unwrap();
        let new_data = next_tree.root_cid().unwrap();

        self.last_us += 100;
        let rev = Tid::from_timestamp_micros(self.last_us, 1);
        let mut commit = CommitV3::new_unsigned(self.did.clone(), new_data, rev.clone(), None);
        commit.sign(&self.key).unwrap();
        let commit_bytes = commit.to_cbor().unwrap();
        let commit_cid = CidV1::cid_for_dag_cbor(&commit_bytes);

        let mut car = CarV1Writer::new(vec![commit_cid]);
        car.add_block(commit_cid, commit_bytes);
        for (c, b) in next_tree.diff_against(&mut self.tree).unwrap() {
            car.add_block(c, b);
        }
        for (c, b) in next_tree.covering_proof(path.as_bytes()).unwrap() {
            car.add_block(c, b);
        }
        car.add_block(rec_cid, rec_bytes);

        let evt = CommitEvent {
            seq: 1,
            rebase: false,
            too_big: false,
            repo: self.did.clone(),
            commit: commit_cid,
            rev,
            since: None,
            blocks: AtBytes(car.finish().unwrap()),
            ops: vec![RepoOp {
                action: "create".to_owned(),
                path,
                cid: Some(rec_cid),
                prev: None,
            }],
            blobs: Vec::new(),
            prev_data: Some(prev_data),
            time: Datetime::now(),
        };
        relay.ingest_local_commit(host, &evt, None).await.unwrap();
        self.tree = next_tree;
    }
}

#[tokio::test]
async fn test_jetstream_query_validation_globs_cursor_and_identity_bypass() {
    let tmp = TempDir::new().unwrap();
    let (addr, relay, handle) = spawn_relay(RelayConfig::for_testing(tmp.path().join("r.sqlite"))).await;
    let base = format!("http://{addr}");
    let ws_base = format!("ws://{addr}");
    let client = Client::new();

    // 1. Non-GET -> 405, plain GET -> 426
    assert_eq!(client.post(format!("{base}/subscribe")).send().await.unwrap().status(), 405);
    assert_eq!(client.get(format!("{base}/subscribe")).send().await.unwrap().status(), 426);

    // 2. Invalid query params -> HTTP 400
    assert_eq!(
        client
            .get(format!("{base}/subscribe?wantedCollections=app.bsky.graph.fo*"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{base}/subscribe?cursor=notanumber"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let too_many_cols: String = (0..101)
        .map(|i| format!("wantedCollections=com.example.col{i}"))
        .collect::<Vec<_>>()
        .join("&");
    assert_eq!(
        client
            .get(format!("{base}/subscribe?{too_many_cols}"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        client
            .get(format!("{base}/subscribe?wantedDids=not-a-did"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // 3. Emit historical events across two collections + identity + account
    let host = "pds.js.test";
    let mut alice = TestActor::new(&relay, "did:plc:aliceaaaaaaaaaaaaaaaaaaa", host);
    let mut bob = TestActor::new(&relay, "did:plc:bobbbbbbbbbbbbbbbbbbbbbb", host);

    let start_us = chrono::Utc::now().timestamp_micros();
    alice
        .emit_create(&relay, host, "app.bsky.feed.post", "p1", json!({"text": "hi"}))
        .await;
    alice
        .emit_create(&relay, host, "app.bsky.graph.follow", "f1", json!({"subject": bob.did.as_str()}))
        .await;
    bob.emit_create(&relay, host, "app.bsky.feed.like", "l1", json!({"n": 1}))
        .await;
    relay
        .ingest_local_event(
            host,
            &SubscribeReposMessage::Identity(IdentityEvent {
                seq: 10,
                did: alice.did.clone(),
                time: Datetime::now(),
                handle: Some(Handle::parse("alice.js.test").unwrap()),
            }),
            None,
        )
        .await
        .unwrap();
    relay
        .ingest_local_event(
            host,
            &SubscribeReposMessage::Account(AccountEvent {
                seq: 11,
                did: alice.did.clone(),
                time: Datetime::now(),
                active: true,
                status: None,
            }),
            None,
        )
        .await
        .unwrap();

    // 4. Past cursor backfill with `wantedCollections=app.bsky.feed.*` & `wantedDids=alice`:
    // MUST receive alice's `app.bsky.feed.post`, alice's `#identity`, and alice's `#account`,
    // while filtering out alice's `app.bsky.graph.follow` and bob's `app.bsky.feed.like`!
    let (mut ws, _) = connect_async(format!(
        "{ws_base}/subscribe?wantedCollections=app.bsky.feed.*&wantedDids={}&cursor={start_us}",
        alice.did
    ))
    .await
    .unwrap();

    let mut received = Vec::new();
    for _ in 0..3 {
        let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(txt) = frame else {
            panic!("expected uncompressed text frame");
        };
        received.push(serde_json::from_str::<JetstreamEvent>(&txt).unwrap());
    }
    assert_eq!(received[0].kind, JetstreamEventKind::Commit);
    assert_eq!(
        received[0].commit.as_ref().unwrap().collection.as_str(),
        "app.bsky.feed.post"
    );
    assert_eq!(received[1].kind, JetstreamEventKind::Identity);
    assert_eq!(received[2].kind, JetstreamEventKind::Account);

    // 5. Future cursor -> silently live-tails (NO error, skips historical events, delivers new live event!)
    let future_us = chrono::Utc::now().timestamp_micros() + 600_000_000;
    let (mut ws_future, _) = connect_async(format!("{ws_base}/subscribe?cursor={future_us}"))
        .await
        .unwrap();
    alice
        .emit_create(&relay, host, "app.bsky.feed.post", "p2", json!({"text": "live-after-future"}))
        .await;
    let live_frame = tokio::time::timeout(Duration::from_secs(5), ws_future.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Text(live_txt) = live_frame else {
        panic!("expected text frame");
    };
    let live_evt: JetstreamEvent = serde_json::from_str(&live_txt).unwrap();
    assert_eq!(live_evt.commit.unwrap().rkey.as_str(), "p2");

    handle.abort();
}

#[tokio::test]
async fn test_jetstream_zstd_require_hello_dynamic_options_update_and_max_size() {
    let tmp = TempDir::new().unwrap();
    let (addr, relay, handle) =
        spawn_relay(RelayConfig::for_testing(tmp.path().join("r_js2.sqlite"))).await;
    let ws_base = format!("ws://{addr}");
    let host = "pds.js2.test";
    let mut actor = TestActor::new(&relay, "did:plc:js2actoraaaaaaaaaaaaaaaa", host);

    // 1. compress=true query param -> Binary zstd frames decompressing to exact JetstreamEvent JSON
    let (mut ws_comp, _) = connect_async(format!("{ws_base}/subscribe?compress=true"))
        .await
        .unwrap();
    // 2. Socket-Encoding: zstd header -> Binary zstd frames too!
    let mut hdr_req = format!("{ws_base}/subscribe").into_client_request().unwrap();
    hdr_req
        .headers_mut()
        .insert("Socket-Encoding", "zstd".parse().unwrap());
    let (mut ws_hdr_comp, _) = connect_async(hdr_req).await.unwrap();

    // 3. maxMessageSizeBytes=400 skips oversized (~685B) payload while delivering small (~285B) payload
    let (mut ws_small, _) = connect_async(format!("{ws_base}/subscribe?maxMessageSizeBytes=400"))
        .await
        .unwrap();

    // 4. requireHello=true pauses delivery until valid options_update arrives
    let (mut ws_hello, _) = connect_async(format!("{ws_base}/subscribe?requireHello=true"))
        .await
        .unwrap();

    // Programmatic zero-hop broadcast subscription
    let mut prog_rx = relay.subscribe_jetstream();

    // Emit one large post (will be dropped by ws_small) and one small like
    actor
        .emit_create(
            &relay,
            host,
            "app.bsky.feed.post",
            "big1",
            json!({ "text": "x".repeat(400) }),
        )
        .await;
    actor
        .emit_create(&relay, host, "app.bsky.feed.like", "sm1", json!({ "n": 1 }))
        .await;

    // Verify programmatic subscribe_jetstream() received both events
    let p1 = prog_rx.recv().await.unwrap();
    let p2 = prog_rx.recv().await.unwrap();
    assert_eq!(p1.commit.unwrap().rkey.as_str(), "big1");
    assert_eq!(p2.commit.unwrap().rkey.as_str(), "sm1");

    // Verify compress=true received zstd binary frames
    let c1 = tokio::time::timeout(Duration::from_secs(5), ws_comp.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Binary(c1_bytes) = c1 else {
        panic!("expected compressed binary frame for compress=true");
    };
    let dec1 = decompress_jetstream_payload(&c1_bytes, None).unwrap();
    let ev1: JetstreamEvent = serde_json::from_slice(&dec1).unwrap();
    assert_eq!(ev1.commit.unwrap().rkey.as_str(), "big1");

    // Verify Socket-Encoding: zstd header received zstd binary frames
    let h1 = tokio::time::timeout(Duration::from_secs(5), ws_hdr_comp.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Binary(h1_bytes) = h1 else {
        panic!("expected compressed binary frame for Socket-Encoding: zstd");
    };
    let dec_h1 = decompress_jetstream_payload(&h1_bytes, None).unwrap();
    let ev_h1: JetstreamEvent = serde_json::from_slice(&dec_h1).unwrap();
    assert_eq!(ev_h1.commit.unwrap().rkey.as_str(), "big1");

    // Verify maxMessageSizeBytes skipped big1 and delivered sm1
    let sm_frame = tokio::time::timeout(Duration::from_secs(5), ws_small.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Text(sm_txt) = sm_frame else {
        panic!("expected text frame");
    };
    let sm_evt: JetstreamEvent = serde_json::from_str(&sm_txt).unwrap();
    assert_eq!(sm_evt.commit.unwrap().rkey.as_str(), "sm1");

    // Verify requireHello=true has NOT delivered anything yet
    let before_hello = tokio::time::timeout(Duration::from_millis(120), ws_hello.next()).await;
    assert!(before_hello.is_err(), "requireHello subscriber must stay paused before hello");

    // Send hello options_update filtering strictly for `app.bsky.feed.post`
    ws_hello
        .send(WsMessage::Text(
            json!({
                "type": "options_update",
                "payload": {
                    "wantedCollections": ["app.bsky.feed.post"],
                    "wantedDids": [actor.did.as_str()]
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    actor
        .emit_create(&relay, host, "app.bsky.feed.like", "ignored_like", json!({"n": 2}))
        .await;
    actor
        .emit_create(&relay, host, "app.bsky.feed.post", "wanted_post", json!({"t": "ok"}))
        .await;

    let h_msg = tokio::time::timeout(Duration::from_secs(5), ws_hello.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Text(h_txt) = h_msg else {
        panic!("expected text frame after hello");
    };
    let h_evt: JetstreamEvent = serde_json::from_str(&h_txt).unwrap();
    assert_eq!(h_evt.commit.unwrap().rkey.as_str(), "wanted_post");

    // Dynamically swap filter mid-stream to `app.bsky.graph.*`
    ws_hello
        .send(WsMessage::Text(
            json!({
                "type": "options_update",
                "payload": {
                    "wantedCollections": ["app.bsky.graph.*"],
                    "wantedDids": []
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    actor
        .emit_create(&relay, host, "app.bsky.feed.post", "now_filtered_out", json!({"t": "no"}))
        .await;
    actor
        .emit_create(&relay, host, "app.bsky.graph.follow", "now_wanted", json!({"s": "x"}))
        .await;

    let swap_msg = tokio::time::timeout(Duration::from_secs(5), ws_hello.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Text(swap_txt) = swap_msg else {
        panic!("expected text frame after live filter swap");
    };
    let swap_evt: JetstreamEvent = serde_json::from_str(&swap_txt).unwrap();
    assert_eq!(swap_evt.commit.unwrap().rkey.as_str(), "now_wanted");

    // Sending an invalid options_update (partial-segment glob) MUST close the WebSocket immediately!
    ws_hello
        .send(WsMessage::Text(
            json!({
                "type": "options_update",
                "payload": {
                    "wantedCollections": ["app.bsky.graph.fo*"],
                    "wantedDids": []
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let closed_frame = tokio::time::timeout(Duration::from_secs(5), ws_hello.next())
        .await
        .expect("server must close socket promptly on invalid options_update");
    assert!(
        matches!(closed_frame, None | Some(Ok(WsMessage::Close(_))) | Some(Err(_))),
        "expected close/termination after invalid options_update, got {closed_frame:?}"
    );

    // 5. Verify > 10,000 wantedDids query validation rejects with HTTP 400
    let over_dids: String = (0..10_001)
        .map(|i| format!("wantedDids=did:plc:{i:024x}"))
        .collect::<Vec<_>>()
        .join("&");
    let parsed_over = atproto_relay::parse_jetstream_query(Some(&over_dids), &axum::http::HeaderMap::new());
    assert!(parsed_over.is_err(), "> 10,000 wantedDids MUST be rejected");

    // 6. Verify custom zstd dictionary compression/decompression round-trip
    let custom_dict = b"{\"did\":\"did:plc:\",\"time_us\":,\"kind\":\"commit\",\"commit\":{\"operation\":\"create\",\"collection\":\"app.bsky.feed.post\"}}".repeat(8);
    let sample_payload = br#"{"did":"did:plc:js2actoraaaaaaaaaaaaaaaa","time_us":1725911162329308,"kind":"commit","commit":{"operation":"create","collection":"app.bsky.feed.post"}}"#;
    let dict_comp =
        atproto_relay::compress_jetstream_payload(sample_payload, Some(&custom_dict)).unwrap();
    assert!(dict_comp.len() < sample_payload.len());
    let dict_dec = decompress_jetstream_payload(&dict_comp, Some(&custom_dict)).unwrap();
    assert_eq!(dict_dec.as_slice(), sample_payload);

    handle.abort();
}
