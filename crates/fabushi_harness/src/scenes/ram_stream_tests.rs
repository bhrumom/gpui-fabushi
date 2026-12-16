use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::TempDir;

use super::*;
use crate::apps::manifest::{AppAuthorSpec, AppEntrypointsSpec, AppPlatform, AppTrustTier};
use crate::apps::package::{FappPackageBuilder, generate_ed25519_keypair};

fn build_signed_multi_file_fapp(
    app_id: &str,
    slug: &str,
    extra_file_count: usize,
) -> (Vec<u8>, FappVerificationPolicy, String) {
    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    let policy = FappVerificationPolicy::default().with_trusted_key("ram-k1", vk);
    let mut m = FabushiAppManifestV1::default();
    m.id = app_id.to_string();
    m.slug = slug.to_string();
    m.name = format!("Scene {slug}");
    m.version = "1.0.0".to_string();
    m.category = "entertainment".to_string();
    m.author = AppAuthorSpec {
        name: "Fabushi".into(),
        ..Default::default()
    };
    m.trust_tier = AppTrustTier::Verified;
    m.platforms = vec![AppPlatform::Desktop];
    m.entry = AppEntrypointsSpec {
        web_dir: Some("ui/web".into()),
        web_index: Some("ui/web/index.html".into()),
        ..Default::default()
    };
    let mut builder = FappPackageBuilder::new(m).expect("builder");
    builder
        .add_file(
            "ui/web/index.html",
            b"<!doctype html><html><body><canvas></canvas><script src=\"/assets/chunk-0.js\"></script></body></html>"
                .to_vec(),
        )
        .unwrap();
    for i in 0..extra_file_count {
        builder
            .add_file(
                &format!("assets/chunk-{i}.js"),
                format!("export const CHUNK_{i} = {i};").into_bytes(),
            )
            .unwrap();
    }
    let raw = builder.build_signed(&sk, "ram-k1").expect("sign");
    let pkg_sha = sha256_hex(&raw);
    (raw, policy, pkg_sha)
}

#[tokio::test]
async fn ram_store_streams_index_lazy_fetches_subassets_and_verifies_fapp_in_ram() {
    let store = RamFappMountStore::new(2, 256 * 1024);
    let fetcher: RemoteStreamAssetFetcher = Arc::new(|_aid, _ver, rel| {
        Box::pin(async move {
            Ok((rel == "app.js" || rel == "ui/web/app.js").then(|| RamStreamedAsset {
                bytes: b"console.log('streamed-lazy');".to_vec(),
                content_type: Some("application/javascript; charset=utf-8".to_string()),
                sha256: None,
            }))
        })
    });
    let s = store
        .mount_ram_stream_index(RamStreamMountSpec {
            app_id: "io.fabushi.stream.demo".into(),
            version: "1.0.0".into(),
            slug: "stream-demo".into(),
            package_sha256: String::new(),
            entry_rel_path: "ui/web/index.html".into(),
            html_bytes: b"<!doctype html><html><body><canvas></canvas></body></html>".to_vec(),
            html_sha256: None,
            manifest: None,
            interactive: None,
            category: Some("entertainment".into()),
            remote_fetcher: Some(fetcher),
        })
        .expect("mount stream index");
    assert_eq!(s.app_id, "io.fabushi.stream.demo");
    let app = store.get("io.fabushi.stream.demo").unwrap();
    let js = app.resolve_or_fetch_asset("app.js", &store).await.unwrap();
    assert_eq!(js.bytes.as_ref(), b"console.log('streamed-lazy');");
    assert!(app.resolve_or_fetch_asset("../secret", &store).await.is_none());

    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    let policy = FappVerificationPolicy::default().with_trusted_key("ram-k1", vk);
    let mut m = FabushiAppManifestV1::default();
    m.id = "io.fabushi.ram.pinball".into();
    m.slug = "pinball".into();
    m.name = "Pinball".into();
    m.version = "1.0.0".into();
    m.category = "game".into();
    m.author = AppAuthorSpec {
        name: "Fabushi".into(),
        ..Default::default()
    };
    m.trust_tier = AppTrustTier::Verified;
    m.platforms = vec![AppPlatform::Desktop];
    m.entry = AppEntrypointsSpec {
        web_dir: Some("ui/web".into()),
        web_index: Some("ui/web/index.html".into()),
        ..Default::default()
    };
    let mut b = FappPackageBuilder::new(m).unwrap();
    b.add_file(
        "ui/web/index.html",
        b"<!doctype html><html><body><script>addEventListener('keydown',()=>{});</script></body></html>"
            .to_vec(),
    )
    .unwrap();
    let raw = b.build_signed(&sk, "ram-k1").unwrap();
    let mounted = store
        .mount_ram_fapp_bytes_with_policy(Some("io.fabushi.ram.pinball"), &raw, &policy)
        .unwrap();
    assert_eq!(mounted.app_id, "io.fabushi.ram.pinball");
    let game = store.get("io.fabushi.ram.pinball").unwrap();
    assert_eq!(
        game.detect_capability(std::str::from_utf8(&game.entry_asset().unwrap().bytes).unwrap()),
        SceneRuntimeCapability::KeyboardGame
    );
    assert!(
        store
            .mount_ram_fapp_bytes_with_policy(Some("io.fabushi.ram.other"), &raw, &policy)
            .is_err()
    );
}

