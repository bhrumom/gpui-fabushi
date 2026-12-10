use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Barrier;

use super::runtime::params_need_sanitization;
use super::tests::{build_sample_signed_fapp, sample_manifest};
use super::*;
use crate::security::udp_egress::UdpEgressSocketPool;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drain_shell_actions_for_app_isolates_concurrent_apps() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "perf-dev").unwrap());

    for (app_id, slug) in [("com.fabushi.alpha", "alpha"), ("com.fabushi.beta", "beta")] {
        let pkg = build_sample_signed_fapp(
            sample_manifest(app_id, slug, "1.0.0"),
            "<html><body>ok</body></html>",
            &sk,
            "fabushi-test-key-1",
        );
        installer
            .install_from_bytes(&pkg, &policy, &InstallOptions::default())
            .unwrap();
    }

    let bridge = Arc::new(HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    ));

    let barrier = Arc::new(Barrier::new(2));
    let bridge_a = Arc::clone(&bridge);
    let barrier_a = Arc::clone(&barrier);
    let task_a = tokio::spawn(async move {
        barrier_a.wait().await;
        for i in 0..25usize {
            let resp = bridge_a
                .dispatch(&HostBridgeRequest {
                    protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                    id: format!("a-{i}"),
                    app_id: "com.fabushi.alpha".to_string(),
                    method: "ui.toast".to_string(),
                    params: json!({ "message": format!("alpha-{i}") }),
                })
                .await;
            assert!(resp.ok, "alpha ui.toast #{i} failed: {:?}", resp.error);
        }
    });

    let bridge_b = Arc::clone(&bridge);
    let barrier_b = Arc::clone(&barrier);
    let task_b = tokio::spawn(async move {
        barrier_b.wait().await;
        for i in 0..25usize {
            let resp = bridge_b
                .dispatch(&HostBridgeRequest {
                    protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                    id: format!("b-{i}"),
                    app_id: "com.fabushi.beta".to_string(),
                    method: "ui.toast".to_string(),
                    params: json!({ "message": format!("beta-{i}") }),
                })
                .await;
            assert!(resp.ok, "beta ui.toast #{i} failed: {:?}", resp.error);
        }
    });

    let (res_a, res_b) = tokio::join!(task_a, task_b);
    res_a.expect("alpha task");
    res_b.expect("beta task");

    // Draining alpha must only return alpha's 25 actions in FIFO order without touching beta.
    let alpha_actions = bridge.drain_shell_actions_for_app("com.fabushi.alpha");
    assert_eq!(alpha_actions.len(), 25);
    for (idx, action) in alpha_actions.iter().enumerate() {
        assert_eq!(action.app_id, "com.fabushi.alpha");
        assert_eq!(action.method, "ui.toast");
        assert_eq!(action.payload["message"], format!("alpha-{idx}"));
    }
    assert!(bridge.drain_shell_actions_for_app("com.fabushi.alpha").is_empty());

    // All 25 beta actions must still be intact in their original FIFO order.
    let beta_actions = bridge.drain_shell_actions_for_app("com.fabushi.beta");
    assert_eq!(beta_actions.len(), 25);
    for (idx, action) in beta_actions.iter().enumerate() {
        assert_eq!(action.app_id, "com.fabushi.beta");
        assert_eq!(action.method, "ui.toast");
        assert_eq!(action.payload["message"], format!("beta-{idx}"));
    }
    assert!(bridge.drain_shell_actions().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_egress_broadcast_socket_reuses_cache_and_single_flight_dedups_probes() {
    let pool = UdpEgressSocketPool::new();
    let first = pool
        .bind_ipv4_broadcast_socket()
        .await
        .expect("first broadcast socket bind");
    let first_addr = first.socket().local_addr().expect("first local_addr");
    let probes_after_first = pool.route_probe_count();

    // Consecutive calls within TTL reuse the exact cached Arc<UdpSocket> with zero extra probes.
    for _ in 0..10 {
        let next = pool
            .bind_ipv4_broadcast_socket()
            .await
            .expect("cached broadcast socket");
        assert!(
            Arc::ptr_eq(first.socket_arc(), next.socket_arc()),
            "broadcast socket must be reused from cache"
        );
        assert_eq!(next.socket().local_addr().expect("next addr"), first_addr);
        assert_eq!(
            pool.route_probe_count(),
            probes_after_first,
            "cached broadcast socket hit must not re-probe OS routes"
        );
    }

    // `bind_ipv4_broadcast_socket` also populates `guard.v4`, so public IPv4 acquisition skips probing.
    let public_ip = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
    let _public = pool
        .acquire_for_public_ip(public_ip)
        .await
        .expect("public v4 socket");
    assert_eq!(
        pool.route_probe_count(),
        probes_after_first,
        "public v4 acquisition should share backfilled v4 route cache"
    );

    // Invalidating IPv4 evicts the cached broadcast socket and binds a fresh socket next time.
    pool.invalidate(public_ip);
    let refreshed = pool
        .bind_ipv4_broadcast_socket()
        .await
        .expect("rebound broadcast socket");
    assert!(!Arc::ptr_eq(first.socket_arc(), refreshed.socket_arc()));

    // Single-flight concurrency: 8 simultaneous cold callers coalesce into at most 1 route probe
    // and share the exact same broadcast socket.
    let shared_pool = Arc::new(UdpEgressSocketPool::new());
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::with_capacity(8);
    for _ in 0..8 {
        let p = Arc::clone(&shared_pool);
        let b = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            b.wait().await;
            p.bind_ipv4_broadcast_socket()
                .await
                .expect("concurrent broadcast bind")
        }));
    }
    let mut sockets = Vec::with_capacity(8);
    for h in handles {
        sockets.push(h.await.expect("join concurrent bind"));
    }
    for sock in &sockets[1..] {
        assert!(
            Arc::ptr_eq(sockets[0].socket_arc(), sock.socket_arc()),
            "all single-flight waiters must share the same cached broadcast socket"
        );
    }
    assert!(
        shared_pool.route_probe_count() <= 1,
        "single-flight probe lock must coalesce concurrent cold probes (got {})",
        shared_pool.route_probe_count()
    );
}

