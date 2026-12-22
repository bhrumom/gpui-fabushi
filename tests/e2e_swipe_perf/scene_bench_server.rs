//! Standalone benchmark loopback server compiled on-demand against `libfabushi_harness.rlib`.
//!
//! Mounts real signed `.fapp` packages from `assets/market_plugins/` into a live
//! `fabushi_harness::scenes::LocalSceneRuntimeServer` using the exact same verification,
//! RAM mount, URL generation, and AOT profiling pipeline as Desktop, prints a single-line
//! JSON manifest to stdout, and serves HTTP cleanly until stdin EOF or SIGTERM/SIGINT.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use fabushi_harness::apps::{
    CameraTourMode, FappVerificationPolicy, InteractiveAssetKind, inspect_and_verify_fapp,
    verifying_key_from_hex,
};
use fabushi_harness::scenes::{
    LocalSceneRuntimeServer, SceneDprMode, SceneInteractionMode, SceneRuntimeUrlOptions,
    WEBGL_GOVERNOR_CACHE_EPOCH, compute_aot_governor_config, profile_scene_html,
};
use serde_json::{Map, Value, json};

struct Args {
    catalog_path: PathBuf,
    plugins_dir: PathBuf,
    mode: String,
    slugs: Vec<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut catalog_path: Option<PathBuf> = None;
    let mut plugins_dir: Option<PathBuf> = None;
    let mut mode = "auto".to_string();
    let mut slugs: Vec<String> = Vec::new();

    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--catalog" => {
                let v = it.next().ok_or("--catalog requires a path")?;
                catalog_path = Some(PathBuf::from(v));
            }
            "--plugins-dir" => {
                let v = it.next().ok_or("--plugins-dir requires a path")?;
                plugins_dir = Some(PathBuf::from(v));
            }
            "--mode" => {
                mode = it.next().ok_or("--mode requires a value")?;
            }
            "--slugs" => {
                let raw = it.next().ok_or("--slugs requires comma-separated slugs")?;
                for s in raw.split(',') {
                    let t = s.trim();
                    if !t.is_empty() {
                        slugs.push(t.to_string());
                    }
                }
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let catalog_path =
        catalog_path.unwrap_or_else(|| PathBuf::from("assets/market_plugins/catalog.json"));
    let plugins_dir = plugins_dir.unwrap_or_else(|| PathBuf::from("assets/market_plugins"));
    Ok(Args {
        catalog_path,
        plugins_dir,
        mode,
        slugs,
    })
}

fn should_autoplay_tour(manifest: &fabushi_harness::apps::FabushiAppManifestV1) -> bool {
    if let Some(spec) = manifest.interactive.as_ref() {
        if let Some(tour) = spec.tour.as_ref() {
            return tour.supported
                && tour.auto_play_on_feed
                && tour.mode != CameraTourMode::None;
        }
        return matches!(
            spec.asset_kind,
            InteractiveAssetKind::Scene3d | InteractiveAssetKind::Animation2d
        );
    }
    false
}

fn initial_interaction_mode(
    manifest: &fabushi_harness::apps::FabushiAppManifestV1,
) -> SceneInteractionMode {
    if should_autoplay_tour(manifest) {
        SceneInteractionMode::Browse
    } else {
        SceneInteractionMode::Explore
    }
}

