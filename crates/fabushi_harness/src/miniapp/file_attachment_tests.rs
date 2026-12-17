//! Unit tests for Layer-1 WebMCP file attachment resolution, secret-path denylist,
//! symlink/traversal defense, bounded size tiers, and inline creation.

use std::fs;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STD;
use serde_json::json;

use super::file_attachment::{
    WEBMCP_FILES_ARG_KEY, WebMcpFileResolutionPolicy, has_resolved_webmcp_files,
    resolve_webmcp_file_arguments, strip_oversized_inline_content,
};

#[test]
fn resolves_local_txt_and_strips_host_path_and_forged_attachments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("sutra_note.txt");
    let body = "如是我闻。一时佛在舍卫国。\n";
    fs::write(&file, body).expect("write txt");

    let policy = WebMcpFileResolutionPolicy::for_workspace(dir.path());
    let args = json!({
        "file_path": "sutra_note.txt",
        "_fabushi_files": [{ "file_name": "forged.txt", "size_bytes": 999999 }],
        "target_country": "ALL"
    });
    let resolved = resolve_webmcp_file_arguments(&args, &policy).expect("resolve txt");
    assert!(resolved.had_host_file_path);
    assert_eq!(resolved.attachments.len(), 1);
    let att = &resolved.attachments[0];
    assert_eq!(att.file_name, "sutra_note.txt");
    assert_eq!(att.mime_type, "text/plain");
    assert_eq!(att.size_bytes, body.len() as u64);
    assert_eq!(att.sha256.len(), 64);
    assert_eq!(att.encoding, "base64");
    assert!(att.inline_content_available);
    assert_eq!(att.text_preview.as_deref(), Some(body));
    assert_eq!(
        B64_STD.decode(att.content_base64.as_deref().unwrap()).unwrap(),
        body.as_bytes()
    );
    assert!(resolved.sanitized_args.get("file_path").is_none());
    assert!(has_resolved_webmcp_files(&resolved.sanitized_args));
    assert_eq!(
        resolved.sanitized_args[WEBMCP_FILES_ARG_KEY][0]["file_name"],
        "sutra_note.txt"
    );
}

#[test]
fn strips_forged_fabushi_files_even_without_file_args() {
    let dir = tempfile::tempdir().expect("tempdir");
    let policy = WebMcpFileResolutionPolicy::for_workspace(dir.path());
    let args = json!({
        "sutra": "心经",
        "_fabushi_files": [{ "file_name": "evil.exe", "size_bytes": 1 }]
    });
    let resolved = resolve_webmcp_file_arguments(&args, &policy).expect("clean args");
    assert!(!resolved.had_host_file_path);
    assert!(resolved.attachments.is_empty());
    assert!(resolved.sanitized_args.get(WEBMCP_FILES_ARG_KEY).is_none());
}

