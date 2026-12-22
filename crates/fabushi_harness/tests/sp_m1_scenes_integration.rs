//! Integration tests for SP-M1 Track A (`SP-F03`, `SP-F04`, `SP-F06`):
//! - `SP-F03`: Multi-file external-JS `.fapp` AOT profiling (synthetic RAM + Installed + real fleet)
//! - `SP-F04`: Background AOT pre-prepare from non-Tokio OS threads via retained `tokio_handle` &
//!   empty-version `get_latest_by_app_id` disk pre-hydration
//! - `SP-F06`: `PreHashedFappBytes` single-pass verification, race-free concurrent
//!   `RemoteFappArchiveFetcherWithSha` + `RemoteFappAppHint`, and hardened `extract_fapp_cover_fast`
//!   / `extract_verified_fapp_cover_fast`

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use fabushi_harness::apps::{
    AppAuthorSpec, AppEntrypointsSpec, AppPlatform, AppTrustTier, FabushiAppInstaller,
    FabushiAppManifestV1, FappPackageBuilder, FappVerificationPolicy, InstallOptions,
    InteractiveAssetKind, InteractivePluginSpec, PackageError, PreHashedFappBytes,
    extract_fapp_cover_fast, extract_verified_fapp_cover_fast, generate_ed25519_keypair,
    inspect_and_verify_fapp, inspect_and_verify_fapp_prehashed, sha256_hex,
    unpack_trusted_cached_fapp_preverified,
};
use fabushi_harness::scenes::{
    LocalSceneRuntimeServer, MAX_MULTI_FILE_PROFILE_TOTAL_BYTES, RamFetchedFappArchive,
    RamStreamMountSpec, RamStreamedAsset, RemoteFappArchiveFetcherWithSha,
    RemoteFappMountRequest, RemoteStreamAssetFetcher, SceneDiskCache, SceneDiskCacheKey,
    SceneDprMode, SceneInteractionMode, ScenePosterCache, SceneRuntimeUrlOptions,
    profile_scene_html, profile_scene_html_with_assets, profile_verified_fapp_package,
};

fn build_heavy_multi_file_fapp(
    app_id: &str,
    slug: &str,
    cover_bytes: Option<&[u8]>,
) -> (Vec<u8>, FappVerificationPolicy, String) {
    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    let policy = FappVerificationPolicy::default().with_trusted_key("sp-m1-k1", vk);
    let mut m = FabushiAppManifestV1::default();
    m.id = app_id.to_string();
    m.slug = slug.to_string();
    m.name = format!("Multi-File Scene {slug}");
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
    m.interactive = Some(InteractivePluginSpec {
        asset_kind: InteractiveAssetKind::Scene3d,
        cover_asset: cover_bytes.map(|_| "assets/cover.jpg".into()),
        ..Default::default()
    });
    let mut b = FappPackageBuilder::new(m).expect("builder");
    // Tiny shell index.html (< 512 bytes) that loads heavy GPU logic from assets/index.js
    b.add_file(
        "ui/web/index.html",
        b"<!doctype html><html><head><title>Shell</title></head><body><div id='root'></div><script type='module' src='./assets/index.js'></script></body></html>".to_vec(),
    )
    .unwrap();
    let heavy_js = format!(
        concat!(
            "const r = new THREE.WebGLRenderer({{ preserveDrawingBuffer: true, antialias: true }});",
            "const c = new EffectComposer(r); const bp = new UnrealBloomPass();",
            "const rt = new THREE.WebGLRenderTarget(4096, 4096, {{ type: THREE.FloatType, depthTexture: new THREE.DepthTexture(4096, 4096) }});",
            "const hud = c2.getContext('2d'); const tex = new THREE.CanvasTexture(c2);",
            "r.setRenderTarget(rt); r.render(s, cam); r.setRenderTarget(rt2); r.render(s, cam);",
            "r.setRenderTarget(rt3); r.render(s, cam); r.copyTextureToTexture(rt.texture, rt2.texture);",
            "const ao = 'SSAO'; function traceViewRay(){{}} gl.finish(); {}"
        ),
        "new ShaderMaterial({fragmentShader:'void main(){}'});".repeat(26)
    );
    b.add_file("ui/web/assets/index.js", heavy_js.into_bytes())
        .unwrap();
    // Vendored three.module.min.js should be skipped by is_profileable_bundle_js_asset
    b.add_file(
        "ui/web/assets/three.module.min.js",
        b"export const REVISION = '180';".to_vec(),
    )
    .unwrap();
    if let Some(cov) = cover_bytes {
        b.add_file("assets/cover.jpg", cov.to_vec()).unwrap();
    }
    let raw = b.build_signed(&sk, "sp-m1-k1").expect("build_signed");
    let sha = sha256_hex(&raw);
    (raw, policy, sha)
}

