use std::cmp::Ordering;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_telegram_desktop::app::{
    compare_semver, is_newer_version, parse_github_release_json, parse_release_manifest,
    AvailableUpdateInfo, DesktopUpdateState, DesktopUpdater, UpdaterNetworkOptions,
    CURRENT_APP_VERSION,
};
use gpui_telegram_desktop::views::boxes::AboutBox;
use gpui_telegram_desktop::views::settings::sections::SettingsAdvancedSections;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn create_mock_app_bundle(root: &Path, version: &str) -> std::path::PathBuf {
    let app = root.join("Fabushi.app");
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    fs::create_dir_all(&macos).unwrap();
    fs::create_dir_all(&resources).unwrap();

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Fabushi</string>
    <key>CFBundleDisplayName</key>
    <string>Fabushi</string>
    <key>CFBundleIdentifier</key>
    <string>com.ombhrum.fabushi</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>CFBundleExecutable</key>
    <string>gpui_telegram_desktop</string>
</dict>
</plist>
"#
    );
    fs::write(contents.join("Info.plist"), plist).unwrap();

    let exe = macos.join("gpui_telegram_desktop");
    let exe_script = format!("#!/bin/sh\necho \"Fabushi Desktop v{version}\"\n");
    fs::write(&exe, exe_script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    app
}

fn sha256_hex(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    let digest = Sha256::digest(&bytes);
    format!("{:x}", digest)
}

fn create_mock_app_zip(root: &Path, version: &str) -> (std::path::PathBuf, Vec<u8>, String) {
    let build_dir = root.join(format!("build_v{}", version.replace('.', "_")));
    let upgraded_app = create_mock_app_bundle(&build_dir, version);
    let zip_path = root.join(format!("Fabushi-{version}-macos-arm64.zip"));
    let zip_ok = if Path::new("/usr/bin/ditto").exists() {
        Command::new("/usr/bin/ditto")
            .args([
                "-c",
                "-k",
                "--sequesterRsrc",
                "--keepParent",
                &upgraded_app.to_string_lossy(),
                &zip_path.to_string_lossy(),
            ])
            .status()
            .unwrap()
            .success()
    } else {
        Command::new("zip")
            .current_dir(&build_dir)
            .args(["-qr", &zip_path.to_string_lossy(), "Fabushi.app"])
            .status()
            .unwrap()
            .success()
    };
    assert!(zip_ok, "archive creation for e2e test must succeed");
    let bytes = fs::read(&zip_path).unwrap();
    let sha = sha256_hex(&zip_path);
    (zip_path, bytes, sha)
}

async fn read_http_request_head(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 512];
    loop {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 8192 {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn extract_range_start(req: &str) -> Option<usize> {
    for line in req.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("range:") {
            let trimmed = rest.trim();
            if let Some(bytes_part) = trimmed.strip_prefix("bytes=") {
                if let Some((start_s, _)) = bytes_part.split_once('-') {
                    return start_s.trim().parse::<usize>().ok();
                }
            }
        }
    }
    None
}

#[test]
fn test_semver_comparison_and_prerelease_rules() {
    assert_eq!(compare_semver("1.2.1", "1.2.0"), Ordering::Greater);
    assert_eq!(compare_semver("v1.3.0", "1.2.9"), Ordering::Greater);
    assert_eq!(
        compare_semver("macos-main-v1.2.78", "1.2.77"),
        Ordering::Greater
    );
    assert_eq!(compare_semver("1.2.0", "1.2.0-beta.1"), Ordering::Greater);
    assert_eq!(compare_semver("1.2.0", "v1.2.0"), Ordering::Equal);

    assert!(is_newer_version("1.2.0", "1.2.1"));
    assert!(is_newer_version("1.2.0-rc.1", "1.2.0"));
    assert!(is_newer_version("1.2.0", "v2.0.0"));
    assert!(!is_newer_version("1.2.0", "1.2.0"));
    assert!(!is_newer_version("1.2.0", "1.1.9"));
    assert!(!is_newer_version("1.2.0", "1.2.0-beta.2"));
    assert!(!is_newer_version("1.2.0", ""));
}

#[test]
fn test_parse_manifest_and_github_release_fallback_json() {
    let manifest_json = r#"{
        "version": "1.3.0",
        "tag_name": "v1.3.0",
        "release_notes": "Auto-update support",
        "platforms": {
            "darwin-arm64": {
                "zip_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v1.3.0/Fabushi-1.3.0-macos-arm64.zip",
                "zip_sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "zip_size": 12345678,
                "dmg_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v1.3.0/Fabushi-1.3.0-macos-arm64.dmg",
                "pkg_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v1.3.0/Fabushi-1.3.0-macos-arm64.pkg"
            },
            "darwin-x86_64": {
                "zip_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v1.3.0/Fabushi-1.3.0-macos-x86_64.zip",
                "zip_sha256": "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
                "zip_size": 12345678
            }
        }
    }"#;
    let parsed = parse_release_manifest(manifest_json).expect("manifest should parse");
    assert_eq!(parsed.version, "1.3.0");
    assert!(parsed.asset_url.contains("Fabushi-1.3.0-macos-"));
    assert!(parsed.sha256.as_ref().is_some_and(|h| h.len() == 64));

    let gh_json = r#"{
        "tag_name": "v1.4.0",
        "name": "Fabushi v1.4.0",
        "body": "Release notes body",
        "assets": [
            {
                "name": "gpui_telegram-v1.4.0-linux-x86_64.tar.gz",
                "browser_download_url": "https://example.com/linux.tar.gz",
                "size": 100
            },
            {
                "name": "Fabushi-1.4.0-macos-arm64.dmg",
                "browser_download_url": "https://example.com/Fabushi-1.4.0-macos-arm64.dmg",
                "size": 200
            },
            {
                "name": "Fabushi-1.4.0-macos-arm64.pkg",
                "browser_download_url": "https://example.com/Fabushi-1.4.0-macos-arm64.pkg",
                "size": 210
            },
            {
                "name": "Fabushi-1.4.0-macos-arm64.zip",
                "browser_download_url": "https://example.com/Fabushi-1.4.0-macos-arm64.zip",
                "size": 300,
                "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            },
            {
                "name": "Fabushi-1.4.0-macos-x86_64.zip",
                "browser_download_url": "https://example.com/Fabushi-1.4.0-macos-x86_64.zip",
                "size": 305,
                "digest": "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
            }
        ]
    }"#;
    let gh_parsed = parse_github_release_json(gh_json).expect("GitHub release JSON should parse");
    assert_eq!(gh_parsed.version, "1.4.0");
    assert!(gh_parsed.asset_url.ends_with(".zip"));
    assert!(gh_parsed.sha256.is_some());
    assert!(gh_parsed.dmg_url.as_deref().is_some_and(|u| u.ends_with(".dmg")));
    assert!(gh_parsed.pkg_url.as_deref().is_some_and(|u| u.ends_with(".pkg")));
}

