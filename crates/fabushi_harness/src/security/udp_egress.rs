//! Physical-interface UDP egress binding and reusable socket pool for direct-to-IP
//! broadcasts (`net.udp.send` / `net.udp.sendBatch`).
//!
//! Why this exists:
//! - On macOS / Windows when a system-wide TUN VPN or proxy client (such as v2rayN,
//!   sing-box, Clash, Surge, or WireGuard) is active, unbound `0.0.0.0:0` UDP sockets
//!   follow the virtual `utun*` / Wintun route into the proxy's userspace TUN stack,
//!   causing high CPU/battery drain and unnecessary proxy traffic consumption.
//! - Binding public-IP UDP sockets directly to the active physical egress interface via
//!   native unprivileged OS socket options (`IP_BOUND_IF` / `IPV6_BOUND_IF` on macOS,
//!   `IP_UNICAST_IF` / `IPV6_UNICAST_IF` on Windows, best-effort `SO_BINDTODEVICE` on
//!   Linux) bypasses TUN virtual interfaces at the kernel routing layer while keeping
//!   TUN mode fully functional for all other traffic.
//! - Reusing the bound `UdpSocket` across calls avoids ephemeral port churn and
//!   per-country socket creation overhead, while refreshing interface discovery on a
//!   bounded TTL and automatically falling back to an unbound OS socket if the physical
//!   interface becomes unreachable.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::net::UdpSocket;

/// Environment toggle allowing operators to opt out of automatic TUN bypass
/// (`FABUSHI_UDP_BYPASS_TUN=0` or `false` forces standard OS routing).
pub const UDP_BYPASS_TUN_ENV_VAR: &str = "FABUSHI_UDP_BYPASS_TUN";

/// How often the pool re-probes the active physical egress interface so Wi-Fi/Ethernet
/// handoffs are detected without spawning OS probes on every packet/country.
const INTERFACE_REFRESH_TTL: Duration = Duration::from_secs(15);

/// Maximum wait time for an OS route-table probe before falling back to unbound routing.
#[cfg(any(target_os = "macos", target_os = "windows"))]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Resolved physical (non-VPN / non-TUN / non-loopback) egress network interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalEgressInterface {
    pub name: String,
    pub index: u32,
}

/// A reusable UDP socket paired with the physical egress interface it was bound to (if any).
#[derive(Debug)]
pub struct BoundUdpSocket {
    socket: Arc<UdpSocket>,
    egress_interface: Option<PhysicalEgressInterface>,
}

impl BoundUdpSocket {
    pub fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    pub fn egress_interface(&self) -> Option<&PhysicalEgressInterface> {
        self.egress_interface.as_ref()
    }

    pub fn bypassed_tunnel(&self) -> bool {
        self.egress_interface.is_some()
    }
}

#[derive(Debug)]
struct PoolEntry {
    bound: Arc<BoundUdpSocket>,
    checked_at: Instant,
    bypass_enabled: bool,
}

#[derive(Debug, Default)]
struct PoolState {
    v4: Option<PoolEntry>,
    v6: Option<PoolEntry>,
}

/// Thread-safe reusable UDP egress socket pool supporting automatic TUN bypass and
/// transparent fallback on network transitions.
#[derive(Debug, Default)]
pub struct UdpEgressSocketPool {
    inner: Mutex<PoolState>,
}