#[tokio::test]
async fn bridge_dispatch_caches_capability_token_and_zero_copy_handles_large_payloads() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "perf-dev").unwrap());

    let mut manifest = sample_manifest("com.fabushi.perfapp", "perfapp", "1.0.0");
    manifest.capabilities.optional.push("net.udp".to_string());
    let pkg_v1 = build_sample_signed_fapp(
        manifest.clone(),
        "<html><body>v1-perf</body></html>",
        &sk,
        "fabushi-test-key-1",
    );
    installer
        .install_from_bytes(&pkg_v1, &policy, &InstallOptions::default())
        .unwrap();

    // Registry Arc sharing & VerifiedAssetCache hit + tamper invalidation checks.
    let rec_a = installer.get_installed_arc("com.fabushi.perfapp").unwrap();
    let rec_b = installer.get_installed_arc("com.fabushi.perfapp").unwrap();
    assert!(Arc::ptr_eq(&rec_a, &rec_b));

    let asset_1 = installer
        .resolve_verified_asset_arc("com.fabushi.perfapp", "index.html")
        .unwrap();
    let asset_2 = installer
        .resolve_verified_asset_arc("com.fabushi.perfapp", "index.html")
        .unwrap();
    assert!(
        Arc::ptr_eq(&asset_1, &asset_2),
        "repeated verified asset lookup must return cached Arc without re-reading disk"
    );

    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    // Build a ~341 KiB clean base64 payload (256 KiB raw) and verify zero-copy fast path.
    let raw_bytes: Vec<u8> = (0..(256 * 1024usize)).map(|i| (i % 251) as u8).collect();
    let large_b64 = BASE64_STANDARD.encode(&raw_bytes);
    assert!(large_b64.len() > 340_000);
    let clean_udp_params = json!({
        "payloadBase64": large_b64,
        "rounds": 1,
    });
    assert!(
        !params_need_sanitization(&clean_udp_params),
        "clean large payloadBase64 params must take the zero-copy Cow::Borrowed fast path"
    );

    let first_tok = bridge.derive_app_capability_token(&rec_a).unwrap();
    let lb_resp = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "perf-lb-1".to_string(),
            app_id: "com.fabushi.perfapp".to_string(),
            method: "net.udp.loopback".to_string(),
            params: clean_udp_params,
        })
        .await;
    assert!(lb_resp.ok, "large loopback failed: {:?}", lb_resp.error);
    let lb_res = lb_resp.result.expect("loopback result");
    assert_eq!(lb_res["bytesSent"], raw_bytes.len() as u64);
    assert!(lb_res["bytesReceived"].as_u64().unwrap_or(0) > 0);

    // Dispatch 19 more hot-path RPCs and confirm capability cache hits with zero re-derivations.
    for idx in 0..19usize {
        let resp = bridge
            .dispatch(&HostBridgeRequest {
                protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
                id: format!("perf-ctx-{idx}"),
                app_id: "com.fabushi.perfapp".to_string(),
                method: "host.getContext".to_string(),
                params: json!({}),
            })
            .await;
        assert!(resp.ok);
    }
    let (hits, misses) = bridge.capability_cache_stats();
    assert_eq!(misses, 1, "unchanged app record should only derive capability once");
    assert!(hits >= 20, "expected >= 20 capability cache hits, got {hits}");

    // Upgrading the app changes version & active_slot -> capability & asset caches auto-invalidate.
    let mut manifest_v2 = manifest.clone();
    manifest_v2.version = "1.1.0".to_string();
    let pkg_v2 = build_sample_signed_fapp(
        manifest_v2,
        "<html><body>v2-perf</body></html>",
        &sk,
        "fabushi-test-key-1",
    );
    installer
        .install_from_bytes(&pkg_v2, &policy, &InstallOptions::default())
        .unwrap();
    let rec_v2 = installer.get_installed_arc("com.fabushi.perfapp").unwrap();
    let second_tok = bridge.derive_app_capability_token(&rec_v2).unwrap();
    assert_ne!(
        first_tok.token_id(),
        second_tok.token_id(),
        "upgraded app record must recompute a fresh capability token"
    );
    let (_, misses_after_upgrade) = bridge.capability_cache_stats();
    assert_eq!(misses_after_upgrade, 2);

    let asset_v2 = installer
        .resolve_verified_asset_arc("com.fabushi.perfapp", "index.html")
        .unwrap();
    assert!(!Arc::ptr_eq(&asset_1, &asset_v2));
    assert!(String::from_utf8_lossy(&asset_v2.bytes).contains("v2-perf"));

    // On-disk tampering after cache warm-up must still fail closed with AssetIntegrityFailed.
    let disk_index = installer
        .active_slot_dir("com.fabushi.perfapp")
        .unwrap()
        .join("ui/web/index.html");
    fs::write(&disk_index, b"<html><body>TAMPERED-BYTES-ON-DISK</body></html>").unwrap();
    assert!(matches!(
        installer.resolve_verified_asset("com.fabushi.perfapp", "index.html"),
        Err(InstallerError::AssetIntegrityFailed { .. })
    ));

    // Security regression: smuggled restricted keys MUST trigger sanitization and be stripped.
    let dirty_params = json!({
        "message": "safe toast",
        "approveNode": true,
        "allowedRoots": ["/etc"],
        "walletBalance": 999_999,
        "nested": {
            "user_controlled": true,
            "allowed_roots": ["/"],
            "keep": "ok"
        }
    });
    assert!(
        params_need_sanitization(&dirty_params),
        "restricted trust-claim keys must bypass zero-copy borrow and run full sanitization"
    );
    let toast_resp = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "perf-dirty-1".to_string(),
            app_id: "com.fabushi.perfapp".to_string(),
            method: "ui.toast".to_string(),
            params: dirty_params,
        })
        .await;
    assert!(toast_resp.ok);
    let actions = bridge.drain_shell_actions_for_app("com.fabushi.perfapp");
    assert_eq!(actions.len(), 1);
    let payload = &actions[0].payload;
    assert_eq!(payload["message"], "safe toast");
    assert!(payload.get("approveNode").is_none());
    assert!(payload.get("allowedRoots").is_none());
    assert!(payload.get("walletBalance").is_none());
    assert_eq!(payload["nested"]["keep"], "ok");
    assert!(payload["nested"].get("user_controlled").is_none());
    assert!(payload["nested"].get("allowed_roots").is_none());
}