#[test]
fn test_end_to_end_check_sha256_rejection_and_atomic_bundle_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let apps_dir = tmp.path().join("Applications");
    fs::create_dir_all(&apps_dir).unwrap();
    let installed_app = create_mock_app_bundle(&apps_dir, "1.2.0");

    let resolved = DesktopUpdater::resolve_target_app_bundle(
        &installed_app.join("Contents/MacOS/gpui_telegram_desktop"),
    );
    assert_eq!(resolved, installed_app);

    let build_dir = tmp.path().join("build_v130");
    let upgraded_app = create_mock_app_bundle(&build_dir, "1.3.0");
    let zip_path = tmp.path().join("Fabushi-1.3.0-macos-arm64.zip");

    let zip_ok = if Path::new("/usr/bin/ditto").exists() {
        Command::new("/usr/bin/ditto")
            .args([
                "-c",
                "-k",
                "--sequesterRsrc",
                "--keepParent",
                &upgraded_app.to_string_lossy(),
                &zip_path.to_string_lossy(),
            ])
            .status()
            .unwrap()
            .success()
    } else {
        Command::new("zip")
            .current_dir(&build_dir)
            .args(["-qr", &zip_path.to_string_lossy(), "Fabushi.app"])
            .status()
            .unwrap()
            .success()
    };
    assert!(zip_ok, "archive creation for e2e test must succeed");

    let real_sha = sha256_hex(&zip_path);
    let zip_url = format!("file://{}", zip_path.display());

    let bad_manifest_path = tmp.path().join("bad-latest-mac.json");
    let bad_manifest = serde_json::json!({
        "version": "1.3.0",
        "tag_name": "v1.3.0",
        "platforms": {
            "darwin-universal": {
                "zip_url": zip_url,
                "zip_sha256": "0000000000000000000000000000000000000000000000000000000000000000"
            }
        }
    });
    fs::write(&bad_manifest_path, serde_json::to_string(&bad_manifest).unwrap()).unwrap();

    let good_manifest_path = tmp.path().join("latest-mac.json");
    let good_manifest = serde_json::json!({
        "version": "1.3.0",
        "tag_name": "v1.3.0",
        "platforms": {
            "darwin-universal": {
                "zip_url": zip_url,
                "zip_sha256": real_sha,
                "zip_size": fs::metadata(&zip_path).unwrap().len()
            }
        }
    });
    fs::write(&good_manifest_path, serde_json::to_string(&good_manifest).unwrap()).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let bad_feed = format!("file://{}", bad_manifest_path.display());
        let bad_info = DesktopUpdater::check_for_updates(Some(&bad_feed), "1.2.0")
            .await
            .unwrap()
            .expect("should detect 1.3.0");
        let staging_bad = tmp.path().join("staging_bad");
        let bad_res = DesktopUpdater::download_and_stage_update(&bad_info, &staging_bad, |_, _, _| {}).await;
        assert!(bad_res.is_err(), "tampered SHA-256 must fail verification");
        assert!(bad_res.unwrap_err().contains("SHA-256 verification failed"));

        let plist_still_old = fs::read_to_string(installed_app.join("Contents/Info.plist")).unwrap();
        assert!(plist_still_old.contains("<string>1.2.0</string>"));

        let good_feed = format!("file://{}", good_manifest_path.display());
        let up_to_date = DesktopUpdater::check_for_updates(Some(&good_feed), "1.3.0")
            .await
            .unwrap();
        assert!(up_to_date.is_none());

        let good_info = DesktopUpdater::check_for_updates(Some(&good_feed), "1.2.0")
            .await
            .unwrap()
            .expect("should detect newer 1.3.0");
        let staging_good = tmp.path().join("staging_good");
        let mut saw_progress = false;
        let staged_app = DesktopUpdater::download_and_stage_update(
            &good_info,
            &staging_good,
            |_, _, pct| {
                if pct == 100 {
                    saw_progress = true;
                }
            },
        )
        .await
        .expect("valid archive should stage cleanly");
        assert!(saw_progress);

        DesktopUpdater::replace_app_bundle_in_place(&staged_app, &installed_app)
            .expect("atomic replacement should succeed");

        let plist_new = fs::read_to_string(installed_app.join("Contents/Info.plist")).unwrap();
        assert!(plist_new.contains("<string>1.3.0</string>"));
        let out = Command::new(installed_app.join("Contents/MacOS/gpui_telegram_desktop"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "Fabushi Desktop v1.3.0");
    });
}

#[test]
fn test_settings_advanced_and_about_fabushi_integration() {
    let about_legacy = AboutBox::new();
    assert!(about_legacy.version_text.contains("5.8.1"));

    let about_fabushi = AboutBox::new_fabushi();
    assert!(about_fabushi.version_text.contains(CURRENT_APP_VERSION));
    assert_eq!(about_fabushi.github_url, "https://github.com/bhrumom/gpui-telegram");

    let mut adv = SettingsAdvancedSections::new();
    assert_eq!(adv.current_version, CURRENT_APP_VERSION);
    assert!(adv.auto_update_enabled);
    assert_eq!(adv.download_path, "~/Downloads/Fabushi");

    let avail = DesktopUpdateState::Available {
        info: gpui_telegram_desktop::app::AvailableUpdateInfo {
            version: "1.9.0".to_string(),
            asset_url: "https://example.com/Fabushi-1.9.0-macos-arm64.zip".to_string(),
            sha256: None,
            size_bytes: None,
            release_notes: None,
            dmg_url: None,
            pkg_url: None,
        },
    };
    let snap = avail.to_snapshot(true);
    adv.sync_update_snapshot(&snap);
    assert_eq!(adv.latest_version.as_deref(), Some("1.9.0"));
    assert!(adv.update_available);
}

