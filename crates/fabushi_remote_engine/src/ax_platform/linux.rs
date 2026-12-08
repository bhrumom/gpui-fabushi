//! Linux display server detection, window discovery (`hyprctl` / `wmctrl` / `xdotool`),
//! and honest AT-SPI availability probing.
//!
//! Production paths NEVER fabricate fake accessibility nodes or fake windows.

use crate::ax_platform::{
    DisplayServerKind, PlatformAppRecord, PlatformAxNode, PlatformWindowRecord,
    find_binary_on_path, run_bounded_probe_command,
};
use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_PROBE_BYTES: usize = 256 * 1024;
const MAX_XDOTOOL_WINDOWS: usize = 64;

/// Snapshot of Linux desktop / accessibility tooling detected on the current host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxDesktopProbe {
    pub display_server: DisplayServerKind,
    pub wayland_display: Option<String>,
    pub hyprland_signature: Option<String>,
    pub x11_display: Option<String>,
    pub hyprctl_path: Option<PathBuf>,
    pub wmctrl_path: Option<PathBuf>,
    pub xdotool_path: Option<PathBuf>,
    pub busctl_path: Option<PathBuf>,
    pub gdbus_path: Option<PathBuf>,
    pub atspi_bus_detected: bool,
    pub window_discovery_backend: Option<String>,
    pub a11y_limitation: Option<String>,
    pub background_input_limitation: Option<String>,
}