async fn async_main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let catalog_raw = fs::read_to_string(&args.catalog_path)?;
    let catalog: Value = serde_json::from_str(&catalog_raw)?;

    let signing_key_id = catalog
        .get("signingKeyId")
        .and_then(Value::as_str)
        .unwrap_or("fabushi-official-v1");
    let signing_pubkey_hex = catalog
        .get("signingPublicKeyHex")
        .and_then(Value::as_str)
        .ok_or("catalog.json missing signingPublicKeyHex")?;
    let verifying_key = verifying_key_from_hex(signing_pubkey_hex)
        .map_err(|e| format!("invalid signingPublicKeyHex: {e}"))?;

    let policy = FappVerificationPolicy::default()
        .with_trusted_key(signing_key_id, verifying_key)
        .allow_self_signed_community(true);

    let dpr_mode = SceneDprMode::parse_str(&args.mode);
    let srv = LocalSceneRuntimeServer::start()
        .await
        .map_err(|e| io::Error::other(e))?;
    // Disable persistent L2 disk cache so measurements always exercise the live compiled harness.
    srv.set_prepared_cache_dir(None);
    srv.set_ram_verification_policy(policy.clone());
    srv.set_active_dpr_mode(dpr_mode);

    // Drain broadcast bridge events so the channel never backs up.
    let mut events_rx = srv.subscribe_events();
    tokio::spawn(async move {
        loop {
            match events_rx.recv().await {
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let packages = catalog
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("catalog.json missing packages array")?;

    let mut by_slug: HashMap<String, &Value> = HashMap::with_capacity(packages.len());
    for pkg in packages {
        if let Some(slug) = pkg.get("slug").and_then(Value::as_str) {
            by_slug.insert(slug.to_string(), pkg);
        }
    }

    let target_slugs: Vec<String> = if args.slugs.is_empty() {
        packages
            .iter()
            .filter_map(|p| p.get("slug").and_then(Value::as_str).map(str::to_string))
            .collect()
    } else {
        args.slugs.clone()
    };

    let mut scenes_map = Map::new();
    let mut feed_ids: Vec<String> = Vec::with_capacity(target_slugs.len());

    for slug in &target_slugs {
        let pkg = by_slug
            .get(slug)
            .ok_or_else(|| format!("slug `{slug}` not found in catalog.json"))?;
        let app_id = pkg
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("slug `{slug}` missing id"))?;
        let file_name = pkg
            .get("file")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("slug `{slug}` missing file"))?;
        let featured_rank = pkg.get("featuredRank").and_then(Value::as_u64);
        let fapp_path = args.plugins_dir.join(file_name);
        let raw_bytes = fs::read(&fapp_path)
            .map_err(|e| format!("failed to read {}: {e}", fapp_path.display()))?;
        let fapp_size_bytes = raw_bytes.len();

        let verified = inspect_and_verify_fapp(&raw_bytes, &policy)
            .map_err(|e| format!("failed to verify `{slug}` ({file_name}): {e}"))?;
        let entry_rel = verified
            .manifest
            .entry
            .web_index
            .as_deref()
            .unwrap_or("ui/web/index.html");
        let entry_bytes = verified
            .files
            .get(entry_rel)
            .ok_or_else(|| format!("slug `{slug}` missing entry `{entry_rel}`"))?;
        let entry_html = String::from_utf8_lossy(entry_bytes);
        let aot_profile = profile_scene_html(&entry_html);
        let aot_config = compute_aot_governor_config(&aot_profile, dpr_mode.as_str());

        let autoplay_tour = should_autoplay_tour(&verified.manifest);
        let interaction_mode = initial_interaction_mode(&verified.manifest);

        srv.mount_ram_fapp_bytes_with_policy(Some(app_id), &raw_bytes, &policy)
            .map_err(|e| format!("failed to mount `{slug}` into LocalSceneRuntimeServer: {e}"))?;

        let url = srv.fapp_entry_url_with_options(
            app_id,
            SceneRuntimeUrlOptions {
                mode: interaction_mode,
                autoplay_tour,
                muted: true,
                preload: false,
                dpr: dpr_mode,
            },
        );
        let preload_url = srv.fapp_entry_url_with_options(
            app_id,
            SceneRuntimeUrlOptions {
                mode: interaction_mode,
                autoplay_tour,
                muted: true,
                preload: true,
                dpr: dpr_mode,
            },
        );

        feed_ids.push(app_id.to_string());
        scenes_map.insert(
            slug.clone(),
            json!({
                "slug": slug,
                "app_id": app_id,
                "file": file_name,
                "catalog_rank": featured_rank,
                "fapp_size_bytes": fapp_size_bytes,
                "package_sha256": verified.package_sha256,
                "interaction_mode": interaction_mode.as_str(),
                "autoplay_tour": autoplay_tour,
                "url": url,
                "preload_url": preload_url,
                "aot_gpu_load_score": aot_profile.gpu_load_score,
                "aot_profile": aot_profile,
                "aot_config": aot_config,
            }),
        );
    }

    let feed_refs: Vec<&str> = feed_ids.iter().map(String::as_str).collect();
    srv.set_feed_sequence(&feed_refs);
    srv.wait_for_aot_idle().await;

    let manifest = json!({
        "base_url": srv.base_url(),
        "token": srv.token(),
        "dpr_mode": dpr_mode.as_str(),
        "governor_cache_epoch": WEBGL_GOVERNOR_CACHE_EPOCH,
        "scenes": scenes_map,
    });

    {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        writeln!(handle, "{}", serde_json::to_string(&manifest)?)?;
        handle.flush()?;
    }

    // Block until parent closes stdin OR SIGTERM/SIGINT arrives.
    let (eof_tx, eof_rx) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let mut stdin = io::stdin();
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = eof_tx.send(());
    });

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = eof_rx => {}
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = eof_rx => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }

    drop(srv);
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async_main())
}