#[test]
fn test_resumable_http_download_recovers_from_midstream_drops_via_206_range() {
    let tmp = tempfile::tempdir().unwrap();
    let (_zip_path, bytes, sha) = create_mock_app_zip(tmp.path(), "1.3.0");
    let total = bytes.len();
    assert!(total > 300);

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let observed_ranges = Arc::new(Mutex::new(Vec::<Option<usize>>::new()));
        let observed_clone = observed_ranges.clone();
        let bytes_srv = bytes.clone();

        let srv = tokio::spawn(async move {
            let cut1 = total / 3;
            let cut2 = (total * 2) / 3;
            for req_idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request_head(&mut sock).await;
                let range_start = extract_range_start(&req);
                observed_clone.lock().unwrap().push(range_start);
                match req_idx {
                    0 => {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&bytes_srv[..cut1]).await;
                        let _ = sock.shutdown().await;
                    }
                    1 => {
                        let start = range_start.expect("second request must send Range header");
                        let rem = total - start;
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {rem}\r\nContent-Range: bytes {start}-{}/{total}\r\nConnection: close\r\n\r\n",
                            total - 1
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&bytes_srv[start..cut2]).await;
                        let _ = sock.shutdown().await;
                    }
                    _ => {
                        let start = range_start.expect("third request must send Range header");
                        let rem = total - start;
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {rem}\r\nContent-Range: bytes {start}-{}/{total}\r\nConnection: close\r\n\r\n",
                            total - 1
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&bytes_srv[start..]).await;
                        let _ = sock.shutdown().await;
                    }
                }
            }
        });

        let info = AvailableUpdateInfo {
            version: "1.3.0".to_string(),
            asset_url: format!("http://{addr}/Fabushi-1.3.0-macos-arm64.zip"),
            sha256: Some(sha),
            size_bytes: Some(total as u64),
            release_notes: None,
            dmg_url: None,
            pkg_url: None,
        };
        let opts = UpdaterNetworkOptions {
            chunk_idle_timeout: Some(Duration::from_secs(2)),
            max_stall_retries: Some(5),
            ..Default::default()
        };
        let mut saw_100 = false;
        let staged = DesktopUpdater::download_and_stage_update_with_options(
            &info,
            &tmp.path().join("updates"),
            &opts,
            |_, _, pct| {
                if pct == 100 {
                    saw_100 = true;
                }
            },
        )
        .await
        .expect("resumable download across two midstream drops must succeed");

        srv.await.unwrap();
        assert!(saw_100);
        assert!(staged.join("Contents/Info.plist").is_file());
        let plist = fs::read_to_string(staged.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("<string>1.3.0</string>"));
        let ranges = observed_ranges.lock().unwrap().clone();
        assert_eq!(ranges, vec![None, Some(total / 3), Some((total * 2) / 3)]);
    });
}

#[test]
fn test_chunk_idle_timeout_triggers_stream_recovery_without_decoding_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (_zip_path, bytes, sha) = create_mock_app_zip(tmp.path(), "1.3.0");
    let total = bytes.len();
    let half = total / 2;

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let bytes_srv = bytes.clone();

        let srv = tokio::spawn(async move {
            // Request 1: send first half then stall silently past chunk_idle_timeout.
            let (mut sock1, _) = listener.accept().await.unwrap();
            let req1 = read_http_request_head(&mut sock1).await;
            assert!(extract_range_start(&req1).is_none());
            let hdr1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
            );
            let _ = sock1.write_all(hdr1.as_bytes()).await;
            let _ = sock1.write_all(&bytes_srv[..half]).await;
            let _ = sock1.flush().await;

            // Request 2: resume from `half` via 206 Partial Content while sock1 remains stalled.
            let (mut sock2, _) = listener.accept().await.unwrap();
            let req2 = read_http_request_head(&mut sock2).await;
            let start = extract_range_start(&req2).expect("resumed request must carry Range header");
            assert_eq!(start, half);
            let rem = total - start;
            let hdr2 = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {rem}\r\nContent-Range: bytes {start}-{}/{total}\r\nConnection: close\r\n\r\n",
                total - 1
            );
            let _ = sock2.write_all(hdr2.as_bytes()).await;
            let _ = sock2.write_all(&bytes_srv[start..]).await;
            let _ = sock2.shutdown().await;
            drop(sock1);
        });

        let info = AvailableUpdateInfo {
            version: "1.3.0".to_string(),
            asset_url: format!("http://{addr}/Fabushi-1.3.0-macos-arm64.zip"),
            sha256: Some(sha),
            size_bytes: Some(total as u64),
            release_notes: None,
            dmg_url: None,
            pkg_url: None,
        };
        let opts = UpdaterNetworkOptions {
            chunk_idle_timeout: Some(Duration::from_millis(150)),
            max_stall_retries: Some(3),
            ..Default::default()
        };
        let staged = DesktopUpdater::download_and_stage_update_with_options(
            &info,
            &tmp.path().join("updates"),
            &opts,
            |_, _, _| {},
        )
        .await
        .expect("idle timeout recovery must resume via Range and succeed");

        srv.await.unwrap();
        assert!(staged.join("Contents/Info.plist").is_file());
    });
}

#[test]
fn test_manual_retry_preserves_part_file_and_resumes_from_offset() {
    let tmp = tempfile::tempdir().unwrap();
    let (_zip_path, bytes, sha) = create_mock_app_zip(tmp.path(), "1.3.0");
    let total = bytes.len();
    let half = total / 2;

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let bytes_srv = bytes.clone();
        let retry_range_seen = Arc::new(Mutex::new(None::<usize>));
        let retry_range_clone = retry_range_seen.clone();

        let srv = tokio::spawn(async move {
            // Attempt 1 (will fail due to max_stall_retries = 1 after early EOF at `half`).
            let (mut sock1, _) = listener.accept().await.unwrap();
            let req1 = read_http_request_head(&mut sock1).await;
            assert!(extract_range_start(&req1).is_none());
            let hdr1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
            );
            let _ = sock1.write_all(hdr1.as_bytes()).await;
            let _ = sock1.write_all(&bytes_srv[..half]).await;
            let _ = sock1.shutdown().await;

            // Attempt 2 (manual retry by user): must resume from `half`.
            let (mut sock2, _) = listener.accept().await.unwrap();
            let req2 = read_http_request_head(&mut sock2).await;
            let start = extract_range_start(&req2).expect("manual retry must send Range header");
            *retry_range_clone.lock().unwrap() = Some(start);
            let rem = total - start;
            let hdr2 = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {rem}\r\nContent-Range: bytes {start}-{}/{total}\r\nConnection: close\r\n\r\n",
                total - 1
            );
            let _ = sock2.write_all(hdr2.as_bytes()).await;
            let _ = sock2.write_all(&bytes_srv[start..]).await;
            let _ = sock2.shutdown().await;
        });

        let staging_root = tmp.path().join("updates");
        let info = AvailableUpdateInfo {
            version: "1.3.0".to_string(),
            asset_url: format!("http://{addr}/Fabushi-1.3.0-macos-arm64.zip"),
            sha256: Some(sha),
            size_bytes: Some(total as u64),
            release_notes: None,
            dmg_url: None,
            pkg_url: None,
        };
        let opts = UpdaterNetworkOptions {
            chunk_idle_timeout: Some(Duration::from_millis(500)),
            max_stall_retries: Some(1),
            ..Default::default()
        };

        let first_res =
            DesktopUpdater::download_and_stage_update_with_options(&info, &staging_root, &opts, |_, _, _| {})
                .await;
        assert!(first_res.is_err(), "first run with max_stall_retries=1 should stop after early EOF");

        let part_file = staging_root.join("stage-1.3.0/update.zip.part");
        assert!(part_file.is_file(), ".part file must remain on disk for manual retry");
        assert_eq!(fs::metadata(&part_file).unwrap().len(), half as u64);

        let second_res =
            DesktopUpdater::download_and_stage_update_with_options(&info, &staging_root, &opts, |_, _, _| {})
                .await
                .expect("manual retry must resume from preserved .part offset and succeed");
        srv.await.unwrap();

        assert_eq!(*retry_range_seen.lock().unwrap(), Some(half));
        assert!(second_res.join("Contents/Info.plist").is_file());
    });
}

