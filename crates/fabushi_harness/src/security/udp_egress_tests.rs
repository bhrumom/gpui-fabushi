use std::sync::Arc;

use super::*;

#[test]
fn tun_bypass_env_defaults_enabled_and_honors_explicit_opt_out() {
    assert!(parse_udp_tun_bypass_env(None));
    assert!(parse_udp_tun_bypass_env(Some("")));
    assert!(parse_udp_tun_bypass_env(Some("1")));
    assert!(parse_udp_tun_bypass_env(Some("true")));
    assert!(!parse_udp_tun_bypass_env(Some("0")));
    assert!(!parse_udp_tun_bypass_env(Some("false")));
    assert!(!parse_udp_tun_bypass_env(Some("FALSE")));
    assert!(!parse_udp_tun_bypass_env(Some("no")));
    assert!(!parse_udp_tun_bypass_env(Some("off")));
}

#[test]
fn virtual_and_tunnel_interface_classifier_distinguishes_physical_vs_tun() {
    for virt in [
        "lo",
        "lo0",
        "utun0",
        "utun4",
        "tun0",
        "tap0",
        "wg0",
        "tailscale0",
        "ipsec0",
        "ppp0",
        "awdl0",
        "llw0",
        "ap1",
        "anpi0",
        "bridge100",
        "vmenet0",
        "docker0",
        "br-a1b2c3",
        "veth1234",
        "singbox_tun",
        "mihomo",
        "clash0",
        "v2ray_tun",
    ] {
        assert!(
            is_virtual_or_tunnel_interface(virt),
            "expected `{virt}` to be classified as virtual/tunnel"
        );
    }

    for phys in [
        "en0", "en5", "en10", "eth0", "enp0s3", "wlan0", "wlp2s0", "pdp_ip0",
    ] {
        assert!(
            !is_virtual_or_tunnel_interface(phys),
            "expected `{phys}` to be classified as physical"
        );
    }
}

#[test]
fn macos_netstat_parser_bypasses_v2rayn_utun_split_and_hijacked_default_routes() {
    // Case 1: v2rayN / sing-box TUN with split routes (0/1, 128.0/1 -> utun4) + en0 default
    let split_route_table = "\
Routing tables

Internet:
Destination        Gateway            Flags               Netif Expire
0/1                utun4              USc                 utun4
default            192.168.1.1        UGScg                 en0
default            link#24            UCSIg               utun4
default            192.168.1.1        UGScIg                en0
127                127.0.0.1          UCS                   lo0
128.0/1            utun4              USc                 utun4
";
    assert_eq!(
        parse_macos_netstat_default_physical_iface(split_route_table).as_deref(),
        Some("en0")
    );

    // Case 2: TUN hijacks unscoped `default` via utun5, demoting Ethernet en5 & Wi-Fi en0 to IFSCOPE (`I`)
    let hijacked_default = "\
Routing tables

Internet:
Destination        Gateway            Flags               Netif Expire
default            utun5              UGScg               utun5
default            10.0.0.1           UGScIg                en5
default            192.168.1.1        UGScIg                en0
";
    assert_eq!(
        parse_macos_netstat_default_physical_iface(hijacked_default).as_deref(),
        Some("en5")
    );

    // Case 3: Older macOS / BSD column layout with Refs & Use columns
    let legacy_cols = "\
Internet:
Destination        Gateway            Flags        Refs      Use   Netif Expire
default            utun3              UGSc            1        0   utun3
default            192.168.50.1       UGScI           4      120     en0
";
    assert_eq!(
        parse_macos_netstat_default_physical_iface(legacy_cols).as_deref(),
        Some("en0")
    );

    // Case 4: Reject / Blackhole / non-UP routes are ignored
    let rejected_routes = "\
Internet:
Destination        Gateway            Flags               Netif Expire
default            192.168.1.1        UGScR                 en9
default            192.168.1.1        UGScB                 en8
default            192.168.1.1        UGScIg                en0
";
    assert_eq!(
        parse_macos_netstat_default_physical_iface(rejected_routes).as_deref(),
        Some("en0")
    );

    // Case 5: IPv6 routing table with utun and en0
    let ipv6_table = "\
Internet6:
Destination                             Gateway                         Flags               Netif Expire
default                                 fe80::%utun4                    UGcg                utun4
default                                 fe80::1%en0                     UGcIg                 en0
";
    assert_eq!(
        parse_macos_netstat_default_physical_iface(ipv6_table).as_deref(),
        Some("en0")
    );
}