impl UdpEgressSocketPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquires a reusable UDP socket for a globally routable public destination IP.
    ///
    /// When TUN bypass is enabled (default), binds the socket to the active physical
    /// egress interface so traffic exits directly through the physical NIC instead of
    /// entering `utun*` / Wintun virtual interfaces.
    pub async fn acquire_for_public_ip(&self, ip: IpAddr) -> Result<Arc<BoundUdpSocket>, String> {
        let is_v6 = ip.is_ipv6();
        let bypass_enabled = is_udp_tun_bypass_enabled() && browser_policy::is_public_ip(ip);

        {
            let guard = self.inner.lock();
            let slot = if is_v6 { &guard.v6 } else { &guard.v4 };
            if let Some(entry) = slot
                && entry.bypass_enabled == bypass_enabled
                && entry.checked_at.elapsed() < INTERFACE_REFRESH_TTL
            {
                return Ok(Arc::clone(&entry.bound));
            }
        }

        let desired_iface = if bypass_enabled {
            discover_physical_egress_interface(is_v6).await
        } else {
            None
        };

        {
            let mut guard = self.inner.lock();
            let slot = if is_v6 { &mut guard.v6 } else { &mut guard.v4 };
            if let Some(entry) = slot.as_mut()
                && entry.bypass_enabled == bypass_enabled
                && entry.bound.egress_interface == desired_iface
            {
                entry.checked_at = Instant::now();
                return Ok(Arc::clone(&entry.bound));
            }
        }

        let bound = Arc::new(bind_udp_socket(ip, desired_iface).await?);

        {
            let mut guard = self.inner.lock();
            let slot = if is_v6 { &mut guard.v6 } else { &mut guard.v4 };
            *slot = Some(PoolEntry {
                bound: Arc::clone(&bound),
                checked_at: Instant::now(),
                bypass_enabled,
            });
        }

        Ok(bound)
    }

    /// Evicts the cached socket for the address family of `ip` (e.g. after a fatal
    /// `send_to` error caused by a Wi-Fi/Ethernet transition).
    pub fn invalidate(&self, ip: IpAddr) {
        let mut guard = self.inner.lock();
        if ip.is_ipv6() {
            guard.v6 = None;
        } else {
            guard.v4 = None;
        }
    }

    /// Binds a fresh unbound OS UDP socket without interface pinning for fallback retry.
    pub async fn bind_unbound_fallback(ip: IpAddr) -> Result<Arc<BoundUdpSocket>, String> {
        Ok(Arc::new(bind_udp_socket(ip, None).await?))
    }

    /// Temporarily caches an unbound fallback socket for `INTERFACE_REFRESH_TTL` after
    /// a physical-bound socket failed fatally (e.g. corporate VPN-only networks where
    /// direct physical egress is firewalled), avoiding repeated chunk-0 failures while
    /// automatically re-probing after the TTL expires.
    pub fn install_unbound_fallback(&self, ip: IpAddr, fallback: Arc<BoundUdpSocket>) {
        let mut guard = self.inner.lock();
        let slot = if ip.is_ipv6() {
            &mut guard.v6
        } else {
            &mut guard.v4
        };
        *slot = Some(PoolEntry {
            bound: fallback,
            checked_at: Instant::now(),
            bypass_enabled: is_udp_tun_bypass_enabled() && browser_policy::is_public_ip(ip),
        });
    }

    /// Binds an IPv4 UDP socket pinned to the cached/active physical LAN interface for
    /// `net.udp.fieldBroadcast` (`255.255.255.255:9999` / `239.255.108.108:9999`) so LAN
    /// field broadcasts also exit via the physical NIC instead of a VPN `utun*` interface.
    pub async fn bind_ipv4_broadcast_socket(&self) -> Result<BoundUdpSocket, String> {
        let probe_ip = IpAddr::V4(std::net::Ipv4Addr::new(1, 1, 1, 1));
        let cached_iface = if is_udp_tun_bypass_enabled() {
            let existing = {
                let guard = self.inner.lock();
                guard
                    .v4
                    .as_ref()
                    .filter(|e| e.bypass_enabled && e.checked_at.elapsed() < INTERFACE_REFRESH_TTL)
                    .and_then(|e| e.bound.egress_interface.clone())
            };
            match existing {
                Some(iface) => Some(iface),
                None => discover_physical_egress_interface(false).await,
            }
        } else {
            None
        };
        bind_udp_socket(probe_ip, cached_iface).await
    }
}

