//! Integration tests for BSKY-F08: Sync CARv1 endpoints, binary 2-item DRISL-CBOR `subscribeRepos`
//! WebSocket firehose, Sync 1.1 inductive MST inversion verification, and cursor/backpressure errors.

use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use atproto_core::cid::CidV1;
use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::com_atproto::sync::{
    FirehoseFrame, SubscribeReposMessage, decode_firehose_frame,
};
use atproto_core::mst::{MstTree, SyncCommitOp, verify_commit_ops_inversion};
use atproto_core::repo::{CarV1Reader, CommitV3};
use atproto_core::syntax::{Datetime, Did, DidDocument, Nsid, RecordKey};
use atproto_pds::{OutboxFrame, PdsConfig, PdsService};

async fn spawn_pds(mut config: PdsConfig) -> (String, String, PdsService, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    config.public_url = format!("http://{addr}");
    let pds = PdsService::new(config).expect("init pds");
    let app = pds.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), format!("ws://{addr}"), pds, handle)
}

#[tokio::test]
async fn test_sync_endpoints_and_firehose_sync11_inversion() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = PdsConfig::for_testing(tmp.path(), "sync.test");
    let (base, ws_base, _pds, server_handle) = spawn_pds(cfg).await;
    let client = Client::new();

    // 1. Non-GET -> 405 Method Not Allowed; plain GET without WS upgrade -> 426 Upgrade Required
    let post_sub = client
        .post(format!("{base}/xrpc/com.atproto.sync.subscribeRepos"))
        .send()
        .await
        .unwrap();
    assert_eq!(post_sub.status(), 405);

    let plain_get_sub = client
        .get(format!("{base}/xrpc/com.atproto.sync.subscribeRepos"))
        .send()
        .await
        .unwrap();
    assert_eq!(plain_get_sub.status(), 426);

    // 2. Create account & execute creates, update, delete, and atomic multi-op applyWrites
    let alice: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({ "handle": "alice.sync.test", "password": "pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_did_str = alice["did"].as_str().unwrap().to_owned();
    let alice_did = Did::parse(&alice_did_str).unwrap();
    let alice_jwt = alice["accessJwt"].as_str().unwrap().to_owned();
    let did_doc: DidDocument = serde_json::from_value(alice["didDoc"].clone()).unwrap();
    let vk = VerifyingKey::from_verification_method(did_doc.atproto_signing_key().unwrap()).unwrap();

    // Create 5 posts to build a non-trivial multi-node MST
    let mut rec_cids = Vec::new();
    for i in 0..5 {
        let res: Value = client
            .post(format!("{base}/xrpc/com.atproto.repo.createRecord"))
            .bearer_auth(&alice_jwt)
            .json(&json!({
                "repo": alice_did_str,
                "collection": "app.bsky.feed.post",
                "rkey": format!("k000{i}"),
                "record": {
                    "$type": "app.bsky.feed.post",
                    "text": format!("Post number {i}"),
                    "createdAt": Datetime::now().as_str()
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        rec_cids.push(res["cid"].as_str().unwrap().to_owned());
    }

    // Update k0001
    let put_res = client
        .post(format!("{base}/xrpc/com.atproto.repo.putRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did_str,
            "collection": "app.bsky.feed.post",
            "rkey": "k0001",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Post number 1 EDITED",
                "createdAt": Datetime::now().as_str()
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_res.status(), 200);

    // Delete k0002
    let del_res = client
        .post(format!("{base}/xrpc/com.atproto.repo.deleteRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did_str,
            "collection": "app.bsky.feed.post",
            "rkey": "k0002"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), 200);

    // Multi-op applyWrites (create + update + delete in a single commit)
    let batch_res = client
        .post(format!("{base}/xrpc/com.atproto.repo.applyWrites"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did_str,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": "k0009",
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "Batch created",
                        "createdAt": Datetime::now().as_str()
                    }
                },
                {
                    "$type": "com.atproto.repo.applyWrites#update",
                    "collection": "app.bsky.feed.post",
                    "rkey": "k0000",
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "Batch updated",
                        "createdAt": Datetime::now().as_str()
                    }
                },
                {
                    "$type": "com.atproto.repo.applyWrites#delete",
                    "collection": "app.bsky.feed.post",
                    "rkey": "k0004"
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(batch_res.status(), 200);

    // 3. Test Sync HTTP endpoints: getLatestCommit, getRepoStatus, listRepos, getRepo, getBlocks, getRecord proof
    let latest: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getLatestCommit?did={alice_did_str}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let head_cid_str = latest["cid"].as_str().unwrap().to_owned();
    let head_cid = CidV1::from_str(&head_cid_str).unwrap();

    let repos_out: Value = client
        .get(format!("{base}/xrpc/com.atproto.sync.listRepos"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repos_out["repos"].as_array().unwrap().len(), 1);
    assert_eq!(repos_out["repos"][0]["head"], head_cid_str);

    // getRepo CARv1
    let full_car = client
        .get(format!("{base}/xrpc/com.atproto.sync.getRepo?did={alice_did_str}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let (car_root, car_blocks) = CarV1Reader::read_with_single_root(&full_car).unwrap();
    assert_eq!(car_root, head_cid);
    let head_commit = CommitV3::from_cbor(car_blocks.get(&car_root).unwrap()).unwrap();
    head_commit.verify(&vk).expect("valid commit signature");

    // getBlocks with repeatable cids query params
    let blocks_car = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getBlocks?did={alice_did_str}&cids={head_cid_str}&cids={}",
            rec_cids[3]
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let parsed_blocks = CarV1Reader::read(&blocks_car).unwrap().into_block_map();
    assert!(parsed_blocks.contains_key(&head_cid));
    assert!(parsed_blocks.contains_key(&CidV1::from_str(&rec_cids[3]).unwrap()));

    // Missing block -> 400 BlockNotFound
    let fake_cid = CidV1::cid_for_dag_cbor(b"nonexistent-block");
    let miss_blk = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getBlocks?did={alice_did_str}&cids={fake_cid}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(miss_blk.status(), 400);
    assert_eq!(miss_blk.json::<Value>().await.unwrap()["error"], "BlockNotFound");

    // getRecord Merkle proof verified with MstTree::from_blocks
    let proof_car = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getRecord?did={alice_did_str}&collection=app.bsky.feed.post&rkey=k0003"
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let (proof_root, proof_blocks) = CarV1Reader::read_with_single_root(&proof_car).unwrap();
    let proof_commit = CommitV3::from_cbor(proof_blocks.get(&proof_root).unwrap()).unwrap();
    proof_commit.verify(&vk).unwrap();
    let partial_mst = MstTree::from_blocks(proof_commit.data, &proof_blocks).unwrap();
    assert_eq!(
        partial_mst.get(b"app.bsky.feed.post/k0003").unwrap(),
        Some(CidV1::from_str(&rec_cids[3]).unwrap())
    );

    // 4. Live WS subscribeRepos?cursor=0: decode EVERY binary DRISL-CBOR frame AND run Sync 1.1 inversion!
    let (mut ws_stream, _) = connect_async(format!(
        "{ws_base}/xrpc/com.atproto.sync.subscribeRepos?cursor=0"
    ))
    .await
    .expect("ws connect");

    // Expected events: #identity(1), #account(2), init #commit(3), 5 creates(4..8), update(9), delete(10), applyWrites(11) = 11 events
    let mut verified_sync11_commits = 0usize;
    let mut prev_seq = 0i64;
    for _ in 0..11 {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
            .await
            .expect("ws timeout")
            .expect("ws frame")
            .expect("ws ok");
        let WsMessage::Binary(raw) = msg else {
            panic!("expected binary DRISL-CBOR frame, got {msg:?}");
        };
        let frame = decode_firehose_frame(&raw).expect("valid 2-item DRISL-CBOR firehose frame");
        let FirehoseFrame::Message(evt) = frame else {
            panic!("unexpected firehose error frame: {frame:?}");
        };
        match evt {
            SubscribeReposMessage::Identity(e) => {
                assert!(e.seq > prev_seq);
                prev_seq = e.seq;
                assert_eq!(e.did, alice_did);
            }
            SubscribeReposMessage::Account(e) => {
                assert!(e.seq > prev_seq);
                prev_seq = e.seq;
                assert!(e.active);
            }
            SubscribeReposMessage::Commit(c) => {
                assert!(c.seq > prev_seq);
                prev_seq = c.seq;
                assert_eq!(c.repo, alice_did);
                assert!(!c.too_big);
                assert!(c.blobs.is_empty());

                let (c_root, c_blocks) = CarV1Reader::read_with_single_root(&c.blocks.0)
                    .expect("valid commit CARv1");
                assert_eq!(c_root, c.commit);
                let commit_obj = CommitV3::from_cbor(c_blocks.get(&c_root).unwrap()).unwrap();
                commit_obj.verify(&vk).expect("valid commit ECDSA low-S sig");

                if let Some(prev_data_cid) = c.prev_data {
                    let sync_ops: Vec<SyncCommitOp> = c
                        .ops
                        .iter()
                        .map(|op| match op.action.as_str() {
                            "create" => SyncCommitOp::Create {
                                path: op.path.clone(),
                                cid: op.cid.expect("create cid"),
                            },
                            "update" => SyncCommitOp::Update {
                                path: op.path.clone(),
                                cid: op.cid.expect("update cid"),
                                prev: op.prev.expect("update prev"),
                            },
                            "delete" => SyncCommitOp::Delete {
                                path: op.path.clone(),
                                prev: op.prev.expect("delete prev"),
                            },
                            other => panic!("unexpected op action {other}"),
                        })
                        .collect();
                    verify_commit_ops_inversion(&commit_obj, prev_data_cid, &c_blocks, &sync_ops)
                        .expect("Sync 1.1 inductive MST inversion MUST succeed");
                    verified_sync11_commits += 1;
                }
            }
            other => panic!("unexpected event variant {other:?}"),
        }
    }
    assert_eq!(
        verified_sync11_commits, 8,
        "expected all 8 mutating commits (5 creates + 1 update + 1 delete + 1 applyWrites) to pass Sync 1.1 inversion"
    );

    server_handle.abort();
}

#[tokio::test]
async fn test_firehose_future_outdated_and_consumer_too_slow() {
    let tmp = TempDir::new().expect("tempdir");
    let mut cfg = PdsConfig::for_testing(tmp.path(), "cursor.test");
    cfg.outbox_max_buffer_size = 2;
    let (_base, ws_base, pds, server_handle) = spawn_pds(cfg).await;

    // Provision an account + 4 records so sequencer has events 1..=7
    let acct = pds
        .ensure_account_for_user("u1", "u1.cursor.test", None, Some("pw"))
        .unwrap();
    let col = Nsid::parse("app.bsky.feed.post").unwrap();
    for i in 0..4 {
        pds.create_record_internal(
            &acct.did,
            &col,
            Some(RecordKey::parse(&format!("r000{i}")).unwrap()),
            json!({
                "$type": "app.bsky.feed.post",
                "text": format!("msg {i}"),
                "createdAt": Datetime::now().as_str()
            }),
            Some(true),
        )
        .unwrap();
    }

    // 1. FutureCursor -> {op: -1, error: "FutureCursor"} + close
    let (mut ws_future, _) = connect_async(format!(
        "{ws_base}/xrpc/com.atproto.sync.subscribeRepos?cursor=999999"
    ))
    .await
    .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), ws_future.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Binary(raw) = first else {
        panic!("expected binary error frame");
    };
    let decoded = decode_firehose_frame(&raw).unwrap();
    match decoded {
        FirehoseFrame::Error(err) => assert_eq!(err.error, "FutureCursor"),
        other => panic!("expected FutureCursor error frame, got {other:?}"),
    }

    // 2. OutdatedCursor: prune events < 5 then connect with cursor=1
    let pruned = pds.prune_sequencer_before(5).unwrap();
    assert!(pruned >= 4);
    let (mut ws_outdated, _) = connect_async(format!(
        "{ws_base}/xrpc/com.atproto.sync.subscribeRepos?cursor=1"
    ))
    .await
    .unwrap();
    let info_msg = tokio::time::timeout(Duration::from_secs(5), ws_outdated.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Binary(info_raw) = info_msg else {
        panic!("expected binary #info frame");
    };
    match decode_firehose_frame(&info_raw).unwrap() {
        FirehoseFrame::Message(SubscribeReposMessage::Info(info)) => {
            assert_eq!(info.name, "OutdatedCursor");
        }
        other => panic!("expected OutdatedCursor #info frame, got {other:?}"),
    }
    // Next frame should be seq == 5
    let resumed_msg = tokio::time::timeout(Duration::from_secs(5), ws_outdated.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Binary(resumed_raw) = resumed_msg else {
        panic!("expected resumed binary frame");
    };
    match decode_firehose_frame(&resumed_raw).unwrap() {
        FirehoseFrame::Message(SubscribeReposMessage::Commit(c)) => assert_eq!(c.seq, 5),
        other => panic!("expected resumed #commit at seq 5, got {other:?}"),
    }

    // 3. ConsumerTooSlow: open Outbox (buffer size 2), burst 6 commits before polling -> ConsumerTooSlow
    let mut slow_outbox = pds.sequencer().open_outbox(None).unwrap();
    for i in 10..16 {
        pds.create_record_internal(
            &acct.did,
            &col,
            Some(RecordKey::parse(&format!("slow{i}")).unwrap()),
            json!({
                "$type": "app.bsky.feed.post",
                "text": format!("burst {i}"),
                "createdAt": Datetime::now().as_str()
            }),
            Some(true),
        )
        .unwrap();
    }
    let slow_frame = slow_outbox.next_frame().await.unwrap().expect("terminal frame");
    match slow_frame {
        OutboxFrame::TerminalError(raw_err) => {
            match decode_firehose_frame(&raw_err).unwrap() {
                FirehoseFrame::Error(err) => assert_eq!(err.error, "ConsumerTooSlow"),
                other => panic!("expected ConsumerTooSlow error frame, got {other:?}"),
            }
        }
        other => panic!("expected OutboxFrame::TerminalError, got {other:?}"),
    }
    assert!(slow_outbox.next_frame().await.unwrap().is_none());

    server_handle.abort();
}