/// Probes the current Linux desktop session environment without spawning any shell.
pub fn probe_linux_desktop() -> LinuxDesktopProbe {
    let wayland_display = non_empty_env("WAYLAND_DISPLAY");
    let hyprland_signature = non_empty_env("HYPRLAND_INSTANCE_SIGNATURE");
    let x11_display = non_empty_env("DISPLAY");
    let session_type = non_empty_env("XDG_SESSION_TYPE");

    let display_server = if wayland_display.is_some()
        || hyprland_signature.is_some()
        || session_type
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("wayland"))
    {
        DisplayServerKind::Wayland
    } else if x11_display.is_some()
        || session_type
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("x11"))
    {
        DisplayServerKind::X11
    } else {
        DisplayServerKind::Headless
    };

    let hyprctl_path = find_binary_on_path("hyprctl");
    let wmctrl_path = find_binary_on_path("wmctrl");
    let xdotool_path = find_binary_on_path("xdotool");
    let busctl_path = find_binary_on_path("busctl");
    let gdbus_path = find_binary_on_path("gdbus");

    let window_discovery_backend = if hyprland_signature.is_some() && hyprctl_path.is_some() {
        Some("hyprctl".to_string())
    } else if x11_display.is_some() && wmctrl_path.is_some() {
        Some("wmctrl".to_string())
    } else if x11_display.is_some() && xdotool_path.is_some() {
        Some("xdotool".to_string())
    } else {
        None
    };

    let atspi_bus_detected = probe_atspi_dbus(&busctl_path, &gdbus_path);

    let a11y_limitation = if !atspi_bus_detected {
        Some(format!(
            "AT-SPI2 D-Bus accessibility bus (org.a11y.Bus) is not active on this Linux {} session",
            display_server.as_str()
        ))
    } else {
        Some(
            "AT-SPI2 bus detected, but native D-Bus accessibility tree traversal adapter is not yet enabled; window enumeration remains available via host compositor/X11 tools"
                .to_string(),
        )
    };

    let background_input_limitation = match display_server {
        DisplayServerKind::Wayland => Some(
            "Wayland security model blocks unfocused background input injection; foreground focus or portal/sandbox is required"
                .to_string(),
        ),
        DisplayServerKind::X11 => {
            if xdotool_path.is_some() {
                Some(
                    "X11 xdotool detected, but deterministic non-focus-stealing background input is limited to XSendEvent-compatible windows; pixel input requires foreground focus"
                        .to_string(),
                )
            } else {
                Some(
                    "X11 background input requires xdotool or AT-SPI2 actions; only foreground input is currently available"
                        .to_string(),
                )
            }
        }
        _ => Some(
            "No active X11 or Wayland display session detected for background GUI input".to_string(),
        ),
    };

    LinuxDesktopProbe {
        display_server,
        wayland_display,
        hyprland_signature,
        x11_display,
        hyprctl_path,
        wmctrl_path,
        xdotool_path,
        busctl_path,
        gdbus_path,
        atspi_bus_detected,
        window_discovery_backend,
        a11y_limitation,
        background_input_limitation,
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn probe_atspi_dbus(busctl: &Option<PathBuf>, gdbus: &Option<PathBuf>) -> bool {
    if is_headless_test_env() {
        return false;
    }
    if non_empty_env("DBUS_SESSION_BUS_ADDRESS").is_none()
        && non_empty_env("XDG_RUNTIME_DIR").is_none()
    {
        return false;
    }
    if let Some(path) = busctl {
        if let Ok(out) = run_bounded_probe_command(
            path,
            &["--user", "status", "org.a11y.Bus"],
            Duration::from_millis(800),
            16 * 1024,
        ) {
            if !out.timed_out && out.exit_code == Some(0) {
                return true;
            }
        }
    }
    if let Some(path) = gdbus {
        if let Ok(out) = run_bounded_probe_command(
            path,
            &[
                "call",
                "--session",
                "--dest",
                "org.freedesktop.DBus",
                "--object-path",
                "/org/freedesktop/DBus",
                "--method",
                "org.freedesktop.DBus.NameHasOwner",
                "org.a11y.Bus",
            ],
            Duration::from_millis(800),
            16 * 1024,
        ) {
            if !out.timed_out && out.exit_code == Some(0) && out.stdout.contains("true") {
                return true;
            }
        }
    }
    false
}

fn parse_hex_or_hash_window_id(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        if let Ok(val) = u64::from_str_radix(hex, 16) {
            if val > 0 {
                return val;
            }
        }
    }
    if let Ok(val) = trimmed.parse::<u64>() {
        if val > 0 {
            return val;
        }
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in trimmed.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash.max(1)
}

/// Parses `hyprctl clients -j` JSON output into platform window records.
pub fn parse_hyprctl_clients_json(raw: &str) -> EngineResult<Vec<PlatformWindowRecord>> {
    let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|err| {
        RemoteEngineError::Other(format!("failed to parse hyprctl clients JSON: {err}"))
    })?;
    let arr = parsed.as_array().ok_or_else(|| {
        RemoteEngineError::Other("hyprctl clients JSON did not return an array".to_string())
    })?;

    let mut windows = Vec::with_capacity(arr.len());
    for item in arr {
        let pid = item
            .get("pid")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if pid <= 0 {
            continue;
        }
        let address = item
            .get("address")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        if address.is_empty() {
            continue;
        }
        let app_name = item
            .get("class")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| item.get("initialClass").and_then(serde_json::Value::as_str))
            .unwrap_or("unknown")
            .to_string();
        let title = item
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let at_x = item
            .get("at")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0) as i32;
        let at_y = item
            .get("at")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.get(1))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0) as i32;
        let size_w = item
            .get("size")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
            .max(0) as i32;
        let size_h = item
            .get("size")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.get(1))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
            .max(0) as i32;
        let display_id = item
            .get("monitor")
            .and_then(serde_json::Value::as_i64)
            .and_then(|m| u32::try_from(m).ok());
        let is_focused = item
            .get("focusHistoryID")
            .and_then(serde_json::Value::as_i64)
            .is_some_and(|id| id == 0);
        let hidden = item
            .get("hidden")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let mapped = item
            .get("mapped")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);

        windows.push(PlatformWindowRecord {
            window_id: parse_hex_or_hash_window_id(address),
            pid: pid as u32,
            app_name,
            title,
            bounds: [at_x, at_y, size_w, size_h],
            display_id,
            scale_factor_x100: 100,
            is_focused,
            is_minimized: hidden,
            is_visible: mapped && !hidden,
        });
    }
    Ok(windows)
}