/// Parses an environment variable value for `FABUSHI_UDP_BYPASS_TUN`.
/// Defaults to `true` unless explicitly disabled with `"0"`, `"false"`, `"no"`, or `"off"`.
pub fn parse_udp_tun_bypass_env(raw: Option<&str>) -> bool {
    let Some(val) = raw else {
        return true;
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return true;
    }
    !matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Returns whether physical-interface TUN bypass is enabled for direct UDP broadcasts.
pub fn is_udp_tun_bypass_enabled() -> bool {
    let raw = std::env::var(UDP_BYPASS_TUN_ENV_VAR).ok();
    parse_udp_tun_bypass_env(raw.as_deref())
}

/// Returns `true` if `iface` looks like a loopback, VPN/TUN/TAP tunnel, proxy virtual
/// interface, peer-to-peer link, or container/VM bridge that should NOT be chosen as a
/// physical direct-egress NIC.
pub fn is_virtual_or_tunnel_interface(iface: &str) -> bool {
    let s = iface.trim().to_ascii_lowercase();
    if s.is_empty() || s == "lo" || s.starts_with("lo0") || s.starts_with("loopback") {
        return true;
    }
    const VIRTUAL_PREFIXES: &[&str] = &[
        "utun", "tun", "tap", "wg", "tailscale", "ts0", "zt", "ipsec", "ppp", "feth", "gif",
        "stf", "sing", "mihomo", "clash", "v2ray", "xray", "nekoray", "flclash", "meta", "awdl",
        "llw", "anpi", "bridge", "vmenet", "vmnet", "vboxnet", "xhc", "pktap", "iptap", "docker",
        "br-", "veth", "virbr", "cni", "flannel", "kube", "podman", "dummy", "lxcbr", "incusbr",
    ];
    if VIRTUAL_PREFIXES.iter().any(|p| s.starts_with(p)) {
        return true;
    }
    // macOS virtual AP interface (`ap0`, `ap1`, ...) without blocking arbitrary names.
    if let Some(rest) = s.strip_prefix("ap")
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

/// Returns `true` if a Windows network adapter (name + description + virtual flag) is
/// a loopback, TUN/Wintun/VPN, or VM/hypervisor virtual adapter.
pub fn is_virtual_or_tunnel_windows_adapter(
    name: &str,
    description: &str,
    is_virtual: bool,
) -> bool {
    if is_virtual || is_virtual_or_tunnel_interface(name) {
        return true;
    }
    let combined = format!(
        "{} {}",
        name.trim().to_ascii_lowercase(),
        description.trim().to_ascii_lowercase()
    );
    const VIRTUAL_KEYWORDS: &[&str] = &[
        "wintun", "sing-box", "singbox", "v2ray", "xray", "clash", "mihomo", "tap-windows",
        "tap-win", "openvpn", "wireguard", "tailscale", "zerotier", "nordlynx", "mullvad",
        "protonvpn", "tunnel", "vpn", "hyper-v", "vethernet", "vmware", "virtualbox", "loopback",
        "teredo", "isatap", "pseudo-interface", "km-test",
    ];
    VIRTUAL_KEYWORDS.iter().any(|kw| combined.contains(kw))
}

/// Parses macOS `netstat -rn -f inet` or `netstat -rn -f inet6` output and returns the
/// highest-priority physical (non-VPN / non-TUN) default egress interface name (e.g. `en0`).
///
/// Works cleanly when v2rayN / sing-box / Clash TUN installs split routes (`0/1`, `128.0/1`)
/// OR replaces the unscoped `default` route with `utun*` while preserving the scoped (`I`)
/// physical default route (`default <gw> UGScIg en0`).
pub fn parse_macos_netstat_default_physical_iface(stdout: &str) -> Option<String> {
    let mut gateway_col: Option<usize> = None;
    let mut flags_col: Option<usize> = None;
    let mut netif_col: Option<usize> = None;

    let mut primary_gateway_candidate: Option<String> = None;
    let mut fallback_up_candidate: Option<String> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.is_empty() {
            continue;
        }
        if cols[0].eq_ignore_ascii_case("Destination") {
            gateway_col = cols.iter().position(|c| c.eq_ignore_ascii_case("Gateway"));
            flags_col = cols.iter().position(|c| c.eq_ignore_ascii_case("Flags"));
            netif_col = cols.iter().position(|c| c.eq_ignore_ascii_case("Netif"));
            continue;
        }
        let (Some(gw_idx), Some(fl_idx), Some(if_idx)) = (gateway_col, flags_col, netif_col) else {
            continue;
        };
        if !matches!(cols[0], "default" | "0.0.0.0/0" | "::/0") {
            continue;
        }
        let Some(&gateway) = cols.get(gw_idx) else {
            continue;
        };
        let Some(&flags) = cols.get(fl_idx) else {
            continue;
        };
        let Some(&netif) = cols.get(if_idx) else {
            continue;
        };
        // Route must be UP (`U`) and neither Reject (`R`) nor Blackhole (`B`).
        if !flags.contains('U') || flags.contains('R') || flags.contains('B') {
            continue;
        }
        if is_virtual_or_tunnel_interface(netif) {
            continue;
        }
        if flags.contains('G') && !gateway.starts_with("link#") {
            if primary_gateway_candidate.is_none() {
                primary_gateway_candidate = Some(netif.to_string());
            }
        } else if fallback_up_candidate.is_none() {
            fallback_up_candidate = Some(netif.to_string());
        }
    }

    primary_gateway_candidate.or(fallback_up_candidate)
}

/// Parses Windows PowerShell tab-separated `<IfIndex>\t<Name>\t<Description>\t<Virtual>`
/// rows (already sorted by lowest route+interface metric) into the best physical interface.
pub fn parse_windows_egress_adapter_output(stdout: &str) -> Option<PhysicalEgressInterface> {
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(4, '\t');
        let index_str = parts.next()?.trim();
        let name = parts.next()?.trim();
        let desc = parts.next().unwrap_or("").trim();
        let virt_str = parts.next().unwrap_or("false").trim();

        let Ok(index) = index_str.parse::<u32>() else {
            continue;
        };
        if index == 0 || name.is_empty() {
            continue;
        }
        let is_virtual = virt_str.eq_ignore_ascii_case("true");
        if is_virtual_or_tunnel_windows_adapter(name, desc, is_virtual) {
            continue;
        }
        return Some(PhysicalEgressInterface {
            name: name.to_string(),
            index,
        });
    }
    None
}