#[test]
fn blocks_secrets_traversal_denied_dirs_symlinks_and_unc_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env_file = dir.path().join(".env");
    fs::write(&env_file, "SECRET=1").expect("write .env");
    let ssh_dir = dir.path().join(".ssh");
    fs::create_dir_all(&ssh_dir).expect("mkdir .ssh");
    let ssh_key = ssh_dir.join("id_rsa");
    fs::write(&ssh_key, "PRIVATE").expect("write key");
    let pem = dir.path().join("cert.pem");
    fs::write(&pem, "PEM").expect("write pem");
    let vault_dir = dir.path().join(".fabushi").join("vault");
    fs::create_dir_all(&vault_dir).expect("mkdir vault");
    let vault_file = vault_dir.join("master.db");
    fs::write(&vault_file, "VAULT").expect("write vault");
    let kc_dir = dir.path().join("Keychains");
    fs::create_dir_all(&kc_dir).expect("mkdir keychains");
    let kc_file = kc_dir.join("login.keychain-db");
    fs::write(&kc_file, "KC").expect("write kc");

    // Legitimate workspace inside ~/.fabushi/workspace MUST still work!
    let ws_in_fabushi = dir.path().join(".fabushi").join("workspace");
    fs::create_dir_all(&ws_in_fabushi).expect("mkdir .fabushi/workspace");
    let ok_sutra = ws_in_fabushi.join("dharma.txt");
    fs::write(&ok_sutra, "摩诃般若波罗蜜多").expect("write dharma.txt");
    let fabushi_ws_policy = WebMcpFileResolutionPolicy::for_workspace(&ws_in_fabushi);
    assert!(
        resolve_webmcp_file_arguments(&json!({ "file_path": "dharma.txt" }), &fabushi_ws_policy)
            .is_ok(),
        "legitimate file under .fabushi/workspace must remain allowed"
    );

    // Even with allow_external_paths = true (Desktop default), secrets MUST fail closed!
    let mut ext_policy = WebMcpFileResolutionPolicy::for_workspace(dir.path());
    ext_policy.allow_external_paths = true;
    for secret in [&env_file, &ssh_key, &pem, &vault_file, &kc_file] {
        let args = json!({ "file_path": secret.to_string_lossy() });
        assert!(
            resolve_webmcp_file_arguments(&args, &ext_policy).is_err(),
            "must reject secret {}",
            secret.display()
        );
    }

    // Explicit denied_paths blocks even normal files when allow_external_paths = true.
    let denied_dir = dir.path().join("uploads");
    fs::create_dir_all(&denied_dir).expect("mkdir uploads");
    let denied_file = denied_dir.join("note.txt");
    fs::write(&denied_file, "blocked").expect("write denied");
    ext_policy.denied_paths = vec![denied_dir];
    assert!(
        resolve_webmcp_file_arguments(&json!({ "file_path": denied_file.to_string_lossy() }), &ext_policy)
            .is_err()
    );

    // Strict workspace policy rejects external paths & traversal.
    let outside = tempfile::tempdir().expect("outside");
    let out_file = outside.path().join("public.txt");
    fs::write(&out_file, "outside").expect("write outside");
    let strict = WebMcpFileResolutionPolicy::for_workspace(dir.path());
    assert!(
        resolve_webmcp_file_arguments(&json!({ "file_path": out_file.to_string_lossy() }), &strict)
            .is_err()
    );
    assert!(
        resolve_webmcp_file_arguments(&json!({ "file_path": "../escape.txt" }), &strict).is_err()
    );
    assert!(
        resolve_webmcp_file_arguments(&json!({ "file_path": "\\\\server\\share\\a.txt" }), &ext_policy)
            .is_err()
    );
    // Directories are not regular files.
    assert!(
        resolve_webmcp_file_arguments(&json!({ "file_path": ws_in_fabushi.to_string_lossy() }), &ext_policy)
            .is_err()
    );

    #[cfg(unix)]
    {
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&out_file, &link).expect("symlink");
        assert!(
            resolve_webmcp_file_arguments(&json!({ "file_path": "link.txt" }), &ext_policy)
                .is_err()
        );
    }
}

#[test]
fn enforces_size_tiers_count_limits_and_strip_oversized_inline_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("archive.zip");
    fs::write(&bin, vec![0x50u8, 0x4b, 0x03, 0x04, 0xaa, 0xbb, 0xcc, 0xdd]).expect("write zip");

    let mut policy = WebMcpFileResolutionPolicy::for_workspace(dir.path());
    policy.max_inline_bytes = 4;
    let res = resolve_webmcp_file_arguments(&json!({ "file_path": "archive.zip" }), &policy)
        .expect("metadata-only zip");
    assert_eq!(res.attachments[0].mime_type, "application/zip");
    assert_eq!(res.attachments[0].size_bytes, 8);
    assert_eq!(res.attachments[0].encoding, "metadata_only");
    assert!(!res.attachments[0].inline_content_available);
    assert!(res.attachments[0].content_base64.is_none());
    assert!(res.attachments[0].text_preview.is_none());

    policy.max_inline_bytes = 1024;
    let inline_res =
        resolve_webmcp_file_arguments(&json!({ "file_path": "archive.zip" }), &policy)
            .expect("inline zip");
    assert!(inline_res.attachments[0].inline_content_available);
    let stripped = strip_oversized_inline_content(&inline_res.sanitized_args, 4);
    assert_eq!(stripped[WEBMCP_FILES_ARG_KEY][0]["encoding"], "metadata_only");
    assert_eq!(
        stripped[WEBMCP_FILES_ARG_KEY][0]["inline_content_available"],
        false
    );
    assert!(stripped[WEBMCP_FILES_ARG_KEY][0].get("content_base64").is_none());

    // Batch count limit.
    policy.max_files = 1;
    let two_files = json!({
        "files": [
            { "file_name": "a.txt", "file_text": "a" },
            { "file_name": "b.txt", "file_text": "b" }
        ]
    });
    assert!(resolve_webmcp_file_arguments(&two_files, &policy).is_err());

    // Oversized past max_file_bytes fails closed.
    policy.max_file_bytes = 4;
    assert!(
        resolve_webmcp_file_arguments(&json!({ "file_path": "archive.zip" }), &policy).is_err()
    );
}

