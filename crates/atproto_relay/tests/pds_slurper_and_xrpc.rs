//! Integration tests for live `PdsService` -> `RelayService` WebSocket `Slurper`,
//! Sync 1.1 verification, global `subscribeRepos` firehose, XRPC queries, `getRepo` redirect, and `/metrics`.

use std::net::SocketAddr;
use std::time::Duration;

use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use atproto_core::lexicon::com_atproto::sync::{
    FirehoseFrame, SubscribeReposMessage, decode_firehose_frame,
};
use atproto_core::syntax::{Datetime, Did, DidDocument, Nsid, RecordKey};
use atproto_pds::{PdsConfig, PdsService};
use atproto_relay::{RelayConfig, RelayService};

async fn spawn_pds(dir: &std::path::Path) -> (SocketAddr, PdsService, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind pds");
    let addr = listener.local_addr().expect("pds local_addr");
    let mut cfg = PdsConfig::for_testing(dir, "pds.test");
    cfg.public_url = format!("http://{addr}");
    let pds = PdsService::new(cfg).expect("init pds");
    let app = pds.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, pds, handle)
}

async fn spawn_relay(
    mut cfg: RelayConfig,
) -> (SocketAddr, RelayService, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind relay");
    let addr = listener.local_addr().expect("relay local_addr");
    cfg.port = addr.port();
    let relay = RelayService::new(cfg).expect("init relay");
    let app = relay.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, relay, handle)
}

