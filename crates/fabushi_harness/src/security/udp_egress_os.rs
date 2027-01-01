//! OS-specific physical-interface route discovery and UDP socket option helpers
//! (`IP_BOUND_IF` / `IP_UNICAST_IF` / `SO_BINDTODEVICE` and `SO_RCVBUF` / `SO_SNDBUF`).

use std::net::IpAddr;

use tokio::net::UdpSocket;

use super::PhysicalEgressInterface;

/// Maximum wait time for an OS route-table probe before falling back to unbound routing.
#[cfg(any(target_os = "macos", target_os = "windows"))]
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(target_os = "windows")]
#[link(name = "ws2_32")]
unsafe extern "system" {
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
}

#[cfg(target_os = "macos")]
pub(super) async fn discover_physical_egress_interface(
    is_ipv6: bool,
) -> Option<PhysicalEgressInterface> {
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
        let name = super::parse_macos_netstat_default_physical_iface(&stdout)?;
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
pub(super) async fn discover_physical_egress_interface(
    is_ipv6: bool,
) -> Option<PhysicalEgressInterface> {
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
        super::parse_windows_egress_adapter_output(&stdout)
    });
    match tokio::time::timeout(PROBE_TIMEOUT, task).await {
        Ok(Ok(res)) => res,
        _ => None,
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn discover_physical_egress_interface(
    is_ipv6: bool,
) -> Option<PhysicalEgressInterface> {
    let task = tokio::task::spawn_blocking(move || {
        let name = if is_ipv6 {
            let contents = std::fs::read_to_string("/proc/net/ipv6_route").ok()?;
            super::parse_linux_proc_net_ipv6_route_default_physical_iface(&contents)?
        } else {
            let contents = std::fs::read_to_string("/proc/net/route").ok()?;
            super::parse_linux_proc_net_route_default_physical_iface(&contents)?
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
pub(super) async fn discover_physical_egress_interface(
    _is_ipv6: bool,
) -> Option<PhysicalEgressInterface> {
    None
}

#[cfg(target_os = "macos")]
pub(super) fn apply_physical_egress_binding(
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
pub(super) fn apply_physical_egress_binding(
    socket: &UdpSocket,
    target_ip: IpAddr,
    iface: &PhysicalEgressInterface,
) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;

    const IPPROTO_IP: i32 = 0;
    const IPPROTO_IPV6: i32 = 41;
    const IP_UNICAST_IF: i32 = 31;
    const IPV6_UNICAST_IF: i32 = 31;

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
pub(super) fn apply_physical_egress_binding(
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
pub(super) fn apply_physical_egress_binding(
    _socket: &UdpSocket,
    _target_ip: IpAddr,
    _iface: &PhysicalEgressInterface,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "physical-interface UDP egress binding is unsupported on this platform",
    ))
}

/// Best-effort kernel buffer sizing (`SO_RCVBUF` and `SO_SNDBUF`) for high-throughput local
/// UDP bursts, stepping down gracefully if the OS enforces a lower `maxsockbuf` ceiling.
#[cfg(unix)]
pub(super) fn tune_udp_socket_buffers(socket: &UdpSocket, target_bytes: usize) {
    use std::os::fd::AsRawFd;

    let fd = socket.as_raw_fd();
    let ladder = [
        target_bytes,
        target_bytes.min(512 * 1024),
        target_bytes.min(256 * 1024),
        target_bytes.min(128 * 1024),
        target_bytes.min(64 * 1024),
    ];
    for optname in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        let mut last_tried = 0usize;
        for candidate in ladder {
            if candidate == 0 || candidate == last_tried {
                continue;
            }
            last_tried = candidate;
            let size = candidate.min(libc::c_int::MAX as usize) as libc::c_int;
            // SAFETY: `fd` is a live UDP socket owned by `socket`, and `size` is a valid
            // `c_int` buffer size hint for `SO_RCVBUF`/`SO_SNDBUF`.
            let rc = unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    optname,
                    (&size as *const libc::c_int).cast::<libc::c_void>(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            if rc == 0 {
                break;
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub(super) fn tune_udp_socket_buffers(socket: &UdpSocket, target_bytes: usize) {
    use std::os::windows::io::AsRawSocket;

    const SOL_SOCKET: i32 = 0xffff;
    const SO_SNDBUF: i32 = 0x1001;
    const SO_RCVBUF: i32 = 0x1002;
    let ladder = [
        target_bytes,
        target_bytes.min(512 * 1024),
        target_bytes.min(256 * 1024),
    ];
    for optname in [SO_RCVBUF, SO_SNDBUF] {
        let mut last_tried = 0usize;
        for candidate in ladder {
            if candidate == 0 || candidate == last_tried {
                continue;
            }
            last_tried = candidate;
            let size = candidate.min(i32::MAX as usize) as i32;
            // SAFETY: `socket.as_raw_socket()` is a live WinSock UDP handle and `size` is
            // a valid 4-byte `i32` buffer size hint for `SO_RCVBUF`/`SO_SNDBUF`.
            let rc = unsafe {
                setsockopt(
                    socket.as_raw_socket() as usize,
                    SOL_SOCKET,
                    optname,
                    (&size as *const i32).cast::<u8>(),
                    std::mem::size_of::<i32>() as i32,
                )
            };
            if rc == 0 {
                break;
            }
        }
    }
}

#[cfg(not(any(unix, target_os = "windows")))]
pub(super) fn tune_udp_socket_buffers(_socket: &UdpSocket, _target_bytes: usize) {}