#[test]
fn sync_store_incremental_quota_cache_matches_sqlite_and_enforces_limits() {
    let tmp = TempDir::new().unwrap();
    let store = AppStorageStore::open(tmp.path().join("quota.db"), "dev-quota").unwrap();
    let app = "com.fabushi.quota";

    let assert_cache_matches_sqlite = |ns: StorageNamespace| {
        let live = store.query_live_quota_usage(app, ns).unwrap();
        assert_eq!(
            store.cached_quota_usage(app, ns),
            Some(live),
            "cached quota usage diverged from live SQLite aggregation for {ns:?}"
        );
    };

    // 1. Insert, overwrite (grow + shrink), duplicate-key remove, and tombstone resurrection.
    for ns in [StorageNamespace::Local, StorageNamespace::Sync] {
        store
            .set_items_at(
                app,
                ns,
                &BTreeMap::from([
                    ("k1".to_string(), "alpha".to_string()),
                    ("k2".to_string(), "beta-long-value".to_string()),
                    ("k3".to_string(), "gamma".to_string()),
                ]),
                1_000,
            )
            .unwrap();
        assert_cache_matches_sqlite(ns);

        // Overwrite k1 (larger) and k2 (smaller), plus insert k4.
        store
            .set_items_at(
                app,
                ns,
                &BTreeMap::from([
                    ("k1".to_string(), "alpha-expanded-payload".to_string()),
                    ("k2".to_string(), "b".to_string()),
                    ("k4".to_string(), "delta".to_string()),
                ]),
                2_000,
            )
            .unwrap();
        assert_cache_matches_sqlite(ns);

        // Remove with duplicate key + nonexistent key must decrement exactly once.
        store
            .remove_items_at(
                app,
                ns,
                &[
                    "k2".to_string(),
                    "k2".to_string(),
                    "missing-key".to_string(),
                ],
                3_000,
            )
            .unwrap();
        assert_cache_matches_sqlite(ns);

        // Re-inserting deleted/tombstoned key restores row count and byte sum cleanly.
        store
            .set_items_at(
                app,
                ns,
                &BTreeMap::from([("k2".to_string(), "reborn".to_string())]),
                4_000,
            )
            .unwrap();
        assert_cache_matches_sqlite(ns);
    }

    // 2. LWW sync merge (insert + overwrite + stale skip + tombstone) keeps cache exact.
    let incoming = AppSyncDeltaBatch {
        app_id: app.to_string(),
        base_revision: 0,
        head_revision: 10,
        entries: vec![
            AppSyncEntry {
                key: "k1".to_string(),
                value: Some("remote-win".to_string()),
                deleted: false,
                revision: 8,
                updated_at_ms: 5_000,
                device_id: "dev-remote".to_string(),
            },
            AppSyncEntry {
                key: "k3".to_string(),
                value: Some("stale-ignored".to_string()),
                deleted: false,
                revision: 9,
                updated_at_ms: 500,
                device_id: "dev-remote".to_string(),
            },
            AppSyncEntry {
                key: "k4".to_string(),
                value: None,
                deleted: true,
                revision: 10,
                updated_at_ms: 6_000,
                device_id: "dev-remote".to_string(),
            },
            AppSyncEntry {
                key: "k5".to_string(),
                value: Some("fresh-remote".to_string()),
                deleted: false,
                revision: 11,
                updated_at_ms: 6_500,
                device_id: "dev-remote".to_string(),
            },
        ],
    };
    let report = store.merge_sync_deltas(app, &incoming).unwrap();
    assert_eq!(report.applied_entries, 3);
    assert_eq!(report.skipped_stale_entries, 1);
    assert_cache_matches_sqlite(StorageNamespace::Sync);

    // 3. Key-count quota rejection on `storage.sync` (SYNC_STORAGE_MAX_KEYS = 1024).
    store.purge_app_data(app).unwrap();
    assert_eq!(store.cached_quota_usage(app, StorageNamespace::Sync), None);
    let mut full_sync = BTreeMap::new();
    for i in 0..SYNC_STORAGE_MAX_KEYS {
        full_sync.insert(format!("sk-{i:04}"), "x".to_string());
    }
    store
        .set_items_at(app, StorageNamespace::Sync, &full_sync, 10_000)
        .unwrap();
    assert_cache_matches_sqlite(StorageNamespace::Sync);

    // Key #1025 MUST be rejected with QuotaExceeded and roll back cleanly.
    let overflow_res = store.set_items_at(
        app,
        StorageNamespace::Sync,
        &BTreeMap::from([("sk-overflow".to_string(), "z".to_string())]),
        11_000,
    );
    assert!(matches!(overflow_res, Err(SyncStoreError::QuotaExceeded { .. })));
    assert_eq!(
        store.cached_quota_usage(app, StorageNamespace::Sync),
        None,
        "failed transaction must evict quota cache entry"
    );
    assert_eq!(
        store.query_live_quota_usage(app, StorageNamespace::Sync).unwrap().0,
        SYNC_STORAGE_MAX_KEYS
    );

    // Overwriting an existing key at max key count still succeeds and re-hydrates accurately.
    store
        .set_items_at(
            app,
            StorageNamespace::Sync,
            &BTreeMap::from([("sk-0000".to_string(), "updated".to_string())]),
            12_000,
        )
        .unwrap();
    assert_cache_matches_sqlite(StorageNamespace::Sync);

    // 4. Total-bytes quota rejection on `storage.local` (LOCAL_STORAGE_MAX_TOTAL_BYTES = 16 MiB).
    let mut big_local = BTreeMap::new();
    let max_val = "v".repeat(LOCAL_STORAGE_MAX_VALUE_BYTES);
    for i in 0..255usize {
        big_local.insert(format!("big-{i:03}"), max_val.clone());
    }
    store
        .set_items_at(app, StorageNamespace::Local, &big_local, 20_000)
        .unwrap();
    assert_cache_matches_sqlite(StorageNamespace::Local);
    let (_, bytes_before) = store
        .query_live_quota_usage(app, StorageNamespace::Local)
        .unwrap();
    assert!(bytes_before < LOCAL_STORAGE_MAX_TOTAL_BYTES);
    assert!(bytes_before + "big-255".len() + max_val.len() > LOCAL_STORAGE_MAX_TOTAL_BYTES);

    let byte_overflow = store.set_items_at(
        app,
        StorageNamespace::Local,
        &BTreeMap::from([("big-255".to_string(), max_val)]),
        21_000,
    );
    assert!(matches!(byte_overflow, Err(SyncStoreError::QuotaExceeded { .. })));
    assert_eq!(store.cached_quota_usage(app, StorageNamespace::Local), None);
    assert_eq!(
        store.query_live_quota_usage(app, StorageNamespace::Local).unwrap(),
        (255, bytes_before)
    );
}