/// Parses Linux `/proc/net/route` and returns the lowest-metric physical default IPv4
/// egress interface (skipping `tun*`, `wg*`, `tailscale*`, `docker*`, `lo`, etc.).
pub fn parse_linux_proc_net_route_default_physical_iface(contents: &str) -> Option<String> {
    const RTF_UP: u32 = 0x0001;
    const RTF_GATEWAY: u32 = 0x0002;
    const RTF_REJECT: u32 = 0x0200;

    let mut best: Option<(u8, u32, String)> = None;
    for raw_line in contents.lines().skip(1) {
        let cols: Vec<&str> = raw_line.split_whitespace().collect();
        if cols.len() < 8 {
            continue;
        }
        let iface = cols[0];
        let dest = cols[1];
        let flags_hex = cols[3];
        let metric_str = cols[6];
        let mask = cols[7];

        if dest != "00000000" || mask != "00000000" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        if (flags & RTF_UP) == 0 || (flags & RTF_REJECT) != 0 {
            continue;
        }
        if is_virtual_or_tunnel_interface(iface) {
            continue;
        }
        let metric = metric_str.parse::<u32>().unwrap_or(u32::MAX);
        let tier: u8 = if (flags & RTF_GATEWAY) != 0 { 0 } else { 1 };
        let candidate = (tier, metric, iface.to_string());
        if best
            .as_ref()
            .is_none_or(|cur| (candidate.0, candidate.1) < (cur.0, cur.1))
        {
            best = Some(candidate);
        }
    }
    best.map(|(_, _, name)| name)
}

/// Parses Linux `/proc/net/ipv6_route` and returns the lowest-metric physical default IPv6
/// egress interface.
pub fn parse_linux_proc_net_ipv6_route_default_physical_iface(contents: &str) -> Option<String> {
    const RTF_UP: u32 = 0x0001;
    const RTF_GATEWAY: u32 = 0x0002;
    const RTF_REJECT: u32 = 0x0200;

    let mut best: Option<(u8, u32, String)> = None;
    for raw_line in contents.lines() {
        let cols: Vec<&str> = raw_line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let dest = cols[0];
        let prefix_len = cols[1];
        let metric_hex = cols[5];
        let flags_hex = cols[8];
        let iface = cols[9];

        if dest != "00000000000000000000000000000000" || prefix_len != "00" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        if (flags & RTF_UP) == 0 || (flags & RTF_REJECT) != 0 {
            continue;
        }
        if is_virtual_or_tunnel_interface(iface) {
            continue;
        }
        let metric = u32::from_str_radix(metric_hex, 16).unwrap_or(u32::MAX);
        let tier: u8 = if (flags & RTF_GATEWAY) != 0 { 0 } else { 1 };
        let candidate = (tier, metric, iface.to_string());
        if best
            .as_ref()
            .is_none_or(|cur| (candidate.0, candidate.1) < (cur.0, cur.1))
        {
            best = Some(candidate);
        }
    }
    best.map(|(_, _, name)| name)
}