#[tokio::test]
async fn test_live_pds_to_relay_slurper_sync11_and_public_xrpc() {
    let tmp = TempDir::new().expect("tempdir");
    let pds_dir = tmp.path().join("pds");
    let relay_db = tmp.path().join("relay.sqlite");

    let (pds_addr, pds, pds_handle) = spawn_pds(&pds_dir).await;
    let relay_cfg = RelayConfig::for_testing(relay_db);
    let (relay_addr, relay, relay_handle) = spawn_relay(relay_cfg).await;

    let pds_base = format!("http://{pds_addr}");
    let relay_base = format!("http://{relay_addr}");
    let relay_ws = format!("ws://{relay_addr}");
    let pds_host = pds_addr.to_string();

    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("reqwest client");

    // 1. Health checks on Relay
    let h1: Value = client
        .get(format!("{relay_base}/xrpc/_health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(h1["version"].as_str().is_some());
    assert_eq!(
        client.get(format!("{relay_base}/_health")).send().await.unwrap().status(),
        200
    );

    // 2. Non-GET -> 405 and non-WS GET -> 426 on Relay subscribeRepos
    assert_eq!(
        client
            .post(format!("{relay_base}/xrpc/com.atproto.sync.subscribeRepos"))
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        client
            .get(format!("{relay_base}/xrpc/com.atproto.sync.subscribeRepos"))
            .send()
            .await
            .unwrap()
            .status(),
        426
    );

    // 3. Create account on live PDS and register its DID doc in Relay resolver
    let acct: Value = client
        .post(format!("{pds_base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({ "handle": "alice.pds.test", "password": "secret-password" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_did_str = acct["did"].as_str().unwrap().to_owned();
    let alice_did = Did::parse(&alice_did_str).unwrap();
    let access_jwt = acct["accessJwt"].as_str().unwrap().to_owned();
    let did_doc: DidDocument = serde_json::from_value(acct["didDoc"].clone()).unwrap();
    relay.register_did_document(did_doc);

    // 4. Ask Relay to crawl live PDS via POST /xrpc/com.atproto.sync.requestCrawl
    let crawl_resp = client
        .post(format!("{relay_base}/xrpc/com.atproto.sync.requestCrawl"))
        .json(&json!({ "hostname": pds_host }))
        .send()
        .await
        .unwrap();
    assert_eq!(crawl_resp.status(), 200);

    // 5. Perform create, update, delete, and multi-op applyWrites on live PDS
    let post_col = Nsid::parse("app.bsky.feed.post").unwrap();
    pds.create_record_internal(
        &alice_did,
        &post_col,
        Some(RecordKey::parse("p001").unwrap()),
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Hello Bluesky Relay!",
            "createdAt": Datetime::now().as_str()
        }),
        Some(true),
    )
    .unwrap();
    pds.create_record_internal(
        &alice_did,
        &post_col,
        Some(RecordKey::parse("p002").unwrap()),
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Second post",
            "createdAt": Datetime::now().as_str()
        }),
        Some(true),
    )
    .unwrap();
    pds.put_record_internal(
        &alice_did,
        &post_col,
        RecordKey::parse("p001").unwrap(),
        json!({
            "$type": "app.bsky.feed.post",
            "text": "Hello Bluesky Relay (edited)!",
            "createdAt": Datetime::now().as_str()
        }),
        Some(true),
    )
    .unwrap();
    pds.delete_record_internal(&alice_did, &post_col, &RecordKey::parse("p002").unwrap())
        .unwrap();

    // Multi-op applyWrites over HTTP
    let batch_status = client
        .post(format!("{pds_base}/xrpc/com.atproto.repo.applyWrites"))
        .bearer_auth(&access_jwt)
        .json(&json!({
            "repo": alice_did_str,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": "p003",
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "Batch created post",
                        "createdAt": Datetime::now().as_str()
                    }
                },
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.like",
                    "rkey": "l001",
                    "value": {
                        "$type": "app.bsky.feed.like",
                        "subject": {
                            "uri": format!("at://{alice_did_str}/app.bsky.feed.post/p001"),
                            "cid": pds.sync_get_latest_commit(&alice_did).unwrap().cid.to_string()
                        },
                        "createdAt": Datetime::now().as_str()
                    }
                }
            ]
        }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(batch_status, 200);

    // 6. Wait for Relay Slurper to verify all 6 commits (init + 2 create + 1 put + 1 delete + 1 applyWrites)
    let expected_pds_latest = pds.sync_get_latest_commit(&alice_did).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(latest) = relay.get_latest_commit(&alice_did)
            && latest.cid == expected_pds_latest.cid
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Relay Slurper did not converge to latest PDS commit in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 7. Verify public XRPC queries: listHosts, getHostStatus, listRepos, getRepoStatus, getLatestCommit, getRepo 302
    let hosts: Value = client
        .get(format!("{relay_base}/xrpc/com.atproto.sync.listHosts"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(hosts["hosts"][0]["hostname"], pds_host);
    assert_eq!(hosts["hosts"][0]["accountCount"], 1);

    let host_status: Value = client
        .get(format!(
            "{relay_base}/xrpc/com.atproto.sync.getHostStatus?hostname={pds_host}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(host_status["hostname"], pds_host);
    assert_eq!(host_status["status"], "active");

    let missing_host = client
        .get(format!(
            "{relay_base}/xrpc/com.atproto.sync.getHostStatus?hostname=missing.example"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_host.status(), 400);
    assert_eq!(missing_host.json::<Value>().await.unwrap()["error"], "HostNotFound");

    let repos: Value = client
        .get(format!("{relay_base}/xrpc/com.atproto.sync.listRepos"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repos["repos"].as_array().unwrap().len(), 1);
    assert_eq!(repos["repos"][0]["did"], alice_did_str);
    assert_eq!(repos["repos"][0]["head"], expected_pds_latest.cid.to_string());

    let repo_status: Value = client
        .get(format!(
            "{relay_base}/xrpc/com.atproto.sync.getRepoStatus?did={alice_did_str}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repo_status["active"], true);
    assert_eq!(repo_status["rev"], expected_pds_latest.rev.as_str());

    let latest_commit: Value = client
        .get(format!(
            "{relay_base}/xrpc/com.atproto.sync.getLatestCommit?did={alice_did_str}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest_commit["cid"], expected_pds_latest.cid.to_string());
    assert_eq!(latest_commit["rev"], expected_pds_latest.rev.as_str());

    // getRepo -> 302 Found redirect pointing to upstream PDS
    let get_repo_resp = client
        .get(format!(
            "{relay_base}/xrpc/com.atproto.sync.getRepo?did={alice_did_str}&since={}",
            expected_pds_latest.rev
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(get_repo_resp.status(), 302);
    let loc = get_repo_resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(
        loc,
        format!(
            "http://{pds_host}/xrpc/com.atproto.sync.getRepo?did={alice_did_str}&since={}",
            expected_pds_latest.rev
        )
    );

    let unknown_repo = client
        .get(format!(
            "{relay_base}/xrpc/com.atproto.sync.getRepo?did=did:plc:aaaaaaaaaaaaaaaaaaaaaaaa"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_repo.status(), 400);
    assert_eq!(unknown_repo.json::<Value>().await.unwrap()["error"], "RepoNotFound");

    // 8. Global WS subscribeRepos?cursor=0 yields strictly monotonic seq across all 8 events
    let (mut ws_stream, _) = connect_async(format!(
        "{relay_ws}/xrpc/com.atproto.sync.subscribeRepos?cursor=0"
    ))
    .await
    .expect("relay ws connect");

    let mut prev_seq = 0i64;
    let mut commit_count = 0usize;
    for _ in 0..8 {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
            .await
            .expect("relay ws timeout")
            .expect("relay ws frame")
            .expect("relay ws ok");
        let WsMessage::Binary(raw) = msg else {
            panic!("expected binary frame, got {msg:?}");
        };
        let FirehoseFrame::Message(evt) = decode_firehose_frame(&raw).unwrap() else {
            panic!("unexpected error frame");
        };
        let seq = match evt {
            SubscribeReposMessage::Identity(e) => e.seq,
            SubscribeReposMessage::Account(e) => e.seq,
            SubscribeReposMessage::Commit(c) => {
                commit_count += 1;
                c.seq
            }
            other => panic!("unexpected variant {other:?}"),
        };
        assert!(seq > prev_seq, "global relay seq must strictly increase");
        prev_seq = seq;
    }
    assert_eq!(commit_count, 6);

    // 9. Verify Prometheus /metrics reflects active consumer + verified commits
    let metrics_text = client
        .get(format!("{relay_base}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(metrics_text.contains("relay_hosts_total 1"));
    assert!(metrics_text.contains("relay_repos_total 1"));
    assert!(metrics_text.contains("relay_commits_verified_total 6"));
    assert!(metrics_text.contains("relay_commits_rejected_total 0"));
    assert!(metrics_text.contains("relay_active_firehose_consumers 1"));
    assert!(metrics_text.contains("relay_events_sequenced_total 8"));

    drop(ws_stream);
    relay.shutdown();
    relay_handle.abort();
    pds_handle.abort();
}

#[tokio::test]
async fn test_relay_firehose_future_outdated_and_consumer_too_slow() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = RelayConfig::for_testing(tmp.path().join("firehose_err.sqlite"));
    cfg.outbox_max_buffer_size = 2;
    let (relay_addr, relay, relay_handle) = spawn_relay(cfg).await;
    let relay_ws = format!("ws://{relay_addr}");
    let did = Did::parse("did:plc:cursoraaaaaaaaaaaaaaaaaa").unwrap();

    // Emit 6 global account events (seq 1..=6)
    for _ in 0..6 {
        relay.admin_takedown_repo(&did).unwrap();
    }

    // 1. FutureCursor -> {op: -1, error: "FutureCursor"}
    let (mut ws_fut, _) = connect_async(format!(
        "{relay_ws}/xrpc/com.atproto.sync.subscribeRepos?cursor=9999"
    ))
    .await
    .unwrap();
    let frame_fut = tokio::time::timeout(Duration::from_secs(5), ws_fut.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Binary(raw_fut) = frame_fut else {
        panic!("expected binary error frame");
    };
    match decode_firehose_frame(&raw_fut).unwrap() {
        FirehoseFrame::Error(e) => assert_eq!(e.error, "FutureCursor"),
        other => panic!("expected FutureCursor, got {other:?}"),
    }

    // 2. OutdatedCursor after pruning seq < 4
    let pruned = relay.store().prune_sequenced_before(4).unwrap();
    assert_eq!(pruned, 3);
    let (mut ws_old, _) = connect_async(format!(
        "{relay_ws}/xrpc/com.atproto.sync.subscribeRepos?cursor=1"
    ))
    .await
    .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), ws_old.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Binary(raw_old) = first else {
        panic!("expected binary #info frame");
    };
    match decode_firehose_frame(&raw_old).unwrap() {
        FirehoseFrame::Message(SubscribeReposMessage::Info(info)) => {
            assert_eq!(info.name, "OutdatedCursor");
        }
        other => panic!("expected OutdatedCursor #info, got {other:?}"),
    }

    // 3. ConsumerTooSlow when outbox lags behind bounded channel (cap 2)
    let mut slow_outbox = relay.sequencer().open_outbox(None).unwrap();
    for _ in 0..5 {
        relay.admin_takedown_repo(&did).unwrap();
    }
    let next = slow_outbox.next_frame().await.unwrap().unwrap();
    match next {
        atproto_relay::OutboxFrame::TerminalError(raw) => {
            match decode_firehose_frame(&raw).unwrap() {
                FirehoseFrame::Error(e) => assert_eq!(e.error, "ConsumerTooSlow"),
                other => panic!("expected ConsumerTooSlow, got {other:?}"),
            }
        }
        other => panic!("expected TerminalError(ConsumerTooSlow), got {other:?}"),
    }

    relay.shutdown();
    relay_handle.abort();
}