#[tokio::test]
async fn single_rtt_multi_file_zip_hydrate_mounts_all_files_and_reuses_disk_cache() {
    assert!(should_prefer_single_rtt_archive(Some(200), Some(581 * 1024)));
    assert!(should_prefer_single_rtt_archive(Some(1), Some(400 * 1024)));
    assert!(!should_prefer_single_rtt_archive(
        Some(200),
        Some((MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES + 1) as u64)
    ));
    assert!(!should_prefer_single_rtt_archive(Some(1), None));

    let (raw_zip, policy, pkg_sha) =
        build_signed_multi_file_fapp("io.fabushi.scene.lanternfall", "lanternfall", 24);
    let tmp = TempDir::new().expect("tempdir");
    let disk_cache = SceneDiskCache::new(tmp.path().join("cache"), 8 * 1024 * 1024, 32);

    let archive_hits = Arc::new(AtomicUsize::new(0));
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let raw_for_fetch = raw_zip.clone();
    let sha_for_fetch = pkg_sha.clone();
    let archive_hits_cl = Arc::clone(&archive_hits);
    let archive_fetcher: RemoteFappArchiveFetcher = Arc::new(move |_aid, _ver| {
        let bytes = raw_for_fetch.clone();
        let sha = sha_for_fetch.clone();
        let hits = Arc::clone(&archive_hits_cl);
        Box::pin(async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Ok(Some(RamFetchedFappArchive {
                bytes,
                sha256: Some(sha),
                etag: Some("\"lanternfall-v1\"".to_string()),
            }))
        })
    });
    let stream_hits_cl = Arc::clone(&stream_hits);
    let stream_fetcher: RemoteStreamAssetFetcher = Arc::new(move |_aid, _ver, _rel| {
        let hits = Arc::clone(&stream_hits_cl);
        Box::pin(async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        })
    });

    let store = Arc::new(RamFappMountStore::default());
    let summary = store
        .hydrate_remote_fapp(RemoteFappMountRequest {
            app_id: "io.fabushi.scene.lanternfall".into(),
            version: "1.0.0".into(),
            slug: "lanternfall".into(),
            package_sha256: pkg_sha.clone(),
            file_count: Some(25),
            archive_size_bytes: Some(raw_zip.len() as u64),
            manifest: None,
            interactive: None,
            category: Some("entertainment".into()),
            verification_policy: policy.clone(),
            archive_fetcher: Some(Arc::clone(&archive_fetcher)),
            stream_fetcher: Some(Arc::clone(&stream_fetcher)),
            disk_cache: Some(disk_cache.clone()),
        })
        .await
        .expect("single-RTT zip hydrate");

    assert_eq!(summary.app_id, "io.fabushi.scene.lanternfall");
    assert_eq!(archive_hits.load(Ordering::SeqCst), 1, "must fetch ZIP in 1 RTT");
    assert_eq!(stream_hits.load(Ordering::SeqCst), 0, "must not issue per-file stream RTTs");
    let mounted = store.get("io.fabushi.scene.lanternfall").expect("mounted");
    assert!(mounted.asset_count() >= 25);
    for i in 0..24 {
        let chunk = mounted
            .resolve_local_asset(&format!("assets/chunk-{i}.js"))
            .expect("chunk mounted locally");
        assert_eq!(chunk.bytes.as_ref(), format!("export const CHUNK_{i} = {i};").as_bytes());
    }

    // Revisit on a fresh RAM store: MUST hydrate from persistent disk cache with ZERO network RTTs!
    let fresh_store = Arc::new(RamFappMountStore::default());
    let cached_summary = fresh_store
        .hydrate_remote_fapp(RemoteFappMountRequest {
            app_id: "io.fabushi.scene.lanternfall".into(),
            version: "1.0.0".into(),
            slug: "lanternfall".into(),
            package_sha256: pkg_sha,
            file_count: Some(25),
            archive_size_bytes: Some(raw_zip.len() as u64),
            manifest: None,
            interactive: None,
            category: Some("entertainment".into()),
            verification_policy: policy,
            archive_fetcher: Some(archive_fetcher),
            stream_fetcher: Some(stream_fetcher),
            disk_cache: Some(disk_cache),
        })
        .await
        .expect("disk cache hydrate");
    assert_eq!(cached_summary.app_id, "io.fabushi.scene.lanternfall");
    assert_eq!(archive_hits.load(Ordering::SeqCst), 1, "disk cache hit must avoid network RTT");
    assert!(fresh_store.asset_count("io.fabushi.scene.lanternfall") >= 25);
}

