use super::*;

#[test]
fn udp_target_validator_enforces_public_ip_and_safe_ports() {
    assert!(parse_validated_public_udp_target("1.0.1.0", 9999).is_ok());
    assert!(parse_validated_public_udp_target("8.8.8.8", 9999).is_ok());
    assert!(parse_validated_public_udp_target("127.0.0.1", 9999).is_err());
    assert!(parse_validated_public_udp_target("10.0.0.1", 9999).is_err());
    assert!(parse_validated_public_udp_target("192.168.1.1", 9999).is_err());
    assert!(parse_validated_public_udp_target("169.254.169.254", 9999).is_err());
    assert!(parse_validated_public_udp_target("example.com", 9999).is_err());
    assert!(parse_validated_public_udp_target("8.8.8.8", 53).is_err());
    assert!(parse_validated_public_udp_target("8.8.8.8", 123).is_err());
    assert!(parse_validated_public_udp_target("8.8.8.8", 1900).is_err());
    assert!(parse_validated_public_udp_target("8.8.8.8", 5353).is_err());
    assert!(parse_validated_public_udp_target("8.8.8.8", 11211).is_err());
}

#[tokio::test]
async fn udp_datagram_fragmentation_delivers_exact_bytes_over_real_os_socket() {
    let receiver = UdpSocket::bind("127.0.0.1:0").await.expect("bind receiver");
    let recv_addr = receiver.local_addr().expect("receiver addr");
    let sender = UdpSocket::bind("127.0.0.1:0").await.expect("bind sender");

    let payload: Vec<u8> = (0..5_000u32).map(|i| (i % 251) as u8).collect();
    let recv_task = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut pkt_sizes = Vec::new();
        let mut buf = [0u8; 2048];
        for _ in 0..4 {
            let (n, _) = tokio::time::timeout(Duration::from_secs(2), receiver.recv_from(&mut buf))
                .await
                .expect("recv timeout")
                .expect("recv_from");
            pkt_sizes.push(n);
            got.extend_from_slice(&buf[..n]);
        }
        (got, pkt_sizes)
    });

    let stats = send_datagrams_with_socket(&sender, recv_addr, &payload)
        .await
        .expect("send datagrams");
    assert_eq!(stats.packets_sent, 4);
    assert_eq!(stats.bytes_sent, 5_000);
    assert_eq!(stats.failed_packets, 0);

    let (received, pkt_sizes) = recv_task.await.expect("join receiver");
    assert_eq!(pkt_sizes, vec![1400, 1400, 1400, 800]);
    assert_eq!(received, payload);
}

#[tokio::test]
async fn stage_host_file_zero_copy_read_slice_isolation_and_multi_gb_stage_begin() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as B64;
    use serde_json::json;
    use std::sync::Arc;
    use tempfile::TempDir;

    use crate::apps::tests::{build_sample_signed_fapp, sample_manifest};
    use crate::apps::{
        AppPlatform, AppStorageStore, FABUSHI_HOST_PROTOCOL_V1, FabushiAppInstaller,
        FappVerificationPolicy, HostBridgeDispatcher, HostBridgeRequest, InstallOptions,
        generate_ed25519_keypair,
    };
    use crate::miniapp::file_attachment::{
        UNLIMITED_WEBMCP_FILE_BYTES, WebMcpFileResolutionPolicy,
        resolve_webmcp_file_arguments_staged,
    };

    let tmp = TempDir::new().expect("tempdir");
    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    let policy = FappVerificationPolicy::default().with_trusted_key("k1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).expect("installer"));
    let storage =
        Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "dev-1").expect("storage"));

    for (app_id, slug) in [("com.fabushi.host-a", "host-a"), ("com.fabushi.host-b", "host-b")] {
        let mut manifest = sample_manifest(app_id, slug, "1.0.0");
        manifest.capabilities.optional.push("net.udp".to_string());
        let pkg = build_sample_signed_fapp(manifest, "<html></html>", &sk, "k1");
        installer
            .install_from_bytes(&pkg, &policy, &InstallOptions::default())
            .expect("install app");
    }

    let dispatcher = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    // 1. Stage a real 300 KiB local file zero-copy via `stage_host_file_for_app`.
    let data_dir = tmp.path().join("files");
    std::fs::create_dir_all(&data_dir).expect("mkdir files");
    let sample_path = data_dir.join("chant.mp3");
    let payload: Vec<u8> = (0..300_000u32).map(|i| ((i * 37 + 11) & 0xFF) as u8).collect();
    std::fs::write(&sample_path, &payload).expect("write chant.mp3");

    let mut file_policy = WebMcpFileResolutionPolicy::for_workspace(&data_dir);
    file_policy.max_file_bytes = UNLIMITED_WEBMCP_FILE_BYTES;
    file_policy.max_inline_bytes = 1024;
    let resolved = resolve_webmcp_file_arguments_staged(
        &json!({ "file_path": "chant.mp3" }),
        &file_policy,
    )
    .expect("resolve staged");
    let staged_file = resolved.staged_files.into_iter().next().expect("1 staged file");
    let info = dispatcher.stage_host_file_for_app("com.fabushi.host-a", staged_file);
    assert_eq!(info.bytes, payload.len() as u64);
    assert_eq!(info.storage_kind, "host_file");
    assert_eq!(info.sha256, resolved.attachments[0].sha256);

    // 2. Owner app reads arbitrary slices via `net.udp.readStagedSlice` and matches exact bytes.
    let read_res = dispatcher
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "r1".to_string(),
            app_id: "com.fabushi.host-a".to_string(),
            method: "net.udp.readStagedSlice".to_string(),
            params: json!({
                "payloadRef": info.payload_ref,
                "offset": 100_000u64,
                "length": 65_536u64
            }),
        })
        .await;
    assert!(read_res.ok, "owner readStagedSlice failed: {read_res:?}");
    let r = read_res.result.expect("result");
    assert_eq!(r["length"], 65_536);
    assert_eq!(r["totalBytes"], payload.len() as u64);
    assert_eq!(r["offset"], 100_000);
    let decoded = B64.decode(r["payloadBase64"].as_str().unwrap()).expect("b64");
    assert_eq!(decoded, payload[100_000..165_536]);

    // 3. Cross-app read MUST fail closed (isolated per app_id).
    let cross_res = dispatcher
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "r2".to_string(),
            app_id: "com.fabushi.host-b".to_string(),
            method: "net.udp.readStagedSlice".to_string(),
            params: json!({
                "payloadRef": info.payload_ref,
                "offset": 0,
                "length": 1024
            }),
        })
        .await;
    assert!(!cross_res.ok, "cross-app readStagedSlice must be denied");

    // 4. `net.udp.stageBegin` accepts > 100 MiB (5 GiB u64) without failing on old 100 MiB cap.
    let five_gb: u64 = 5 * 1024 * 1024 * 1024;
    let begin_res = dispatcher
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "b1".to_string(),
            app_id: "com.fabushi.host-a".to_string(),
            method: "net.udp.stageBegin".to_string(),
            params: json!({ "totalBytes": five_gb }),
        })
        .await;
    assert!(begin_res.ok, "5 GiB stageBegin must succeed: {begin_res:?}");
    let upload_id = begin_res.result.unwrap()["uploadId"]
        .as_str()
        .unwrap()
        .to_string();
    let abort_res = dispatcher
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "a1".to_string(),
            app_id: "com.fabushi.host-a".to_string(),
            method: "net.udp.stageAbort".to_string(),
            params: json!({ "uploadId": upload_id }),
        })
        .await;
    assert!(abort_res.ok);
}

