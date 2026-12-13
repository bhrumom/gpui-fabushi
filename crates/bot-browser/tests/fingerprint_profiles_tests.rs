use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bot_browser::orchestrator::{BotBrowserOrchestrator, OrchestratorConfig};
use bot_browser::{
    BotBrowserError, CefEngineHostPool, ContextKind, CreateFingerprintProfileInput,
    CredentialVault, CursorKind, ENGINE_REVISION, EngineMsg, FileMasterKeyStore,
    FingerprintProfileManager, HostMsg, LocalProxyBridge, OpenTabOptions, PROXY_BRIDGE_REALM,
    PermissionScope, ProxyBridgeManager, ProxyCredentials, RemoteProxyConfig, TabSnapshot,
    UnlockedUserVaultKey, UpdateFingerprintProfilePatch, UserVaultCategory,
    build_cdp_fingerprint_bundle, socks5_handshake_connect,
};
use browser_policy::{
    AuditGrade, ExitGeoHint, NoiseMode, OsFamily, ProxyProfileSpec, ProxyProtocol,
    WebRtcPolicyMode, is_valid_noise_seed_hex, validate_proxy_endpoint,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn open_test_manager(dir: &std::path::Path) -> FingerprintProfileManager {
    let key_store = FileMasterKeyStore::new(dir.join("vault-master.key"));
    let vault = Arc::new(
        CredentialVault::open(dir.join("vault.db"), &key_store).expect("open disk vault"),
    );
    FingerprintProfileManager::open(dir, vault).expect("open fingerprint profile manager")
}

#[test]
fn sqlite_crud_seed_stability_vault_redaction_and_chromium_sync() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let secret_pass = "UltraSecretProxyPass_99812!";
    let secret_user = "res_user_8842";

    let created_id: String;
    let initial_seed: String;
    {
        let mgr = open_test_manager(tmp.path());
        assert!(!FingerprintProfileManager::list_templates().is_empty());

        let proxy = ProxyProfileSpec {
            protocol: ProxyProtocol::Socks5,
            host: "us-proxy.example.com".to_owned(),
            port: 1080,
            credential_ref: None,
            has_credentials: false,
            bypass_list: vec![],
            remote_dns: true,
            fail_closed: true,
        };
        let input = CreateFingerprintProfileInput {
            name: Some("US Shop Account".to_owned()),
            template_id: Some("macos_15_m3_pro".to_owned()),
            notes: Some("Primary storefront account".to_owned()),
            color_hue: Some(158),
            proxy: Some(proxy),
            proxy_username: Some(secret_user.to_owned()),
            proxy_password: Some(secret_pass.to_owned()),
            timezone: Some("America/New_York".to_owned()),
            locale: Some("en-US".to_owned()),
            webrtc_mode: Some(WebRtcPolicyMode::DisableNonProxiedUdp),
            tags: Some(vec!["ecommerce".to_owned(), "us-east".to_owned()]),
            bot_accessible: Some(true),
            chromium_major: Some(156),
            ..Default::default()
        };

        // Debug representation of input MUST redact credentials.
        let input_dbg = format!("{input:?}");
        assert!(!input_dbg.contains(secret_pass));
        assert!(!input_dbg.contains(secret_user));

        let rec = mgr.create_profile(input).expect("create profile");
        created_id = rec.spec.profile_id.clone();
        initial_seed = rec.spec.noise_seed_hex.clone();

        assert!(is_valid_noise_seed_hex(&initial_seed));
        assert_eq!(rec.spec.name, "US Shop Account");
        assert_eq!(rec.spec.os_family, OsFamily::MacOs);
        assert_eq!(rec.spec.chromium_major, 156);
        assert!(rec.spec.proxy.has_credentials);
        assert_eq!(
            rec.spec.proxy.credential_ref.as_deref(),
            Some(format!("vault:proxy:{created_id}").as_str())
        );
        assert_eq!(rec.last_audit_grade, Some(AuditGrade::Excellent));
        assert!(rec.storage_dir.exists());

        // Serialized JSON & Debug output MUST NEVER contain plaintext proxy password.
        let rec_json = serde_json::to_string(&rec).expect("serialize record");
        let rec_dbg = format!("{rec:?}");
        assert!(!rec_json.contains(secret_pass));
        assert!(!rec_json.contains(secret_user));
        assert!(!rec_dbg.contains(secret_pass));

        // Raw SQLite file bytes MUST NEVER contain plaintext proxy password.
        let raw_db = std::fs::read(mgr.db_path()).expect("read sqlite db bytes");
        assert!(
            !raw_db
                .windows(secret_pass.len())
                .any(|w| w == secret_pass.as_bytes()),
            "plaintext proxy password leaked into fingerprint_profiles.db!"
        );

        // Vault resolution returns decrypted credentials wrapped in Zeroizing.
        let resolved = mgr
            .resolve_proxy_credentials(&created_id)
            .expect("resolve creds")
            .expect("creds exist");
        assert_eq!(resolved.username, secret_user);
        assert_eq!(resolved.password, secret_pass);
        assert!(!format!("{resolved:?}").contains(secret_pass));

        // Space & bot bindings (space binding is exclusive across profiles).
        let second = mgr
            .create_profile(CreateFingerprintProfileInput {
                name: Some("EU Research".to_owned()),
                os_family: Some(OsFamily::Windows),
                ..Default::default()
            })
            .expect("create second profile");

        mgr.bind_space(&created_id, "space-alpha")
            .expect("bind space to first");
        assert_eq!(
            mgr.profile_for_space("space-alpha")
                .unwrap()
                .map(|r| r.spec.profile_id),
            Some(created_id.clone())
        );
        mgr.bind_space(&second.spec.profile_id, "space-alpha")
            .expect("rebind space to second");
        assert_eq!(
            mgr.profile_for_space("space-alpha")
                .unwrap()
                .map(|r| r.spec.profile_id),
            Some(second.spec.profile_id.clone())
        );
        assert!(
            mgr.get_profile(&created_id)
                .unwrap()
                .bound_space_ids
                .is_empty(),
            "space must be unbound from previous owner"
        );

        mgr.bind_bot(&created_id, "bot-shopper")
            .expect("bind bot");
        let bot_profiles = mgr.profiles_for_bot("bot-shopper").unwrap();
        assert_eq!(bot_profiles.len(), 1);
        assert_eq!(bot_profiles[0].spec.profile_id, created_id);
        mgr.unbind_bot(&created_id, "bot-shopper")
            .expect("unbind bot");
        assert!(mgr.profiles_for_bot("bot-shopper").unwrap().is_empty());

        // Update profile + auto-align exit geo.
        let updated = mgr
            .update_profile(
                &created_id,
                UpdateFingerprintProfilePatch {
                    name: Some("US Shop Account v2".to_owned()),
                    canvas_mode: Some(NoiseMode::ConsistentNoise),
                    ..Default::default()
                },
            )
            .expect("update profile");
        assert_eq!(updated.spec.name, "US Shop Account v2");
        assert_eq!(updated.spec.noise_seed_hex, initial_seed);

        let (aligned, report) = mgr
            .record_exit_geo_and_audit(
                &created_id,
                Some(ExitGeoHint {
                    exit_ip: Some("203.0.113.99".to_owned()),
                    country_code: Some("JP".to_owned()),
                    timezone: Some("Asia/Tokyo".to_owned()),
                    locale: Some("ja-JP".to_owned()),
                    latitude: Some(35.6895),
                    longitude: Some(139.6917),
                }),
                Some(42),
                true,
            )
            .expect("record exit geo");
        assert_eq!(aligned.spec.locale_geo.timezone, "Asia/Tokyo");
        assert_eq!(aligned.spec.locale_geo.locale, "ja-JP");
        assert_eq!(aligned.last_proxy_latency_ms, Some(42));
        assert!(report.score >= 90, "aligned profile must audit clean: {report:?}");

        // Clone creates fresh profile_id & fresh seed, and copies proxy credentials cleanly.
        let cloned = mgr
            .clone_profile(&created_id, Some("Cloned Account".to_owned()), true)
            .expect("clone profile");
        assert_ne!(cloned.spec.profile_id, created_id);
        assert_ne!(cloned.spec.noise_seed_hex, initial_seed);
        let cloned_creds = mgr
            .resolve_proxy_credentials(&cloned.spec.profile_id)
            .unwrap()
            .expect("cloned proxy creds");
        assert_eq!(cloned_creds.password, secret_pass);

        // Explicit seed regeneration produces a fresh valid seed.
        let regen = mgr.regenerate_seed(&cloned.spec.profile_id).unwrap();
        assert_ne!(regen.spec.noise_seed_hex, cloned.spec.noise_seed_hex);
        assert!(is_valid_noise_seed_hex(&regen.spec.noise_seed_hex));

        // Private/IMDS proxy targets MUST be hard-rejected on public protocols.
        for bad_host in ["127.0.0.1", "169.254.169.254", "10.0.0.5", "localhost"] {
            let err = mgr.set_proxy_with_credentials(
                &created_id,
                ProxyProfileSpec {
                    protocol: ProxyProtocol::Socks5,
                    host: bad_host.to_owned(),
                    port: 1080,
                    credential_ref: None,
                    has_credentials: false,
                    bypass_list: vec![],
                    remote_dns: true,
                    fail_closed: true,
                },
                None,
                None,
            );
            assert!(
                matches!(err, Err(BotBrowserError::PermissionDenied(_))),
                "private/IMDS proxy host `{bad_host}` must be blocked"
            );
        }
    }

    // Reopen from disk: seed remains stable, and runtime Chromium major bump auto-syncs UA & brands!
    {
        let reopened = open_test_manager(tmp.path());
        reopened.set_runtime_chromium_major(160);
        let loaded = reopened.get_profile(&created_id).expect("reload profile");
        assert_eq!(loaded.spec.noise_seed_hex, initial_seed);
        assert_eq!(loaded.spec.chromium_major, 160);
        assert!(
            loaded.spec.user_agent.contains("Chrome/160.0.0.0"),
            "UA must auto-sync to runtime Chromium major: {}",
            loaded.spec.user_agent
        );

        let audit = reopened.audit_profile(&created_id, Some(160), None).unwrap();
        assert!(audit.score >= 90, "synced audit should be clean: {audit:?}");

        // Deleting profile cleans up both SQLite row and vaulted proxy credential.
        assert!(reopened.delete_profile(&created_id, true).unwrap());
        assert!(reopened.get_profile(&created_id).is_err());
        assert!(reopened.resolve_proxy_credentials(&created_id).unwrap().is_none());
    }
}