#[test]
fn windows_adapter_parser_skips_wintun_and_selects_physical_nic() {
    let sample = "\
27\tsingbox_tun\tWintun Userspace Tunnel\tFalse
19\tvEthernet (WSL)\tHyper-V Virtual Ethernet Adapter\tTrue
12\tWi-Fi\tIntel(R) Wi-Fi 6E AX211 160MHz\tFalse
8\t以太网\tRealtek PCIe GbE Family Controller\tFalse
";
    let resolved = parse_windows_egress_adapter_output(sample).expect("physical nic");
    assert_eq!(
        resolved,
        PhysicalEgressInterface {
            name: "Wi-Fi".to_string(),
            index: 12,
        }
    );

    let cn_eth = "\
31\tv2rayN-TUN\tWintun Userspace Tunnel\tFalse
8\t以太网\tRealtek PCIe GbE Family Controller\tFalse
";
    let resolved_cn = parse_windows_egress_adapter_output(cn_eth).expect("cn physical eth");
    assert_eq!(resolved_cn.index, 8);
    assert_eq!(resolved_cn.name, "以太网");
}

#[test]
fn linux_proc_net_route_parsers_skip_tun_and_reject_entries() {
    let v4 = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
tun0\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
enp0s3\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
";
    assert_eq!(
        parse_linux_proc_net_route_default_physical_iface(v4).as_deref(),
        Some("enp0s3")
    );

    let v6 = "\
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200 lo
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 0000000a 00000001 00000000 00000003 tun0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000064 00000001 00000000 00000003 enp0s3
";
    assert_eq!(
        parse_linux_proc_net_ipv6_route_default_physical_iface(v6).as_deref(),
        Some("enp0s3")
    );
}

#[tokio::test]
async fn pool_reuses_same_local_udp_socket_across_public_targets_and_supports_fallback() {
    let pool = UdpEgressSocketPool::new();
    let ip1: IpAddr = "45.83.75.1".parse().expect("ip1");
    let ip2: IpAddr = "8.8.8.8".parse().expect("ip2");

    let sock1 = pool.acquire_for_public_ip(ip1).await.expect("acquire 1");
    let sock2 = pool.acquire_for_public_ip(ip2).await.expect("acquire 2");
    assert_eq!(
        sock1.socket().local_addr().expect("addr1"),
        sock2.socket().local_addr().expect("addr2"),
        "pool should reuse the same UDP socket/ephemeral port across consecutive countries"
    );

    pool.invalidate(ip1);
    let sock3 = pool.acquire_for_public_ip(ip1).await.expect("acquire 3");
    assert!(!Arc::ptr_eq(&sock1, &sock3));

    let fallback = UdpEgressSocketPool::bind_unbound_fallback(ip1)
        .await
        .expect("bind fallback");
    assert!(!fallback.bypassed_tunnel());
    pool.install_unbound_fallback(ip1, Arc::clone(&fallback));
    let sock4 = pool.acquire_for_public_ip(ip1).await.expect("acquire 4");
    assert!(Arc::ptr_eq(&fallback, &sock4));
}

#[tokio::test]
async fn pool_never_pins_physical_interface_for_loopback_targets() {
    let pool = UdpEgressSocketPool::new();
    let loopback: IpAddr = "127.0.0.1".parse().expect("loopback");
    let sock = pool
        .acquire_for_public_ip(loopback)
        .await
        .expect("acquire loopback");
    assert!(
        !sock.bypassed_tunnel(),
        "loopback addresses must never be pinned to a physical NIC"
    );
}