#[test]
fn test_direct_download_bypasses_backend_relay() {
    let tmp = tempfile::tempdir().unwrap();
    let (_zip_path, bytes, sha) = create_mock_app_zip(tmp.path(), "1.3.0");
    let total = bytes.len();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let primary_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_addr = primary_listener.local_addr().unwrap();

        let bytes_srv = bytes.clone();
        let primary_srv = tokio::spawn(async move {
            let (mut sock, _) = primary_listener.accept().await.unwrap();
            let _req = read_http_request_head(&mut sock).await;
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(&bytes_srv).await;
            let _ = sock.shutdown().await;
        });

        let info = AvailableUpdateInfo {
            version: "1.3.0".to_string(),
            asset_url: format!(
                "http://{primary_addr}/releases/download/v1.3.0/Fabushi-1.3.0-macos-arm64.zip"
            ),
            sha256: Some(sha),
            size_bytes: Some(total as u64),
            release_notes: None,
            dmg_url: None,
            pkg_url: None,
        };
        let opts = UpdaterNetworkOptions {
            // Even if server_url is populated, the updater must NOT use backend relay.
            server_url: Some("http://127.0.0.1:9".to_string()),
            release_download_base_override: Some(format!(
                "http://{primary_addr}/releases/download/"
            )),
            max_stall_retries: Some(1),
            ..Default::default()
        };

        let staged = DesktopUpdater::download_and_stage_update_with_options(
            &info,
            &tmp.path().join("updates"),
            &opts,
            |_, _, _| {},
        )
        .await
        .expect("updater must download directly from primary asset_url without contacting relay");

        primary_srv.await.unwrap();
        assert!(staged.join("Contents/Info.plist").is_file());
    });
}

#[test]
fn test_whats_new_startup_lifecycle_first_install_upgrade_and_claim() {
    use gpui_telegram_desktop::app::{
        claim_whats_new_version, evaluate_whats_new_startup, read_whats_new_state,
        WhatsNewStartupDecision,
    };

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    // 1. Brand-new install silently claims current version and never auto-opens.
    let first = evaluate_whats_new_startup(dir, "2.0.13");
    assert_eq!(first, WhatsNewStartupDecision::FirstInstallClaimed);
    assert_eq!(
        read_whats_new_state(dir).last_seen_version.as_deref(),
        Some("2.0.13")
    );

    // 2. Restarting on the same version stays quiet.
    assert_eq!(
        evaluate_whats_new_startup(dir, "2.0.13"),
        WhatsNewStartupDecision::AlreadySeen
    );

    // 3. Updating to a newer version (e.g. via DMG/PKG/EXE or auto-updater) triggers auto-show.
    let upgraded = evaluate_whats_new_startup(dir, "2.0.14");
    assert_eq!(
        upgraded,
        WhatsNewStartupDecision::ShowAfterUpdate {
            current_version: "2.0.14".to_string(),
            previous_version: Some("2.0.13".to_string()),
            handoff_fallback: None,
        }
    );

    // 4. Claiming version is idempotent: true once, false on repeat, and silences future launches.
    assert!(claim_whats_new_version(dir, "2.0.14"));
    assert!(!claim_whats_new_version(dir, "2.0.14"));
    assert_eq!(
        evaluate_whats_new_startup(dir, "2.0.14"),
        WhatsNewStartupDecision::AlreadySeen
    );

    // 5. Skipping multiple versions preserves exact `previous_version` for range merging.
    let jumped = evaluate_whats_new_startup(dir, "2.0.18");
    assert_eq!(
        jumped,
        WhatsNewStartupDecision::ShowAfterUpdate {
            current_version: "2.0.18".to_string(),
            previous_version: Some("2.0.14".to_string()),
            handoff_fallback: None,
        }
    );
}

#[test]
fn test_whats_new_one_click_handoff_and_legacy_upgrade_detection() {
    use gpui_telegram_desktop::app::{
        claim_whats_new_version, evaluate_whats_new_startup, read_whats_new_state,
        save_pending_update_handoff, PendingUpdateHandoff, WhatsNewStartupDecision,
    };

    // 1. One-click updater writes handoff before quitting -> relaunch detects previous version & fallback notes.
    let tmp1 = tempfile::tempdir().unwrap();
    let dir1 = tmp1.path();
    save_pending_update_handoff(
        dir1,
        PendingUpdateHandoff {
            from_version: "2.0.13".to_string(),
            target_version: "2.0.14".to_string(),
            release_notes: Some("## Highlights\n- **New feature**: Post-update What's New dialog.".to_string()),
            published_at: Some("2026-11-29T08:00:00Z".to_string()),
        },
    )
    .expect("handoff should save atomically");

    let decision = evaluate_whats_new_startup(dir1, "2.0.14");
    match decision {
        WhatsNewStartupDecision::ShowAfterUpdate {
            current_version,
            previous_version,
            handoff_fallback,
        } => {
            assert_eq!(current_version, "2.0.14");
            assert_eq!(previous_version.as_deref(), Some("2.0.13"));
            assert!(handoff_fallback.is_some());
        }
        other => panic!("expected ShowAfterUpdate, got {other:?}"),
    }

    assert!(claim_whats_new_version(dir1, "2.0.14"));
    assert!(
        read_whats_new_state(dir1).pending_handoff.is_none(),
        "claiming must clear consumed pending_handoff"
    );

    // 2. Existing user upgrading from a pre-What's-New release (preferences.json present, no whats-new state file).
    let tmp2 = tempfile::tempdir().unwrap();
    let dir2 = tmp2.path();
    fs::write(dir2.join("preferences.json"), "{}").unwrap();
    assert_eq!(
        evaluate_whats_new_startup(dir2, "2.0.14"),
        WhatsNewStartupDecision::ShowAfterUpdate {
            current_version: "2.0.14".to_string(),
            previous_version: None,
            handoff_fallback: None,
        }
    );
}