#[tokio::test]
async fn sp_f03_multi_file_external_js_fapp_profiles_accurately_on_ram_installed_and_real_fleet() {
    let (raw, policy, _sha) =
        build_heavy_multi_file_fapp("io.fabushi.test.lantern-sim", "lantern-sim", None);
    let verified = inspect_and_verify_fapp(&raw, &policy).unwrap();

    // Naive index-only profile scores 4 (blind to external assets/index.js), while bundle profile >= 88!
    let index_only =
        profile_scene_html(std::str::from_utf8(&verified.files["ui/web/index.html"]).unwrap());
    assert!(index_only.gpu_load_score < 20);
    let bundle_prof = profile_verified_fapp_package(&verified);
    assert!(
        bundle_prof.gpu_load_score >= 88,
        "expected ultra-heavy multi-file bundle score >= 88, got {}",
        bundle_prof.gpu_load_score
    );

    let srv = LocalSceneRuntimeServer::start().await.unwrap();
    srv.set_prepared_cache_dir(None);
    let client = reqwest::Client::new();

    // 1. RAM-mounted path injects ultra-heavy AOT config (`staticDprCap: 0.88`, `shadowMapCap: 1024`)
    srv.mount_ram_fapp_bytes_with_policy(Some("io.fabushi.test.lantern-sim"), &raw, &policy)
        .unwrap();
    let ram_url = srv.fapp_entry_url_with_options(
        "io.fabushi.test.lantern-sim",
        SceneRuntimeUrlOptions {
            mode: SceneInteractionMode::Browse,
            autoplay_tour: true,
            muted: false,
            preload: false,
            dpr: SceneDprMode::Auto,
        },
    );
    let ram_html = client.get(&ram_url).send().await.unwrap().text().await.unwrap();
    let cfg_snippet = ram_html
        .find("__FABUSHI_SHIM_CFG__=")
        .map(|i| &ram_html[i..ram_html.len().min(i + 260)])
        .unwrap_or("<missing __FABUSHI_SHIM_CFG__>");
    assert!(
        ram_html.contains(r#""staticDprCap":0.88"#) && ram_html.contains(r#""shadowMapCap":1024"#),
        "RAM multi-file scene must inject ultra-heavy AOT governor config, got: {cfg_snippet}"
    );

    // 2. Installed path also profiles sibling `.js` files accurately!
    let tmp = TempDir::new().unwrap();
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let (raw_inst, policy_inst, _) =
        build_heavy_multi_file_fapp("io.fabushi.test.lantern-inst", "lantern-inst", None);
    installer
        .install_from_bytes(&raw_inst, &policy_inst, &InstallOptions::default())
        .unwrap();
    srv.set_fapp_host(installer, None);
    let inst_url = srv.fapp_entry_url_with_options(
        "io.fabushi.test.lantern-inst",
        SceneRuntimeUrlOptions {
            mode: SceneInteractionMode::Browse,
            autoplay_tour: true,
            muted: false,
            preload: false,
            dpr: SceneDprMode::Auto,
        },
    );
    let inst_html = client.get(&inst_url).send().await.unwrap().text().await.unwrap();
    assert!(
        inst_html.contains(r#""staticDprCap":0.88"#) && inst_html.contains(r#""shadowMapCap":1024"#),
        "Installed multi-file scene must inject ultra-heavy AOT governor config"
    );

    // 3. Real fleet verification against ALL 5 multi-file assets/market_plugins/*.fapp archives.
    let market_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/market_plugins");
    for (filename, min_score, expect_raw_webgl2, expect_canvas2d_upload) in [
        ("lanternfall.fapp", 85u8, false, false),
        ("first-light.fapp", 85u8, false, false),
        ("whopper-ad-recreation.fapp", 75u8, false, false),
        ("anime-impact-scene-sonnet.fapp", 35u8, true, true),
        ("voice-noise-music-video.fapp", 35u8, true, true),
    ] {
        let p = market_dir.join(filename);
        if !p.is_file() {
            continue;
        }
        let bytes = std::fs::read(&p).unwrap();
        let mut fleet_policy = FappVerificationPolicy::default().allow_self_signed_community(true);
        if let Some(sig_raw) = fabushi_harness::apps::extract_single_zip_entry_bounded(
            &bytes,
            "signature.ed25519",
            16 * 1024,
        ) && let Ok(env) =
            serde_json::from_slice::<fabushi_harness::apps::FappSignatureEnvelope>(&sig_raw)
            && let Ok(vk) = fabushi_harness::apps::verifying_key_from_hex(&env.public_key)
        {
            fleet_policy = fleet_policy.with_trusted_key(env.key_id, vk);
        }
        let pkg = inspect_and_verify_fapp(&bytes, &fleet_policy)
            .unwrap_or_else(|e| panic!("verify {filename}: {e}"));
        let prof = profile_verified_fapp_package(&pkg);
        assert!(
            prof.gpu_load_score >= min_score,
            "real fleet {filename} must score >= {min_score}, got {}",
            prof.gpu_load_score
        );
        if expect_raw_webgl2 {
            assert!(
                prof.uses_raw_webgl2,
                "real fleet {filename} must detect 2-arg getContext WebGL (`uses_raw_webgl2 == true`)"
            );
        }
        if expect_canvas2d_upload {
            assert!(
                prof.has_canvas2d_upload,
                "real fleet {filename} must detect Canvas2D upload (`has_canvas2d_upload == true`)"
            );
        }
        // Verify live served HTML from LocalSceneRuntimeServer embeds the exact same high score!
        let app_id = pkg.manifest.id.clone();
        srv.mount_ram_fapp_bytes_with_policy(Some(&app_id), &bytes, &fleet_policy)
            .unwrap();
        let url = srv.fapp_entry_url_with_options(
            &app_id,
            SceneRuntimeUrlOptions::default(),
        );
        let html = client.get(&url).send().await.unwrap().text().await.unwrap();
        let expected_needle = format!(r#""gpuLoadScore":{}"#, prof.gpu_load_score);
        assert!(
            html.contains(&expected_needle),
            "live served HTML for {filename} missing `{expected_needle}`"
        );
    }
}

#[tokio::test]
async fn sp_f04_off_tokio_os_thread_prewarm_and_empty_version_disk_neighbor_hydration() {
    let tmp = TempDir::new().unwrap();
    let disk_cache = SceneDiskCache::new(tmp.path().join("scenes_disk"), 32 * 1024 * 1024, 64);
    let prep_dir = tmp.path().join("scenes_prepared");

    let (raw0, policy0, sha0) =
        build_heavy_multi_file_fapp("io.fabushi.sp4.slide-0", "slide-0", None);
    let (raw1, policy1, sha1) =
        build_heavy_multi_file_fapp("io.fabushi.sp4.slide-1", "slide-1", None);
    let (raw2, policy2, sha2) =
        build_heavy_multi_file_fapp("io.fabushi.sp4.slide-2", "slide-2", None);

    // Pre-seed slide-2 into disk cache (simulating warm restart where version isn't passed to neighbor prewarm!)
    // Trust slide-2's signing key in the server verification policy (with distinct key ids so none overwrite).
    let mut combo_policy = FappVerificationPolicy::default().allow_self_signed_community(true);
    for (prefix, pol) in [("s0", &policy0), ("s1", &policy1), ("s2", &policy2)] {
        for (k, v) in &pol.trusted_public_keys {
            combo_policy
                .trusted_public_keys
                .insert(format!("{prefix}-{k}"), *v);
        }
    }
    // Also retain slide-2's exact key id (`sp-m1-k1`) so `inspect_and_verify_fapp` verifies slide-2 directly!
    for (k, v) in &policy2.trusted_public_keys {
        combo_policy.trusted_public_keys.insert(k.clone(), *v);
    }
    let prehashed2 = PreHashedFappBytes::from_vec(raw2.clone());
    assert_eq!(prehashed2.sha256(), sha2);
    disk_cache
        .put(
            SceneDiskCacheKey::new("io.fabushi.sp4.slide-2", "1.0.0", &sha2),
            raw2.clone(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // Verify get_latest_by_app_id succeeds with no version specified!
    let latest = disk_cache
        .get_latest_by_app_id("io.fabushi.sp4.slide-2".into(), None)
        .await
        .unwrap()
        .expect("get_latest_by_app_id hit");
    assert_eq!(latest.bytes, raw2);

    let srv = Arc::new(LocalSceneRuntimeServer::start().await.unwrap());
    srv.set_prepared_cache_dir(Some(prep_dir.clone()));
    srv.set_scene_disk_cache(Some(disk_cache));
    srv.set_ram_verification_policy(combo_policy.clone());

    // Mount slide-0 & slide-1 in RAM with AOT temporarily disabled so we prove the off-Tokio calls trigger AOT!
    srv.set_aot_preprepare_enabled(false);
    srv.mount_ram_fapp_bytes_with_policy(Some("io.fabushi.sp4.slide-0"), &raw0, &policy0)
        .unwrap();
    srv.mount_ram_fapp_bytes_with_policy(Some("io.fabushi.sp4.slide-1"), &raw1, &policy1)
        .unwrap();
    assert_eq!(sha0.len(), 64);
    assert_eq!(sha1.len(), 64);

    // Re-enable AOT and call set_feed_sequence + set_ram_pinned_apps + prewarm_bidirectional_window
    // from a PLAIN std::thread::spawn (guaranteed NO ambient Tokio runtime!)
    srv.set_aot_preprepare_enabled(true);
    let srv_thread = Arc::clone(&srv);
    std::thread::spawn(move || {
        assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "must execute outside any Tokio runtime thread"
        );
        srv_thread.set_feed_sequence(&[
            "io.fabushi.sp4.slide-0",
            "io.fabushi.sp4.slide-1",
            "io.fabushi.sp4.slide-2",
        ]);
        srv_thread.set_ram_pinned_apps(&["io.fabushi.sp4.slide-0", "io.fabushi.sp4.slide-1"]);
        srv_thread.prewarm_bidirectional_window("io.fabushi.sp4.slide-0", 1);
    })
    .join()
    .expect("off-Tokio prewarm thread panicked");

    srv.wait_for_aot_idle().await;
    assert!(
        srv.has_ram_mounted_app("io.fabushi.sp4.slide-2"),
        "empty-version disk neighbor hydration must verify and mount slide-2 into RAM"
    );

    // L2 `.fprep` files MUST exist on disk proving background AOT genuinely ran from the off-Tokio thread!
    let fprep_count = std::fs::read_dir(&prep_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("fprep"))
        .count();
    assert!(
        fprep_count >= 4,
        "off-Tokio AOT pre-prepare must persist preload=1 & preload=0 variants (got {fprep_count} .fprep files)"
    );

    let client = reqwest::Client::new();
    let resp = client
        .get(srv.fapp_entry_url("io.fabushi.sp4.slide-1", SceneInteractionMode::Browse, true))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn sp_f06_single_hash_race_free_concurrent_fetcher_and_hardened_fast_cover() {
    // 1. PreHashedFappBytes single-hash APIs
    let cover_jpg = b"\xFF\xD8\xFF\xE0FAKE_VERIFIED_COVER_JPG_BYTES";
    let (raw_a, policy_a, sha_a) = build_heavy_multi_file_fapp(
        "io.fabushi.sp6.alpha",
        "alpha",
        Some(cover_jpg),
    );
    let (raw_b, policy_b, sha_b) = build_heavy_multi_file_fapp(
        "io.fabushi.sp6.beta",
        "beta",
        Some(b"\x89PNG\r\n\x1A\nBETA"),
    );

    let prehashed_a = PreHashedFappBytes::from_vec(raw_a.clone());
    assert_eq!(prehashed_a.sha256(), sha_a);
    assert!(prehashed_a.matches_sha256_ct(&sha_a));
    assert!(!prehashed_a.matches_sha256_ct(&sha_b));

    let verified_a = inspect_and_verify_fapp_prehashed(&prehashed_a, &policy_a).unwrap();
    assert_eq!(verified_a.package_sha256, sha_a);
    let fast_unpacked = unpack_trusted_cached_fapp_preverified(&prehashed_a).unwrap();
    assert_eq!(fast_unpacked.package_sha256, sha_a);
    assert_eq!(fast_unpacked.manifest.id, "io.fabushi.sp6.alpha");

    // 2. Race-free concurrent RemoteFappArchiveFetcherWithSha + RemoteFappAppHint
    let srv = Arc::new(LocalSceneRuntimeServer::start().await.unwrap());
    srv.set_prepared_cache_dir(None);
    let tmp = TempDir::new().unwrap();
    let disk_cache = SceneDiskCache::new(tmp.path().join("cache"), 32 * 1024 * 1024, 32);
    srv.set_scene_disk_cache(Some(disk_cache));

    let raw_map = Arc::new(std::collections::HashMap::from([
        ("io.fabushi.sp6.alpha".to_string(), (raw_a.clone(), sha_a.clone())),
        ("io.fabushi.sp6.beta".to_string(), (raw_b.clone(), sha_b.clone())),
    ]));
    let sha_mismatches = Arc::new(AtomicUsize::new(0));
    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let raw_map_cl = Arc::clone(&raw_map);
    let sha_mismatches_cl = Arc::clone(&sha_mismatches);
    let fetch_calls_cl = Arc::clone(&fetch_calls);

    let fetcher: RemoteFappArchiveFetcherWithSha = Arc::new(move |app_id, _ver, expected_sha| {
        let map = Arc::clone(&raw_map_cl);
        let mismatches = Arc::clone(&sha_mismatches_cl);
        let calls = Arc::clone(&fetch_calls_cl);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let Some((bytes, real_sha)) = map.get(&app_id) else {
                return Ok(None);
            };
            if expected_sha.as_deref() != Some(real_sha.as_str()) {
                mismatches.fetch_add(1, Ordering::SeqCst);
                return Err(format!("expected_sha mismatch for {app_id}: got {expected_sha:?}"));
            }
            Ok(Some(RamFetchedFappArchive {
                bytes: bytes.clone(),
                sha256: Some(real_sha.clone()),
                etag: None,
            }))
        })
    });

    srv.set_remote_fapp_archive_fetcher_with_sha(Some(fetcher));
    srv.register_remote_fapp_hints(&[
        ("io.fabushi.sp6.alpha".into(), "1.0.0".into(), Some(sha_a.clone())),
        ("io.fabushi.sp6.beta".into(), "1.0.0".into(), Some(sha_b.clone())),
    ]);

    let mut req_a = RemoteFappMountRequest {
        app_id: "io.fabushi.sp6.alpha".into(),
        version: String::new(),
        slug: "alpha".into(),
        package_sha256: String::new(), // resolved from hint!
        file_count: Some(4),
        archive_size_bytes: Some(raw_a.len() as u64),
        manifest: None,
        interactive: None,
        category: None,
        verification_policy: policy_a.clone(),
        archive_fetcher: None,
        stream_fetcher: None,
        disk_cache: None,
    };
    let req_b = RemoteFappMountRequest {
        app_id: "io.fabushi.sp6.beta".into(),
        version: String::new(),
        slug: "beta".into(),
        package_sha256: String::new(), // resolved from hint!
        file_count: Some(4),
        archive_size_bytes: Some(raw_b.len() as u64),
        manifest: None,
        interactive: None,
        category: None,
        verification_policy: policy_b.clone(),
        archive_fetcher: None,
        stream_fetcher: None,
        disk_cache: None,
    };
    let (res_a, res_b) = tokio::join!(srv.hydrate_remote_fapp(req_a), srv.hydrate_remote_fapp(req_b));
    assert_eq!(res_a.expect("hydrate alpha").package_sha256, sha_a);
    assert_eq!(res_b.expect("hydrate beta").package_sha256, sha_b);
    assert_eq!(sha_mismatches.load(Ordering::SeqCst), 0, "zero cross-app SHA race mismatches");
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 2);

    // Fresh server with same disk cache hits warm single-hash disk cache with 0 network calls!
    let srv2 = LocalSceneRuntimeServer::start().await.unwrap();
    srv2.set_prepared_cache_dir(None);
    srv2.set_scene_disk_cache(Some(SceneDiskCache::new(
        tmp.path().join("cache"),
        32 * 1024 * 1024,
        32,
    )));
    // Wait briefly for writeback persistence to flush
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    req_a = RemoteFappMountRequest {
        app_id: "io.fabushi.sp6.alpha".into(),
        version: "1.0.0".into(),
        slug: "alpha".into(),
        package_sha256: sha_a.clone(),
        file_count: Some(4),
        archive_size_bytes: Some(raw_a.len() as u64),
        manifest: None,
        interactive: None,
        category: None,
        verification_policy: policy_a.clone(),
        archive_fetcher: None,
        stream_fetcher: None,
        disk_cache: None,
    };
    let warm_a = srv2.hydrate_remote_fapp(req_a).await.expect("warm disk hit");
    assert_eq!(warm_a.package_sha256, sha_a);

    // 3. Hardened single-entry fast cover extraction: valid, zip-slip, symlink, tampered cover, untrusted key!
    let fast_cov = extract_fapp_cover_fast(&raw_a, None).unwrap().expect("fast cover");
    assert_eq!(fast_cov, cover_jpg);

    let verified_cov = extract_verified_fapp_cover_fast(&raw_a, &policy_a, None)
        .unwrap()
        .expect("verified fast cover");
    assert_eq!(verified_cov, cover_jpg);

    // Rejects unsafe preferred_cover_rel fail-closed!
    assert!(matches!(
        extract_fapp_cover_fast(&raw_a, Some("../escape.jpg")),
        Err(PackageError::UnsafeArchiveEntry { .. })
    ));
    assert!(matches!(
        extract_verified_fapp_cover_fast(&raw_a, &policy_a, Some("../escape.jpg")),
        Err(PackageError::UnsafeArchiveEntry { .. })
    ));

    // Rejects untrusted key on verified extraction!
    let empty_policy = FappVerificationPolicy::default();
    assert!(extract_verified_fapp_cover_fast(&raw_a, &empty_policy, None).is_err());

    // Rejects Unix symlink cover entry!
    let mut cur = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let reg = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o644);
        let mut m = FabushiAppManifestV1::default();
        m.id = "io.fabushi.sp6.symlink".into();
        m.slug = "symlink".into();
        m.name = "Symlink".into();
        m.version = "1.0.0".into();
        m.author = AppAuthorSpec { name: "Test".into(), ..Default::default() };
        m.platforms = vec![AppPlatform::Desktop];
        m.interactive = Some(InteractivePluginSpec {
            cover_asset: Some("assets/cover.jpg".into()),
            ..Default::default()
        });
        zw.start_file("manifest.json", reg).unwrap();
        zw.write_all(&serde_json::to_vec(&m).unwrap()).unwrap();
        zw.add_symlink("assets/cover.jpg", "/etc/passwd", reg).unwrap();
        zw.finish().unwrap();
    }
    assert!(matches!(
        extract_fapp_cover_fast(&cur.into_inner(), None),
        Err(PackageError::UnsafeArchiveEntry { .. })
    ));

    // Rejects tampered cover bytes on verified extraction (even though signature is intact)!
    let verified_files = verified_a.files;
    let mut cur2 = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur2);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o644);
        for (rel, data) in &verified_files {
            zw.start_file(rel, opts).unwrap();
            if rel == "assets/cover.jpg" {
                zw.write_all(b"\xFF\xD8\xFF\xE0TAMPERED_COVER_BYTES").unwrap();
            } else {
                zw.write_all(data).unwrap();
            }
        }
        zw.finish().unwrap();
    }
    let tampered_zip = cur2.into_inner();
    assert!(matches!(
        extract_verified_fapp_cover_fast(&tampered_zip, &policy_a, None),
        Err(PackageError::IntegrityMismatch { .. })
    ));
}