/// Parses `wmctrl -lpG` output into platform window records.
/// Format per line: `<win_hex> <desktop> <pid> <x> <y> <w> <h> <host> <title...>`
pub fn parse_wmctrl_lpg_output(
    raw: &str,
    active_x11_window_dec: Option<u64>,
) -> Vec<PlatformWindowRecord> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(win_hex) = parts.next() else { continue };
        let Some(desktop_str) = parts.next() else { continue };
        let Some(pid_str) = parts.next() else { continue };
        let Some(x_str) = parts.next() else { continue };
        let Some(y_str) = parts.next() else { continue };
        let Some(w_str) = parts.next() else { continue };
        let Some(h_str) = parts.next() else { continue };
        let Some(_host) = parts.next() else { continue };

        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        if pid == 0 {
            continue;
        }
        let x = x_str.parse::<i32>().unwrap_or(0);
        let y = y_str.parse::<i32>().unwrap_or(0);
        let w = w_str.parse::<i32>().unwrap_or(0).max(0);
        let h = h_str.parse::<i32>().unwrap_or(0).max(0);
        let desktop = desktop_str.parse::<i32>().unwrap_or(0);

        let title = parts.collect::<Vec<_>>().join(" ");
        let window_id = parse_hex_or_hash_window_id(win_hex);
        let is_focused = active_x11_window_dec.is_some_and(|active| active == window_id);
        let app_name = read_proc_comm(pid).unwrap_or_else(|| format!("pid-{pid}"));

        out.push(PlatformWindowRecord {
            window_id,
            pid,
            app_name,
            title,
            bounds: [x, y, w, h],
            display_id: Some(0),
            scale_factor_x100: 100,
            is_focused,
            is_minimized: desktop < 0,
            is_visible: desktop >= 0,
        });
    }
    out
}