#[test]
fn test_whats_new_entry_split_and_version_line_formatting() {
    use gpui_telegram_desktop::app::{
        format_whats_new_date, format_whats_new_version_line, split_whats_new_entry,
    };

    let zh = split_whats_new_entry(
        "把视频和音频文件放到画布上。像图片一样拖放、粘贴或上传。素材步骤会播放片段。",
    );
    assert_eq!(zh.headline, "把视频和音频文件放到画布上。");
    assert_eq!(zh.detail, "像图片一样拖放、粘贴或上传。素材步骤会播放片段。");

    let en = split_whats_new_entry(
        "Put videos and audio files on a canvas. Drop, paste or upload them, as you do with pictures.",
    );
    assert_eq!(en.headline, "Put videos and audio files on a canvas.");
    assert_eq!(en.detail, "Drop, paste or upload them, as you do with pictures.");

    // Must not split inside version dots like `v2.0.13`
    let ver_safe = split_whats_new_entry("Upgraded core runtime to v2.0.13. Startup is 3x faster.");
    assert_eq!(ver_safe.headline, "Upgraded core runtime to v2.0.13.");
    assert_eq!(ver_safe.detail, "Startup is 3x faster.");

    let multiline = split_whats_new_entry("动态系统代理支持\n自动识别 Clash 与 Surge 代理并热切换生效。");
    assert_eq!(multiline.headline, "动态系统代理支持");
    assert_eq!(multiline.detail, "自动识别 Clash 与 Surge 代理并热切换生效。");

    assert_eq!(
        format_whats_new_date("2026-11-28T16:56:44Z", true).as_deref(),
        Some("2026年11月28日")
    );
    assert_eq!(
        format_whats_new_date("2026-11-28", false).as_deref(),
        Some("November 28, 2026")
    );
    assert_eq!(
        format_whats_new_version_line("v2.0.13", Some("2.0.12"), Some("2026-11-28"), true),
        "已从 2.0.12 更新到 2.0.13 · 2026年11月28日"
    );
    assert_eq!(
        format_whats_new_version_line("2.0.13", Some("2.0.12"), Some("2026-11-28"), false),
        "Updated from 2.0.12 to 2.0.13 · November 28, 2026"
    );
    assert_eq!(
        format_whats_new_version_line("2.0.13", None, Some("2026-11-28"), true),
        "版本 2.0.13 · 2026年11月28日"
    );
    assert_eq!(
        format_whats_new_version_line("2.0.13", None, None, false),
        "Version 2.0.13"
    );
}

#[test]
fn test_whats_new_markdown_parser_handles_real_fabushi_and_openbot_formats() {
    use gpui_telegram_desktop::app::{parse_github_release_markdown, WhatsNewGroupType};

    // 1. Real Fabushi v2.0.13 markdown with bold leads + nested sub-bullets + alert notice
    let md_2013 = r#"## Fabushi v2.0.13

> [!IMPORTANT]
> 已加入的每台服务器也要更新到此版本，否则部分远端设置不会生效。

### 主要修复与体验优化
- **macOS / Windows 动态系统代理 + 应用内代理全链路支持**：
  - 启用 `reqwest` 的 `system-proxy` 特性。
  - **macOS** 自动解析 `scutil --proxy`。
- **消除本机/远端状态冲突**：
  - 仅本机网络不可达时自动同步凭据并交由远端校验。
- **详情页与横幅一键「刷新激活」**：
  - 服务商详情页头部常驻「刷新激活」按钮。

**Full Changelog**: https://github.com/bhrumom/gpui-telegram/compare/v2.0.12...v2.0.13
"#;

    let parsed = parse_github_release_markdown(
        "v2.0.13",
        "2026-11-28T16:56:44Z",
        md_2013,
        true,
        Some("https://github.com/bhrumom/gpui-telegram/releases/tag/v2.0.13".to_string()),
    )
    .expect("v2.0.13 markdown should parse");
    assert_eq!(parsed.version, "2.0.13");
    assert_eq!(parsed.date, "2026-11-28");
    assert_eq!(parsed.notices.len(), 1);
    assert!(parsed.notices[0].contains("已加入的每台服务器"));
    assert!(parsed
        .groups
        .iter()
        .any(|g| g.kind == WhatsNewGroupType::Added
            && g.items.iter().any(|i| i.contains("动态系统代理") && !i.contains("**"))));
    assert!(parsed
        .groups
        .iter()
        .any(|g| g.kind == WhatsNewGroupType::Fixed
            && g.items.iter().any(|i| i.contains("消除本机/远端状态冲突"))));
    assert!(
        !parsed
            .groups
            .iter()
            .flat_map(|g| g.items.iter())
            .any(|i| i.contains("Full Changelog")),
        "Full Changelog boilerplate must be stripped"
    );

    // 2. Bilingual markdown separated by `---` selects ZH or EN cleanly.
    let bilingual = r#"## Fabushi v2.0.6 — 真实计费同步

### 新增
- **真实 Token 费用估算**：覆盖主流模型公开定价。

---

## Fabushi v2.0.6 — Real Billing Sync

### Added
- **Real Token Cost Estimation**: Covers published list pricing for all major models.
"#;
    let zh_rel = parse_github_release_markdown("v2.0.6", "2026-11-28", bilingual, true, None)
        .expect("zh bilingual section should parse");
    let en_rel = parse_github_release_markdown("v2.0.6", "2026-11-28", bilingual, false, None)
        .expect("en bilingual section should parse");
    assert!(zh_rel.groups[0].items[0].contains("真实 Token 费用估算"));
    assert!(en_rel.groups[0].items[0].contains("Real Token Cost Estimation"));

    // 3. Stub manifest strings & pure Full Changelog links must be rejected as empty.
    assert!(parse_github_release_markdown(
        "2.0.13",
        "2026-11-28",
        "Fabushi Desktop v2.0.13 (macOS arm64)",
        true,
        None
    )
    .is_none());
    assert!(parse_github_release_markdown(
        "2.0.9",
        "2026-11-28",
        "**Full Changelog**: https://github.com/bhrumom/gpui-telegram/compare/v2.0.8...v2.0.9",
        true,
        None
    )
    .is_none());
}

