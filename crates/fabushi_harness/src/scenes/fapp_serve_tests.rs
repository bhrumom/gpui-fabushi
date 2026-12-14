use std::borrow::Cow;
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::apps::installer::{FabushiAppInstaller, InstallOptions};
use crate::apps::interactive_spec::{
    CameraTourMode, CameraTourSpec, InteractiveAssetKind, InteractivePluginSpec,
};
use crate::apps::manifest::{
    AppAuthorSpec, AppEntrypointsSpec, AppPlatform, AppTrustTier, FabushiAppManifestV1,
};
use crate::apps::package::{FappPackageBuilder, FappVerificationPolicy, generate_ed25519_keypair};
use crate::scenes::{
    LocalSceneRuntimeServer, RamStreamMountSpec, SceneInteractionMode, SceneRuntimeUrlOptions,
};

#[test]
fn rewrites_root_ui_and_assets_paths_for_fapp_html() {
    let html = r#"<html><head><link href="/assets/icon.svg"><link href="/other/x.css"></head><body><script src="/ui/web/app.js"></script><img src='/assets/earth_texture.jpg'></body></html>"#;
    let out = rewrite_fapp_html_root_paths(html, "/s/tok/fapp/com.fabushi.global-dharma");
    assert!(out.contains(r#"href="/s/tok/fapp/com.fabushi.global-dharma/assets/icon.svg""#));
    assert!(out.contains(r#"src="/s/tok/fapp/com.fabushi.global-dharma/ui/web/app.js""#));
    assert!(out.contains(r#"src='/s/tok/fapp/com.fabushi.global-dharma/assets/earth_texture.jpg'"#));
    assert!(out.contains(r#"href="/other/x.css""#));
    assert!(matches!(
        rewrite_fapp_html_root_paths_cow("<html><body>plain</body></html>", "/s/tok/fapp/x"),
        Cow::Borrowed(_)
    ));
}

#[test]
fn builds_per_app_csp_with_worker_media_wasm_and_allow_hosts() {
    let mut manifest = FabushiAppManifestV1::default();
    manifest.network.allow_hosts = vec!["api.example.com".to_string(), "bad;host.evil".to_string()];
    manifest.network.allow_subdomains = true;
    let csp = build_fapp_loopback_csp(&manifest);
    assert!(csp.contains("worker-src 'self' blob: data:"));
    assert!(csp.contains("media-src 'self' blob: data:"));
    assert!(csp.contains("'wasm-unsafe-eval'"));
    assert!(csp.contains("'unsafe-inline'"));
    assert!(csp.contains("https://api.example.com"));
    assert!(csp.contains("https://*.api.example.com"));
    assert!(!csp.contains("bad;host.evil"));
}

#[test]
fn pure_ui_plugin_defaults_to_explore_and_no_autoplay_tour() {
    let manifest = FabushiAppManifestV1::default();
    assert_eq!(
        resolve_effective_fapp_playback(&manifest, None, None),
        (SceneInteractionMode::Explore, false)
    );
    assert_eq!(
        resolve_effective_fapp_playback(&manifest, Some("explore"), Some("1")),
        (SceneInteractionMode::Explore, false)
    );
    let mut scene_manifest = FabushiAppManifestV1::default();
    scene_manifest.interactive = Some(InteractivePluginSpec {
        asset_kind: InteractiveAssetKind::Scene3d,
        tour: Some(CameraTourSpec {
            supported: true,
            auto_play_on_feed: true,
            duration_secs: Some(100.0),
            loops: true,
            mode: CameraTourMode::DirectorApi,
            ..Default::default()
        }),
        ..Default::default()
    });
    assert_eq!(
        resolve_effective_fapp_playback(&scene_manifest, None, None),
        (SceneInteractionMode::Browse, true)
    );
    let hint = tour_hint_from_manifest(&scene_manifest).expect("tour hint");
    assert_eq!(hint.mode.as_deref(), Some("director_api"));
    assert_eq!(hint.duration_secs, Some(100.0));
}

#[tokio::test]
async fn loopback_fapp_serving_caches_html_assets_cover_and_dispatches_rpc() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("test-k1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());

    let mut manifest = FabushiAppManifestV1::default();
    manifest.id = "io.fabushi.test.dharma-ui".to_string();
    manifest.slug = "dharma-ui".to_string();
    manifest.name = "Dharma Test".to_string();
    manifest.version = "1.0.0".to_string();
    manifest.author = AppAuthorSpec {
        name: "Fabushi".to_string(),
        ..Default::default()
    };
    manifest.trust_tier = AppTrustTier::Verified;
    manifest.platforms = vec![AppPlatform::Desktop];
    manifest.entry = AppEntrypointsSpec {
        web_dir: Some("ui/web".to_string()),
        web_index: Some("ui/web/index.html".to_string()),
        ..Default::default()
    };
    manifest.interactive = Some(InteractivePluginSpec {
        cover_asset: Some("assets/cover.jpg".to_string()),
        ..Default::default()
    });

    let mut builder = FappPackageBuilder::new(manifest).unwrap();
    builder
        .add_file(
            "ui/web/index.html",
            br#"<!doctype html><html><head><link href="/assets/icon.svg"></head><body><script src="/ui/web/app.js"></script></body></html>"#
                .to_vec(),
        )
        .unwrap();
    builder
        .add_file("ui/web/app.js", b"console.log('dharma ready');".to_vec())
        .unwrap();
    builder
        .add_file("assets/icon.svg", b"<svg></svg>".to_vec())
        .unwrap();
    builder
        .add_file("assets/cover.jpg", b"\xFF\xD8\xFF\xE0TESTJPG".to_vec())
        .unwrap();
    let bytes = builder.build_signed(&sk, "test-k1").unwrap();
    installer
        .install_from_bytes(&bytes, &policy, &InstallOptions::default())
        .unwrap();

    let srv = LocalSceneRuntimeServer::start().await.unwrap();
    let client = reqwest::Client::new();
    let entry_url =
        srv.fapp_entry_url("io.fabushi.test.dharma-ui", SceneInteractionMode::Explore, false);

    assert_eq!(
        client.get(&entry_url).send().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    srv.set_fapp_host(Arc::clone(&installer), None);

    let resp = client.get(&entry_url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(etag.starts_with('"') && !etag.starts_with("W/"), "strong ETag required");
    assert!(
        resp.headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cc| cc.contains("max-age="))
    );
    let html = resp.text().await.unwrap();
    assert!(html.contains("window.__FABUSHI_ASSET_URL__"));
    assert!(html.contains("/fapp/io.fabushi.test.dharma-ui/ui/web/app.js"));
    // 304 on ETag hit
    let resp304 = client
        .get(&entry_url)
        .header(reqwest::header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp304.status(), StatusCode::NOT_MODIFIED);

    // Cover route serves cached cover image with immutable Cache-Control + strong ETag
    let cover_resp = client
        .get(srv.fapp_cover_url("io.fabushi.test.dharma-ui"))
        .send()
        .await
        .unwrap();
    assert_eq!(cover_resp.status(), StatusCode::OK);
    assert!(
        cover_resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cc| cc.contains("immutable"))
    );
    assert_eq!(cover_resp.bytes().await.unwrap().as_ref(), b"\xFF\xD8\xFF\xE0TESTJPG");

    let base_app = entry_url.split("/?").next().unwrap();
    let js_resp = client
        .get(format!("{base_app}/ui/web/app.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(js_resp.status(), StatusCode::OK);
    assert!(
        js_resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cc| cc.contains("immutable"))
    );
    assert!(js_resp.headers().get(reqwest::header::ETAG).is_some());
    assert_eq!(
        client
            .get(format!("{base_app}/app.js"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .get(format!("{base_app}/assets/icon.svg"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let rpc_url = base_app.replace("/fapp/", "/fapp-rpc/");
    let handler: FappRpcHandler = Arc::new(|app_id, req| {
        Box::pin(async move { json!({ "ok": true, "appId": app_id, "echo": req["method"] }) })
    });
    srv.set_fapp_host(installer, Some(handler));
    let ok_resp: Value = client
        .post(&rpc_url)
        .json(&json!({"method":"host.getCapabilities"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_resp["ok"], json!(true));
    assert_eq!(ok_resp["appId"], json!("io.fabushi.test.dharma-ui"));
}

#[tokio::test]
async fn cache_before_scan_skips_capability_scan_on_hit_and_offloads_large_html() {
    let srv = LocalSceneRuntimeServer::start().await.expect("start server");
    srv.set_aot_preprepare_enabled(false);
    let client = reqwest::Client::new();

    // Build a > 128 KiB HTML payload to exercise the `spawn_blocking` offload path AND cache-before-scan.
    let pad = "a".repeat(HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES + 16 * 1024);
    let large_html = format!(
        "<!doctype html><html><head></head><body><canvas></canvas><script>new OrbitControls();/*{pad}*/</script></body></html>"
    );
    srv.mount_ram_stream_index(RamStreamMountSpec {
        app_id: "io.fabushi.scene.large-cache-test".into(),
        version: "1.0.0".into(),
        slug: "large-cache-test".into(),
        package_sha256: String::new(),
        entry_rel_path: "ui/web/index.html".into(),
        html_bytes: large_html.into_bytes(),
        html_sha256: None,
        manifest: None,
        interactive: None,
        category: Some("entertainment".into()),
        remote_fetcher: None,
    })
    .expect("mount large ram html");

    let url = srv.fapp_entry_url_with_options(
        "io.fabushi.scene.large-cache-test",
        SceneRuntimeUrlOptions {
            mode: SceneInteractionMode::Browse,
            autoplay_tour: true,
            muted: true,
            preload: true,
            dpr: SceneDprMode::Auto,
        },
    );

    let app_id = "io.fabushi.scene.large-cache-test";
    test_html_prepare_counts().lock().remove(app_id);

    // 1st request: cache miss -> offloads to `spawn_blocking` and runs capability scan once.
    let r1 = client.get(&url).send().await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let etag1 = r1
        .headers()
        .get(reqwest::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let body1 = r1.text().await.unwrap();
    assert!(body1.contains(r#""capability":"interactive_3d""#));

    let after_first = test_html_prepare_counts()
        .lock()
        .get(app_id)
        .copied()
        .unwrap_or_default();
    assert_eq!(
        after_first,
        (1, 1),
        "first miss of >= 128 KiB HTML must run prepare once and offload once"
    );

    // 2nd & 3rd requests (full 200 cache hit + 304 conditional hit): MUST NOT re-scan or offload!
    let r2 = client.get(&url).send().await.unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.text().await.unwrap(), body1);

    let r3 = client
        .get(&url)
        .header(reqwest::header::IF_NONE_MATCH, &etag1)
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::NOT_MODIFIED);

    let after_hits = test_html_prepare_counts()
        .lock()
        .get(app_id)
        .copied()
        .unwrap_or_default();
    assert_eq!(
        after_hits,
        (1, 1),
        "cache hits must skip UTF-8 decode, capability scan, and spawn_blocking"
    );
}

#[tokio::test]
async fn persistent_l2_prepared_cache_hits_across_fresh_servers_and_invalidates_on_epoch() {
    let tmp = TempDir::new().unwrap();
    let cache_dir = tmp.path().join("scenes_prepared");
    let client = reqwest::Client::new();

    let pad = "b".repeat(HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES + 8 * 1024);
    let html_bytes = format!(
        concat!(
            "<!doctype html><html><head>",
            r#"<link href="/assets/icon.svg">"#,
            r#"<script type="importmap">{{"imports":{{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js"}}}}</script>"#,
            "</head><body><canvas></canvas>",
            r#"<script src="/ui/web/scene.js"></script><script>new OrbitControls();/*{pad}*/</script></body></html>"#
        ),
        pad = pad
    )
    .into_bytes();

    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("l2-k1", vk);
    let mut manifest = FabushiAppManifestV1::default();
    manifest.id = "io.fabushi.scene.l2-disk-test".to_string();
    manifest.slug = "l2-disk-test".to_string();
    manifest.name = "L2 Disk Cache Test".to_string();
    manifest.version = "1.0.0".to_string();
    manifest.author = AppAuthorSpec { name: "Fabushi".into(), ..Default::default() };
    manifest.trust_tier = AppTrustTier::Verified;
    manifest.platforms = vec![AppPlatform::Desktop];
    manifest.entry = AppEntrypointsSpec {
        web_dir: Some("ui/web".into()),
        web_index: Some("ui/web/index.html".into()),
        ..Default::default()
    };
    let mut builder = FappPackageBuilder::new(manifest).unwrap();
    builder.add_file("ui/web/index.html", html_bytes).unwrap();
    builder
        .add_file(
            "ui/web/scene.js",
            b"import * as THREE from 'https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js'; console.log(THREE);".to_vec(),
        )
        .unwrap();
    builder.add_file("assets/icon.svg", b"<svg></svg>".to_vec()).unwrap();
    let fapp_bytes = builder.build_signed(&sk, "l2-k1").unwrap();

    let app_id = "io.fabushi.scene.l2-disk-test";
    let opts = SceneRuntimeUrlOptions {
        mode: SceneInteractionMode::Browse,
        autoplay_tour: true,
        muted: false,
        preload: false,
        dpr: SceneDprMode::Auto,
    };

    // Server 1: cold miss compiles HTML & rewritten JS and persists atomically to L2 disk cache.
    let srv1 = LocalSceneRuntimeServer::start().await.unwrap();
    srv1.set_aot_preprepare_enabled(false);
    srv1.set_prepared_cache_dir(Some(cache_dir.clone()));
    srv1.mount_ram_fapp_bytes_with_policy(Some(app_id), &fapp_bytes, &policy)
        .unwrap();
    let tok1 = srv1.token().to_string();

    test_html_prepare_counts().lock().remove(app_id);
    let url1 = srv1.fapp_entry_url_with_options(app_id, opts);
    let r1 = client.get(&url1).send().await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let etag1 = r1.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
    let html1 = r1.text().await.unwrap();
    assert!(html1.contains(&format!("/s/{tok1}/fapp/{app_id}/assets/icon.svg")));
    assert!(html1.contains(&format!("/s/{tok1}/vendor/three@0.180.0/three.module.js")));
    assert!(html1.contains(&format!("/s/{tok1}/events")));
    assert!(!html1.contains(PREPARED_TOKEN_PLACEHOLDER));
    assert_eq!(
        test_html_prepare_counts().lock().get(app_id).copied().unwrap_or_default(),
        (1, 1)
    );

    let js1_url = format!("{}/s/{tok1}/fapp/{app_id}/ui/web/scene.js", srv1.base_url());
    let js1 = client.get(&js1_url).send().await.unwrap();
    assert_eq!(js1.status(), StatusCode::OK);
    assert_eq!(
        js1.headers().get(reqwest::header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some(IMMUTABLE_ASSET_CACHE_CONTROL)
    );
    let js1_body = js1.text().await.unwrap();
    assert!(js1_body.contains(&format!("/s/{tok1}/vendor/three@0.180.0/three.module.js")));
    srv1.wait_for_aot_idle().await;
    drop(srv1);

    // Verify atomic .fprep files exist with zero leftover .tmp- files.
    let disk_entries: Vec<_> = std::fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(
        disk_entries.iter().any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("fprep")),
        "expected persisted .fprep entries on disk"
    );
    assert!(
        disk_entries.iter().all(|e| !e.file_name().to_string_lossy().contains(".tmp-")),
        "zero leftover temp files allowed"
    );

    // Server 2 (fresh restart with DIFFERENT 128-bit CSPRNG token): MUST hit L2 disk with ZERO HTML scanning!
    let srv2 = LocalSceneRuntimeServer::start().await.unwrap();
    srv2.set_aot_preprepare_enabled(false);
    srv2.set_prepared_cache_dir(Some(cache_dir.clone()));
    srv2.mount_ram_fapp_bytes_with_policy(Some(app_id), &fapp_bytes, &policy)
        .unwrap();
    let tok2 = srv2.token().to_string();
    assert_ne!(tok1, tok2, "fresh server must generate fresh 128-bit token");

    test_html_prepare_counts().lock().remove(app_id);
    let url2 = srv2.fapp_entry_url_with_options(app_id, opts);
    let r2 = client.get(&url2).send().await.unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let html2 = r2.text().await.unwrap();
    assert_eq!(
        test_html_prepare_counts().lock().get(app_id).copied().unwrap_or_default(),
        (0, 0),
        "cold restart L2 hit MUST skip UTF-8 decode, capability scan, and HTML rewrite completely"
    );
    assert!(html2.contains(&format!("/s/{tok2}/fapp/{app_id}/assets/icon.svg")));
    assert!(html2.contains(&format!("/s/{tok2}/vendor/three@0.180.0/three.module.js")));
    assert!(html2.contains(&format!("/s/{tok2}/events")));
    assert!(!html2.contains(&tok1), "stale session token from srv1 must never leak");
    assert!(!html2.contains(PREPARED_TOKEN_PLACEHOLDER));

    let js2_url = format!("{}/s/{tok2}/fapp/{app_id}/ui/web/scene.js", srv2.base_url());
    let js2 = client.get(&js2_url).send().await.unwrap();
    assert_eq!(js2.status(), StatusCode::OK);
    let js2_etag = js2.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
    let js2_body = js2.text().await.unwrap();
    assert!(js2_body.contains(&format!("/s/{tok2}/vendor/three@0.180.0/three.module.js")));
    assert!(!js2_body.contains(&tok1));
    assert_eq!(
        client
            .get(&js2_url)
            .header(reqwest::header::IF_NONE_MATCH, &js2_etag)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );

    // Cache epoch bump MUST invalidate both L1 RAM and L2 Disk automatically!
    srv2.set_prepared_cache_epoch("fprep-upgraded:webgl-gov-v99");
    let r3 = client.get(&url2).send().await.unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    let etag3 = r3.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap().to_string();
    assert_ne!(etag1, etag3, "upgraded epoch must emit distinct strong ETag");
    assert_eq!(
        test_html_prepare_counts().lock().get(app_id).copied().unwrap_or_default(),
        (1, 1),
        "epoch bump must force fresh HTML prepare"
    );
}

#[tokio::test]
async fn proactive_background_aot_preprepare_warms_l1_and_l2_before_first_http_request() {
    let tmp = TempDir::new().unwrap();
    let cache_dir = tmp.path().join("scenes_prepared");
    let client = reqwest::Client::new();

    let srv = LocalSceneRuntimeServer::start().await.unwrap();
    srv.set_prepared_cache_dir(Some(cache_dir.clone()));
    srv.set_active_dpr_mode(SceneDprMode::Extreme);

    let app_id = "io.fabushi.scene.aot-warmup-test";
    test_html_prepare_counts().lock().remove(app_id);

    let pad = "c".repeat(HTML_PREPARE_OFFLOAD_THRESHOLD_BYTES + 4096);
    let html = format!(
        "<!doctype html><html><head></head><body><canvas></canvas><script>new OrbitControls();/*{pad}*/</script></body></html>"
    );
    srv.mount_ram_stream_index(RamStreamMountSpec {
        app_id: app_id.into(),
        version: "1.0.0".into(),
        slug: "aot-warmup-test".into(),
        package_sha256: String::new(),
        entry_rel_path: "ui/web/index.html".into(),
        html_bytes: html.into_bytes(),
        html_sha256: None,
        manifest: None,
        interactive: Some(InteractivePluginSpec {
            asset_kind: InteractiveAssetKind::Scene3d,
            ..Default::default()
        }),
        category: Some("entertainment".into()),
        remote_fetcher: None,
    })
    .unwrap();

    // Wait for proactive background AOT pre-prepare (both preload=1 and preload=0) to complete.
    srv.wait_for_aot_idle().await;
    let warmed = test_html_prepare_counts().lock().get(app_id).copied().unwrap_or_default();
    assert!(
        warmed.0 >= 2,
        "proactive background AOT must pre-prepare preload=1 and preload=0 variants (got {warmed:?})"
    );

    // Reset counter: WebView HTTP GETs MUST achieve 100% L1 RAM hits with ZERO prepares!
    test_html_prepare_counts().lock().remove(app_id);
    for (preload, muted) in [(true, true), (false, false)] {
        let url = srv.fapp_entry_url_with_options(
            app_id,
            SceneRuntimeUrlOptions {
                mode: SceneInteractionMode::Browse,
                autoplay_tour: true,
                muted,
                preload,
                dpr: SceneDprMode::Extreme,
            },
        );
        let resp = client.get(&url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.text().await.unwrap();
        assert!(body.contains(r#""dprMode":"extreme""#));
    }
    assert_eq!(
        test_html_prepare_counts().lock().get(app_id).copied().unwrap_or_default(),
        (0, 0),
        "first WebView navigation after mount MUST hit L1 RAM cache with zero HTML rewriting"
    );
    let fprep_count = std::fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("fprep"))
        .count();
    assert!(
        fprep_count >= 2,
        "proactive background AOT must persist both preload=1 and preload=0 variants to L2 disk (got {fprep_count})"
    );
}

#[tokio::test]
async fn dpr_extreme_aot_profile_injection_singleflight_and_bridge_event_backcompat() {
    let srv = LocalSceneRuntimeServer::start().await.unwrap();
    let client = reqwest::Client::new();

    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("w-k1", vk);
    let mut manifest = FabushiAppManifestV1::default();
    manifest.id = "io.fabushi.scene.aot-profile-demo".into();
    manifest.slug = "aot-profile-demo".into();
    manifest.name = "AOT Profile Demo".into();
    manifest.version = "1.0.0".into();
    manifest.author = AppAuthorSpec { name: "Fabushi".into(), ..Default::default() };
    manifest.trust_tier = AppTrustTier::Verified;
    manifest.platforms = vec![AppPlatform::Desktop];
    manifest.entry = AppEntrypointsSpec {
        web_dir: Some("ui/web".into()),
        web_index: Some("ui/web/index.html".into()),
        ..Default::default()
    };
    let mut builder = FappPackageBuilder::new(manifest).unwrap();
    builder
        .add_file(
            "ui/web/index.html",
            br#"<!doctype html><html><head></head><body><canvas></canvas><script>
                const r = new THREE.WebGLRenderer({ preserveDrawingBuffer: true, antialias: true });
                r.shadowMap.enabled = true; const dr = new G1(4096, 4096, { depthTexture: new Go(4096, 4096) });
                const t = THREE.FloatType; const bloom = 1; function traceViewRay(){} gl.finish();
            </script></body></html>"#
                .to_vec(),
        )
        .unwrap();
    let fapp_bytes = builder.build_signed(&sk, "w-k1").unwrap();
    srv.mount_ram_fapp_bytes_with_policy(
        Some("io.fabushi.scene.aot-profile-demo"),
        &fapp_bytes,
        &policy,
    )
    .unwrap();

    // 1. `?dpr=extreme` on Heavy (55..=87) injects static AOT profile (DPR 0.72, shadow 512, finishToFlush: true).
    let extreme_url = format!(
        "{}/s/{}/fapp/io.fabushi.scene.aot-profile-demo/?dpr=extreme",
        srv.base_url(),
        srv.token()
    );
    let html = client.get(&extreme_url).send().await.unwrap().text().await.unwrap();
    assert!(html.contains(r#""dprMode":"extreme""#));
    assert!(html.contains(r#""staticDprCap":0.72"#));
    assert!(html.contains(r#""shadowMapCap":512"#));
    assert!(html.contains(r#""finishToFlush":true"#));
    assert_eq!(srv.active_dpr_mode(), SceneDprMode::Extreme);

    // 2. SceneBridgeEvent backwards-compatible deserialization (missing vs present governor fields).
    let legacy: crate::scenes::SceneBridgeEvent =
        serde_json::from_str(r#"{"slug":"demo","kind":"ready","detail":"live"}"#).unwrap();
    assert_eq!(legacy.frame_ms, None);
    assert_eq!(legacy.drs_scale, None);
    assert_eq!(legacy.governor_active, None);
    let gov: crate::scenes::SceneBridgeEvent = serde_json::from_str(
        r#"{"slug":"demo","kind":"tour_state_changed","detail":"playing","frame_ms":14.2,"drs_scale":1.0,"governor_active":true}"#,
    )
    .unwrap();
    assert_eq!(gov.frame_ms, Some(14.2));
    assert_eq!(gov.drs_scale, Some(1.0));
    assert_eq!(gov.governor_active, Some(true));
}

#[tokio::test]
async fn live_navigation_prewarms_bidirectional_neighbors_and_preseeds_poster_cache_ram() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("bi-k1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let poster_cache =
        crate::scenes::ScenePosterCache::new_at(tmp.path().join("posters"), 4 * 1024 * 1024, 8 * 1024 * 1024);

    let ids = [
        "io.fabushi.feed.slide-0",
        "io.fabushi.feed.slide-1",
        "io.fabushi.feed.slide-2",
        "io.fabushi.feed.slide-3",
        "io.fabushi.feed.slide-4",
    ];
    for (idx, &aid) in ids.iter().enumerate() {
        let mut manifest = FabushiAppManifestV1::default();
        manifest.id = aid.to_string();
        manifest.slug = format!("slide-{idx}");
        manifest.name = format!("Slide {idx}");
        manifest.version = "1.0.0".to_string();
        manifest.author = AppAuthorSpec { name: "Fabushi".into(), ..Default::default() };
        manifest.trust_tier = AppTrustTier::Verified;
        manifest.platforms = vec![AppPlatform::Desktop];
        manifest.entry = AppEntrypointsSpec {
            web_dir: Some("ui/web".into()),
            web_index: Some("ui/web/index.html".into()),
            ..Default::default()
        };
        manifest.interactive = Some(InteractivePluginSpec {
            asset_kind: InteractiveAssetKind::Scene3d,
            cover_asset: Some("assets/cover.jpg".into()),
            ..Default::default()
        });
        let mut builder = FappPackageBuilder::new(manifest).unwrap();
        builder
            .add_file(
                "ui/web/index.html",
                format!("<!doctype html><html><body><canvas></canvas><script>const SLIDE={idx};</script></body></html>")
                    .into_bytes(),
            )
            .unwrap();
        builder
            .add_file("assets/cover.jpg", format!("COVER_BYTES_{idx}").into_bytes())
            .unwrap();
        let pkg = builder.build_signed(&sk, "bi-k1").unwrap();
        installer
            .install_from_bytes(&pkg, &policy, &InstallOptions::default())
            .unwrap();
    }

    let srv = LocalSceneRuntimeServer::start().await.unwrap();
    srv.set_poster_cache(Some(Arc::clone(&poster_cache)));
    srv.set_fapp_host(Arc::clone(&installer), None);
    srv.set_feed_sequence(&ids);

    let client = reqwest::Client::new();
    // Navigate to N = 1 (`slide-1`, `preload=0`): must prewarm bidirectional neighbors `[0, 2, 3]`!
    let nav_url = srv.fapp_entry_url("io.fabushi.feed.slide-1", SceneInteractionMode::Browse, true);
    assert_eq!(client.get(&nav_url).send().await.unwrap().status(), StatusCode::OK);
    srv.wait_for_aot_idle().await;

    // Neighbors N-1 (0), N+1 (2), N+2 (3) MUST have pre-seeded RAM posters AND L1 AOT HTML!
    for neighbor_idx in [0usize, 2, 3] {
        let aid = ids[neighbor_idx];
        let key = crate::scenes::ScenePosterCache::fapp_poster_key(aid, "1.0.0");
        assert_eq!(
            poster_cache.get_ram(&key).expect("RAM poster seeded").as_slice(),
            format!("COVER_BYTES_{neighbor_idx}").as_bytes(),
        );
        test_html_prepare_counts().lock().remove(aid);
        let u = srv.fapp_entry_url_with_options(
            aid,
            SceneRuntimeUrlOptions {
                mode: SceneInteractionMode::Browse,
                autoplay_tour: true,
                muted: true,
                preload: true,
                dpr: SceneDprMode::Auto,
            },
        );
        assert_eq!(client.get(&u).send().await.unwrap().status(), StatusCode::OK);
        assert_eq!(
            test_html_prepare_counts().lock().get(aid).copied().unwrap_or_default(),
            (0, 0),
            "bidirectional neighbor {aid} MUST hit pre-warmed L1 RAM HTML cache"
        );
    }
    assert!(
        !poster_cache.has_ram(&crate::scenes::ScenePosterCache::fapp_poster_key(ids[4], "1.0.0")),
        "slide-4 outside [N-1, N, N+1, N+2] window should remain cold"
    );
}
