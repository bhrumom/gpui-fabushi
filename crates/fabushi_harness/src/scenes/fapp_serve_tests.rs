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
