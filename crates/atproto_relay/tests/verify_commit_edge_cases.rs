//! Integration tests for Sync 1.1 `VerifyRepoCommit` edge cases, unknown Lexicon acceptance,
//! high-S rejection, MST inversion failure, PDS host mismatch, and DID force-refresh on key rotation.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::routing::get;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use atproto_core::cbor::{AtBytes, from_atproto_json, to_drisl_cbor};
use atproto_core::cid::CidV1;
use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::lexicon::com_atproto::sync::{CommitEvent, RepoOp};
use atproto_core::mst::{EMPTY_MST_ROOT_CID_STR, MstTree};
use atproto_core::repo::{CarV1Writer, CommitV3};
use atproto_core::syntax::{
    Datetime, Did, DidDocument, ServiceEndpoint, Tid, VerificationMethod,
};
use atproto_relay::{RelayConfig, RelayError, RelayService};

fn make_did_doc(did: &Did, key: &SigningKey, pds_url: &str) -> DidDocument {
    DidDocument {
        context: vec!["https://www.w3.org/ns/did/v1".to_owned()],
        id: did.clone(),
        also_known_as: vec!["at://tester.example.com".to_owned()],
        verification_method: vec![VerificationMethod {
            id: format!("{did}#atproto"),
            key_type: "Multikey".to_owned(),
            controller: did.as_str().to_owned(),
            public_key_multibase: Some(key.verifying_key().to_multikey()),
        }],
        service: vec![ServiceEndpoint {
            id: "#atproto_pds".to_owned(),
            service_type: "AtprotoPersonalDataServer".to_owned(),
            service_endpoint: pds_url.to_owned(),
        }],
    }
}

fn build_commit_event(
    did: &Did,
    key: &SigningKey,
    prev_tree: &mut MstTree,
    new_tree: &mut MstTree,
    rev: Tid,
    since: Option<Tid>,
    ops: Vec<RepoOp>,
    record_blocks: BTreeMap<CidV1, Vec<u8>>,
    tamper_sig: Option<Vec<u8>>,
) -> CommitEvent {
    let prev_data = prev_tree.root_cid().unwrap();
    let new_data = new_tree.root_cid().unwrap();
    let mut commit = CommitV3::new_unsigned(did.clone(), new_data, rev.clone(), None);
    if let Some(sig) = tamper_sig {
        commit.sig = Some(sig);
    } else {
        commit.sign(key).unwrap();
    }
    let commit_bytes = commit.to_cbor().unwrap();
    let commit_cid = CidV1::cid_for_dag_cbor(&commit_bytes);

    let mut car = CarV1Writer::new(vec![commit_cid]);
    car.add_block(commit_cid, commit_bytes);

    let diff_blocks = new_tree.diff_against(prev_tree).unwrap();
    for (cid, bytes) in diff_blocks {
        car.add_block(cid, bytes);
    }
    for op in &ops {
        let proof_blocks = new_tree.covering_proof(op.path.as_bytes()).unwrap();
        for (cid, bytes) in proof_blocks {
            car.add_block(cid, bytes);
        }
    }
    for (cid, bytes) in record_blocks {
        car.add_block(cid, bytes);
    }

    CommitEvent {
        seq: 1,
        rebase: false,
        too_big: false,
        repo: did.clone(),
        commit: commit_cid,
        rev,
        since,
        blocks: AtBytes(car.finish().unwrap()),
        ops,
        blobs: Vec::new(),
        prev_data: Some(prev_data),
        time: Datetime::now(),
    }
}

fn encode_record(val: &Value) -> (CidV1, Vec<u8>) {
    let drisl = from_atproto_json(val).unwrap();
    let bytes = to_drisl_cbor(&drisl).unwrap();
    let cid = CidV1::cid_for_dag_cbor(&bytes);
    (cid, bytes)
}

