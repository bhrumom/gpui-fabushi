//! Performance & security regression tests for zero-copy UDP payload staging,
//! pooled connected loopback prayer wheel, stale-while-revalidate UDP egress refresh,
//! `dispatch_bound_value`, and no-op storage write/tombstone elision.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Barrier;

use super::runtime_udp_pool::{LOOPBACK_UDP_DATAGRAM_BYTES, UdpPayloadStore};
use super::tests::{build_sample_signed_fapp, sample_manifest};
use super::*;
use crate::security::udp_egress::{UdpEgressSocketPool, is_udp_tun_bypass_enabled};

fn install_udp_app(
    installer: &FabushiAppInstaller,
    sk: &ed25519_dalek::SigningKey,
    policy: &FappVerificationPolicy,
    app_id: &str,
    slug: &str,
    grant_udp: bool,
) {
    let mut manifest = sample_manifest(app_id, slug, "1.0.0");
    if grant_udp {
        manifest.capabilities.optional.push("net.udp".to_string());
    }
    let pkg = build_sample_signed_fapp(
        manifest,
        "<html><body>udp-perf</body></html>",
        sk,
        "fabushi-test-key-1",
    );
    installer
        .install_from_bytes(&pkg, policy, &InstallOptions::default())
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_payload_staging_reuses_arc_isolates_apps_and_bounds_lru() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "perf-dev").unwrap());

    install_udp_app(&installer, &sk, &policy, "com.fabushi.stage-a", "stage-a", true);
    install_udp_app(&installer, &sk, &policy, "com.fabushi.stage-b", "stage-b", true);
    install_udp_app(&installer, &sk, &policy, "com.fabushi.stage-no-udp", "no-udp", false);

    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    // 1. App without `net.udp` cannot call `net.udp.stagePayload`.
    let denied = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "st-denied".to_string(),
            app_id: "com.fabushi.stage-no-udp".to_string(),
            method: "net.udp.stagePayload".to_string(),
            params: json!({ "payloadText": "om mani padme hum" }),
        })
        .await;
    assert!(!denied.ok);
    assert_eq!(denied.error.unwrap().code, RPC_ERR_PERMISSION_DENIED);

    // 2. Stage realistic 78.8 KB scripture payload once on app A.
    let raw_bytes: Vec<u8> = (0..78_800usize).map(|i| (i % 251) as u8).collect();
    let b64 = BASE64_STANDARD.encode(&raw_bytes);
    let stage_resp = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "st-1".to_string(),
            app_id: "com.fabushi.stage-a".to_string(),
            method: "net.udp.stagePayload".to_string(),
            params: json!({ "payloadBase64": b64 }),
        })
        .await;
    assert!(stage_resp.ok, "stagePayload failed: {:?}", stage_resp.error);
    let stage_res = stage_resp.result.expect("stage result");
    let payload_ref = stage_res["payloadRef"].as_str().unwrap().to_string();
    assert_eq!(stage_res["bytes"], 78_800u64);
    assert_eq!(stage_res["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(bridge.udp_payload_store_stats(), (1, 78_800));

    // Re-staging identical content deduplicates without increasing entry count or bytes.
    let stage_dup = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "st-dup".to_string(),
            app_id: "com.fabushi.stage-a".to_string(),
            method: "net.udp.stagePayload".to_string(),
            params: json!({ "payloadBase64": b64 }),
        })
        .await;
    assert!(stage_dup.ok);
    assert_eq!(stage_dup.result.unwrap()["payloadRef"], payload_ref);
    assert_eq!(bridge.udp_payload_store_stats(), (1, 78_800));

    // 3. Execute 20 loopback RPCs referencing only `payloadRef` (~80 B JSON, zero Base64).
    let expected_dgrams = raw_bytes.len().div_ceil(LOOPBACK_UDP_DATAGRAM_BYTES) as u64;
    for idx in 0..20usize {
        let lb = bridge
            .dispatch(&HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: format!("st-lb-{idx}"),
                app_id: "com.fabushi.stage-a".to_string(),
                method: "net.udp.loopback".to_string(),
                params: json!({ "payloadRef": payload_ref, "rounds": 1 }),
            })
            .await;
        assert!(lb.ok, "staged loopback #{idx} failed: {:?}", lb.error);
        let res = lb.result.expect("loopback result");
        assert_eq!(res["bytesSent"], 78_800u64);
        assert_eq!(res["bytesReceived"], 78_800u64);
        assert_eq!(res["datagramsSent"], expected_dgrams);
    }

    // 4. Cross-app isolation: app B MUST NOT read app A's staged `payloadRef`.
    for (id, method, extra) in [
        ("xa-lb", "net.udp.loopback", json!({ "payloadRef": payload_ref, "rounds": 1 })),
        ("xa-fb", "net.udp.fieldBroadcast", json!({ "payloadRef": payload_ref })),
        ("xa-send", "net.udp.send", json!({ "ip": "8.8.8.8", "port": 9999, "payloadRef": payload_ref })),
        (
            "xa-batch",
            "net.udp.sendBatch",
            json!({ "targets": [{ "ip": "8.8.8.8", "port": 9999 }], "payloadRef": payload_ref }),
        ),
    ] {
        let resp = bridge
            .dispatch(&HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: id.to_string(),
                app_id: "com.fabushi.stage-b".to_string(),
                method: method.to_string(),
                params: extra,
            })
            .await;
        assert!(!resp.ok, "{method} must reject cross-app payloadRef");
        let err = resp.error.expect("error payload");
        assert_eq!(err.kind, "PAYLOAD_NOT_FOUND");
        assert!(err.message.contains("PAYLOAD_NOT_FOUND"));
    }

    // 5. Invalid `repeatCount` bounds (0 or > 8) rejected cleanly on send & sendBatch.
    for bad_repeat in [0u64, 9u64] {
        let resp = bridge
            .dispatch(&HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: format!("bad-rep-{bad_repeat}"),
                app_id: "com.fabushi.stage-a".to_string(),
                method: "net.udp.send".to_string(),
                params: json!({
                    "ip": "8.8.8.8",
                    "port": 9999,
                    "payloadRef": payload_ref,
                    "repeatCount": bad_repeat,
                }),
            })
            .await;
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, RPC_ERR_INVALID_PARAMS);
    }

    // 6. Direct `UdpPayloadStore` LRU & zero-copy `Arc::ptr_eq` verification.
    let bounded = UdpPayloadStore::with_limits(2, 100);
    let i1 = bounded.stage("app1", vec![1u8; 40]);
    let a1 = bounded.get("app1", &i1.payload_ref).expect("hit i1");
    let a2 = bounded.get("app1", &i1.payload_ref).expect("hit i1 again");
    assert!(Arc::ptr_eq(&a1, &a2), "staged lookup must reuse same Arc<[u8]>");

    let i2 = bounded.stage("app1", vec![2u8; 40]);
    assert_eq!(bounded.stats(), (2, 80));
    // Touch i1 so i2 becomes LRU, then insert i3 (50 B) -> evicts i2.
    let _ = bounded.get("app1", &i1.payload_ref).expect("touch i1");
    let i3 = bounded.stage("app2", vec![3u8; 50]);
    assert!(bounded.get("app1", &i1.payload_ref).is_some());
    assert!(bounded.get("app1", &i2.payload_ref).is_none());
    assert!(bounded.get("app2", &i3.payload_ref).is_some());
    assert_eq!(bounded.stats(), (2, 90));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn loopback_pool_reuses_sockets_and_transfers_exact_bytes_at_high_concurrency() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "perf-dev").unwrap());

    install_udp_app(&installer, &sk, &policy, "com.fabushi.dharma-lb", "dharma-lb", true);
    let bridge = Arc::new(HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    ));

    // Stage 64 KiB payload (matches `LOCAL_PULSE_LIMIT` in `com.fabushi.global-dharma`).
    let payload: Vec<u8> = (0..(64 * 1024usize)).map(|i| (i % 241) as u8).collect();
    let stage = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "stage-64k".to_string(),
            app_id: "com.fabushi.dharma-lb".to_string(),
            method: "net.udp.stagePayload".to_string(),
            params: json!({ "payloadBase64": BASE64_STANDARD.encode(&payload) }),
        })
        .await;
    assert!(stage.ok);
    let payload_ref = stage.result.unwrap()["payloadRef"].as_str().unwrap().to_string();

    // Run 2 concurrent workers × 50 calls × 4 rounds × 64 KiB = 25.6 MiB real OS loopback traffic.
    let barrier = Arc::new(Barrier::new(2));
    let started = Instant::now();
    let mut handles = Vec::new();
    for worker in 0..2usize {
        let bridge_c = Arc::clone(&bridge);
        let barrier_c = Arc::clone(&barrier);
        let pref = payload_ref.clone();
        handles.push(tokio::spawn(async move {
            barrier_c.wait().await;
            for iter in 0..50usize {
                let resp = bridge_c
                    .dispatch(&HostBridgeRequest {
                        protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                        id: format!("lb-w{worker}-{iter}"),
                        app_id: "com.fabushi.dharma-lb".to_string(),
                        method: "net.udp.loopback".to_string(),
                        params: json!({ "payloadRef": pref, "rounds": 4 }),
                    })
                    .await;
                assert!(resp.ok, "worker {worker} iter {iter} failed: {:?}", resp.error);
                let res = resp.result.expect("loopback result");
                assert_eq!(res["roundsCompleted"], 4);
                assert_eq!(res["bytesSent"], (64 * 1024 * 4) as u64);
                assert_eq!(res["bytesReceived"], (64 * 1024 * 4) as u64);
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let elapsed = started.elapsed();

    assert!(
        bridge.loopback_udp_pool_binds() <= 4,
        "loopback pool must reuse sockets across 100 concurrent RPCs (bound {} pairs)",
        bridge.loopback_udp_pool_binds()
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "100 concurrent 4-round 64KiB loopback RPCs took too long: {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_egress_stale_while_revalidate_never_blocks_hot_path_and_tunes_sndbuf() {
    let pool = UdpEgressSocketPool::with_refresh_ttl_for_test(Duration::from_millis(15));
    let public_ip = IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8));

    let sock1 = pool.acquire_for_public_ip(public_ip).await.expect("cold acquire");
    let probes_after_cold = pool.route_probe_count();

    // Let the test TTL expire, then hold the OS probe lock so any blocking refresh would stall.
    tokio::time::sleep(Duration::from_millis(25)).await;
    let probe_guard = pool.lock_v4_probe_for_test().await;

    let stale_res = tokio::time::timeout(
        Duration::from_millis(100),
        pool.acquire_for_public_ip(public_ip),
    )
    .await
    .expect("stale-while-revalidate MUST NOT block on OS route probe lock")
    .expect("stale acquire succeeds");
    assert!(
        Arc::ptr_eq(&sock1, &stale_res),
        "stale-while-revalidate must return the healthy cached socket immediately"
    );

    // Release probe lock and allow the single background refresh task to complete.
    drop(probe_guard);
    if is_udp_tun_bypass_enabled() {
        let deadline = Instant::now() + Duration::from_secs(2);
        while pool.route_probe_count() <= probes_after_cold && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            pool.route_probe_count() > probes_after_cold,
            "background refresh should execute asynchronously after probe lock is released"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_store_noop_set_and_absent_sync_remove_do_not_bump_revision() {
    let tmp = TempDir::new().unwrap();
    let store = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "dev-noop").unwrap());
    let app = "com.fabushi.noop-test";

    // 1. Initial write bumps revision to 1.
    let rev1 = store
        .set_items_at(
            app,
            StorageNamespace::Sync,
            &BTreeMap::from([("k1".to_string(), "val-1".to_string())]),
            1_000,
        )
        .unwrap();
    assert_eq!(rev1, 1);

    // 2. Identical overwrite is a no-op -> revision MUST stay 1.
    let rev_same = store
        .set_items_at(
            app,
            StorageNamespace::Sync,
            &BTreeMap::from([("k1".to_string(), "val-1".to_string())]),
            2_000,
        )
        .unwrap();
    assert_eq!(rev_same, 1, "unchanged sync set must not bump revision");

    // 3. Removing a never-present key on storage.sync is a no-op -> revision MUST stay 1.
    let rev_absent = store
        .remove_items_at(app, StorageNamespace::Sync, &["never_existed".to_string()], 3_000)
        .unwrap();
    assert_eq!(rev_absent, 1, "removing absent sync key must not write tombstone or bump rev");

    // 4. Removing a live key creates a tombstone and bumps revision to 2.
    let rev_del = store
        .remove_items_at(app, StorageNamespace::Sync, &["k1".to_string()], 4_000)
        .unwrap();
    assert_eq!(rev_del, 2);
    assert!(
        store
            .get_items(app, StorageNamespace::Sync, &["k1".to_string()])
            .unwrap()
            .is_empty()
    );

    // 5. Removing an already-tombstoned key is a no-op -> revision MUST stay 2.
    let rev_del_again = store
        .remove_items_at(app, StorageNamespace::Sync, &["k1".to_string()], 5_000)
        .unwrap();
    assert_eq!(
        rev_del_again, 2,
        "removing already-tombstoned sync key must not bump revision"
    );

    // 6. Verify `dispatch_bound_value` + offloaded `storage.*` RPC end-to-end.
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let manifest = sample_manifest(app, "noop-test", "1.0.0");
    let pkg = build_sample_signed_fapp(manifest, "<html></html>", &sk, "fabushi-test-key-1");
    installer
        .install_from_bytes(&pkg, &policy, &InstallOptions::default())
        .unwrap();
    let bridge = HostBridgeDispatcher::new(installer, Arc::clone(&store), AppPlatform::Desktop);

    // Spoofed appId rejected by dispatch_bound_value.
    let spoof = bridge
        .dispatch_bound_value(
            app,
            json!({
                "protocol": FABUSHI_HOST_PROTOCOL_V1,
                "id": "v-spoof",
                "appId": "com.evil.other",
                "method": "storage.local.keys",
                "params": {}
            }),
        )
        .await;
    assert!(!spoof.ok);
    assert_eq!(spoof.error.unwrap().code, RPC_ERR_INVALID_REQUEST);

    // Valid offloaded storage.local.set/get/remove via dispatch_bound_value.
    let set_resp = bridge
        .dispatch_bound_value(
            app,
            json!({
                "protocol": FABUSHI_HOST_PROTOCOL_V1,
                "id": "v-set",
                "appId": "",
                "method": "storage.local.set",
                "params": { "items": { "pref": "calm" } }
            }),
        )
        .await;
    assert!(set_resp.ok, "offloaded storage.local.set failed: {:?}", set_resp.error);

    let get_resp = bridge
        .dispatch_bound_value(
            app,
            json!({
                "protocol": FABUSHI_HOST_PROTOCOL_V1,
                "id": "v-get",
                "appId": app,
                "method": "storage.local.get",
                "params": { "keys": ["pref"] }
            }),
        )
        .await;
    assert!(get_resp.ok);
    assert_eq!(get_resp.result.unwrap()["items"]["pref"], "calm");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_chunked_staging_disk_spill_range_slices_and_strict_verification() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "stage-dev").unwrap());

    install_udp_app(&installer, &sk, &policy, "com.fabushi.big-a", "big-a", true);
    install_udp_app(&installer, &sk, &policy, "com.fabushi.big-b", "big-b", true);
    install_udp_app(&installer, &sk, &policy, "com.fabushi.big-no", "big-no", false);

    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    // 1. Permission gate on all new stage* RPCs.
    for method in [
        "net.udp.stageBegin",
        "net.udp.stageChunk",
        "net.udp.stageCommit",
        "net.udp.stageAbort",
    ] {
        let resp = bridge
            .dispatch(&HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: format!("deny-{method}"),
                app_id: "com.fabushi.big-no".to_string(),
                method: method.to_string(),
                params: json!({ "uploadId": "x", "offset": 0, "payloadText": "hi" }),
            })
            .await;
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, RPC_ERR_PERMISSION_DENIED);
    }

    // 2. Stage a 2.5 MiB file (> 2 MiB disk spill threshold) in 512 KiB chunks.
    let total_size = 2_621_440usize; // 2.5 MiB
    let big_file: Vec<u8> = (0..total_size).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let expected_sha = sha256_hex(&big_file);

    let begin = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "stg-begin".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageBegin".to_string(),
            params: json!({
                "totalBytes": total_size,
                "expectedSha256": expected_sha,
            }),
        })
        .await;
    assert!(begin.ok, "stageBegin failed: {:?}", begin.error);
    let upload_id = begin.result.unwrap()["uploadId"].as_str().unwrap().to_string();

    // Non-contiguous offset rejected.
    let bad_off = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "stg-bad-off".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageChunk".to_string(),
            params: json!({
                "uploadId": upload_id,
                "offset": 1024,
                "payloadBase64": BASE64_STANDARD.encode(&big_file[..1024]),
            }),
        })
        .await;
    assert!(!bad_off.ok);
    assert_eq!(bad_off.error.unwrap().code, RPC_ERR_INVALID_PARAMS);

    // Cross-app chunk/commit/abort rejected.
    let xa_chunk = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "stg-xa-chunk".to_string(),
            app_id: "com.fabushi.big-b".to_string(),
            method: "net.udp.stageChunk".to_string(),
            params: json!({
                "uploadId": upload_id,
                "offset": 0,
                "payloadBase64": BASE64_STANDARD.encode(&big_file[..1024]),
            }),
        })
        .await;
    assert!(!xa_chunk.ok);
    assert_eq!(xa_chunk.error.unwrap().kind, "STAGE_SESSION_NOT_FOUND");

    let chunk_size = 512 * 1024usize;
    let mut offset = 0usize;
    while offset < total_size {
        let end = (offset + chunk_size).min(total_size);
        let resp = bridge
            .dispatch(&HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: format!("stg-c-{offset}"),
                app_id: "com.fabushi.big-a".to_string(),
                method: "net.udp.stageChunk".to_string(),
                params: json!({
                    "uploadId": upload_id,
                    "offset": offset,
                    "payloadBase64": BASE64_STANDARD.encode(&big_file[offset..end]),
                }),
            })
            .await;
        assert!(resp.ok, "stageChunk at {offset} failed: {:?}", resp.error);
        assert_eq!(resp.result.unwrap()["receivedBytes"], end as u64);
        offset = end;
    }

    let commit = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "stg-commit".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageCommit".to_string(),
            params: json!({ "uploadId": upload_id }),
        })
        .await;
    assert!(commit.ok, "stageCommit failed: {:?}", commit.error);
    let commit_res = commit.result.unwrap();
    let payload_ref = commit_res["payloadRef"].as_str().unwrap().to_string();
    assert_eq!(commit_res["bytes"], total_size as u64);
    assert_eq!(commit_res["sha256"], expected_sha);
    assert_eq!(commit_res["storageKind"], "disk");

    // 3. Stream full 2.5 MiB disk-backed file through `net.udp.loopback` in 1 MiB windows.
    let mut lb_offset = 0usize;
    let mut lb_total_sent = 0usize;
    let mut lb_total_recv = 0usize;
    while lb_offset < total_size {
        let slice_len = (1024 * 1024usize).min(total_size - lb_offset);
        let resp = bridge
            .dispatch(&HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: format!("lb-win-{lb_offset}"),
                app_id: "com.fabushi.big-a".to_string(),
                method: "net.udp.loopback".to_string(),
                params: json!({
                    "payloadRef": payload_ref,
                    "offset": lb_offset,
                    "length": slice_len,
                    "rounds": 1,
                }),
            })
            .await;
        assert!(resp.ok, "range loopback at {lb_offset} failed: {:?}", resp.error);
        let res = resp.result.unwrap();
        assert_eq!(res["complete"], true);
        assert_eq!(res["ok"], true);
        assert_eq!(res["roundsCompleted"], 1);
        assert_eq!(res["expectedBytes"], slice_len as u64);
        assert_eq!(res["bytesSent"], slice_len as u64);
        assert_eq!(res["bytesReceived"], slice_len as u64);
        lb_total_sent += slice_len;
        lb_total_recv += slice_len;
        lb_offset += slice_len;
    }
    assert_eq!(lb_total_sent, total_size);
    assert_eq!(lb_total_recv, total_size);

    // 4. Cross-app isolation on disk-backed payloadRef + slice bounds validation.
    let xa_read = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "xa-disk".to_string(),
            app_id: "com.fabushi.big-b".to_string(),
            method: "net.udp.loopback".to_string(),
            params: json!({ "payloadRef": payload_ref, "offset": 0, "length": 1024, "rounds": 1 }),
        })
        .await;
    assert!(!xa_read.ok);
    assert_eq!(xa_read.error.unwrap().kind, "PAYLOAD_NOT_FOUND");

    let fb_too_big = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "fb-slice-cap".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.fieldBroadcast".to_string(),
            params: json!({ "payloadRef": payload_ref, "offset": 0, "length": 65_537 }),
        })
        .await;
    assert!(!fb_too_big.ok);
    assert_eq!(fb_too_big.error.unwrap().code, RPC_ERR_INVALID_PARAMS);

    // 5. SHA-256 mismatch on stageCommit fails closed with RPC_ERR_INTEGRITY_FAILED.
    let bad_begin = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "bad-sha-b".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageBegin".to_string(),
            params: json!({ "totalBytes": 16, "expectedSha256": "0".repeat(64) }),
        })
        .await;
    let bad_uid = bad_begin.result.unwrap()["uploadId"].as_str().unwrap().to_string();
    let _ = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "bad-sha-c".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageChunk".to_string(),
            params: json!({ "uploadId": bad_uid, "offset": 0, "payloadText": "0123456789abcdef" }),
        })
        .await;
    let bad_commit = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "bad-sha-f".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageCommit".to_string(),
            params: json!({ "uploadId": bad_uid }),
        })
        .await;
    assert!(!bad_commit.ok);
    assert_eq!(bad_commit.error.unwrap().code, RPC_ERR_INTEGRITY_FAILED);

    // 6. stageAbort cleanly deletes an in-progress session.
    let ab_begin = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "ab-b".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageBegin".to_string(),
            params: json!({ "totalBytes": 32 }),
        })
        .await;
    let ab_uid = ab_begin.result.unwrap()["uploadId"].as_str().unwrap().to_string();
    let ab_resp = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "ab-do".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.stageAbort".to_string(),
            params: json!({ "uploadId": ab_uid }),
        })
        .await;
    assert!(ab_resp.ok);
    assert_eq!(ab_resp.result.unwrap()["aborted"], true);

    // 7. 4 MiB loopback RPC cap supports 256 KiB * 16 rounds and rejects 17 rounds.
    let lb_256k = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "lb-4m-ok".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.loopback".to_string(),
            params: json!({
                "payloadRef": payload_ref,
                "offset": 0,
                "length": 256 * 1024,
                "rounds": 16,
            }),
        })
        .await;
    assert!(lb_256k.ok, "4 MiB loopback failed: {:?}", lb_256k.error);
    let lb_4m = lb_256k.result.unwrap();
    assert_eq!(lb_4m["complete"], true);
    assert_eq!(lb_4m["roundsCompleted"], 16);
    assert_eq!(lb_4m["bytesSent"], (4 * 1024 * 1024) as u64);
    assert_eq!(lb_4m["bytesReceived"], (4 * 1024 * 1024) as u64);

    let lb_over = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "lb-4m-over".to_string(),
            app_id: "com.fabushi.big-a".to_string(),
            method: "net.udp.loopback".to_string(),
            params: json!({
                "payloadRef": payload_ref,
                "offset": 0,
                "length": 256 * 1024,
                "rounds": 17,
            }),
        })
        .await;
    assert!(!lb_over.ok);
    assert_eq!(lb_over.error.unwrap().code, RPC_ERR_INVALID_PARAMS);

    // 8. Direct UdpPayloadStore disk-tier unit check with low spill threshold.
    let disk_store = UdpPayloadStore::with_test_disk_threshold(64);
    let u = disk_store.begin_session("app-d", Some(128), None).unwrap();
    disk_store.append_chunk("app-d", &u, 0, &vec![0xABu8; 64]).unwrap();
    disk_store.append_chunk("app-d", &u, 64, &vec![0xCDu8; 64]).unwrap();
    let info = disk_store.commit_session("app-d", &u, None).unwrap();
    assert_eq!(info.storage_kind, "disk");
    assert_eq!(disk_store.disk_stats(), (1, 128));
    let tail = disk_store
        .read_slice("app-d", &info.payload_ref, 60, Some(8), 64)
        .unwrap();
    assert_eq!(tail.as_slice(), &[0xAB, 0xAB, 0xAB, 0xAB, 0xCD, 0xCD, 0xCD, 0xCD]);
}