#[tokio::test]
async fn sp_m1_warm_prepare_scene_html_and_cached_serve_latency_proof() {
    use fabushi_harness::scenes::{
        SceneHostBridgeConfig, SceneRuntimeCapability, prepare_scene_html_with_options,
    };
    use std::time::Instant;

    let heavy_html = format!(
        concat!(
            "<!doctype html><html><head><title>Warm Latency Scene</title>",
            r#"<script type="importmap">{{"imports":{{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js","three/addons/":"https://cdn.jsdelivr.net/npm/three@0.174.0/examples/jsm/"}}}}</script>"#,
            "</head><body><canvas id=\"c\"></canvas><script type=\"module\">",
            "const r = new THREE.WebGLRenderer({{ preserveDrawingBuffer: true, antialias: true }});",
            "const rt = new THREE.WebGLRenderTarget(2048, 2048, {{ type: THREE.FloatType }});",
            "{}</script></body></html>"
        ),
        "const m = new ShaderMaterial({fragmentShader:'void main(){gl_FragColor=vec4(1.0);}'});\n"
            .repeat(120)
    );
    let cfg = SceneHostBridgeConfig {
        scene_slug: "warm-latency-proof",
        events_url: "/s/0123456789abcdef0123456789abcdef/events",
        autoplay_tour: true,
        interaction_mode: SceneInteractionMode::Browse,
        tour_hint: None,
        is_playable_game: false,
        initial_muted: false,
        preload: false,
        dpr_mode: SceneDprMode::Auto,
        capability: SceneRuntimeCapability::Interactive3D,
    };
    let vendor_url = "/s/0123456789abcdef0123456789abcdef/vendor/three@0.180.0/three.module.js";

    // Warm up OnceLock JS templates + allocator
    for _ in 0..5 {
        let out = prepare_scene_html_with_options(&heavy_html, vendor_url, None, &cfg);
        assert!(out.contains("webgl-gov-v4-adaptive-120hz"));
    }

    // Measure 100 warm uncached prepare_scene_html_with_options calls (debug opt-level=0 vs release)
    let mut prep_us = Vec::with_capacity(100);
    for _ in 0..100 {
        let t0 = Instant::now();
        let out = prepare_scene_html_with_options(&heavy_html, vendor_url, None, &cfg);
        prep_us.push(t0.elapsed().as_micros());
        assert!(out.len() > heavy_html.len());
    }
    prep_us.sort_unstable();
    let prep_avg_us = prep_us.iter().sum::<u128>() / prep_us.len() as u128;
    let prep_p95_us = prep_us[94];
    eprintln!("WARM_PREPARE_HTML_US avg={prep_avg_us}us p95={prep_p95_us}us");
    let (max_prep_avg_us, max_prep_p95_us) = if cfg!(debug_assertions) {
        (10_000u128, 20_000u128)
    } else {
        (500u128, 1_000u128)
    };
    assert!(
        prep_avg_us < max_prep_avg_us && prep_p95_us < max_prep_p95_us,
        "warm prepare_scene_html_with_options too slow: avg={prep_avg_us}us p95={prep_p95_us}us"
    );

    // Measure 100 warm L1 prepared-cache HTTP serves via LocalSceneRuntimeServer (sub-millisecond!)
    let (raw, policy, _sha) =
        build_heavy_multi_file_fapp("io.fabushi.perf.warm-serve", "warm-serve", None);
    let srv = LocalSceneRuntimeServer::start().await.unwrap();
    srv.set_prepared_cache_dir(None);
    srv.mount_ram_fapp_bytes_with_policy(Some("io.fabushi.perf.warm-serve"), &raw, &policy)
        .unwrap();
    srv.wait_for_aot_idle().await;
    let client = reqwest::Client::new();
    let url = srv.fapp_entry_url_with_options(
        "io.fabushi.perf.warm-serve",
        SceneRuntimeUrlOptions::default(),
    );
    // Warm connection + L1 cache
    for _ in 0..5 {
        let r = client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let _ = r.bytes().await.unwrap();
    }
    let mut serve_us = Vec::with_capacity(100);
    for _ in 0..100 {
        let t0 = Instant::now();
        let r = client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let body = r.bytes().await.unwrap();
        serve_us.push(t0.elapsed().as_micros());
        assert!(!body.is_empty());
    }
    serve_us.sort_unstable();
    let serve_avg_us = serve_us.iter().sum::<u128>() / serve_us.len() as u128;
    let serve_p95_us = serve_us[94];
    eprintln!("WARM_L1_SERVE_HTML_US avg={serve_avg_us}us p95={serve_p95_us}us");
    assert!(
        serve_avg_us < 1_000 && serve_p95_us < 2_500,
        "warm L1 LocalSceneRuntimeServer serve too slow: avg={serve_avg_us}us p95={serve_p95_us}us"
    );
}