#[tokio::test]
async fn test_verify_commit_accepts_unknown_lexicon_and_rejects_all_protocol_violations() {
    let tmp = TempDir::new().unwrap();
    let relay = RelayService::new(RelayConfig::for_testing(tmp.path().join("relay.sqlite"))).unwrap();
    let mut js_rx = relay.subscribe_jetstream();

    let key = SigningKey::generate(KeyCurve::K256).unwrap();
    let did = Did::parse("did:plc:abcdefghijklmnopqrstuvwx").unwrap();
    let host = "pds.example.test";
    let did_doc = make_did_doc(&did, &key, &format!("http://{host}"));
    relay.register_did_document(did_doc.clone());

    let mut tree = MstTree::new();
    let now_us = chrono::Utc::now().timestamp_micros() as u64;

    // 1. Unknown custom collection (`com.example.customNote`) MUST be ACCEPTED by Relay!
    let mut next_tree = tree.clone();
    let custom_val = json!({
        "$type": "com.example.customNote",
        "title": "Arbitrary lexicon payload",
        "count": 42
    });
    let (rec_cid, rec_bytes) = encode_record(&custom_val);
    next_tree.put(b"com.example.customNote/note1", rec_cid).unwrap();
    let rev1 = Tid::from_timestamp_micros(now_us, 1);
    let mut rec_map = BTreeMap::new();
    rec_map.insert(rec_cid, rec_bytes);
    let evt1 = build_commit_event(
        &did,
        &key,
        &mut tree,
        &mut next_tree,
        rev1.clone(),
        None,
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.customNote/note1".to_owned(),
            cid: Some(rec_cid),
            prev: None,
        }],
        rec_map,
        None,
    );
    let seq1 = relay.ingest_local_commit(host, &evt1, None).await.unwrap();
    assert_eq!(seq1.seq, 1);

    let js_evt = js_rx.try_recv().unwrap();
    let js_commit = js_evt.commit.unwrap();
    assert_eq!(js_commit.collection.as_str(), "com.example.customNote");
    assert_eq!(js_commit.record.unwrap()["title"], "Arbitrary lexicon payload");
    tree = next_tree;

    // 2. Reject blocks > 2,000,000 bytes
    let mut big_blocks = evt1.clone();
    big_blocks.blocks = AtBytes(vec![0u8; 2_000_001]);
    assert!(matches!(
        relay.ingest_local_commit(host, &big_blocks, None).await,
        Err(RelayError::InvalidCommit(_))
    ));

    // 3. Reject ops > 200
    let mut too_many_ops = evt1.clone();
    too_many_ops.ops = (0..201)
        .map(|i| RepoOp {
            action: "create".to_owned(),
            path: format!("com.example.customNote/r{i}"),
            cid: Some(rec_cid),
            prev: None,
        })
        .collect();
    assert!(matches!(
        relay.ingest_local_commit(host, &too_many_ops, None).await,
        Err(RelayError::InvalidCommit(_))
    ));

    // 4. Reject single record block > 1,000,000 bytes
    let mut t_big_rec = tree.clone();
    let huge_str = "a".repeat(1_000_050);
    let (huge_cid, huge_bytes) = encode_record(&json!({ "blob": huge_str }));
    t_big_rec.put(b"com.example.customNote/huge", huge_cid).unwrap();
    let mut huge_map = BTreeMap::new();
    huge_map.insert(huge_cid, huge_bytes);
    let rev_huge = Tid::from_timestamp_micros(now_us + 10, 1);
    let evt_huge = build_commit_event(
        &did,
        &key,
        &mut tree.clone(),
        &mut t_big_rec,
        rev_huge,
        Some(rev1.clone()),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.customNote/huge".to_owned(),
            cid: Some(huge_cid),
            prev: None,
        }],
        huge_map,
        None,
    );
    assert!(matches!(
        relay.ingest_local_commit(host, &evt_huge, None).await,
        Err(RelayError::InvalidCommit(_))
    ));

    // 5. Reject future rev > now + 5m (`FutureRev`)
    let mut t_future = tree.clone();
    let (f_cid, f_bytes) = encode_record(&json!({ "ok": true }));
    t_future.put(b"com.example.customNote/future", f_cid).unwrap();
    let mut f_map = BTreeMap::new();
    f_map.insert(f_cid, f_bytes.clone());
    let rev_future = Tid::from_timestamp_micros(now_us + 10 * 60 * 1_000_000, 1);
    let evt_future = build_commit_event(
        &did,
        &key,
        &mut tree.clone(),
        &mut t_future,
        rev_future,
        Some(rev1.clone()),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.customNote/future".to_owned(),
            cid: Some(f_cid),
            prev: None,
        }],
        f_map,
        None,
    );
    assert!(matches!(
        relay.ingest_local_commit(host, &evt_future, None).await,
        Err(RelayError::FutureRev(_))
    ));

    // 6. Reject non-monotonic rev <= prev_rev (`NonMonotonicRev`)
    let mut t_nonmono = tree.clone();
    t_nonmono.put(b"com.example.customNote/nm", f_cid).unwrap();
    let mut nm_map = BTreeMap::new();
    nm_map.insert(f_cid, f_bytes.clone());
    let evt_nonmono = build_commit_event(
        &did,
        &key,
        &mut tree.clone(),
        &mut t_nonmono,
        rev1.clone(),
        Some(rev1.clone()),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.customNote/nm".to_owned(),
            cid: Some(f_cid),
            prev: None,
        }],
        nm_map,
        None,
    );
    assert!(matches!(
        relay.ingest_local_commit(host, &evt_nonmono, None).await,
        Err(RelayError::NonMonotonicRev(_))
    ));
}