#[test]
fn e2ee_fingerprint_profile_roundtrip_with_user_vault_category() {
    let dir_a = tempfile::tempdir().expect("dir_a");
    let dir_b = tempfile::tempdir().expect("dir_b");
    let mgr_a = open_test_manager(dir_a.path());
    let mgr_b = open_test_manager(dir_b.path());

    let profile = mgr_a
        .create_profile(CreateFingerprintProfileInput {
            name: Some("Synced Identity".to_owned()),
            template_id: Some("win11_desktop_rtx4060".to_owned()),
            proxy: Some(ProxyProfileSpec {
                protocol: ProxyProtocol::Http,
                host: "eu-proxy.example.com".to_owned(),
                port: 8080,
                credential_ref: None,
                has_credentials: false,
                bypass_list: vec![],
                remote_dns: true,
                fail_closed: true,
            }),
            proxy_username: Some("sync_user".to_owned()),
            proxy_password: Some("SyncSecret_4471!".to_owned()),
            ..Default::default()
        })
        .expect("create profile on device A");

    let root_key = UnlockedUserVaultKey::from_bytes([0x5Au8; 32]);
    let blob = mgr_a
        .seal_profile_for_e2ee(&profile.spec.profile_id, 42, 1, &root_key)
        .expect("seal e2ee blob");
    assert_eq!(blob.category, UserVaultCategory::FingerprintProfile);
    assert_eq!(blob.category.as_str(), "fingerprint_profile");
    assert_eq!(
        UserVaultCategory::from_str("fingerprint_profile").unwrap(),
        UserVaultCategory::FingerprintProfile
    );
    assert!(!blob.ciphertext_b64.contains("SyncSecret_4471!"));

    let imported = mgr_b
        .import_profile_from_e2ee_blob(42, &blob, &root_key)
        .expect("import blob on device B")
        .expect("imported profile record");
    assert_eq!(imported.spec.profile_id, profile.spec.profile_id);
    assert_eq!(imported.spec.noise_seed_hex, profile.spec.noise_seed_hex);
    assert!(imported.e2ee_synced);

    let imported_creds = mgr_b
        .resolve_proxy_credentials(&imported.spec.profile_id)
        .unwrap()
        .expect("imported proxy creds");
    assert_eq!(imported_creds.username, "sync_user");
    assert_eq!(imported_creds.password, "SyncSecret_4471!");

    // Tombstone payload deletes imported profile cleanly.
    let mut payload = mgr_a
        .export_e2ee_payload(&profile.spec.profile_id)
        .expect("export payload");
    payload.deleted = true;
    assert!(mgr_b.import_e2ee_payload(&payload).unwrap().is_none());
    assert!(mgr_b.get_profile(&profile.spec.profile_id).is_err());
}