#[tokio::test]
async fn sp_f03_partial_ram_stream_never_poisons_l1_or_l2_cache_across_upgrade_and_restart() {
    let client = reqwest::Client::new();
    let count_fprep = |dir: &std::path::Path| -> usize {
        std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("fprep"))
            .count()
    };

    // Part A: Real `assets/market_plugins/lanternfall.fapp` partial stream -> full mount -> restart sharing L2 disk cache
    let lantern_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/market_plugins/lanternfall.fapp");
    if lantern_path.is_file() {
        let bytes = std::fs::read(&lantern_path).unwrap();
        let mut fleet_policy = FappVerificationPolicy::default().allow_self_signed_community(true);
        if let Some(sig_raw) = fabushi_harness::apps::extract_single_zip_entry_bounded(
            &bytes,
            "signature.ed25519",
            16 * 1024,
        ) && let Ok(env) =
            serde_json::from_slice::<fabushi_harness::apps::FappSignatureEnvelope>(&sig_raw)
            && let Ok(vk) = fabushi_harness::apps::verifying_key_from_hex(&env.public_key)
        {
            fleet_policy = fleet_policy.with_trusted_key(env.key_id, vk);
        }
        let pkg = inspect_and_verify_fapp(&bytes, &fleet_policy).unwrap();
        let true_prof = profile_verified_fapp_package(&pkg);
        assert!(
            true_prof.gpu_load_score >= 85,
            "lanternfall.fapp ground-truth score must be >= 85, got {}",
            true_prof.gpu_load_score
        );
        let app_id = pkg.manifest.id.clone();
        let entry_rel = pkg
            .manifest
            .entry
            .web_index
            .clone()
            .unwrap_or_else(|| "ui/web/index.html".to_string());
        let index_bytes = pkg.files.get(&entry_rel).unwrap().clone();

        let tmp = TempDir::new().unwrap();
        let prep_dir = tmp.path().join("scenes_prepared");
        let srv1 = LocalSceneRuntimeServer::start().await.unwrap();
        srv1.set_prepared_cache_dir(Some(prep_dir.clone()));

        // Step 1: Partial stream-only index mount (`asset_count() == 1`, `< 16 KiB`)
        srv1.mount_ram_stream_index(RamStreamMountSpec {
            app_id: app_id.clone(),
            version: pkg.manifest.version.clone(),
            slug: pkg.manifest.slug.clone(),
            package_sha256: pkg.package_sha256.clone(),
            entry_rel_path: entry_rel.clone(),
            html_bytes: index_bytes,
            html_sha256: None,
            manifest: Some(pkg.manifest.clone()),
            interactive: pkg.manifest.interactive.clone(),
            category: Some(pkg.manifest.category.clone()),
            remote_fetcher: None,
        })
        .unwrap();
        srv1.wait_for_aot_idle().await;
        let url1 = srv1.fapp_entry_url_with_options(&app_id, SceneRuntimeUrlOptions::default());
        let partial_html = client.get(&url1).send().await.unwrap().text().await.unwrap();
        assert!(
            !partial_html.contains(&format!(r#""gpuLoadScore":{}"#, true_prof.gpu_load_score)),
            "partial index-only mount should reflect index-only score before upgrade"
        );
        assert_eq!(
            count_fprep(&prep_dir),
            0,
            "partial stream-only mount MUST NOT write poisoned `.fprep` files to L2 disk cache!"
        );

        // Step 2: Full 201-file mount upgrade on the SAME server -> L1 MUST NOT serve poisoned partial HTML!
        srv1.mount_ram_fapp_bytes_with_policy(Some(&app_id), &bytes, &fleet_policy)
            .unwrap();
        srv1.wait_for_aot_idle().await;
        let full_html = client.get(&url1).send().await.unwrap().text().await.unwrap();
        let expected_score = format!(r#""gpuLoadScore":{}"#, true_prof.gpu_load_score);
        assert!(
            full_html.contains(&expected_score) && full_html.contains(r#""capShaderLoops":true"#),
            "full mount after partial mount MUST serve true score `{expected_score}` & capShaderLoops:true"
        );

        // Step 3: Fresh server restart sharing the SAME L2 `scenes_prepared` directory (FULL mount only)
        let srv2 = LocalSceneRuntimeServer::start().await.unwrap();
        srv2.set_prepared_cache_dir(Some(prep_dir.clone()));
        srv2.mount_ram_fapp_bytes_with_policy(Some(&app_id), &bytes, &fleet_policy)
            .unwrap();
        srv2.wait_for_aot_idle().await;
        let url2 = srv2.fapp_entry_url_with_options(&app_id, SceneRuntimeUrlOptions::default());
        let restart_html = client.get(&url2).send().await.unwrap().text().await.unwrap();
        assert!(
            restart_html.contains(&expected_score)
                && restart_html.contains(r#""capShaderLoops":true"#),
            "fresh server sharing L2 cache MUST serve true score `{expected_score}` & capShaderLoops:true"
        );
    }

    // Part B: In-place `try_bulk_upgrade_from_archive` upgrade on synthetic heavy multi-file `.fapp`
    {
        let (raw, policy, sha) =
            build_heavy_multi_file_fapp("io.fabushi.sp3.bulk-upgrade", "bulk-upgrade", None);
        let pkg = inspect_and_verify_fapp(&raw, &policy).unwrap();
        let true_score = profile_verified_fapp_package(&pkg).gpu_load_score;
        assert!(true_score >= 88);
        let index_bytes = pkg.files.get("ui/web/index.html").unwrap().clone();

        let tmp = TempDir::new().unwrap();
        let prep_dir = tmp.path().join("scenes_prepared_bulk");
        let srv = LocalSceneRuntimeServer::start().await.unwrap();
        srv.set_prepared_cache_dir(Some(prep_dir.clone()));
        srv.set_ram_verification_policy(policy.clone());
        let raw_arc = Arc::new(raw);
        let sha_arc = sha.clone();
        let fetcher: RemoteFappArchiveFetcherWithSha =
            Arc::new(move |_app_id, _ver, _exp_sha| {
                let b = Arc::clone(&raw_arc);
                let s = sha_arc.clone();
                Box::pin(async move {
                    Ok(Some(RamFetchedFappArchive {
                        bytes: (*b).clone(),
                        etag: Some("\"bulk-v1\"".into()),
                        sha256: Some(s),
                    }))
                })
            });
        srv.set_remote_fapp_archive_fetcher_with_sha(Some(fetcher));

        srv.mount_ram_stream_index(RamStreamMountSpec {
            app_id: "io.fabushi.sp3.bulk-upgrade".into(),
            version: "1.0.0".into(),
            slug: "bulk-upgrade".into(),
            package_sha256: sha,
            entry_rel_path: "ui/web/index.html".into(),
            html_bytes: index_bytes,
            html_sha256: None,
            manifest: Some(pkg.manifest.clone()),
            interactive: pkg.manifest.interactive.clone(),
            category: Some(pkg.manifest.category.clone()),
            remote_fetcher: None,
        })
        .unwrap();
        srv.wait_for_aot_idle().await;
        let entry_url = srv.fapp_entry_url_with_options(
            "io.fabushi.sp3.bulk-upgrade",
            SceneRuntimeUrlOptions::default(),
        );
        let before_html = client.get(&entry_url).send().await.unwrap().text().await.unwrap();
        assert!(before_html.contains(r#""capShaderLoops":false"#));
        assert_eq!(count_fprep(&prep_dir), 0);

        // Request sub-asset -> triggers in-place `try_bulk_upgrade_from_archive`!
        let sub_url = format!(
            "{}/s/{}/fapp/io.fabushi.sp3.bulk-upgrade/assets/index.js",
            srv.base_url(),
            srv.token()
        );
        let sub_resp = client.get(&sub_url).send().await.unwrap();
        assert_eq!(sub_resp.status(), StatusCode::OK);

        // Re-fetching entry HTML on the exact same server MUST now compute full score (not poisoned L1)!
        let after_html = client.get(&entry_url).send().await.unwrap().text().await.unwrap();
        let expected_score = format!(r#""gpuLoadScore":{true_score}"#);
        assert!(
            after_html.contains(&expected_score)
                && after_html.contains(r#""capShaderLoops":true"#)
                && after_html.contains(r#""staticDprCap":0.88"#),
            "in-place bulk upgrade MUST serve full score `{expected_score}` & capShaderLoops:true"
        );
    }

    // Part C: Single >8 MiB JS chunk strictly capped to MAX_MULTI_FILE_PROFILE_TOTAL_BYTES (Challenger 2 P2-1)
    {
        let mut oversized = vec![b' '; MAX_MULTI_FILE_PROFILE_TOTAL_BYTES + 2048];
        let tail_marker = b"new THREE.WebGLRenderer({ preserveDrawingBuffer: true }); gl.finish();";
        let start = MAX_MULTI_FILE_PROFILE_TOTAL_BYTES + 128;
        oversized[start..start + tail_marker.len()].copy_from_slice(tail_marker);
        let prof = profile_scene_html_with_assets(
            "<!doctype html><html><body><canvas></canvas></body></html>",
            [oversized.as_slice()],
        );
        assert!(
            !prof.uses_three_js && !prof.has_gl_finish,
            "profiler MUST slice single oversized first JS chunk strictly to 8 MiB budget"
        );
    }
}

#[tokio::test]
async fn sp_f03_iter5_explicit_archive_complete_and_partial_etag_no_store_on_real_lanternfall() {
    let lantern_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/market_plugins/lanternfall.fapp");
    assert!(
        lantern_path.is_file(),
        "real assets/market_plugins/lanternfall.fapp required for Iteration 5 SP-F03 regression test"
    );
    let raw_bytes = std::fs::read(&lantern_path).unwrap();
    let mut fleet_policy = FappVerificationPolicy::default().allow_self_signed_community(true);
    if let Some(sig_raw) = fabushi_harness::apps::extract_single_zip_entry_bounded(
        &raw_bytes,
        "signature.ed25519",
        16 * 1024,
    ) && let Ok(env) =
        serde_json::from_slice::<fabushi_harness::apps::FappSignatureEnvelope>(&sig_raw)
        && let Ok(vk) = fabushi_harness::apps::verifying_key_from_hex(&env.public_key)
    {
        fleet_policy = fleet_policy.with_trusted_key(env.key_id, vk);
    }
    let pkg = inspect_and_verify_fapp(&raw_bytes, &fleet_policy).unwrap();
    let true_prof = profile_verified_fapp_package(&pkg);
    assert_eq!(true_prof.gpu_load_score, 100);
    let expected_score = format!(r#""gpuLoadScore":{}"#, true_prof.gpu_load_score);
    let app_id = pkg.manifest.id.clone();
    let entry_rel = pkg
        .manifest
        .entry
        .web_index
        .clone()
        .unwrap_or_else(|| "ui/web/index.html".to_string());
    let cover_rel = pkg
        .manifest
        .interactive
        .as_ref()
        .and_then(|i| i.cover_asset.clone())
        .expect("lanternfall coverAsset");
    let index_bytes = pkg.files.get(&entry_rel).unwrap().clone();
    let cover_bytes = pkg.files.get(&cover_rel).unwrap().clone();
    let sub_js_rel = pkg
        .files
        .keys()
        .find(|k| k.ends_with(".js") && !k.contains("three."))
        .expect("lanternfall sibling js")
        .clone();
    let pkg_files = Arc::new(pkg.files.clone());

    let make_stream_fetcher = |files: Arc<std::collections::BTreeMap<String, Vec<u8>>>,
                               entry: String|
     -> RemoteStreamAssetFetcher {
        Arc::new(move |_app_id, _ver, rel| {
            let files = Arc::clone(&files);
            let entry = entry.clone();
            Box::pin(async move {
                let target = if rel.is_empty() { entry } else { rel };
                Ok(files.get(&target).map(|b| RamStreamedAsset {
                    bytes: b.clone(),
                    content_type: None,
                    sha256: None,
                }))
            })
        })
    };
    let count_fprep = |dir: &std::path::Path| -> usize {
        std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("fprep"))
            .count()
    };
    let client = reqwest::Client::new();

    // (a) Cold-launch `hydrate_remote_fapp` stream fallback with fresh `ScenePosterCache`
    // (automatically fetches `assets/cover.jpg`, bumping `asset_count()` 1 -> 2 with 0 `.js` files!)
    {
        let tmp = TempDir::new().unwrap();
        let prep_dir = tmp.path().join("prep_a");
        let poster_cache = ScenePosterCache::new_at(tmp.path().join("posters_a"), 8 * 1024 * 1024, 16 * 1024 * 1024);
        let srv1 = LocalSceneRuntimeServer::start().await.unwrap();
        srv1.set_prepared_cache_dir(Some(prep_dir.clone()));
        srv1.set_poster_cache(Some(Arc::clone(&poster_cache)));

        srv1.hydrate_remote_fapp(RemoteFappMountRequest {
            app_id: app_id.clone(),
            version: pkg.manifest.version.clone(),
            slug: pkg.manifest.slug.clone(),
            package_sha256: pkg.package_sha256.clone(),
            file_count: Some(pkg.files.len()),
            archive_size_bytes: Some(raw_bytes.len() as u64),
            manifest: Some(pkg.manifest.clone()),
            interactive: pkg.manifest.interactive.clone(),
            category: Some(pkg.manifest.category.clone()),
            verification_policy: fleet_policy.clone(),
            archive_fetcher: None,
            stream_fetcher: Some(make_stream_fetcher(Arc::clone(&pkg_files), entry_rel.clone())),
            disk_cache: None,
        })
        .await
        .unwrap();
        srv1.wait_for_aot_idle().await;
        assert!(
            poster_cache.has_ram(&ScenePosterCache::fapp_poster_key(&app_id, &pkg.manifest.version)),
            "cold-launch stream fallback must have fetched assets/cover.jpg (bumping asset_count to 2)"
        );

        let url_auto = srv1.fapp_entry_url_with_options(&app_id, SceneRuntimeUrlOptions::default());
        let resp_partial = client.get(&url_auto).send().await.unwrap();
        assert_eq!(resp_partial.status(), StatusCode::OK);
        let partial_etag = resp_partial
            .headers()
            .get(reqwest::header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let partial_cc = resp_partial
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let partial_html = resp_partial.text().await.unwrap();
        assert!(
            partial_etag.starts_with("\"fapp-html-partial-"),
            "partial HTML MUST emit distinct fapp-html-partial ETag, got {partial_etag}"
        );
        assert_eq!(partial_cc, "no-store", "partial HTML MUST send Cache-Control: no-store");
        assert!(!partial_html.contains(&expected_score));
        assert_eq!(count_fprep(&prep_dir), 0, "0 .fprep files written while partial");

        // Upgrade via `hydrate_remote_fapp` with full archive fetcher (proves hydrate_remote_fapp does NOT short-circuit partial mount!)
        let raw_arc = Arc::new(raw_bytes.clone());
        let sha_arc = pkg.package_sha256.clone();
        srv1.set_remote_fapp_archive_fetcher_with_sha(Some(Arc::new(move |_id, _ver, _sha| {
            let b = Arc::clone(&raw_arc);
            let s = sha_arc.clone();
            Box::pin(async move {
                Ok(Some(RamFetchedFappArchive {
                    bytes: (*b).clone(),
                    etag: None,
                    sha256: Some(s),
                }))
            })
        })));
        srv1.hydrate_remote_fapp(RemoteFappMountRequest {
            app_id: app_id.clone(),
            version: pkg.manifest.version.clone(),
            slug: pkg.manifest.slug.clone(),
            package_sha256: pkg.package_sha256.clone(),
            file_count: Some(pkg.files.len()),
            archive_size_bytes: Some(raw_bytes.len() as u64),
            manifest: Some(pkg.manifest.clone()),
            interactive: pkg.manifest.interactive.clone(),
            category: Some(pkg.manifest.category.clone()),
            verification_policy: fleet_policy.clone(),
            archive_fetcher: None,
            stream_fetcher: None,
            disk_cache: None,
        })
        .await
        .unwrap();
        srv1.wait_for_aot_idle().await;

        // Conditional If-None-Match with partial_etag MUST return 200 OK (NEVER 304) with gpuLoadScore: 100!
        let resp_full_auto = client
            .get(&url_auto)
            .header(reqwest::header::IF_NONE_MATCH, &partial_etag)
            .send()
            .await
            .unwrap();
        assert_eq!(resp_full_auto.status(), StatusCode::OK, "If-None-Match partial ETag after full upgrade MUST NOT return 304");
        let full_etag = resp_full_auto
            .headers()
            .get(reqwest::header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let full_cc = resp_full_auto
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let full_auto_html = resp_full_auto.text().await.unwrap();
        assert!(full_etag.starts_with("\"fapp-html-") && !full_etag.starts_with("\"fapp-html-partial-"));
        assert_ne!(full_etag, partial_etag);
        assert_eq!(full_cc, "private, max-age=60");
        assert!(
            full_auto_html.contains(&expected_score) && full_auto_html.contains(r#""capShaderLoops":true"#),
            "upgraded auto HTML must have {expected_score} & capShaderLoops:true"
        );

        // Turbo DPR check proves `bundle_profiles` was NEVER poisoned!
        let url_turbo = srv1.fapp_entry_url_with_options(
            &app_id,
            SceneRuntimeUrlOptions { dpr: SceneDprMode::Turbo, ..Default::default() },
        );
        let full_turbo_html = client.get(&url_turbo).send().await.unwrap().text().await.unwrap();
        assert!(
            full_turbo_html.contains(&expected_score) && full_turbo_html.contains(r#""staticDprCap":0.75"#),
            "upgraded turbo HTML must have unpoisoned {expected_score} & staticDprCap:0.75"
        );

        // Fresh server restart sharing the SAME L2 `.fprep` cache MUST serve gpuLoadScore: 100!
        let srv2 = LocalSceneRuntimeServer::start().await.unwrap();
        srv2.set_prepared_cache_dir(Some(prep_dir.clone()));
        srv2.mount_ram_fapp_bytes_with_policy(Some(&app_id), &raw_bytes, &fleet_policy).unwrap();
        srv2.wait_for_aot_idle().await;
        let restart_html = client
            .get(srv2.fapp_entry_url_with_options(&app_id, SceneRuntimeUrlOptions::default()))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            restart_html.contains(&expected_score) && restart_html.contains(r#""capShaderLoops":true"#),
            "fresh restart sharing L2 cache must serve unpoisoned {expected_score}"
        );
    }

    // (b) & (c1) `mount_ram_stream_index` + `GET /cover` (200 OK, asset_count == 2) -> `GET /` (0 .fprep, no-store)
    //     -> `mount_ram_fapp_bytes_with_policy` -> conditional `If-None-Match: <partial_etag>` returns 200 OK + restart = 100!
    {
        let tmp = TempDir::new().unwrap();
        let prep_dir = tmp.path().join("prep_b");
        let srv1 = LocalSceneRuntimeServer::start().await.unwrap();
        srv1.set_prepared_cache_dir(Some(prep_dir.clone()));
        srv1.set_poster_cache(Some(ScenePosterCache::new_at(
            tmp.path().join("posters_b"),
            8 * 1024 * 1024,
            16 * 1024 * 1024,
        )));

        srv1.mount_ram_stream_index(RamStreamMountSpec {
            app_id: app_id.clone(),
            version: pkg.manifest.version.clone(),
            slug: pkg.manifest.slug.clone(),
            package_sha256: pkg.package_sha256.clone(),
            entry_rel_path: entry_rel.clone(),
            html_bytes: index_bytes.clone(),
            html_sha256: None,
            manifest: Some(pkg.manifest.clone()),
            interactive: pkg.manifest.interactive.clone(),
            category: Some(pkg.manifest.category.clone()),
            remote_fetcher: Some(make_stream_fetcher(Arc::clone(&pkg_files), entry_rel.clone())),
        })
        .unwrap();

        let cover_resp = client.get(srv1.fapp_cover_url(&app_id)).send().await.unwrap();
        assert_eq!(cover_resp.status(), StatusCode::OK);
        assert_eq!(cover_resp.bytes().await.unwrap().as_ref(), cover_bytes.as_slice());

        let url1 = srv1.fapp_entry_url_with_options(&app_id, SceneRuntimeUrlOptions::default());
        let resp_partial = client.get(&url1).send().await.unwrap();
        let partial_etag = resp_partial.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
        assert_eq!(
            resp_partial.headers().get(reqwest::header::CACHE_CONTROL).unwrap().to_str().unwrap(),
            "no-store"
        );
        assert!(partial_etag.starts_with("\"fapp-html-partial-"));
        assert_eq!(count_fprep(&prep_dir), 0, "GET /cover + GET / on stream mount MUST write 0 .fprep files");

        srv1.mount_ram_fapp_bytes_with_policy(Some(&app_id), &raw_bytes, &fleet_policy).unwrap();
        srv1.wait_for_aot_idle().await;
        let resp_reval = client
            .get(&url1)
            .header(reqwest::header::IF_NONE_MATCH, &partial_etag)
            .send()
            .await
            .unwrap();
        assert_eq!(resp_reval.status(), StatusCode::OK);
        assert_eq!(
            resp_reval.headers().get(reqwest::header::CACHE_CONTROL).unwrap().to_str().unwrap(),
            "private, max-age=60"
        );
        let upgraded_etag = resp_reval.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
        assert_ne!(upgraded_etag, partial_etag);
        assert!(upgraded_etag.starts_with("\"fapp-html-") && !upgraded_etag.starts_with("\"fapp-html-partial-"));
        let upgraded_html = resp_reval.text().await.unwrap();
        assert!(upgraded_html.contains(&expected_score) && upgraded_html.contains(r#""capShaderLoops":true"#));

        let srv2 = LocalSceneRuntimeServer::start().await.unwrap();
        srv2.set_prepared_cache_dir(Some(prep_dir.clone()));
        srv2.mount_ram_fapp_bytes_with_policy(Some(&app_id), &raw_bytes, &fleet_policy).unwrap();
        srv2.wait_for_aot_idle().await;
        let restart_html = client
            .get(srv2.fapp_entry_url_with_options(&app_id, SceneRuntimeUrlOptions::default()))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(restart_html.contains(&expected_score));
    }

    // (c2) Conditional `If-None-Match: <partial_etag>` returns 200 OK (NEVER 304) with gpuLoadScore: 100
    //      after in-place `try_bulk_upgrade_from_archive` on real `lanternfall.fapp`!
    {
        let tmp = TempDir::new().unwrap();
        let prep_dir = tmp.path().join("prep_c2");
        let srv = LocalSceneRuntimeServer::start().await.unwrap();
        srv.set_prepared_cache_dir(Some(prep_dir.clone()));
        srv.set_ram_verification_policy(fleet_policy.clone());
        let raw_arc = Arc::new(raw_bytes.clone());
        let sha_arc = pkg.package_sha256.clone();
        srv.set_remote_fapp_archive_fetcher_with_sha(Some(Arc::new(move |_id, _ver, _sha| {
            let b = Arc::clone(&raw_arc);
            let s = sha_arc.clone();
            Box::pin(async move {
                Ok(Some(RamFetchedFappArchive {
                    bytes: (*b).clone(),
                    etag: None,
                    sha256: Some(s),
                }))
            })
        })));
        srv.mount_ram_stream_index(RamStreamMountSpec {
            app_id: app_id.clone(),
            version: pkg.manifest.version.clone(),
            slug: pkg.manifest.slug.clone(),
            package_sha256: pkg.package_sha256.clone(),
            entry_rel_path: entry_rel.clone(),
            html_bytes: index_bytes,
            html_sha256: None,
            manifest: Some(pkg.manifest.clone()),
            interactive: pkg.manifest.interactive.clone(),
            category: Some(pkg.manifest.category.clone()),
            remote_fetcher: None,
        })
        .unwrap();
        srv.wait_for_aot_idle().await;

        let url = srv.fapp_entry_url_with_options(&app_id, SceneRuntimeUrlOptions::default());
        let resp_before = client.get(&url).send().await.unwrap();
        let partial_etag = resp_before.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
        assert!(partial_etag.starts_with("\"fapp-html-partial-"));
        assert_eq!(
            resp_before.headers().get(reqwest::header::CACHE_CONTROL).unwrap().to_str().unwrap(),
            "no-store"
        );
        assert_eq!(count_fprep(&prep_dir), 0);

        // Trigger in-place `try_bulk_upgrade_from_archive` by requesting a sibling JS file!
        let sub_url = format!("{}/s/{}/fapp/{}/{}", srv.base_url(), srv.token(), app_id, sub_js_rel);
        assert_eq!(client.get(&sub_url).send().await.unwrap().status(), StatusCode::OK);

        // Conditional If-None-Match with partial_etag MUST return 200 OK (NEVER 304) with gpuLoadScore: 100!
        let resp_after = client
            .get(&url)
            .header(reqwest::header::IF_NONE_MATCH, &partial_etag)
            .send()
            .await
            .unwrap();
        assert_eq!(resp_after.status(), StatusCode::OK, "If-None-Match after try_bulk_upgrade_from_archive MUST return 200 OK");
        assert_eq!(
            resp_after.headers().get(reqwest::header::CACHE_CONTROL).unwrap().to_str().unwrap(),
            "private, max-age=60"
        );
        let after_etag = resp_after.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
        assert_ne!(after_etag, partial_etag);
        assert!(after_etag.starts_with("\"fapp-html-") && !after_etag.starts_with("\"fapp-html-partial-"));
        let after_html = resp_after.text().await.unwrap();
        assert!(
            after_html.contains(&expected_score) && after_html.contains(r#""capShaderLoops":true"#),
            "HTML after try_bulk_upgrade_from_archive must serve {expected_score} & capShaderLoops:true"
        );
    }
}