#[tokio::test]
async fn hydrate_falls_back_to_stream_and_upgrades_on_first_subasset_miss() {
    let (raw_zip, policy, _) =
        build_signed_multi_file_fapp("io.fabushi.scene.whopper", "whopper", 8);

    // 1. Corrupt archive failing verification during hydrate -> gracefully falls back to single-entry stream.
    let store = Arc::new(RamFappMountStore::default());
    let corrupt_archive: RemoteFappArchiveFetcher = Arc::new(|_aid, _ver| {
        Box::pin(async {
            Ok(Some(RamFetchedFappArchive {
                bytes: b"not-a-valid-fapp-zip".to_vec(),
                sha256: None,
                etag: None,
            }))
        })
    });
    let stream_calls = Arc::new(AtomicUsize::new(0));
    let stream_calls_cl = Arc::clone(&stream_calls);
    let stream_fetcher: RemoteStreamAssetFetcher = Arc::new(move |_aid, _ver, rel| {
        let calls = Arc::clone(&stream_calls_cl);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if rel.is_empty() {
                Ok(Some(RamStreamedAsset {
                    bytes: b"<!doctype html><html><body><canvas></canvas></body></html>".to_vec(),
                    content_type: Some("text/html; charset=utf-8".into()),
                    sha256: None,
                }))
            } else {
                Ok(Some(RamStreamedAsset {
                    bytes: format!("// fallback {rel}").into_bytes(),
                    content_type: Some("application/javascript".into()),
                    sha256: None,
                }))
            }
        })
    });
    store
        .hydrate_remote_fapp(RemoteFappMountRequest {
            app_id: "io.fabushi.scene.whopper".into(),
            version: "1.0.0".into(),
            slug: "whopper".into(),
            package_sha256: String::new(),
            file_count: Some(9),
            archive_size_bytes: Some(128 * 1024),
            manifest: None,
            interactive: None,
            category: None,
            verification_policy: policy.clone(),
            archive_fetcher: Some(corrupt_archive),
            stream_fetcher: Some(stream_fetcher),
            disk_cache: None,
        })
        .await
        .expect("stream fallback hydrate");
    assert_eq!(stream_calls.load(Ordering::SeqCst), 1);

    // 2. Wire store-level archive fetcher: first sub-asset miss upgrades all 8 chunks in 1 RTT!
    let upgrade_calls = Arc::new(AtomicUsize::new(0));
    let upgrade_calls_cl = Arc::clone(&upgrade_calls);
    store.set_verification_policy(policy);
    store.set_archive_fetcher(Some(Arc::new(move |_aid, _ver| {
        let bytes = raw_zip.clone();
        let calls = Arc::clone(&upgrade_calls_cl);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Some(RamFetchedFappArchive {
                bytes,
                sha256: None,
                etag: None,
            }))
        })
    })));
    let app = store.get("io.fabushi.scene.whopper").unwrap();
    let c0 = app.resolve_or_fetch_asset("assets/chunk-0.js", &store).await.unwrap();
    let c7 = app.resolve_or_fetch_asset("assets/chunk-7.js", &store).await.unwrap();
    assert_eq!(c0.bytes.as_ref(), b"export const CHUNK_0 = 0;");
    assert_eq!(c7.bytes.as_ref(), b"export const CHUNK_7 = 7;");
    assert_eq!(upgrade_calls.load(Ordering::SeqCst), 1, "all 8 chunks loaded in 1 archive RTT");
    assert_eq!(stream_calls.load(Ordering::SeqCst), 1, "no per-file stream RTTs after upgrade");
}