fn read_proc_comm(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_proc_exe(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Discovers real Linux desktop windows (or deterministic minimal fixture inside unit/integration tests).
pub fn list_windows(pid_filter: Option<u32>) -> EngineResult<Vec<PlatformWindowRecord>> {
    if is_headless_test_env() {
        let mut fixture = vec![
            PlatformWindowRecord {
                window_id: 100_101,
                pid: 1001,
                app_name: "Fabushi".to_string(),
                title: "Fabushi Workbench".to_string(),
                bounds: [0, 0, 1280, 720],
                display_id: Some(0),
                scale_factor_x100: 100,
                is_focused: true,
                is_minimized: false,
                is_visible: true,
            },
            PlatformWindowRecord {
                window_id: 100_201,
                pid: 1002,
                app_name: "Notes".to_string(),
                title: "Scratchpad".to_string(),
                bounds: [120, 80, 960, 640],
                display_id: Some(0),
                scale_factor_x100: 100,
                is_focused: false,
                is_minimized: false,
                is_visible: true,
            },
        ];
        if let Some(pid) = pid_filter {
            fixture.retain(|w| w.pid == pid);
        }
        return Ok(fixture);
    }

    let probe = probe_linux_desktop();
    let mut windows = if probe.hyprland_signature.is_some() {
        if let Some(hyprctl) = &probe.hyprctl_path {
            let out = run_bounded_probe_command(
                hyprctl,
                &["clients", "-j"],
                PROBE_TIMEOUT,
                MAX_PROBE_BYTES,
            )?;
            if out.timed_out || out.exit_code != Some(0) {
                return Err(RemoteEngineError::Unavailable(format!(
                    "hyprctl clients -j failed (timed_out={}, exit={:?}): {}",
                    out.timed_out,
                    out.exit_code,
                    out.stderr.trim()
                )));
            }
            parse_hyprctl_clients_json(&out.stdout)?
        } else {
            return Err(RemoteEngineError::Unavailable(
                "Hyprland session detected, but `hyprctl` is not installed on PATH".to_string(),
            ));
        }
    } else if probe.x11_display.is_some() {
        if let Some(wmctrl) = &probe.wmctrl_path {
            let active_win = probe.xdotool_path.as_ref().and_then(|xdotool| {
                run_bounded_probe_command(
                    xdotool,
                    &["getactivewindow"],
                    Duration::from_millis(500),
                    4096,
                )
                .ok()
                .filter(|o| !o.timed_out && o.exit_code == Some(0))
                .and_then(|o| o.stdout.trim().parse::<u64>().ok())
            });
            let out =
                run_bounded_probe_command(wmctrl, &["-lpG"], PROBE_TIMEOUT, MAX_PROBE_BYTES)?;
            if out.timed_out || out.exit_code != Some(0) {
                return Err(RemoteEngineError::Unavailable(format!(
                    "wmctrl -lpG failed (timed_out={}, exit={:?}): {}",
                    out.timed_out,
                    out.exit_code,
                    out.stderr.trim()
                )));
            }
            parse_wmctrl_lpg_output(&out.stdout, active_win)
        } else if let Some(xdotool) = &probe.xdotool_path {
            discover_windows_via_xdotool(xdotool)?
        } else {
            return Err(RemoteEngineError::Unavailable(
                "Linux X11 window discovery requires `wmctrl` or `xdotool` on PATH".to_string(),
            ));
        }
    } else {
        return Err(RemoteEngineError::Unavailable(format!(
            "Linux window discovery is unavailable on display server '{}' (install wmctrl/xdotool on X11 or hyprctl on Hyprland)",
            probe.display_server.as_str()
        )));
    };

    if let Some(pid) = pid_filter {
        windows.retain(|w| w.pid == pid);
    }
    Ok(windows)
}

fn discover_windows_via_xdotool(xdotool: &PathBuf) -> EngineResult<Vec<PlatformWindowRecord>> {
    let search = run_bounded_probe_command(
        xdotool,
        &["search", "--onlyvisible", "--name", ""],
        PROBE_TIMEOUT,
        MAX_PROBE_BYTES,
    )?;
    if search.timed_out {
        return Err(RemoteEngineError::Timeout(
            "xdotool window search timed out".to_string(),
        ));
    }
    let active_win = run_bounded_probe_command(
        xdotool,
        &["getactivewindow"],
        Duration::from_millis(500),
        4096,
    )
    .ok()
    .filter(|o| !o.timed_out && o.exit_code == Some(0))
    .map(|o| o.stdout.trim().to_string());

    let mut windows = Vec::new();
    for wid in search
        .stdout
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(MAX_XDOTOOL_WINDOWS)
    {
        let pid = run_bounded_probe_command(
            xdotool,
            &["getwindowpid", wid],
            Duration::from_millis(300),
            4096,
        )
        .ok()
        .filter(|o| !o.timed_out && o.exit_code == Some(0))
        .and_then(|o| o.stdout.trim().parse::<u32>().ok())
        .unwrap_or(0);
        if pid == 0 {
            continue;
        }
        let title = run_bounded_probe_command(
            xdotool,
            &["getwindowname", wid],
            Duration::from_millis(300),
            8192,
        )
        .ok()
        .filter(|o| !o.timed_out && o.exit_code == Some(0))
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default();
        let geom = run_bounded_probe_command(
            xdotool,
            &["getwindowgeometry", "--shell", wid],
            Duration::from_millis(300),
            4096,
        )
        .ok()
        .filter(|o| !o.timed_out && o.exit_code == Some(0))
        .map(|o| parse_xdotool_geometry_shell(&o.stdout))
        .unwrap_or([0, 0, 0, 0]);
        let app_name = read_proc_comm(pid).unwrap_or_else(|| format!("pid-{pid}"));
        let is_focused = active_win.as_deref() == Some(wid);

        windows.push(PlatformWindowRecord {
            window_id: parse_hex_or_hash_window_id(wid),
            pid,
            app_name,
            title,
            bounds: geom,
            display_id: Some(0),
            scale_factor_x100: 100,
            is_focused,
            is_minimized: false,
            is_visible: true,
        });
    }
    Ok(windows)
}

fn parse_xdotool_geometry_shell(raw: &str) -> [i32; 4] {
    let mut x = 0i32;
    let mut y = 0i32;
    let mut w = 0i32;
    let mut h = 0i32;
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "X" => x = v.trim().parse().unwrap_or(0),
                "Y" => y = v.trim().parse().unwrap_or(0),
                "WIDTH" => w = v.trim().parse().unwrap_or(0),
                "HEIGHT" => h = v.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    [x, y, w.max(0), h.max(0)]
}

/// Lists running Linux GUI applications aggregated from discovered windows.
pub fn list_apps() -> EngineResult<Vec<PlatformAppRecord>> {
    let windows = list_windows(None)?;
    let mut by_pid: BTreeMap<u32, PlatformAppRecord> = BTreeMap::new();
    for win in windows {
        let entry = by_pid.entry(win.pid).or_insert_with(|| PlatformAppRecord {
            pid: win.pid,
            name: win.app_name.clone(),
            bundle_id: None,
            executable_path: if is_headless_test_env() {
                Some(format!("/usr/bin/{}", win.app_name.to_ascii_lowercase()))
            } else {
                read_proc_exe(win.pid)
            },
            is_frontmost: false,
            window_count: 0,
        });
        entry.window_count += 1;
        if win.is_focused {
            entry.is_frontmost = true;
        }
    }
    Ok(by_pid.into_values().collect())
}

/// Captures a window accessibility tree on Linux.
///
/// In production (`!is_headless_test_env()`), returns honest `RemoteEngineError::Unavailable`
/// with concrete display-server and AT-SPI diagnostics — NEVER fabricates fake AX nodes!
pub fn capture_window_ax_tree(
    pid: u32,
    window_id: u64,
    _max_depth: u32,
) -> EngineResult<PlatformAxNode> {
    if is_headless_test_env() {
        return Ok(headless_linux_ax_fixture(pid, window_id));
    }
    let probe = probe_linux_desktop();
    let detail = probe.a11y_limitation.unwrap_or_else(|| {
        format!(
            "Linux AT-SPI2 accessibility tree inspection is unavailable on {}",
            probe.display_server.as_str()
        )
    });
    Err(RemoteEngineError::Unavailable(format!(
        "{detail} (requested pid={pid}, window_id={window_id})"
    )))
}

fn headless_linux_ax_fixture(pid: u32, window_id: u64) -> PlatformAxNode {
    PlatformAxNode {
        element_id: format!("linux-headless:{pid}:root"),
        ax_path: "root".to_string(),
        role: "AXWindow".to_string(),
        name: Some(format!("Window {window_id}")),
        value: None,
        enabled: Some(true),
        selected: Some(false),
        focused: Some(true),
        bounds: Some([0, 0, 1280, 720]),
        actions: vec!["focus".to_string()],
        custom_actions: Vec::new(),
        children: vec![
            PlatformAxNode {
                element_id: format!("linux-headless:{pid}:0"),
                ax_path: "0".to_string(),
                role: "AXButton".to_string(),
                name: Some("Submit".to_string()),
                value: None,
                enabled: Some(true),
                selected: Some(false),
                focused: Some(false),
                bounds: Some([40, 80, 120, 36]),
                actions: vec!["press".to_string(), "focus".to_string()],
                custom_actions: vec!["AXShowMenu".to_string()],
                children: Vec::new(),
            },
            PlatformAxNode {
                element_id: format!("linux-headless:{pid}:1"),
                ax_path: "1".to_string(),
                role: "AXTextField".to_string(),
                name: Some("Search".to_string()),
                value: Some("ready".to_string()),
                enabled: Some(true),
                selected: Some(false),
                focused: Some(true),
                bounds: Some([40, 24, 320, 32]),
                actions: vec!["focus".to_string(), "set_value".to_string()],
                custom_actions: Vec::new(),
                children: Vec::new(),
            },
        ],
    }
}