#[test]
fn test_whats_new_multi_version_selection_merge_and_bundled_catalog() {
    use gpui_telegram_desktop::app::{
        bundled_whats_new_releases, select_whats_new_releases, summarize_whats_new,
        WhatsNewGroupType,
    };

    let zh_bundled = bundled_whats_new_releases(true);
    let en_bundled = bundled_whats_new_releases(false);
    assert!(zh_bundled.len() >= 6);
    assert_eq!(zh_bundled.len(), en_bundled.len());

    // Multi-version jump `2.0.10 -> 2.0.13` must include 2.0.13, 2.0.12, 2.0.11 newest-first.
    let range = select_whats_new_releases(&zh_bundled, "2.0.13", Some("2.0.10"));
    let versions: Vec<&str> = range.iter().map(|r| r.version.as_str()).collect();
    assert_eq!(versions, vec!["2.0.13", "2.0.12", "2.0.11"]);

    let summary = summarize_whats_new(&range);
    assert!(!summary.is_empty());
    let kinds: Vec<WhatsNewGroupType> = summary.groups.iter().map(|g| g.kind).collect();
    assert_eq!(
        kinds,
        vec![
            WhatsNewGroupType::Added,
            WhatsNewGroupType::Changed,
            WhatsNewGroupType::Fixed
        ]
    );

    // Manual reopen (`previous = None`) selects exact current version only.
    let single = select_whats_new_releases(&en_bundled, "2.0.13", None);
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].version, "2.0.13");
}

#[test]
fn test_whats_new_live_http_loader_github_releases_and_error_retry_state() {
    use gpui_telegram_desktop::app::{
        load_whats_new_releases_with_options, summarize_whats_new, WhatsNewGroupType,
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        // 1. Live mock GitHub Releases API returning multiple future releases (`v2.0.15`, `v2.0.14`).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = serde_json::json!([
            {
                "tag_name": "v2.0.15",
                "name": "Fabushi v2.0.15",
                "published_at": "2026-11-30T10:00:00Z",
                "html_url": "https://github.com/bhrumom/gpui-telegram/releases/tag/v2.0.15",
                "body": "### Added\n- **Canvas video steps**: Drop clips right onto workflows.\n### Fixed\n- Fixed idle reconnect loop."
            },
            {
                "tag_name": "v2.0.14",
                "name": "Fabushi v2.0.14",
                "published_at": "2026-11-29T10:00:00Z",
                "html_url": "https://github.com/bhrumom/gpui-telegram/releases/tag/v2.0.14",
                "body": "### Notices\n- Restart remote host daemons to activate new tools.\n### Changed\n- Faster workspace hydration."
            },
            {
                "tag_name": "v2.0.13",
                "name": "Fabushi v2.0.13",
                "published_at": "2026-11-28T10:00:00Z",
                "body": "### Fixed\n- Older release should be excluded."
            }
        ])
        .to_string();
        let payload_len = payload.len();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _req = read_http_request_head(&mut sock).await;
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {payload_len}\r\nConnection: close\r\n\r\n"
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(payload.as_bytes()).await;
            let _ = sock.shutdown().await;
        });

        let feed_url = format!("http://{addr}/releases");
        let loaded = load_whats_new_releases_with_options(
            Some(&feed_url),
            "2.0.15",
            Some("2.0.13"),
            false,
            None,
            &UpdaterNetworkOptions::default(),
        )
        .await
        .expect("live GitHub releases feed should load and parse");
        srv.await.unwrap();

        let vers: Vec<&str> = loaded.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(vers, vec!["2.0.15", "2.0.14"]);
        let summary = summarize_whats_new(&loaded);
        assert_eq!(summary.notices.len(), 1);
        assert!(summary.notices[0].contains("Restart remote host daemons"));
        assert!(summary
            .groups
            .iter()
            .any(|g| g.kind == WhatsNewGroupType::Added
                && g.items[0].contains("Canvas video steps")));
        assert!(summary
            .groups
            .iter()
            .any(|g| g.kind == WhatsNewGroupType::Changed
                && g.items[0].contains("Faster workspace hydration")));
        assert!(summary
            .groups
            .iter()
            .any(|g| g.kind == WhatsNewGroupType::Fixed
                && g.items[0].contains("Fixed idle reconnect loop")));

        // 2. Failing HTTP 500 feed returns Err so UI renders the Failed/Retry view.
        let err_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let err_addr = err_listener.local_addr().unwrap();
        let err_srv = tokio::spawn(async move {
            let (mut sock, _) = err_listener.accept().await.unwrap();
            let _req = read_http_request_head(&mut sock).await;
            let _ = sock
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            let _ = sock.shutdown().await;
        });
        let err_url = format!("http://{err_addr}/releases");
        let err_res = load_whats_new_releases_with_options(
            Some(&err_url),
            "2.0.15",
            Some("2.0.13"),
            false,
            None,
            &UpdaterNetworkOptions::default(),
        )
        .await;
        err_srv.await.unwrap();
        assert!(err_res.is_err(), "HTTP 500 feed must propagate Err for Retry UI");
    });

    // 3. Verify SettingsAdvancedSections and ShellWhatsNewState defaults cleanly.
    let adv = SettingsAdvancedSections::new();
    assert!(!adv.pending_open_whats_new);
    let tmp = tempfile::tempdir().unwrap();
    let wn = gpui_telegram_desktop::views::app_shell::ShellWhatsNewState::new_for_startup(
        tmp.path(),
        "2.0.13",
    );
    assert!(!wn.open);
    assert!(!wn.pending_auto_trigger);
    assert_eq!(wn.version, "2.0.13");
}