#[test]
fn pinned_active_and_next_slots_survive_stale_lru_eviction() {
    let store = RamFappMountStore::new(8, 64 * 1024);
    let make_spec = |id: &str, fill: usize| RamStreamMountSpec {
        app_id: id.into(),
        version: "1.0.0".into(),
        slug: id.into(),
        package_sha256: String::new(),
        entry_rel_path: "ui/web/index.html".into(),
        html_bytes: vec![b'x'; fill],
        html_sha256: None,
        manifest: None,
        interactive: None,
        category: None,
        remote_fetcher: None,
    };

    // Mount active (20 KiB), next (20 KiB), and stale (20 KiB) = 60 KiB <= 64 KiB.
    store.mount_ram_stream_index(make_spec("io.fabushi.slot.active", 20 * 1024)).unwrap();
    store.mount_ram_stream_index(make_spec("io.fabushi.slot.next", 20 * 1024)).unwrap();
    store.mount_ram_stream_index(make_spec("io.fabushi.slot.stale", 20 * 1024)).unwrap();

    // Even though `active` and `next` have older ticks than `stale`, pinning protects them!
    store.set_pinned_apps(&["io.fabushi.slot.active", "io.fabushi.slot.next"]);
    store.mount_ram_stream_index(make_spec("io.fabushi.slot.incoming", 20 * 1024)).unwrap();

    assert!(store.contains("io.fabushi.slot.active"), "active slot must not be evicted");
    assert!(store.contains("io.fabushi.slot.next"), "next slot must not be evicted");
    assert!(store.contains("io.fabushi.slot.incoming"), "incoming mount retained");
    assert!(!store.contains("io.fabushi.slot.stale"), "stale unpinned entry evicted smoothly");
}