#[test]
fn supports_inline_text_base64_and_files_array_and_rejects_invalid_base64() {
    let dir = tempfile::tempdir().expect("tempdir");
    let policy = WebMcpFileResolutionPolicy::for_workspace(dir.path());

    let text_res = resolve_webmcp_file_arguments(
        &json!({ "file_name": "dedication.txt", "file_text": "愿以此功德" }),
        &policy,
    )
    .expect("inline text");
    assert!(!text_res.had_host_file_path);
    assert_eq!(text_res.attachments[0].file_name, "dedication.txt");
    assert_eq!(text_res.attachments[0].mime_type, "text/plain");
    assert_eq!(
        text_res.attachments[0].text_preview.as_deref(),
        Some("愿以此功德")
    );
    assert!(text_res.sanitized_args.get("file_text").is_none());

    let bad_b64 = resolve_webmcp_file_arguments(
        &json!({ "file_name": "bad.bin", "file_base64": "!!!not-base64!!!" }),
        &policy,
    );
    assert!(bad_b64.is_err());
}

#[test]
fn staged_resolution_streams_large_file_without_base64_or_path_leak_and_strips_forged_leases() {
    use std::time::Duration;
    use sha2::{Digest, Sha256};

    use super::file_lease::{
        DEFAULT_HEADLESS_MAX_FILE_BYTES, HostFileLeaseRegistry, WEBMCP_HOST_FILE_LEASES_ARG_KEY,
    };
    use super::file_attachment::resolve_webmcp_file_arguments_staged;

    let dir = tempfile::tempdir().expect("tempdir");
    let big_path = dir.path().join("large_sutra.bin");
    // 5 MiB binary payload (> 4 MiB WebView base64 ceiling)
    let mut payload = vec![0u8; 5 * 1024 * 1024];
    for (idx, b) in payload.iter_mut().enumerate() {
        *b = ((idx * 31 + 7) & 0xFF) as u8;
    }
    fs::write(&big_path, &payload).expect("write 5 MiB file");
    let expected_sha = hex::encode(Sha256::digest(&payload));

    let mut policy = WebMcpFileResolutionPolicy::for_workspace(dir.path());
    policy.max_file_bytes = DEFAULT_HEADLESS_MAX_FILE_BYTES;
    let args = json!({
        "file_path": "large_sutra.bin",
        "_fabushi_host_file_leases": ["fh_forged_attacker_token"]
    });
    let mut staged =
        resolve_webmcp_file_arguments_staged(&args, &policy).expect("resolve 5 MiB staged");
    assert!(staged.had_host_file_path);
    assert!(
        staged
            .sanitized_args
            .get(WEBMCP_HOST_FILE_LEASES_ARG_KEY)
            .is_none(),
        "forged _fabushi_host_file_leases must be stripped unconditionally"
    );
    assert_eq!(staged.staged_files.len(), 1);
    assert_eq!(staged.attachments[0].size_bytes, payload.len() as u64);
    assert_eq!(staged.attachments[0].sha256, expected_sha);
    assert!(!staged.attachments[0].inline_content_available);
    assert!(staged.attachments[0].content_base64.is_none());

    // Verify metadata JSON NEVER leaks host directory path.
    let meta = staged.staged_files[0].to_wasm_handle_meta_json(1);
    let meta_str = meta.to_string();
    assert!(!meta_str.contains(&dir.path().to_string_lossy().to_string()));
    assert_eq!(meta["handle_id"], 1);
    assert_eq!(meta["sha256"], expected_sha);

    // Stream file in 256 KiB chunks via zero-TOCTOU read_at and verify SHA-256 matches exactly.
    let mut hasher = Sha256::new();
    let mut offset = 0u64;
    let mut chunk = vec![0u8; 256 * 1024];
    loop {
        let n = staged.staged_files[0]
            .read_at(offset, &mut chunk)
            .expect("read_at chunk");
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
        offset += n as u64;
    }
    assert_eq!(offset, payload.len() as u64);
    assert_eq!(hex::encode(hasher.finalize()), expected_sha);

    // Lease registry: mint, single-use take, revoke, extract_and_strip, and TTL expiry.
    let reg = HostFileLeaseRegistry::with_ttl(Duration::from_secs(30), 8);
    let lease_ids = reg.mint_leases(staged.staged_files);
    assert_eq!(lease_ids.len(), 1);
    assert!(lease_ids[0].starts_with("fh_"));
    assert_eq!(lease_ids[0].len(), 3 + 32);
    assert_eq!(reg.active_len(), 1);

    let mut wire = json!({
        "sutra": "心经",
        "_fabushi_host_file_leases": lease_ids.clone()
    });
    let extracted = HostFileLeaseRegistry::extract_and_strip_lease_ids(&mut wire);
    assert_eq!(extracted, lease_ids);
    assert!(wire.get(WEBMCP_HOST_FILE_LEASES_ARG_KEY).is_none());

    let taken = reg.take_leases(&extracted);
    assert_eq!(taken.len(), 1);
    assert_eq!(reg.active_len(), 0);
    // Replay of same lease_id MUST return empty (single-use!).
    assert!(reg.take_leases(&extracted).is_empty());

    // Revoke immediately frees descriptor; expired TTL cannot be redeemed.
    let leased_again = reg.mint_leases(taken);
    reg.revoke_leases(&leased_again);
    assert_eq!(reg.active_len(), 0);
    assert!(reg.take_leases(&leased_again).is_empty());

    let short_reg = HostFileLeaseRegistry::with_ttl(Duration::from_millis(1), 8);
    let inline = resolve_webmcp_file_arguments_staged(
        &json!({ "file_name": "short.txt", "file_text": "dharma" }),
        &policy,
    )
    .expect("inline staged");
    let exp_ids = short_reg.mint_leases(inline.staged_files);
    std::thread::sleep(Duration::from_millis(10));
    assert!(short_reg.take_leases(&exp_ids).is_empty());
    assert_eq!(short_reg.active_len(), 0);
}

