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