#[tokio::test]
async fn hydrate_bidirectional_window_mounts_four_neighbors_and_preseeds_poster_cache_ram() {
    use crate::apps::interactive_spec::{InteractiveAssetKind, InteractivePluginSpec};

    assert_eq!(bidirectional_neighbor_indices(6, 2, 1), vec![2, 3, 4, 1]);
    assert_eq!(bidirectional_neighbor_indices(6, 0, 1), vec![0, 1, 2, 5]);
    assert_eq!(bidirectional_neighbor_indices(6, 2, -1), vec![2, 1, 0, 3]);
    assert_eq!(bidirectional_neighbor_indices(2, 1, 1), vec![1, 0]);

    let tmp = TempDir::new().expect("tempdir");
    let poster_cache =
        ScenePosterCache::new_at(tmp.path().join("posters"), 4 * 1024 * 1024, 8 * 1024 * 1024);
    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    let policy = FappVerificationPolicy::default().with_trusted_key("win-k1", vk);

    let mut archives = std::collections::HashMap::new();
    let mut requests = Vec::new();
    for idx in 0..6usize {
        let aid = format!("io.fabushi.window.slide-{idx}");
        let mut m = FabushiAppManifestV1::default();
        m.id = aid.clone();
        m.slug = format!("slide-{idx}");
        m.name = format!("Window Slide {idx}");
        m.version = "1.0.0".into();
        m.category = if idx == 3 { "game".into() } else { "entertainment".into() };
        m.author = AppAuthorSpec { name: "Fabushi".into(), ..Default::default() };
        m.trust_tier = AppTrustTier::Verified;
        m.platforms = vec![AppPlatform::Desktop];
        m.entry = AppEntrypointsSpec {
            web_dir: Some("ui/web".into()),
            web_index: Some("ui/web/index.html".into()),
            ..Default::default()
        };
        m.interactive = Some(InteractivePluginSpec {
            asset_kind: if idx == 3 { InteractiveAssetKind::Game3d } else { InteractiveAssetKind::Scene3d },
            cover_asset: Some("assets/cover.png".into()),
            ..Default::default()
        });
        let mut b = FappPackageBuilder::new(m).unwrap();
        b.add_file(
            "ui/web/index.html",
            format!("<!doctype html><html><body><canvas></canvas><script>const W={idx};</script></body></html>").into_bytes(),
        )
        .unwrap();
        b.add_file("assets/cover.png", format!("PNG_COVER_{idx}").into_bytes())
            .unwrap();
        let raw = b.build_signed(&sk, "win-k1").unwrap();
        let sha = sha256_hex(&raw);
        archives.insert(aid.clone(), (raw.clone(), sha.clone()));
        requests.push((aid, sha, raw.len() as u64));
    }

    // Pre-populate a live captured poster for slide-2 to verify static cover NEVER clobbers it!
    poster_cache.put_poster_jpeg(
        &ScenePosterCache::fapp_poster_key("io.fabushi.window.slide-2", "1.0.0"),
        b"CAPTURED_JPEG_2".to_vec(),
    );

    let archives = Arc::new(archives);
    let archive_fetcher: RemoteFappArchiveFetcher = Arc::new(move |aid, _ver| {
        let map = Arc::clone(&archives);
        Box::pin(async move {
            Ok(map.get(&aid).map(|(bytes, sha)| RamFetchedFappArchive {
                bytes: bytes.clone(),
                sha256: Some(sha.clone()),
                etag: None,
            }))
        })
    });

    let store = Arc::new(RamFappMountStore::default());
    store.set_poster_cache(Some(Arc::clone(&poster_cache)));
    let mount_reqs: Vec<RemoteFappMountRequest> = requests
        .iter()
        .map(|(aid, sha, sz)| RemoteFappMountRequest {
            app_id: aid.clone(),
            version: "1.0.0".into(),
            slug: aid.clone(),
            package_sha256: sha.clone(),
            file_count: Some(2),
            archive_size_bytes: Some(*sz),
            manifest: None,
            interactive: None,
            category: None,
            verification_policy: policy.clone(),
            archive_fetcher: Some(Arc::clone(&archive_fetcher)),
            stream_fetcher: None,
            disk_cache: None,
        })
        .collect();

    // Active N = 2, forward swipe_dir = 1 -> bidirectional window [N-1, N, N+1, N+2] = {1, 2, 3, 4}
    let outcomes = store.hydrate_bidirectional_window(mount_reqs, 2, 1).await;
    assert_eq!(outcomes.len(), BIDIRECTIONAL_PREHYDRATE_WINDOW);
    assert!(outcomes.iter().all(Result::is_ok));

    for idx in [1usize, 2, 3, 4] {
        let aid = format!("io.fabushi.window.slide-{idx}");
        assert!(store.contains(&aid), "neighbor {aid} must be mounted in RAM");
        assert!(store.pinned_apps().contains(&aid), "neighbor {aid} must be pinned");
    }
    assert!(!store.contains("io.fabushi.window.slide-0"));
    assert!(!store.contains("io.fabushi.window.slide-5"));

    // Captured poster on slide-2 preserved; embedded covers on slides 1, 3 (plus game key!), 4 seeded in RAM!
    assert_eq!(
        poster_cache.get_ram(&ScenePosterCache::fapp_poster_key("io.fabushi.window.slide-2", "1.0.0")).unwrap().as_slice(),
        b"CAPTURED_JPEG_2"
    );
    for idx in [1usize, 3, 4] {
        let key = ScenePosterCache::fapp_poster_key(&format!("io.fabushi.window.slide-{idx}"), "1.0.0");
        assert_eq!(
            poster_cache.get_ram(&key).expect("cover pre-seeded in RAM").as_slice(),
            format!("PNG_COVER_{idx}").as_bytes()
        );
    }
    assert_eq!(
        poster_cache.get_ram(&ScenePosterCache::game_poster_key("io.fabushi.window.slide-3")).unwrap().as_slice(),
        b"PNG_COVER_3"
    );
}