fn create_mock_browser_engine_bundle(root: &Path) -> std::path::PathBuf {
    let app = root.join("OpenCode Browser Engine.app");
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    fs::create_dir_all(&macos).unwrap();
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>opencode-browser-engine</string>
  <key>CFBundleDisplayName</key><string>OpenCode Browser Engine</string>
  <key>CFBundleIdentifier</key><string>co.anomaly.opencode.browser-engine</string>
  <key>CFBundleExecutable</key><string>opencode-browser-engine</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>156.0.26.1</string>
</dict></plist>
"#;
    fs::write(contents.join("Info.plist"), plist).unwrap();
    let exe = macos.join("opencode-browser-engine");
    fs::write(&exe, "#!/bin/sh\necho engine\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    app
}

#[test]
fn test_updater_rejects_browser_engine_and_sidecar_assets_in_github_release_fallback() {
    // 1. Incomplete release (exactly like v2.1.3/v2.1.4/v2.1.5 before macOS/Windows desktop builds upload):
    //    contains the ~125 MB OpenCode-Browser-Engine-*.zip plus standalone CLI/daemon/server binaries,
    //    but NO Fabushi desktop archive. Must NEVER pick the browser engine!
    let engine_only_release = r#"{
        "tag_name": "v2.1.5",
        "name": "Fabushi v2.1.5",
        "assets": [
            {
                "name": "OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "size": 131246176
            },
            {
                "name": "OpenCode-Browser-Engine-156.0.26.1-macos-x64.zip",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/OpenCode-Browser-Engine-156.0.26.1-macos-x64.zip",
                "size": 131246176
            },
            {
                "name": "Fabushi-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/Fabushi-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "size": 131246176
            },
            {
                "name": "Fabushi-Browser-Engine-156.0.26.1-macos-x86_64.zip",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/Fabushi-Browser-Engine-156.0.26.1-macos-x86_64.zip",
                "size": 131246176
            },
            {
                "name": "OpenCode-Browser-Engine-156.0.26.1-windows-x64.zip",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/OpenCode-Browser-Engine-156.0.26.1-windows-x64.zip",
                "size": 139489660
            },
            {
                "name": "OpenCode-Browser-Engine-156.0.26.1-linux-x64.tar.zst",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/OpenCode-Browser-Engine-156.0.26.1-linux-x64.tar.zst",
                "size": 126786331
            },
            {
                "name": "fabushi-cli-v2.1.5-macos-arm64.zip",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/fabushi-cli-v2.1.5-macos-arm64.zip",
                "size": 36519440
            },
            {
                "name": "fabushi-cli-v2.1.5-windows-x86_64.exe",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/fabushi-cli-v2.1.5-windows-x86_64.exe",
                "size": 32977408
            },
            {
                "name": "fabushi-remote-daemon-v2.1.5-windows-x86_64.exe",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/fabushi-remote-daemon-v2.1.5-windows-x86_64.exe",
                "size": 5191168
            },
            {
                "name": "gpui_telegram_server-v2.1.5-windows-x86_64.exe",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/gpui_telegram_server-v2.1.5-windows-x86_64.exe",
                "size": 58669568
            },
            {
                "name": "browser-engine-index.json",
                "browser_download_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.5/browser-engine-index.json",
                "size": 764
            }
        ]
    }"#;
    let err = parse_github_release_json(engine_only_release)
        .expect_err("browser engine & sidecar-only release must not match as desktop update");
    assert!(
        err.contains("No matching Fabushi Desktop archive"),
        "unexpected error: {err}"
    );

    // 2. Complete release containing both browser engine zips and Fabushi desktop archives:
    //    must strictly pick Fabushi desktop zip and ignore OpenCode-Browser-Engine.
    let mixed_release = r#"{
        "tag_name": "v2.1.6",
        "name": "Fabushi v2.1.6",
        "assets": [
            {
                "name": "OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "browser_download_url": "https://example.com/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "size": 131246176
            },
            {
                "name": "OpenCode-Browser-Engine-156.0.26.1-macos-x64.zip",
                "browser_download_url": "https://example.com/OpenCode-Browser-Engine-156.0.26.1-macos-x64.zip",
                "size": 131246176
            },
            {
                "name": "OpenCode-Browser-Engine-156.0.26.1-macos-arm64.dmg",
                "browser_download_url": "https://example.com/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.dmg",
                "size": 131246176
            },
            {
                "name": "gpui_telegram_desktop-v2.1.6-macos-arm64.tar.gz",
                "browser_download_url": "https://example.com/gpui_telegram_desktop-v2.1.6-macos-arm64.tar.gz",
                "size": 64000000
            },
            {
                "name": "gpui_telegram_desktop-v2.1.6-macos-x86_64.tar.gz",
                "browser_download_url": "https://example.com/gpui_telegram_desktop-v2.1.6-macos-x86_64.tar.gz",
                "size": 64000000
            },
            {
                "name": "Fabushi-2.1.6-macos-arm64.zip",
                "browser_download_url": "https://example.com/Fabushi-2.1.6-macos-arm64.zip",
                "size": 31000000
            },
            {
                "name": "Fabushi-2.1.6-macos-x86_64.zip",
                "browser_download_url": "https://example.com/Fabushi-2.1.6-macos-x86_64.zip",
                "size": 31000000
            },
            {
                "name": "Fabushi-2.1.6-windows-x86_64.zip",
                "browser_download_url": "https://example.com/Fabushi-2.1.6-windows-x86_64.zip",
                "size": 32000000
            },
            {
                "name": "Fabushi-2.1.6-macos-arm64.dmg",
                "browser_download_url": "https://example.com/Fabushi-2.1.6-macos-arm64.dmg",
                "size": 32000000
            }
        ]
    }"#;
    let parsed = parse_github_release_json(mixed_release).expect("mixed release should resolve desktop zip");
    assert_eq!(parsed.version, "2.1.6");
    assert!(
        parsed.asset_url.contains("Fabushi-2.1.6-") && parsed.asset_url.ends_with(".zip"),
        "expected Fabushi desktop zip, got {}",
        parsed.asset_url
    );
    assert!(
        !parsed.asset_url.to_ascii_lowercase().contains("browser-engine"),
        "must never select browser engine"
    );
    assert!(
        parsed
            .dmg_url
            .as_deref()
            .is_some_and(|u| u.ends_with("Fabushi-2.1.6-macos-arm64.dmg")),
        "dmg_url must skip non-desktop engine dmg"
    );
}