fn negate_k256_low_s_to_high_s(sig: &[u8; 64]) -> Vec<u8> {
    const SECP256K1_N: [u8; 32] = [
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE,
        0xBA, 0xAE, 0xDC, 0xE6, 0xAF, 0x48, 0xA0, 0x3B,
        0xBF, 0xD2, 0x5E, 0x8C, 0xD0, 0x36, 0x41, 0x41,
    ];
    let mut out = sig.to_vec();
    let mut borrow: u16 = 0;
    for i in (0..32).rev() {
        let n = u16::from(SECP256K1_N[i]);
        let s = u16::from(sig[32 + i]) + borrow;
        if n >= s {
            out[32 + i] = (n - s) as u8;
            borrow = 0;
        } else {
            out[32 + i] = (256 + n - s) as u8;
            borrow = 1;
        }
    }
    out
}

#[tokio::test]
async fn test_verify_commit_rejects_forged_high_s_mst_mismatch_pds_mismatch_and_rotates_did_key() {
    let tmp = TempDir::new().unwrap();
    let relay = RelayService::new(RelayConfig::for_testing(tmp.path().join("r2.sqlite"))).unwrap();

    let key = SigningKey::generate(KeyCurve::K256).unwrap();
    let wrong_key = SigningKey::generate(KeyCurve::K256).unwrap();
    let did = Did::parse("did:plc:zzzzzzzzzzzzzzzzzzzzzzzz").unwrap();
    let host = "good-pds.test";
    let did_doc = make_did_doc(&did, &key, &format!("http://{host}"));
    relay.register_did_document(did_doc.clone());

    let now_us = chrono::Utc::now().timestamp_micros() as u64;
    let mut tree = MstTree::new();
    let (r1_cid, r1_bytes) = encode_record(&json!({"v": 1}));
    let mut t1 = tree.clone();
    t1.put(b"com.example.item/a1", r1_cid).unwrap();
    let mut m1 = BTreeMap::new();
    m1.insert(r1_cid, r1_bytes);
    let rev1 = Tid::from_timestamp_micros(now_us, 1);
    let evt1 = build_commit_event(
        &did,
        &key,
        &mut tree,
        &mut t1,
        rev1.clone(),
        None,
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.item/a1".to_owned(),
            cid: Some(r1_cid),
            prev: None,
        }],
        m1,
        None,
    );
    relay.ingest_local_commit(host, &evt1, None).await.unwrap();
    tree = t1;

    // 7. Reject forged signature (signed with wrong_key)
    let (r2_cid, r2_bytes) = encode_record(&json!({"v": 2}));
    let mut t2 = tree.clone();
    t2.put(b"com.example.item/a2", r2_cid).unwrap();
    let mut m2 = BTreeMap::new();
    m2.insert(r2_cid, r2_bytes.clone());
    let rev2 = Tid::from_timestamp_micros(now_us + 50, 1);
    let evt_forged = build_commit_event(
        &did,
        &wrong_key,
        &mut tree.clone(),
        &mut t2.clone(),
        rev2.clone(),
        Some(rev1.clone()),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.item/a2".to_owned(),
            cid: Some(r2_cid),
            prev: None,
        }],
        m2.clone(),
        None,
    );
    assert!(matches!(
        relay.ingest_local_commit(host, &evt_forged, None).await,
        Err(RelayError::InvalidCommit(_))
    ));

    // 8. Reject malleable high-S ECDSA signature
    let new_data = t2.root_cid().unwrap();
    let mut unsigned = CommitV3::new_unsigned(did.clone(), new_data, rev2.clone(), None);
    unsigned.sign(&key).unwrap();
    let low_s: [u8; 64] = unsigned.sig.unwrap().try_into().unwrap();
    let high_s = negate_k256_low_s_to_high_s(&low_s);
    let evt_high_s = build_commit_event(
        &did,
        &key,
        &mut tree.clone(),
        &mut t2.clone(),
        rev2.clone(),
        Some(rev1.clone()),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.item/a2".to_owned(),
            cid: Some(r2_cid),
            prev: None,
        }],
        m2.clone(),
        Some(high_s),
    );
    assert!(matches!(
        relay.ingest_local_commit(host, &evt_high_s, None).await,
        Err(RelayError::InvalidCommit(_))
    ));

    // 9. Reject wrong prevData
    let mut evt_wrong_prev = build_commit_event(
        &did,
        &key,
        &mut tree.clone(),
        &mut t2.clone(),
        rev2.clone(),
        Some(rev1.clone()),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.item/a2".to_owned(),
            cid: Some(r2_cid),
            prev: None,
        }],
        m2.clone(),
        None,
    );
    evt_wrong_prev.prev_data = Some(EMPTY_MST_ROOT_CID_STR.parse().unwrap());
    assert!(matches!(
        relay.ingest_local_commit(host, &evt_wrong_prev, None).await,
        Err(RelayError::InvalidCommit(_))
    ));

    // 10. Reject broken MST inversion (claim delete op that didn't happen)
    let evt_bad_mst = build_commit_event(
        &did,
        &key,
        &mut tree.clone(),
        &mut t2.clone(),
        rev2.clone(),
        Some(rev1.clone()),
        vec![RepoOp {
            action: "delete".to_owned(),
            path: "com.example.item/a1".to_owned(),
            cid: None,
            prev: Some(r1_cid),
        }],
        m2.clone(),
        None,
    );
    assert!(matches!(
        relay.ingest_local_commit(host, &evt_bad_mst, None).await,
        Err(RelayError::InvalidCommit(_))
    ));

    // 11. Reject PDS host mismatch when enforce_pds_host_match=true
    let evt_valid = build_commit_event(
        &did,
        &key,
        &mut tree.clone(),
        &mut t2.clone(),
        rev2.clone(),
        Some(rev1.clone()),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.item/a2".to_owned(),
            cid: Some(r2_cid),
            prev: None,
        }],
        m2,
        None,
    );
    assert!(matches!(
        relay.ingest_local_commit("spoofed-pds.test", &evt_valid, None).await,
        Err(RelayError::InvalidCommit(_))
    ));
    assert!(relay.metrics().commits_rejected_total() >= 5);

    // 12. Live HTTP did:web resolution + 1x force-refresh retry on signing key rotation!
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web_port = listener.local_addr().unwrap().port();
    let web_did = Did::parse(&format!("did:web:localhost%3A{web_port}")).unwrap();
    let web_host = format!("localhost:{web_port}");

    let k1 = SigningKey::generate(KeyCurve::K256).unwrap();
    let k2 = SigningKey::generate(KeyCurve::K256).unwrap();
    let current_doc = Arc::new(RwLock::new(make_did_doc(
        &web_did,
        &k1,
        &format!("http://{web_host}"),
    )));
    let fetches = Arc::new(AtomicUsize::new(0));
    let doc_state = Arc::clone(&current_doc);
    let fetch_state = Arc::clone(&fetches);
    let mock_app = Router::new().route(
        "/.well-known/did.json",
        get(move || {
            let doc = doc_state.read().unwrap().clone();
            let count = Arc::clone(&fetch_state);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                axum::Json(doc)
            }
        }),
    );
    let web_srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let mut wt = MstTree::new();
    let mut wt1 = wt.clone();
    let (wc1, wb1) = encode_record(&json!({"step": 1}));
    wt1.put(b"com.example.rot/k1", wc1).unwrap();
    let mut wm1 = BTreeMap::new();
    wm1.insert(wc1, wb1);
    let wr1 = Tid::from_timestamp_micros(now_us + 100, 1);
    let we1 = build_commit_event(
        &web_did,
        &k1,
        &mut wt,
        &mut wt1,
        wr1.clone(),
        None,
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.rot/k1".to_owned(),
            cid: Some(wc1),
            prev: None,
        }],
        wm1,
        None,
    );
    relay.ingest_local_commit(&web_host, &we1, None).await.unwrap();
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    wt = wt1;

    // Rotate signing key in live DID document on server; Relay cache still holds k1!
    *current_doc.write().unwrap() = make_did_doc(&web_did, &k2, &format!("http://{web_host}"));

    let mut wt2 = wt.clone();
    let (wc2, wb2) = encode_record(&json!({"step": 2}));
    wt2.put(b"com.example.rot/k2", wc2).unwrap();
    let mut wm2 = BTreeMap::new();
    wm2.insert(wc2, wb2);
    let wr2 = Tid::from_timestamp_micros(now_us + 200, 1);
    let we2 = build_commit_event(
        &web_did,
        &k2,
        &mut wt,
        &mut wt2,
        wr2,
        Some(wr1),
        vec![RepoOp {
            action: "create".to_owned(),
            path: "com.example.rot/k2".to_owned(),
            cid: Some(wc2),
            prev: None,
        }],
        wm2,
        None,
    );
    // Relay MUST force-refresh DID doc once and accept the commit signed with k2!
    relay.ingest_local_commit(&web_host, &we2, None).await.unwrap();
    assert_eq!(fetches.load(Ordering::SeqCst), 2);

    web_srv.abort();
}

#[tokio::test]
async fn test_resolver_rejects_oversized_did_document_body() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = RelayConfig::for_testing(tmp.path().join("oversized.sqlite"));
    cfg.dev_mode = true;
    let relay = RelayService::new(cfg).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let web_did = Did::parse(&format!("did:web:localhost%3A{}", addr.port())).unwrap();
    let oversized_payload = "x".repeat(atproto_relay::resolver::MAX_DID_DOC_BYTES + 1024);

    let app = Router::new().route(
        "/.well-known/did.json",
        get(move || {
            let body = oversized_payload.clone();
            async move { body }
        }),
    );
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let err = relay
        .resolver()
        .resolve(&web_did, true)
        .await
        .expect_err("oversized DID document must be rejected before unbounded buffering");
    assert!(
        err.to_string().contains("exceeds maximum allowed size"),
        "expected size-bound error message, got: {err}"
    );
    srv.abort();
}