#[tokio::test]
async fn trusted_cached_fapp_persists_policy_tag_rejects_tamper_and_zero_alloc_sast_blocks_mixed_case() {
    use crate::apps::package::{inspect_and_verify_fapp, unpack_trusted_cached_fapp};

    let (raw_zip, policy, pkg_sha) =
        build_signed_multi_file_fapp("io.fabushi.scene.trusted-cache", "trusted-cache", 6);
    let other_policy = policy.clone().allow_local_dev(true);
    assert_ne!(
        policy.policy_fingerprint(),
        other_policy.policy_fingerprint(),
        "policy fingerprint must change whenever verification settings change"
    );

    // 1. Direct fast unpack verifies SHA-256 constant-time and rejects mismatch / tampering.
    let unpacked = unpack_trusted_cached_fapp(&raw_zip, &pkg_sha).expect("trusted fast unpack");
    assert_eq!(unpacked.manifest.id, "io.fabushi.scene.trusted-cache");
    assert_eq!(unpacked.package_sha256, pkg_sha);
    assert!(unpack_trusted_cached_fapp(&raw_zip, "0".repeat(64).as_str()).is_err());
    let mut tampered = raw_zip.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(unpack_trusted_cached_fapp(&tampered, &pkg_sha).is_err());

    // 2. End-to-end hydrate persists `verified_policy_tag` and fast-mounts on fresh store hit.
    let tmp = TempDir::new().expect("tempdir");
    let disk_cache = SceneDiskCache::new(tmp.path().join("cache"), 8 * 1024 * 1024, 32);
    let raw_cl = raw_zip.clone();
    let sha_cl = pkg_sha.clone();
    let fetcher: RemoteFappArchiveFetcher = Arc::new(move |_aid, _ver| {
        let b = raw_cl.clone();
        let s = sha_cl.clone();
        Box::pin(async move {
            Ok(Some(RamFetchedFappArchive { bytes: b, sha256: Some(s), etag: None }))
        })
    });
    let store1 = Arc::new(RamFappMountStore::default());
    store1
        .hydrate_remote_fapp(RemoteFappMountRequest {
            app_id: "io.fabushi.scene.trusted-cache".into(),
            version: "1.0.0".into(),
            slug: "trusted-cache".into(),
            package_sha256: pkg_sha.clone(),
            file_count: Some(7),
            archive_size_bytes: Some(raw_zip.len() as u64),
            manifest: None,
            interactive: None,
            category: Some("entertainment".into()),
            verification_policy: policy.clone(),
            archive_fetcher: Some(fetcher),
            stream_fetcher: None,
            disk_cache: Some(disk_cache.clone()),
        })
        .await
        .expect("initial hydrate");

    let cached = disk_cache
        .get(SceneDiskCacheKey::new("io.fabushi.scene.trusted-cache", "1.0.0", &pkg_sha))
        .await
        .unwrap()
        .expect("cached entry");
    assert_eq!(
        cached.meta.verified_policy_tag.as_deref(),
        Some(policy.policy_fingerprint().as_str())
    );

    let store2 = Arc::new(RamFappMountStore::default());
    let fast_summary = store2
        .hydrate_remote_fapp(RemoteFappMountRequest {
            app_id: "io.fabushi.scene.trusted-cache".into(),
            version: "1.0.0".into(),
            slug: "trusted-cache".into(),
            package_sha256: pkg_sha,
            file_count: Some(7),
            archive_size_bytes: Some(raw_zip.len() as u64),
            manifest: None,
            interactive: None,
            category: Some("entertainment".into()),
            verification_policy: policy,
            archive_fetcher: None,
            stream_fetcher: None,
            disk_cache: Some(disk_cache),
        })
        .await
        .expect("trusted fast disk hydrate");
    assert_eq!(fast_summary.app_id, "io.fabushi.scene.trusted-cache");
    assert!(store2.asset_count("io.fabushi.scene.trusted-cache") >= 7);

    // 3. Zero-allocation HTML SAST scan still catches mixed-case forbidden schemes & SSRF scripts.
    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    let bad_policy = FappVerificationPolicy::default().with_trusted_key("sast-k1", vk);
    let mut m = FabushiAppManifestV1::default();
    m.id = "io.fabushi.scene.bad-html".into();
    m.slug = "bad-html".into();
    m.name = "Bad HTML".into();
    m.version = "1.0.0".into();
    m.category = "entertainment".into();
    m.author = AppAuthorSpec { name: "Fabushi".into(), ..Default::default() };
    m.trust_tier = AppTrustTier::Verified;
    m.platforms = vec![AppPlatform::Desktop];
    m.entry = AppEntrypointsSpec {
        web_dir: Some("ui/web".into()),
        web_index: Some("ui/web/index.html".into()),
        ..Default::default()
    };
    let mut bad_builder = FappPackageBuilder::new(m).unwrap();
    bad_builder
        .add_file(
            "ui/web/index.html",
            b"<html><SCRIPT SRC=\"HTTP://127.0.0.1/evil.js\"></SCRIPT><a href=\"FiLe:///etc/passwd\">x</a></html>"
                .to_vec(),
        )
        .unwrap();
    let bad_raw = bad_builder.build_signed(&sk, "sast-k1").unwrap();
    let err = inspect_and_verify_fapp(&bad_raw, &bad_policy).expect_err("must block mixed-case SSRF + file://");
    let msg = err.to_string();
    assert!(msg.contains("web.forbidden_scheme"), "missing forbidden_scheme: {msg}");
    assert!(msg.contains("web.ssrf_script_src"), "missing ssrf_script_src: {msg}");
}

