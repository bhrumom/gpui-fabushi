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