async fn bind_udp_socket(
    target_ip: IpAddr,
    physical_iface: Option<PhysicalEgressInterface>,
) -> Result<BoundUdpSocket, String> {
    let bind_addr = match target_ip {
        IpAddr::V4(_) => "0.0.0.0:0",
        IpAddr::V6(_) => "[::]:0",
    };
    let socket = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| format!("failed to bind local UDP socket ({bind_addr}): {e}"))?;

    let bound_iface = if let Some(iface) = physical_iface {
        match apply_physical_egress_binding(&socket, target_ip, &iface) {
            Ok(()) => {
                tracing::debug!(
                    iface = %iface.name,
                    if_index = iface.index,
                    ipv6 = target_ip.is_ipv6(),
                    "Bound direct UDP egress socket to physical interface (bypassing TUN)"
                );
                Some(iface)
            }
            Err(err) => {
                tracing::debug!(
                    iface = %iface.name,
                    if_index = iface.index,
                    error = %err,
                    "Physical-interface UDP socket binding unavailable; falling back to default OS routing"
                );
                None
            }
        }
    } else {
        None
    };

    Ok(BoundUdpSocket {
        socket: Arc::new(socket),
        egress_interface: bound_iface,
    })
}

#[cfg(target_os = "macos")]
async fn discover_physical_egress_interface(is_ipv6: bool) -> Option<PhysicalEgressInterface> {
    let task = tokio::task::spawn_blocking(move || {
        let family = if is_ipv6 { "inet6" } else { "inet" };
        let output = std::process::Command::new("/usr/sbin/netstat")
            .args(["-rn", "-f", family])
            .output()
            .or_else(|_| {
                std::process::Command::new("netstat")
                    .args(["-rn", "-f", family])
                    .output()
            })
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let name = parse_macos_netstat_default_physical_iface(&stdout)?;
        let c_name = std::ffi::CString::new(name.as_str()).ok()?;
        // SAFETY: `c_name` is a valid NUL-terminated C string; `if_nametoindex` returns 0 on error.
        let index = unsafe { libc::if_nametoindex(c_name.as_ptr()) };
        if index == 0 {
            return None;
        }
        Some(PhysicalEgressInterface { name, index })
    });
    match tokio::time::timeout(PROBE_TIMEOUT, task).await {
        Ok(Ok(res)) => res,
        _ => None,
    }
}

#[cfg(target_os = "windows")]
async fn discover_physical_egress_interface(is_ipv6: bool) -> Option<PhysicalEgressInterface> {
    let task = tokio::task::spawn_blocking(move || {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let ps_script = if is_ipv6 {
            "Get-NetRoute -AddressFamily IPv6 -DestinationPrefix '::/0' -ErrorAction SilentlyContinue | Where-Object { $_.NextHop -ne '::' } | Sort-Object { $_.RouteMetric + $_.InterfaceMetric } | ForEach-Object { $a = Get-NetAdapter -InterfaceIndex $_.InterfaceIndex -ErrorAction SilentlyContinue; if ($a -and $a.Status -eq 'Up') { \"{0}`t{1}`t{2}`t{3}\" -f $_.InterfaceIndex, $a.Name, $a.InterfaceDescription, $a.Virtual } }"
        } else {
            "Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue | Where-Object { $_.NextHop -ne '0.0.0.0' } | Sort-Object { $_.RouteMetric + $_.InterfaceMetric } | ForEach-Object { $a = Get-NetAdapter -InterfaceIndex $_.InterfaceIndex -ErrorAction SilentlyContinue; if ($a -and $a.Status -eq 'Up') { \"{0}`t{1}`t{2}`t{3}\" -f $_.InterfaceIndex, $a.Name, $a.InterfaceDescription, $a.Virtual } }"
        };
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                ps_script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_windows_egress_adapter_output(&stdout)
    });
    match tokio::time::timeout(PROBE_TIMEOUT, task).await {
        Ok(Ok(res)) => res,
        _ => None,
    }
}