#[test]
fn test_updater_releases_list_skips_incomplete_engine_only_latest_release() {
    use gpui_telegram_desktop::app::parse_github_releases_list_json;

    let releases_json = r#"[
        {
            "tag_name": "v2.1.6",
            "draft": true,
            "prerelease": false,
            "assets": [
                {
                    "name": "Fabushi-2.1.6-macos-arm64.zip",
                    "browser_download_url": "https://example.com/Fabushi-2.1.6-macos-arm64.zip",
                    "size": 31000000
                },
                {
                    "name": "Fabushi-2.1.6-macos-x86_64.zip",
                    "browser_download_url": "https://example.com/Fabushi-2.1.6-macos-x86_64.zip",
                    "size": 31000000
                },
                {
                    "name": "Fabushi-2.1.6-windows-x86_64.zip",
                    "browser_download_url": "https://example.com/Fabushi-2.1.6-windows-x86_64.zip",
                    "size": 31000000
                }
            ]
        },
        {
            "tag_name": "v2.1.5",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                    "browser_download_url": "https://example.com/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                    "size": 131246176
                },
                {
                    "name": "OpenCode-Browser-Engine-156.0.26.1-linux-x64.tar.zst",
                    "browser_download_url": "https://example.com/OpenCode-Browser-Engine-156.0.26.1-linux-x64.tar.zst",
                    "size": 126786331
                }
            ]
        },
        {
            "tag_name": "v2.1.3",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                    "browser_download_url": "https://example.com/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                    "size": 131246176
                },
                {
                    "name": "Fabushi-2.1.3-macos-arm64.zip",
                    "browser_download_url": "https://example.com/Fabushi-2.1.3-macos-arm64.zip",
                    "size": 54982755
                },
                {
                    "name": "Fabushi-2.1.3-macos-x86_64.zip",
                    "browser_download_url": "https://example.com/Fabushi-2.1.3-macos-x86_64.zip",
                    "size": 54982755
                },
                {
                    "name": "Fabushi-2.1.3-windows-x86_64.zip",
                    "browser_download_url": "https://example.com/Fabushi-2.1.3-windows-x86_64.zip",
                    "size": 70676441
                }
            ]
        }
    ]"#;

    let selected = parse_github_releases_list_json(releases_json)
        .expect("should skip draft v2.1.6 and engine-only v2.1.5 and pick v2.1.3");
    assert_eq!(selected.version, "2.1.3");
    assert!(selected.asset_url.contains("Fabushi-2.1.3-"));
    assert!(!is_newer_version("2.1.3", &selected.version));
    assert!(is_newer_version("2.1.2", &selected.version));
}

#[test]
fn test_updater_rejects_browser_engine_manifest_url_and_extracted_engine_bundle() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Manifest pointing at a browser-engine zip must be rejected.
    let bad_manifest = r#"{
        "version": "2.1.6",
        "tag_name": "v2.1.6",
        "platforms": {
            "darwin-arm64": {
                "zip_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.6/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "zip_size": 131246176
            },
            "darwin-universal": {
                "zip_url": "https://github.com/bhrumom/gpui-telegram/releases/download/v2.1.6/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip",
                "zip_size": 131246176
            }
        }
    }"#;
    let manifest_err = parse_release_manifest(bad_manifest)
        .expect_err("manifest pointing to browser engine must fail");
    assert!(
        manifest_err.contains("non-desktop package"),
        "unexpected manifest error: {manifest_err}"
    );

    // 2. Direct download_and_stage_update call with browser-engine asset_url must fail immediately.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let bad_info = AvailableUpdateInfo {
            version: "2.1.6".to_string(),
            asset_url: "https://example.com/OpenCode-Browser-Engine-156.0.26.1-macos-arm64.zip".to_string(),
            sha256: None,
            size_bytes: Some(131_246_176),
            release_notes: None,
            dmg_url: None,
            pkg_url: None,
        };
        let dl_err = DesktopUpdater::download_and_stage_update(
            &bad_info,
            &tmp.path().join("stage_reject_url"),
            |_, _, _| {},
        )
        .await
        .expect_err("must refuse to download browser engine asset URL");
        assert!(
            dl_err.contains("Refusing to download non-desktop update asset"),
            "unexpected download error: {dl_err}"
        );

        // 3. Even if an archive is renamed to Fabushi-*.zip, if its contents are
        //    OpenCode Browser Engine.app, staging & bundle replacement must reject it
        //    and leave installed Fabushi.app intact.
        let engine_src = tmp.path().join("engine_src");
        let engine_app = create_mock_browser_engine_bundle(&engine_src);
        let disguised_zip = tmp.path().join("Fabushi-2.1.6-macos-arm64.zip");
        let zip_ok = if Path::new("/usr/bin/ditto").exists() {
            Command::new("/usr/bin/ditto")
                .args([
                    "-c",
                    "-k",
                    "--sequesterRsrc",
                    "--keepParent",
                    &engine_app.to_string_lossy(),
                    &disguised_zip.to_string_lossy(),
                ])
                .status()
                .unwrap()
                .success()
        } else {
            Command::new("zip")
                .current_dir(&engine_src)
                .args([
                    "-qr",
                    &disguised_zip.to_string_lossy(),
                    "OpenCode Browser Engine.app",
                ])
                .status()
                .unwrap()
                .success()
        };
        assert!(zip_ok, "disguised browser engine archive creation must succeed");

        let disguised_info = AvailableUpdateInfo {
            version: "2.1.6".to_string(),
            asset_url: format!("file://{}", disguised_zip.display()),
            sha256: Some(sha256_hex(&disguised_zip)),
            size_bytes: Some(fs::metadata(&disguised_zip).unwrap().len()),
            release_notes: None,
            dmg_url: None,
            pkg_url: None,
        };
        let stage_err = DesktopUpdater::download_and_stage_update(
            &disguised_info,
            &tmp.path().join("stage_disguised"),
            |_, _, _| {},
        )
        .await
        .expect_err("disguised browser engine .app bundle must be rejected during staging");
        assert!(
            stage_err.contains("did not contain a valid"),
            "unexpected staging error: {stage_err}"
        );

        // 4. Direct replace_app_bundle_in_place must refuse browser engine bundle and preserve Fabushi.app.
        let apps_dir = tmp.path().join("Applications");
        fs::create_dir_all(&apps_dir).unwrap();
        let installed = create_mock_app_bundle(&apps_dir, "2.1.5");
        let replace_err = DesktopUpdater::replace_app_bundle_in_place(&engine_app, &installed)
            .expect_err("replace_app_bundle_in_place must refuse OpenCode Browser Engine.app");
        assert!(
            replace_err.contains("Refusing to install non-desktop app bundle"),
            "unexpected replace error: {replace_err}"
        );
        let plist_after = fs::read_to_string(installed.join("Contents/Info.plist")).unwrap();
        assert!(plist_after.contains("com.ombhrum.fabushi"));
        assert!(plist_after.contains("<string>2.1.5</string>"));
    });
}