#[tokio::test]
async fn proxy_bridge_policy_rejection_loopback_tunnel_and_socks5_atyp_0x03() {
    // 1. Direct & non-public public-protocol targets MUST be rejected by LocalProxyBridge::start.
    assert!(LocalProxyBridge::start("fp_dir", ProxyProfileSpec::direct(), None).await.is_err());
    let imds_spec = ProxyProfileSpec {
        protocol: ProxyProtocol::Socks5,
        host: "169.254.169.254".to_owned(),
        port: 1080,
        credential_ref: None,
        has_credentials: false,
        bypass_list: vec![],
        remote_dns: true,
        fail_closed: true,
    };
    assert!(matches!(
        LocalProxyBridge::start("fp_imds", imds_spec, None).await,
        Err(BotBrowserError::PermissionDenied(_))
    ));

    // 2. End-to-end LoopbackTunnel bridge over real 127.0.0.1 mock HTTP proxy + 407 auth + rotation.
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = upstream_listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move {
        let (mut sock, _) = upstream_listener.accept().await.unwrap();
        let mut buf = vec![0u8; 1024];
        let n = sock.read(&mut buf).await.unwrap();
        let head = String::from_utf8_lossy(&buf[..n]);
        assert!(head.starts_with("CONNECT api.example.com:443 HTTP/1.1"));
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .unwrap();
        let mut data = [0u8; 4];
        sock.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"PING");
        sock.write_all(b"PONG").await.unwrap();
    });

    let tunnel_spec = ProxyProfileSpec {
        protocol: ProxyProtocol::LoopbackTunnel,
        host: "127.0.0.1".to_owned(),
        port: upstream_port,
        credential_ref: None,
        has_credentials: false,
        bypass_list: vec![],
        remote_dns: true,
        fail_closed: true,
    };
    let mgr = ProxyBridgeManager::new();
    let cfg = mgr
        .ensure_bridge("fp_tunnel", &tunnel_spec, None)
        .await
        .expect("start loopback tunnel bridge")
        .expect("remote proxy config");
    assert_eq!(cfg.host, "127.0.0.1");
    assert_eq!(cfg.realm.as_deref(), Some(PROXY_BRIDGE_REALM));
    validate_proxy_endpoint(
        &cfg.host,
        cfg.port,
        cfg.username.as_deref(),
        cfg.password.as_deref(),
    )
    .expect("bridge config passes browser_policy::validate_proxy_endpoint");

    // Re-calling ensure_bridge with identical config reuses the exact same port & creds.
    let cfg_again = mgr
        .ensure_bridge("fp_tunnel", &tunnel_spec, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cfg, cfg_again);

    // Wrong credentials -> 407 Proxy Authentication Required.
    {
        let mut s = TcpStream::connect(("127.0.0.1", cfg.port)).await.unwrap();
        let bad_auth = BASE64_STANDARD.encode("wrong:creds");
        let req = format!(
            "CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\nProxy-Authorization: Basic {bad_auth}\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 407"));
    }

    // Valid credentials -> 200 tunnel established and bidirectional echo succeeds.
    {
        let mut s = TcpStream::connect(("127.0.0.1", cfg.port)).await.unwrap();
        let good_auth = BASE64_STANDARD.encode(format!(
            "{}:{}",
            cfg.username.as_deref().unwrap(),
            cfg.password.as_deref().unwrap()
        ));
        let req = format!(
            "CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\nProxy-Authorization: Basic {good_auth}\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut hdr = [0u8; 39];
        s.read_exact(&mut hdr).await.unwrap();
        assert!(String::from_utf8_lossy(&hdr).starts_with("HTTP/1.1 200"));
        s.write_all(b"PING").await.unwrap();
        let mut pong = [0u8; 4];
        s.read_exact(&mut pong).await.unwrap();
        assert_eq!(&pong, b"PONG");
    }
    upstream_task.await.unwrap();

    // Switching profile to Direct immediately stops the bridge (fail-closed).
    assert!(
        mgr.ensure_bridge("fp_tunnel", &ProxyProfileSpec::direct(), None)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(mgr.active_count(), 0);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(TcpStream::connect(("127.0.0.1", cfg.port)).await.is_err());

    // 3. Direct RFC 1928/1929 SOCKS5 handshake verification (ATYP = 0x03 domain name).
    let s5_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s5_addr = s5_listener.local_addr().unwrap();
    let s5_server = tokio::spawn(async move {
        let (mut sock, _) = s5_listener.accept().await.unwrap();
        let mut g = [0u8; 4];
        sock.read_exact(&mut g).await.unwrap();
        assert_eq!(g, [0x05, 0x02, 0x00, 0x02]);
        sock.write_all(&[0x05, 0x02]).await.unwrap();
        let mut auth = [0u8; 13];
        sock.read_exact(&mut auth).await.unwrap();
        assert_eq!(auth[0], 0x01);
        assert_eq!(&auth[2..7], b"alice");
        assert_eq!(&auth[8..13], b"s3crt");
        sock.write_all(&[0x01, 0x00]).await.unwrap();

        let mut req_hdr = [0u8; 4];
        sock.read_exact(&mut req_hdr).await.unwrap();
        assert_eq!(req_hdr, [0x05, 0x01, 0x00, 0x03]);
        let mut dlen = [0u8; 1];
        sock.read_exact(&mut dlen).await.unwrap();
        let mut dom = vec![0u8; usize::from(dlen[0])];
        sock.read_exact(&mut dom).await.unwrap();
        assert_eq!(dom, b"remote-only.example.invalid");
        let mut port_b = [0u8; 2];
        sock.read_exact(&mut port_b).await.unwrap();
        assert_eq!(u16::from_be_bytes(port_b), 443);
        sock.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
    });
    let mut s5_client = TcpStream::connect(s5_addr).await.unwrap();
    socks5_handshake_connect(
        &mut s5_client,
        "remote-only.example.invalid",
        443,
        Some(&ProxyCredentials {
            username: "alice".to_owned(),
            password: "s3crt".to_owned(),
        }),
    )
    .await
    .expect("socks5 ATYP=0x03 handshake must succeed");
    s5_server.await.unwrap();
}

#[test]
fn wire_protocol_serde_redaction_and_cdp_fingerprint_bundle() {
    assert_eq!(ENGINE_REVISION, 16);

    let tmp = tempfile::tempdir().unwrap();
    let mgr = open_test_manager(tmp.path());
    let rec = mgr
        .create_profile(CreateFingerprintProfileInput {
            name: Some("Wire Test".to_owned()),
            template_id: Some("linux_ubuntu_mesa_uhd".to_owned()),
            ..Default::default()
        })
        .unwrap();

    // ContextKind::FingerprintProfile redaction MUST strip proxy credentials completely.
    let raw_ctx = ContextKind::FingerprintProfile {
        profile_id: rec.spec.profile_id.clone(),
        proxy: Some(RemoteProxyConfig {
            host: "127.0.0.1".to_owned(),
            port: 49152,
            username: Some("ephemeral_u".to_owned()),
            password: Some("ephemeral_secret_p".to_owned()),
            realm: Some(PROXY_BRIDGE_REALM.to_owned()),
        }),
        accept_language: Some(rec.spec.locale_geo.accept_language.clone()),
    };
    let snap = TabSnapshot {
        tab_id: 7,
        url: "https://example.com".to_owned(),
        title: "Example".to_owned(),
        loading: false,
        can_go_back: false,
        can_go_forward: false,
        zoom: 1.0,
        cursor: CursorKind::Default,
        load_error: None,
        favicon: None,
        context: raw_ctx.clone(),
        preview: None,
        agent_driven: true,
        document: 1,
        audible: false,
    };
    let redacted_snap = snap.redacted();
    let redacted_json = serde_json::to_string(&redacted_snap).unwrap();
    assert!(!redacted_json.contains("ephemeral_secret_p"));
    assert!(!redacted_json.contains("ephemeral_u"));
    assert!(matches!(
        redacted_snap.context,
        ContextKind::FingerprintProfile { proxy: None, .. }
    ));
    assert_eq!(
        PermissionScope::from_context(&redacted_snap.context),
        PermissionScope::Session(format!("profile:{}", rec.spec.profile_id))
    );

    // HostMsg::OpenTab, SetProfileProxy, UpdateTabFingerprint serde roundtrip.
    let open_msg = HostMsg::OpenTab {
        tab_id: 1,
        url: "https://example.com".to_owned(),
        width_pt: 1280.0,
        height_pt: 800.0,
        scale: 2.0,
        focused: true,
        file_roots: vec![],
        context: raw_ctx,
        preview: None,
        agent_driven: true,
        isolated: true,
        allow_extension_pages: false,
        is_popup: false,
        ext_open_request_id: None,
        fingerprint: Some(rec.spec.clone()),
    };
    let open_json = serde_json::to_string(&open_msg).unwrap();
    let open_back: HostMsg = serde_json::from_str(&open_json).unwrap();
    assert!(matches!(
        open_back,
        HostMsg::OpenTab { fingerprint: Some(fp), .. } if fp.profile_id == rec.spec.profile_id
    ));

    let set_proxy = HostMsg::SetProfileProxy {
        profile_id: rec.spec.profile_id.clone(),
        proxy: None,
    };
    let sp_back: HostMsg =
        serde_json::from_str(&serde_json::to_string(&set_proxy).unwrap()).unwrap();
    assert!(matches!(
        sp_back,
        HostMsg::SetProfileProxy { ref profile_id, proxy: None } if profile_id == &rec.spec.profile_id
    ));

    let update_fp = HostMsg::UpdateTabFingerprint {
        tab_id: 1,
        fingerprint: rec.spec.clone(),
    };
    let uf_back: HostMsg =
        serde_json::from_str(&serde_json::to_string(&update_fp).unwrap()).unwrap();
    assert!(matches!(
        uf_back,
        HostMsg::UpdateTabFingerprint { tab_id: 1, .. }
    ));

    // EngineMsg::Ready backward compatibility when fingerprint_profiles is omitted.
    let old_ready_json = r#"{"type":"ready","chromium_major":156,"pid":1234}"#;
    let parsed_ready: EngineMsg = serde_json::from_str(old_ready_json).unwrap();
    assert!(matches!(
        parsed_ready,
        EngineMsg::Ready {
            chromium_major: 156,
            fingerprint_profiles: false,
            ..
        }
    ));

    // Chrome CDP fallback bundle delegates cleanly to browser_policy::build_fingerprint_*.
    let (cdp_cmds, stealth_js) = build_cdp_fingerprint_bundle(&rec.spec);
    assert!(cdp_cmds.iter().any(|c| c.method == "Emulation.setUserAgentOverride"));
    assert!(cdp_cmds.iter().any(|c| c.method == "Emulation.setTimezoneOverride"));
    assert!(stealth_js.contains("navigator"));
}

#[test]
fn host_pool_profile_isolation_lru_cap_and_orchestrator_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let engine_root = tmp.path().join("engine");
    let pool = Arc::new(CefEngineHostPool::with_limits(
        &data_dir,
        &engine_root,
        2,
        Duration::from_secs(60),
    ));

    let h1 = pool.get_or_create_host("fp_alpha", "en-US").unwrap();
    let h2 = pool.get_or_create_host("fp_beta", "ja-JP").unwrap();
    assert_ne!(h1.profile_dir(), h2.profile_dir());
    assert!(h1.profile_dir().starts_with(data_dir.join("fingerprint-profiles")));
    assert!(h2.profile_dir().starts_with(data_dir.join("fingerprint-profiles")));
    assert_eq!(h1.locale(), "en-US");
    assert_eq!(h2.locale(), "ja-JP");
    assert_eq!(pool.len(), 2);

    // Opening a tab with proxy context keeps CefTabState.context redacted!
    let tid = h1.open_tab_with_options(
        "https://example.com",
        OpenTabOptions::default()
            .with_agent_driven(true)
            .with_profile_id("fp_alpha")
            .with_context(ContextKind::FingerprintProfile {
                profile_id: "fp_alpha".to_owned(),
                proxy: Some(RemoteProxyConfig {
                    host: "127.0.0.1".to_owned(),
                    port: 44444,
                    username: Some("u".to_owned()),
                    password: Some("secret_bridge_pass".to_owned()),
                    realm: Some(PROXY_BRIDGE_REALM.to_owned()),
                }),
                accept_language: Some("en-US,en;q=0.9".to_owned()),
            }),
    );
    let tab_state = h1.tab(tid).expect("tab state exists");
    assert!(
        matches!(tab_state.context, ContextKind::FingerprintProfile { proxy: None, .. }),
        "CefTabState.context MUST be redacted in memory!"
    );

    // Adding a 3rd host under LRU cap=2 evicts idle `fp_beta` (0 tabs) rather than busy `fp_alpha` (1 tab).
    let _h3 = pool.get_or_create_host("fp_gamma", "de-DE").unwrap();
    assert_eq!(pool.len(), 2);
    assert!(pool.get_host("fp_alpha").is_some());
    assert!(pool.get_host("fp_gamma").is_some());
    assert!(pool.get_host("fp_beta").is_none());

    // Orchestrator runtime attachment & session profile binding validation.
    let key_store = FileMasterKeyStore::new(data_dir.join("vault-master.key"));
    let vault = Arc::new(CredentialVault::open(data_dir.join("vault.db"), &key_store).unwrap());
    let profile_mgr = Arc::new(FingerprintProfileManager::open(&data_dir, Arc::clone(&vault)).unwrap());
    let proxy_mgr = Arc::new(ProxyBridgeManager::new());
    let orch = BotBrowserOrchestrator::new(OrchestratorConfig::new(&data_dir), vault);
    orch.attach_fingerprint_runtime(
        Arc::clone(&profile_mgr),
        Arc::clone(&proxy_mgr),
        Arc::clone(&pool),
    );

    let created = profile_mgr
        .create_profile(CreateFingerprintProfileInput {
            name: Some("Orch Profile".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert!(orch.bind_session_profile("sess-1", "nonexistent_profile").is_err());
    orch.bind_session_profile("sess-1", &created.spec.profile_id)
        .expect("bind existing profile");
    assert_eq!(
        orch.active_session_profile("sess-1").as_deref(),
        Some(created.spec.profile_id.as_str())
    );
    assert_eq!(
        orch.unbind_session_profile("sess-1").as_deref(),
        Some(created.spec.profile_id.as_str())
    );
    assert!(orch.active_session_profile("sess-1").is_none());

    pool.shutdown_all();
    assert!(pool.is_empty());
}

#[tokio::test]
async fn session_factory_fails_closed_when_profile_id_configured_without_runtime() {
    use bot_browser::orchestrator::SessionTransportFactory;
    use bot_browser::{BotBrowserEvent, CefEngineSessionFactory};
    use tokio::sync::broadcast;

    let tmp = tempfile::tempdir().expect("tempdir");
    let factory = CefEngineSessionFactory::new();
    factory.configure_session_profile("sess-profile-missing-runtime", "fp_isolated_account");
    let (event_tx, _) = broadcast::channel::<BotBrowserEvent>(8);

    let err = factory
        .create_transport("sess-profile-missing-runtime", tmp.path(), None, &event_tx)
        .await
        .err()
        .expect("missing profile runtime MUST fail closed instead of falling back to default host");
    match err {
        BotBrowserError::Unavailable(msg) => {
            assert!(
                msg.contains("CefEngineHostPool") && msg.contains("fp_isolated_account"),
                "unexpected fail-closed error message: {msg}"
            );
        }
        other => panic!("expected BotBrowserError::Unavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn preferred_session_factory_fails_closed_for_profile_without_runtime() {
    use bot_browser::orchestrator::{PreferredBrowserSessionFactory, SessionTransportFactory};
    use bot_browser::BotBrowserEvent;
    use tokio::sync::broadcast;

    let tmp = tempfile::tempdir().expect("tempdir");
    let factory = PreferredBrowserSessionFactory::new();
    factory.configure_session_profile("sess-pref-missing-rt", "fp_chatgpt_second_account");
    let (event_tx, _) = broadcast::channel::<BotBrowserEvent>(8);

    let err = factory
        .create_transport("sess-pref-missing-rt", tmp.path(), None, &event_tx)
        .await
        .err()
        .expect("PreferredBrowserSessionFactory MUST fail closed when fingerprint runtime is missing");
    let msg = err.to_string();
    assert!(
        msg.contains("fp_chatgpt_second_account"),
        "fail-closed error must mention requested profile_id, got: {msg}"
    );
}

#[test]
fn cef_host_tab_health_reports_profile_id_and_isolated_status() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data_dir = tmp.path().join("data");
    let engine_root = tmp.path().join("engine");
    let host = bot_browser::engine::CefEngineHost::new_with_engine_root(&data_dir, &engine_root);

    let default_tid = host.open_tab("https://chatgpt.com", false, false);
    let default_health = host.tab_health(default_tid);
    assert_eq!(default_health.profile_id, None);
    assert_eq!(default_health.isolated, Some(false));

    let fp_tid = host.open_tab_with_options(
        "https://chatgpt.com",
        OpenTabOptions::default()
            .with_agent_driven(true)
            .with_profile_id("fp_chatgpt_second")
            .with_context(ContextKind::FingerprintProfile {
                profile_id: "fp_chatgpt_second".to_owned(),
                proxy: None,
                accept_language: Some("en-US,en;q=0.9".to_owned()),
            }),
    );
    let fp_health = host.tab_health(fp_tid);
    assert_eq!(fp_health.profile_id.as_deref(), Some("fp_chatgpt_second"));
    assert_eq!(fp_health.isolated, Some(true));
}