#[cfg(target_os = "linux")]
async fn discover_physical_egress_interface(is_ipv6: bool) -> Option<PhysicalEgressInterface> {
    let task = tokio::task::spawn_blocking(move || {
        let name = if is_ipv6 {
            let contents = std::fs::read_to_string("/proc/net/ipv6_route").ok()?;
            parse_linux_proc_net_ipv6_route_default_physical_iface(&contents)?
        } else {
            let contents = std::fs::read_to_string("/proc/net/route").ok()?;
            parse_linux_proc_net_route_default_physical_iface(&contents)?
        };
        let c_name = std::ffi::CString::new(name.as_str()).ok()?;
        // SAFETY: `c_name` is a valid NUL-terminated C string; `if_nametoindex` returns 0 on error.
        let index = unsafe { libc::if_nametoindex(c_name.as_ptr()) };
        if index == 0 {
            return None;
        }
        Some(PhysicalEgressInterface { name, index })
    });
    task.await.ok().flatten()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
async fn discover_physical_egress_interface(_is_ipv6: bool) -> Option<PhysicalEgressInterface> {
    None
}

#[cfg(target_os = "macos")]
fn apply_physical_egress_binding(
    socket: &UdpSocket,
    target_ip: IpAddr,
    iface: &PhysicalEgressInterface,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    let fd = socket.as_raw_fd();
    let idx: libc::c_uint = iface.index;
    let (level, optname) = match target_ip {
        IpAddr::V4(_) => (libc::IPPROTO_IP, libc::IP_BOUND_IF),
        IpAddr::V6(_) => (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF),
    };
    // SAFETY: `fd` is a live UDP socket owned by `socket`, and `idx` is a valid 4-byte
    // `c_uint` interface index expected by Darwin `IP_BOUND_IF` / `IPV6_BOUND_IF`.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            optname,
            (&idx as *const libc::c_uint).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_uint>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "windows")]
fn apply_physical_egress_binding(
    socket: &UdpSocket,
    target_ip: IpAddr,
    iface: &PhysicalEgressInterface,
) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;

    const IPPROTO_IP: i32 = 0;
    const IPPROTO_IPV6: i32 = 41;
    const IP_UNICAST_IF: i32 = 31;
    const IPV6_UNICAST_IF: i32 = 31;

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn setsockopt(
            s: usize,
            level: i32,
            optname: i32,
            optval: *const u8,
            optlen: i32,
        ) -> i32;
    }

    // Per Microsoft WinSock2 documentation:
    // - IPv4 `IP_UNICAST_IF` takes the 4-byte interface index in network byte order (`htonl`).
    // - IPv6 `IPV6_UNICAST_IF` takes the 4-byte interface index in host byte order.
    let (level, optname, optval): (i32, i32, u32) = match target_ip {
        IpAddr::V4(_) => (IPPROTO_IP, IP_UNICAST_IF, iface.index.to_be()),
        IpAddr::V6(_) => (IPPROTO_IPV6, IPV6_UNICAST_IF, iface.index),
    };
    // SAFETY: `socket.as_raw_socket()` is a live WinSock UDP handle and `optval` is a
    // 4-byte `u32` expected by `IP_UNICAST_IF` / `IPV6_UNICAST_IF`.
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            level,
            optname,
            (&optval as *const u32).cast::<u8>(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn apply_physical_egress_binding(
    socket: &UdpSocket,
    _target_ip: IpAddr,
    iface: &PhysicalEgressInterface,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    let c_name = std::ffi::CString::new(iface.name.as_str()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "interface name contains interior NUL byte",
        )
    })?;
    let bytes = c_name.as_bytes_with_nul();
    // SAFETY: `socket.as_raw_fd()` is a live UDP socket and `bytes` is a NUL-terminated
    // interface name slice passed to `SO_BINDTODEVICE`. Unprivileged Linux processes
    // normally receive `EPERM`, which the caller cleanly degrades to unbound routing.
    let rc = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            bytes.as_ptr().cast::<libc::c_void>(),
            bytes.len() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn apply_physical_egress_binding(
    _socket: &UdpSocket,
    _target_ip: IpAddr,
    _iface: &PhysicalEgressInterface,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "physical-interface UDP egress binding is unsupported on this platform",
    ))
}

#[cfg(test)]
#[path = "udp_egress_tests.rs"]
mod tests;
