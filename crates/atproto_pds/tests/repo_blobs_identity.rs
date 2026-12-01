//! Integration tests for BSKY-F07: repo CRUD, MST, atomic applyWrites, swapCommit/swapRecord,
//! CARv1 importRepo, blob lifecycle + CSP headers + GC, identity, and actor preferences.

use std::net::SocketAddr;

use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use atproto_core::repo::BlobRef;
use atproto_core::syntax::Datetime;
use atproto_pds::{PdsConfig, PdsService};

async fn spawn_pds(mut config: PdsConfig) -> (String, PdsService, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local_addr");
    config.public_url = format!("http://{addr}");
    let pds = PdsService::new(config).expect("init pds");
    let app = pds.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), pds, handle)
}

#[tokio::test]
async fn test_repo_crud_apply_writes_swaps_and_import() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = PdsConfig::for_testing(tmp.path(), "repo.test");
    let (base, _pds, server_handle) = spawn_pds(cfg).await;
    let client = Client::new();

    let alice: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({ "handle": "alice.repo.test", "password": "pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_did = alice["did"].as_str().unwrap().to_owned();
    let alice_jwt = alice["accessJwt"].as_str().unwrap().to_owned();

    // Reject DRISL floats
    let float_err = client
        .post(format!("{base}/xrpc/com.atproto.repo.createRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "collection": "com.example.custom",
            "record": { "score": 1.25 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(float_err.status(), 400);

    // Reject PostRecord exceeding 300 graphemes
    let too_long = "a".repeat(305);
    let long_err = client
        .post(format!("{base}/xrpc/com.atproto.repo.createRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": too_long,
                "createdAt": Datetime::now().as_str()
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(long_err.status(), 400);

    // Create 3 posts
    let mut created_cids = Vec::new();
    let mut created_rkeys = Vec::new();
    let mut latest_commit_cid = String::new();
    for i in 1..=3 {
        let rkey = format!("post000{i}");
        let res: Value = client
            .post(format!("{base}/xrpc/com.atproto.repo.createRecord"))
            .bearer_auth(&alice_jwt)
            .json(&json!({
                "repo": alice_did,
                "collection": "app.bsky.feed.post",
                "rkey": rkey,
                "record": {
                    "$type": "app.bsky.feed.post",
                    "text": format!("Hello post #{i}"),
                    "createdAt": Datetime::now().as_str()
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(res["validationStatus"], "valid");
        created_cids.push(res["cid"].as_str().unwrap().to_owned());
        created_rkeys.push(rkey);
        latest_commit_cid = res["commit"]["cid"].as_str().unwrap().to_owned();
    }

    // describeRepo lists app.bsky.feed.post
    let desc: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.repo.describeRepo?repo={alice_did}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(desc["handleIsCorrect"], true);
    assert_eq!(desc["collections"][0], "app.bsky.feed.post");

    // getRecord + CID match & mismatch
    let got: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.repo.getRecord?repo={alice_did}&collection=app.bsky.feed.post&rkey=post0001&cid={}",
            created_cids[0]
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got["value"]["text"], "Hello post #1");

    let bad_cid_get = client
        .get(format!(
            "{base}/xrpc/com.atproto.repo.getRecord?repo={alice_did}&collection=app.bsky.feed.post&rkey=post0001&cid={}",
            created_cids[1]
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_cid_get.status(), 400);
    assert_eq!(bad_cid_get.json::<Value>().await.unwrap()["error"], "RecordNotFound");

    // listRecords: default (DESC) with limit & cursor, and reverse=true (ASC)
    let page1: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.repo.listRecords?repo={alice_did}&collection=app.bsky.feed.post&limit=2"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page1["records"].as_array().unwrap().len(), 2);
    assert!(page1["records"][0]["uri"].as_str().unwrap().ends_with("post0003"));
    let cursor = page1["cursor"].as_str().unwrap();

    let page2: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.repo.listRecords?repo={alice_did}&collection=app.bsky.feed.post&limit=2&cursor={cursor}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page2["records"].as_array().unwrap().len(), 1);
    assert!(page2["records"][0]["uri"].as_str().unwrap().ends_with("post0001"));

    let rev_list: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.repo.listRecords?repo={alice_did}&collection=app.bsky.feed.post&reverse=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(rev_list["records"][0]["uri"].as_str().unwrap().ends_with("post0001"));

    // swapRecord mismatch -> 400 InvalidSwap
    let bad_swap_rec = client
        .post(format!("{base}/xrpc/com.atproto.repo.putRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "rkey": "post0001",
            "swapRecord": created_cids[2],
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Should fail",
                "createdAt": Datetime::now().as_str()
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_swap_rec.status(), 400);
    assert_eq!(bad_swap_rec.json::<Value>().await.unwrap()["error"], "InvalidSwap");

    // swapCommit mismatch -> 400 InvalidSwap
    let bad_swap_commit = client
        .post(format!("{base}/xrpc/com.atproto.repo.putRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "rkey": "post0001",
            "swapCommit": created_cids[0],
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Should fail commit swap",
                "createdAt": Datetime::now().as_str()
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_swap_commit.status(), 400);
    assert_eq!(bad_swap_commit.json::<Value>().await.unwrap()["error"], "InvalidSwap");

    // Valid putRecord with matching swapRecord & swapCommit
    let ok_put: Value = client
        .post(format!("{base}/xrpc/com.atproto.repo.putRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "rkey": "post0001",
            "swapRecord": created_cids[0],
            "swapCommit": latest_commit_cid,
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Updated post #1",
                "createdAt": Datetime::now().as_str()
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let updated_commit = ok_put["commit"]["cid"].as_str().unwrap().to_owned();

    // Atomic applyWrites: create + update + delete in a single commit
    let batch_out: Value = client
        .post(format!("{base}/xrpc/com.atproto.repo.applyWrites"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "swapCommit": updated_commit,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": "post0004",
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "Batch created #4",
                        "createdAt": Datetime::now().as_str()
                    }
                },
                {
                    "$type": "com.atproto.repo.applyWrites#update",
                    "collection": "app.bsky.feed.post",
                    "rkey": "post0002",
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "Batch updated #2",
                        "createdAt": Datetime::now().as_str()
                    }
                },
                {
                    "$type": "com.atproto.repo.applyWrites#delete",
                    "collection": "app.bsky.feed.post",
                    "rkey": "post0003"
                }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(batch_out["results"].as_array().unwrap().len(), 3);

    // Export Alice's repo as CARv1 and importRepo into Bob's repo
    let car_bytes = client
        .get(format!("{base}/xrpc/com.atproto.sync.getRepo?did={alice_did}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let bob: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({ "handle": "bob.repo.test", "password": "pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_did = bob["did"].as_str().unwrap().to_owned();
    let bob_jwt = bob["accessJwt"].as_str().unwrap().to_owned();

    let imp_resp = client
        .post(format!("{base}/xrpc/com.atproto.repo.importRepo"))
        .bearer_auth(&bob_jwt)
        .header("content-type", "application/vnd.ipld.car")
        .body(car_bytes)
        .send()
        .await
        .unwrap();
    assert_eq!(imp_resp.status(), 200);

    let bob_post4: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.repo.getRecord?repo={bob_did}&collection=app.bsky.feed.post&rkey=post0004"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_post4["value"]["text"], "Batch created #4");

    server_handle.abort();
}

#[tokio::test]
async fn test_blobs_gc_identity_and_preferences() {
    let tmp = TempDir::new().expect("tempdir");
    let mut cfg = PdsConfig::for_testing(tmp.path(), "media.test");
    cfg.blob_upload_limit = 1024;
    let (base, pds, server_handle) = spawn_pds(cfg).await;
    let client = Client::new();

    let alice: Value = client
        .post(format!("{base}/xrpc/com.atproto.server.createAccount"))
        .json(&json!({ "handle": "alice.media.test", "password": "pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_did = alice["did"].as_str().unwrap().to_owned();
    let alice_jwt = alice["accessJwt"].as_str().unwrap().to_owned();

    // Oversized blob rejected with 413 PayloadTooLarge
    let too_big = client
        .post(format!("{base}/xrpc/com.atproto.repo.uploadBlob"))
        .bearer_auth(&alice_jwt)
        .header("content-type", "image/png")
        .body(vec![0xAB; 2048])
        .send()
        .await
        .unwrap();
    assert_eq!(too_big.status(), 413);

    // Upload two blobs: one to be promoted, one left unreferenced for GC
    let avatar_bytes = b"\x89PNG\r\n\x1a\nfake-png-bytes".to_vec();
    let up1: Value = client
        .post(format!("{base}/xrpc/com.atproto.repo.uploadBlob"))
        .bearer_auth(&alice_jwt)
        .header("content-type", "image/png")
        .body(avatar_bytes.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let avatar_cid = up1["blob"]["ref"]["$link"].as_str().unwrap().to_owned();

    let orphan_bytes = b"orphan-temp-blob".to_vec();
    let up2: Value = client
        .post(format!("{base}/xrpc/com.atproto.repo.uploadBlob"))
        .bearer_auth(&alice_jwt)
        .header("content-type", "text/plain")
        .body(orphan_bytes)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let orphan_cid = up2["blob"]["ref"]["$link"].as_str().unwrap().to_owned();

    // Unreferenced blob MUST be rejected by getBlob and omitted from listBlobs!
    let unref_get = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getBlob?did={alice_did}&cid={avatar_cid}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unref_get.status(), 400);
    assert_eq!(unref_get.json::<Value>().await.unwrap()["error"], "BlobNotFound");

    let list_before: Value = client
        .get(format!("{base}/xrpc/com.atproto.sync.listBlobs?did={alice_did}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list_before["cids"].as_array().unwrap().is_empty());

    // Promote avatar blob by committing an app.bsky.actor.profile record referencing it
    let prof_res = client
        .post(format!("{base}/xrpc/com.atproto.repo.putRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {
                "$type": "app.bsky.actor.profile",
                "displayName": "Alice",
                "avatar": up1["blob"]
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(prof_res.status(), 200);

    // Promoted blob now downloadable with strict CSP + nosniff!
    let blob_resp = client
        .get(format!(
            "{base}/xrpc/com.atproto.sync.getBlob?did={alice_did}&cid={avatar_cid}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(blob_resp.status(), 200);
    assert_eq!(
        blob_resp
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap(),
        "default-src 'none'; sandbox"
    );
    assert_eq!(
        blob_resp
            .headers()
            .get("x-content-type-options")
            .unwrap()
            .to_str()
            .unwrap(),
        "nosniff"
    );
    assert_eq!(blob_resp.bytes().await.unwrap().as_ref(), avatar_bytes.as_slice());

    // listBlobs includes ONLY the promoted avatar CID, NOT the orphan temp blob
    let list_after: Value = client
        .get(format!("{base}/xrpc/com.atproto.sync.listBlobs?did={alice_did}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_after["cids"], json!([avatar_cid]));

    // GC with max_age_secs = 0 removes orphan blob while preserving referenced avatar blob
    let gc_removed = pds.gc_unreferenced_blobs(0).expect("gc");
    assert_eq!(gc_removed, 1);
    assert_ne!(orphan_cid, avatar_cid);

    // Record referencing a never-uploaded blob shows up in listMissingBlobs
    let phantom_blob = BlobRef::from_bytes(b"never-uploaded", "image/jpeg").unwrap();
    let phantom_res = client
        .post(format!("{base}/xrpc/com.atproto.repo.createRecord"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "repo": alice_did,
            "collection": "com.example.phantom",
            "validate": false,
            "record": { "attachment": phantom_blob }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(phantom_res.status(), 200);

    let missing: Value = client
        .get(format!("{base}/xrpc/com.atproto.repo.listMissingBlobs"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing["blobs"].as_array().unwrap().len(), 1);
    assert_eq!(missing["blobs"][0]["cid"], phantom_blob.ref_cid.to_string());

    // Identity: resolveHandle & updateHandle
    let resolved: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.identity.resolveHandle?handle=alice.media.test"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved["did"], alice_did);

    assert_eq!(
        client
            .post(format!("{base}/xrpc/com.atproto.identity.updateHandle"))
            .bearer_auth(&alice_jwt)
            .json(&json!({ "handle": "alice2.media.test" }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let resolved2: Value = client
        .get(format!(
            "{base}/xrpc/com.atproto.identity.resolveHandle?handle=alice2.media.test"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved2["did"], alice_did);

    // Preferences: putPreferences & getPreferences roundtrip
    let put_prefs = client
        .post(format!("{base}/xrpc/app.bsky.actor.putPreferences"))
        .bearer_auth(&alice_jwt)
        .json(&json!({
            "preferences": [
                { "$type": "app.bsky.actor.defs#adultContentPref", "enabled": true },
                { "$type": "app.bsky.actor.defs#interestsPref", "tags": ["rust", "atproto"] }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_prefs.status(), 200);

    let got_prefs: Value = client
        .get(format!("{base}/xrpc/app.bsky.actor.getPreferences"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got_prefs["preferences"].as_array().unwrap().len(), 2);
    assert_eq!(got_prefs["preferences"][0]["enabled"], true);

    server_handle.abort();
}