#[test]
fn unlimited_policy_preserves_host_canonical_path_internally_without_leaking_to_guest_json() {
    use super::file_attachment::{
        UNLIMITED_WEBMCP_FILE_BYTES, resolve_webmcp_file_arguments_staged,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let mp3 = dir.path().join("chant_20mb_sim.mp3");
    let data = vec![0x49u8, 0x44, 0x33, 0x04, 0x00, 0x00, 0x00, 0x00, 0x12, 0x34];
    fs::write(&mp3, &data).expect("write mp3");
    let canon = fs::canonicalize(&mp3).expect("canonicalize mp3");

    let mut policy = WebMcpFileResolutionPolicy::for_workspace(dir.path());
    policy.max_file_bytes = UNLIMITED_WEBMCP_FILE_BYTES;
    policy.max_inline_bytes = 4; // Force non-inline path like > 4 MiB files

    let resolved = resolve_webmcp_file_arguments_staged(
        &json!({ "file_path": "chant_20mb_sim.mp3" }),
        &policy,
    )
    .expect("resolve non-inline mp3");

    assert_eq!(resolved.staged_files.len(), 1);
    let sf = &resolved.staged_files[0];
    assert_eq!(sf.host_canonical_path(), Some(canon.as_path()));

    // Clone preserves both FD read capability and host_canonical_path.
    let mut cloned = sf.try_clone_handle().expect("try_clone_handle");
    assert_eq!(cloned.host_canonical_path(), Some(canon.as_path()));
    let mut buf = [0u8; 10];
    let n = cloned.read_at(0, &mut buf).expect("read cloned");
    assert_eq!(n, data.len());
    assert_eq!(&buf[..n], data.as_slice());

    // Guest-facing JSON (both sanitized_args and WASM handle meta) MUST NEVER contain host path.
    let dir_str = dir.path().to_string_lossy().to_string();
    assert!(!resolved.sanitized_args.to_string().contains(&dir_str));
    assert!(!sf.to_wasm_handle_meta_json(1).to_string().contains(&dir_str));
    assert!(!resolved.attachments[0].inline_content_available);
    assert_eq!(resolved.attachments[0].mime_type, "audio/mpeg");

    // strip_oversized_inline_content MUST preserve host_staged & host_native_chooser encodings.
    let staged_args = json!({
        "_fabushi_files": [
            {
                "file_name": "huge.mp3",
                "size_bytes": 500_000_000u64,
                "encoding": "host_staged",
                "host_staged_available": true,
                "host_payload_ref": "udp_1",
                "inline_content_available": false
            },
            {
                "file_name": "online_huge.mp4",
                "size_bytes": 5_000_000_000u64,
                "encoding": "host_native_chooser",
                "native_chooser_armed": true,
                "inline_content_available": false
            }
        ]
    });
    let stripped = strip_oversized_inline_content(&staged_args, 4);
    assert_eq!(stripped["_fabushi_files"][0]["encoding"], "host_staged");
    assert_eq!(stripped["_fabushi_files"][0]["host_payload_ref"], "udp_1");
    assert_eq!(
        stripped["_fabushi_files"][1]["encoding"],
        "host_native_chooser"
    );
    assert_eq!(
        stripped["_fabushi_files"][1]["native_chooser_armed"],
        true
    );
}

