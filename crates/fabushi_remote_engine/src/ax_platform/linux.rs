//! Linux display server detection, native X11 (`x11rb`) / compositor (`hyprctl` / `wmctrl` /
//! `xdotool`) window discovery, and native AT-SPI2 accessibility tree & semantic action execution
//! over `zbus` 5 (works on both X11 and Wayland without stealing focus).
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
    } else if x11_display.is_some() {
        #[cfg(target_os = "linux")]
        {
            Some("x11rb".to_string())
        }
        #[cfg(not(target_os = "linux"))]
        {
            if wmctrl_path.is_some() {
                Some("wmctrl".to_string())
            } else if xdotool_path.is_some() {
                Some("xdotool".to_string())
            } else {
                None
            }
        }
    } else {
        None
    };

    let atspi_bus_detected = probe_atspi_bus(&busctl_path, &gdbus_path);

    let a11y_limitation = if !atspi_bus_detected {
        Some(format!(
            "AT-SPI2 D-Bus accessibility bus (org.a11y.Bus) is not active on this Linux {} session",
            display_server.as_str()
        ))
    } else {
        #[cfg(target_os = "linux")]
        {
            None
        }
        #[cfg(not(target_os = "linux"))]
        {
            Some("Linux AT-SPI2 accessibility is only available on Linux hosts".to_string())
        }
    };

    let background_input_limitation = match display_server {
        DisplayServerKind::Wayland => {
            if atspi_bus_detected {
                Some(
                    "Wayland AT-SPI2 semantic background actions are active; raw unfocused pointer/keyboard injection is blocked by Wayland security policy and requires foreground escalation"
                        .to_string(),
                )
            } else {
                Some(
                    "Wayland security model blocks unfocused raw background input injection; enable AT-SPI2 for semantic background actions or use foreground escalation"
                        .to_string(),
                )
            }
        }
        DisplayServerKind::X11 => Some(
            "X11 XSendEvent and AT-SPI2 semantic background actions are active; GTK3/4/Chromium/Electron/WebKitGTK raw pixel/key events require AT-SPI2 element_token or foreground escalation"
                .to_string(),
        ),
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

fn probe_atspi_bus(busctl: &Option<PathBuf>, gdbus: &Option<PathBuf>) -> bool {
    if is_headless_test_env() {
        return false;
    }
    if non_empty_env("AT_SPI_BUS_ADDRESS").is_some() {
        #[cfg(target_os = "linux")]
        {
            if native_linux::probe_atspi_connection() {
                return true;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            return true;
        }
    }
    if non_empty_env("DBUS_SESSION_BUS_ADDRESS").is_none()
        && non_empty_env("XDG_RUNTIME_DIR").is_none()
    {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if native_linux::probe_atspi_connection() {
            return true;
        }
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
        #[cfg(target_os = "linux")]
        {
            if let Ok(native_wins) = native_linux::list_windows_x11rb(pid_filter) {
                if !native_wins.is_empty() || pid_filter.is_some() {
                    return Ok(native_wins);
                }
            }
        }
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
                "Linux X11 window discovery failed via x11rb and neither `wmctrl` nor `xdotool` is installed"
                    .to_string(),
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

/// Captures a window accessibility tree on Linux via native AT-SPI2 D-Bus (`zbus` 5).
pub fn capture_window_ax_tree(
    pid: u32,
    window_id: u64,
    max_depth: u32,
) -> EngineResult<PlatformAxNode> {
    if is_headless_test_env() {
        return Ok(headless_linux_ax_fixture(pid, window_id));
    }
    #[cfg(target_os = "linux")]
    {
        native_linux::capture_window_ax_tree_atspi(pid, window_id, max_depth)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = max_depth;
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
}

/// Executes an AT-SPI2 semantic action for a window element path (`atspi|<bus>|<obj_path>` or
/// numeric index path) on BOTH X11 and Wayland without stealing foreground focus.
pub fn perform_ax_path_action_for_window(
    target_pid: u32,
    window_id: Option<u64>,
    path: &str,
    action: &str,
    value: Option<&str>,
) -> EngineResult<()> {
    if is_headless_test_env() {
        let _ = (target_pid, window_id, path, action, value);
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        native_linux::perform_ax_path_action_atspi(target_pid, window_id, path, action, value)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (target_pid, window_id, path, action, value);
        Err(RemoteEngineError::Unavailable(
            "Linux AT-SPI2 semantic actions are only available on Linux hosts".to_string(),
        ))
    }
}

/// Hit-tests `(screen_x, screen_y)` in the target Linux application's AT-SPI2 tree and
/// executes a semantic background action (`DoAction` / `EditableText` / `Value` / `Selection`)
/// on BOTH X11 and Wayland without moving the pointer or stealing focus.
pub fn hit_test_and_perform_background(
    target_pid: u32,
    window_id: u64,
    screen_x: i32,
    screen_y: i32,
    action: &str,
    value: Option<&str>,
) -> EngineResult<bool> {
    if is_headless_test_env() {
        let _ = (target_pid, window_id, screen_x, screen_y, action, value);
        return Ok(false);
    }
    #[cfg(target_os = "linux")]
    {
        native_linux::hit_test_and_perform_atspi(
            target_pid, window_id, screen_x, screen_y, action, value,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (target_pid, window_id, screen_x, screen_y, action, value);
        Ok(false)
    }
}

/// Inspects the UI element at logical screen coordinates `(screen_x, screen_y)` beneath
/// Fabushi's overlay on Linux, skipping `exclude_pid`, with bounded AT-SPI2 hit-testing
/// and graceful fallback to window bounds (or `None` on Wayland compositors without geometry).
pub fn inspect_element_at_point(
    screen_x: f64,
    screen_y: f64,
    exclude_pid: u32,
) -> Option<crate::ax_platform::point_inspect::PointInspectResult> {
    if is_headless_test_env() {
        let _ = (screen_x, screen_y, exclude_pid);
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        native_linux::inspect_element_at_point(screen_x, screen_y, exclude_pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (screen_x, screen_y, exclude_pid);
        None
    }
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

#[cfg(target_os = "linux")]
mod native_linux {
    use super::*;
    use crate::ax_platform::point_inspect::{
        MAX_ANCESTORS, MAX_AX_TEXT_BYTES, MAX_SNIPPET_CHARS, POINT_INSPECT_BUDGET,
        PointInspectAncestor, PointInspectResult, compose_ax_text, fallback_window_result,
        is_distinct_larger_ancestor, normalize_bounds_f32, point_in_bounds, sanitize_browser_url,
        sanitize_snippet,
    };
    use std::sync::mpsc;
    use std::time::Instant;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, MapState, Window};
    use x11rb::rust_connection::RustConnection;
    use zbus::names::BusName;
    use zbus::proxy::CacheProperties;
    use zbus::zvariant::{OwnedObjectPath, Value};

    const ATSPI_REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
    const ATSPI_ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
    const IFACE_ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
    const IFACE_APPLICATION: &str = "org.a11y.atspi.Application";
    const IFACE_ACTION: &str = "org.a11y.atspi.Action";
    const IFACE_COMPONENT: &str = "org.a11y.atspi.Component";
    const IFACE_TEXT: &str = "org.a11y.atspi.Text";
    const IFACE_EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
    const IFACE_VALUE: &str = "org.a11y.atspi.Value";
    const IFACE_SELECTION: &str = "org.a11y.atspi.Selection";
    const IFACE_DBUS_PROPS: &str = "org.freedesktop.DBus.Properties";

    // Exact AtspiStateType bit indices (verified against at-spi2-core / atspi::State).
    const STATE_BIT_ACTIVE: u64 = 1u64 << 1;
    const STATE_BIT_CHECKED: u64 = 1u64 << 4;
    const STATE_BIT_ENABLED: u64 = 1u64 << 8;
    const STATE_BIT_FOCUSED: u64 = 1u64 << 12;
    const STATE_BIT_SELECTED: u64 = 1u64 << 23;
    const STATE_BIT_SENSITIVE: u64 = 1u64 << 24;
    const STATE_BIT_SHOWING: u64 = 1u64 << 25;

    const ATSPI_COORD_SCREEN: u32 = 0;
    const ATSPI_COORD_WINDOW: u32 = 1;
    const CHILD_ENUMERATION_CAP: usize = 2048;
    const MAX_WALK_NODES: usize = 1200;
    const CALL_TIMEOUT: Duration = Duration::from_millis(1200);
    const OP_TIMEOUT: Duration = Duration::from_secs(12);
    const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(700);

    // ── Native x11rb window enumeration ─────────────────────────────────────

    pub fn list_windows_x11rb(pid_filter: Option<u32>) -> EngineResult<Vec<PlatformWindowRecord>> {
        let (conn, screen_num) = RustConnection::connect(None).map_err(|e| {
            RemoteEngineError::Unavailable(format!("x11rb connect failed: {e}"))
        })?;
        let root = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| RemoteEngineError::Unavailable("missing X11 screen".to_string()))?
            .root;

        let active = intern_atom(&conn, "_NET_ACTIVE_WINDOW")
            .and_then(|atom| {
                conn.get_property(false, root, atom, AtomEnum::WINDOW, 0, 1)
                    .ok()?
                    .reply()
                    .ok()?
                    .value32()?
                    .next()
            })
            .filter(|&w| w != 0);

        let mut xids = Vec::new();
        for prop_name in ["_NET_CLIENT_LIST_STACKING", "_NET_CLIENT_LIST"] {
            if let Some(atom) = intern_atom(&conn, prop_name) {
                if let Some(reply) = conn
                    .get_property(false, root, atom, AtomEnum::WINDOW, 0, 4096)
                    .ok()
                    .and_then(|c| c.reply().ok())
                {
                    if reply.type_ != x11rb::NONE {
                        if let Some(vals) = reply.value32() {
                            xids = vals.collect();
                            if !xids.is_empty() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        if xids.is_empty() {
            if let Some(tree) = conn.query_tree(root).ok().and_then(|c| c.reply().ok()) {
                xids = tree.children;
            }
        }

        let net_wm_pid = intern_atom(&conn, "_NET_WM_PID");
        let net_wm_name = intern_atom(&conn, "_NET_WM_NAME");
        let utf8_string = intern_atom(&conn, "UTF8_STRING");

        let mut records = Vec::new();
        for xid in xids {
            let Some(attrs) = conn
                .get_window_attributes(xid)
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                continue;
            };
            let is_viewable = attrs.map_state == MapState::VIEWABLE;
            let pid = x11_window_pid(&conn, xid, net_wm_pid).unwrap_or(0);
            if pid == 0 {
                continue;
            }
            if let Some(filter) = pid_filter {
                if pid != filter {
                    continue;
                }
            }
            let title = x11_window_title(&conn, xid, net_wm_name, utf8_string).unwrap_or_default();
            let app_name = x11_window_class(&conn, xid)
                .or_else(|| read_proc_comm(pid))
                .unwrap_or_else(|| format!("pid-{pid}"));
            let bounds = if let Some(geom) = conn.get_geometry(xid).ok().and_then(|c| c.reply().ok())
            {
                let (rx, ry) = conn
                    .translate_coordinates(xid, root, 0, 0)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|t| (i32::from(t.dst_x), i32::from(t.dst_y)))
                    .unwrap_or((i32::from(geom.x), i32::from(geom.y)));
                [rx, ry, i32::from(geom.width), i32::from(geom.height)]
            } else {
                [0, 0, 0, 0]
            };
            if title.is_empty() && bounds[2] <= 1 && bounds[3] <= 1 {
                continue;
            }
            records.push(PlatformWindowRecord {
                window_id: u64::from(xid),
                pid,
                app_name,
                title,
                bounds,
                display_id: Some(0),
                scale_factor_x100: 100,
                is_focused: active == Some(xid),
                is_minimized: !is_viewable,
                is_visible: is_viewable,
            });
        }
        Ok(records)
    }

    fn intern_atom(conn: &RustConnection, name: &str) -> Option<u32> {
        conn.intern_atom(false, name.as_bytes())
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
            .filter(|&a| a != 0)
    }

    fn x11_window_pid(conn: &RustConnection, xid: Window, atom: Option<u32>) -> Option<u32> {
        if let Some(atom) = atom {
            if let Some(pid) = conn
                .get_property(false, xid, atom, AtomEnum::CARDINAL, 0, 1)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32()?.next())
                .filter(|&p| p > 0)
            {
                return Some(pid);
            }
        }
        let spec = ClientIdSpec {
            client: xid,
            mask: ClientIdMask::LOCAL_CLIENT_PID,
        };
        conn.res_query_client_ids(&[spec])
            .ok()?
            .reply()
            .ok()?
            .ids
            .into_iter()
            .find_map(|id| id.value.first().copied().filter(|&p| p > 0))
    }

    fn x11_window_title(
        conn: &RustConnection,
        xid: Window,
        net_wm_name: Option<u32>,
        utf8_string: Option<u32>,
    ) -> Option<String> {
        if let (Some(atom), Some(utf8)) = (net_wm_name, utf8_string) {
            if let Some(reply) = conn
                .get_property(false, xid, atom, utf8, 0, 512)
                .ok()
                .and_then(|c| c.reply().ok())
            {
                if !reply.value.is_empty() {
                    return Some(String::from_utf8_lossy(&reply.value).into_owned());
                }
            }
        }
        let reply = conn
            .get_property(false, xid, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 512)
            .ok()?
            .reply()
            .ok()?;
        (!reply.value.is_empty()).then(|| String::from_utf8_lossy(&reply.value).into_owned())
    }

    fn x11_window_class(conn: &RustConnection, xid: Window) -> Option<String> {
        let reply = conn
            .get_property(false, xid, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()?
            .reply()
            .ok()?;
        if reply.value.is_empty() {
            return None;
        }
        let parts: Vec<&str> = reply
            .value
            .split(|&b| b == 0)
            .filter_map(|slice| std::str::from_utf8(slice).ok())
            .filter(|s| !s.is_empty())
            .collect();
        parts.get(1).or_else(|| parts.first()).map(|s| (*s).to_string())
    }

    // ── AT-SPI2 over zbus 5 (isolated thread -> safe inside/outside Tokio) ──

    #[derive(Clone, Debug)]
    struct AtspiRef {
        bus: String,
        path: String,
    }

    impl AtspiRef {
        fn encode_ax_path(&self) -> String {
            format!("atspi|{}|{}", self.bus, self.path)
        }

        fn decode_ax_path(encoded: &str) -> Option<Self> {
            let rest = encoded.strip_prefix("atspi|")?;
            let (bus, path) = rest.split_once('|')?;
            if bus.is_empty() || path.is_empty() {
                return None;
            }
            Some(Self {
                bus: bus.to_string(),
                path: path.to_string(),
            })
        }
    }

    /// Runs an async AT-SPI2 operation on a dedicated OS thread with its own single-thread
    /// Tokio timer runtime so calling from inside an active Tokio worker NEVER panics.
    fn run_atspi_isolated<T, F, Fut>(budget: Duration, work: F) -> EngineResult<T>
    where
        T: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = EngineResult<T>> + 'static,
    {
        run_atspi_isolated_with_slack(budget, Duration::from_millis(500), work)
    }

    fn run_atspi_isolated_with_slack<T, F, Fut>(
        budget: Duration,
        recv_slack: Duration,
        work: F,
    ) -> EngineResult<T>
    where
        T: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = EngineResult<T>> + 'static,
    {
        let (tx, rx) = mpsc::sync_channel::<EngineResult<T>>(1);
        std::thread::Builder::new()
            .name("fabushi-atspi-op".to_string())
            .spawn(move || {
                let res = match tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                {
                    Ok(rt) => rt.block_on(async move {
                        match tokio::time::timeout(budget, work()).await {
                            Ok(inner) => inner,
                            Err(_) => Err(RemoteEngineError::Timeout(
                                "AT-SPI2 D-Bus operation timed out".to_string(),
                            )),
                        }
                    }),
                    Err(err) => Err(RemoteEngineError::Unavailable(format!(
                        "failed to build AT-SPI2 runtime: {err}"
                    ))),
                };
                let _ = tx.send(res);
            })
            .map_err(|err| {
                RemoteEngineError::Unavailable(format!("failed to spawn AT-SPI2 worker: {err}"))
            })?;

        match rx.recv_timeout(budget + recv_slack) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(RemoteEngineError::Timeout(
                "AT-SPI2 D-Bus worker timed out".to_string(),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(RemoteEngineError::Unavailable(
                "AT-SPI2 D-Bus worker terminated unexpectedly".to_string(),
            )),
        }
    }

    pub fn probe_atspi_connection() -> bool {
        run_atspi_isolated(PROBE_CONNECT_TIMEOUT, || async {
            let _ = connect_atspi_bus().await?;
            Ok(())
        })
        .is_ok()
    }

    fn process_has_no_at_bridge(pid: u32) -> bool {
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/environ")) else {
            return false;
        };
        raw.split(|&b| b == 0).any(|entry| entry == b"NO_AT_BRIDGE=1")
    }

    async fn build_uncached_proxy<'a>(
        conn: &'a zbus::Connection,
        dest: &'a str,
        path: &'a str,
        interface: &'a str,
    ) -> EngineResult<zbus::Proxy<'a>> {
        // CacheProperties::No avoids Properties.GetAll, which segfaults Qt5's AT-SPI2 bridge!
        let builder = zbus::proxy::Builder::<zbus::Proxy<'a>>::new(conn)
            .cache_properties(CacheProperties::No)
            .destination(dest)
            .map_err(|e| RemoteEngineError::Unavailable(format!("invalid AT-SPI bus name: {e}")))?
            .path(path)
            .map_err(|e| RemoteEngineError::Unavailable(format!("invalid AT-SPI object path: {e}")))?
            .interface(interface)
            .map_err(|e| RemoteEngineError::Unavailable(format!("invalid AT-SPI interface: {e}")))?;
        tokio::time::timeout(CALL_TIMEOUT, builder.build())
            .await
            .map_err(|_| RemoteEngineError::Timeout("AT-SPI proxy build timed out".to_string()))?
            .map_err(|e| RemoteEngineError::Unavailable(format!("AT-SPI proxy build failed: {e}")))
    }

    async fn connect_atspi_bus() -> EngineResult<zbus::Connection> {
        if let Some(addr) = non_empty_env("AT_SPI_BUS_ADDRESS") {
            if let Ok(builder) = zbus::connection::Builder::address(addr.as_str()) {
                if let Ok(Ok(conn)) = tokio::time::timeout(CALL_TIMEOUT, builder.build()).await {
                    return Ok(conn);
                }
            }
        }
        let session = tokio::time::timeout(CALL_TIMEOUT, zbus::Connection::session())
            .await
            .map_err(|_| {
                RemoteEngineError::Timeout("connecting to D-Bus session bus timed out".to_string())
            })?
            .map_err(|e| {
                RemoteEngineError::Unavailable(format!(
                    "failed to connect to D-Bus session bus: {e}"
                ))
            })?;
        let bus_proxy =
            build_uncached_proxy(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus").await?;
        let address: String = tokio::time::timeout(
            CALL_TIMEOUT,
            bus_proxy.call::<_, _, String>("GetAddress", &()),
        )
        .await
        .map_err(|_| RemoteEngineError::Timeout("org.a11y.Bus.GetAddress timed out".to_string()))?
        .map_err(|e| {
            RemoteEngineError::Unavailable(format!(
                "org.a11y.Bus.GetAddress failed (AT-SPI2 accessibility daemon inactive): {e}"
            ))
        })?;
        let trimmed = address.trim();
        if trimmed.is_empty() {
            return Err(RemoteEngineError::Unavailable(
                "org.a11y.Bus.GetAddress returned empty accessibility bus address".to_string(),
            ));
        }
        let builder = zbus::connection::Builder::address(trimmed).map_err(|e| {
            RemoteEngineError::Unavailable(format!("invalid AT-SPI bus address '{trimmed}': {e}"))
        })?;
        tokio::time::timeout(CALL_TIMEOUT, builder.build())
            .await
            .map_err(|_| {
                RemoteEngineError::Timeout("connecting to AT-SPI2 bus timed out".to_string())
            })?
            .map_err(|e| {
                RemoteEngineError::Unavailable(format!("failed to connect to AT-SPI2 bus: {e}"))
            })
    }

    async fn get_children_raw(
        conn: &zbus::Connection,
        oref: &AtspiRef,
    ) -> EngineResult<Vec<AtspiRef>> {
        let proxy = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACCESSIBLE).await?;
        // Guard against massive spreadsheet grids (e.g. LibreOffice Calc billions of cells).
        if let Ok(Ok(count)) =
            tokio::time::timeout(CALL_TIMEOUT, proxy.get_property::<i32>("ChildCount")).await
        {
            if count <= 0 || (count as usize) > CHILD_ENUMERATION_CAP {
                return Ok(Vec::new());
            }
        }
        let raw: Vec<(String, OwnedObjectPath)> = tokio::time::timeout(
            CALL_TIMEOUT,
            proxy.call::<_, _, Vec<(String, OwnedObjectPath)>>("GetChildren", &()),
        )
        .await
        .map_err(|_| {
            RemoteEngineError::Timeout("AT-SPI Accessible.GetChildren timed out".to_string())
        })?
        .map_err(|e| RemoteEngineError::Unavailable(format!("AT-SPI GetChildren failed: {e}")))?;
        Ok(raw
            .into_iter()
            .filter(|(bus, path)| !bus.is_empty() && path.as_str() != "/org/a11y/atspi/null")
            .map(|(bus, path)| AtspiRef {
                bus,
                path: path.to_string(),
            })
            .collect())
    }

    async fn resolve_app_for_pid(
        conn: &zbus::Connection,
        target_pid: u32,
    ) -> EngineResult<Option<AtspiRef>> {
        let root_ref = AtspiRef {
            bus: ATSPI_REGISTRY_DEST.to_string(),
            path: ATSPI_ROOT_PATH.to_string(),
        };
        let apps = get_children_raw(conn, &root_ref).await?;
        let dbus = tokio::time::timeout(CALL_TIMEOUT, zbus::fdo::DBusProxy::new(conn))
            .await
            .map_err(|_| RemoteEngineError::Timeout("DBusProxy init timed out".to_string()))?
            .map_err(|e| RemoteEngineError::Unavailable(format!("DBusProxy failed: {e}")))?;

        let mut fallback: Option<AtspiRef> = None;
        for app in apps {
            let Ok(bus_name) = BusName::try_from(app.bus.as_str()) else {
                continue;
            };
            let matched_pid = match tokio::time::timeout(
                CALL_TIMEOUT,
                dbus.get_connection_unix_process_id(bus_name),
            )
            .await
            {
                Ok(Ok(p)) => p == target_pid,
                _ => false,
            };
            if !matched_pid {
                continue;
            }
            // Prefer an application object that actually exposes children (Qt may publish an
            // empty stub application before its populated object).
            let has_children = get_children_raw(conn, &app)
                .await
                .is_ok_and(|kids| !kids.is_empty());
            if has_children {
                return Ok(Some(app));
            }
            if fallback.is_none() {
                // Touch Application.Id so IFACE_APPLICATION is exercised for diagnostics.
                if let Ok(app_proxy) =
                    build_uncached_proxy(conn, &app.bus, &app.path, IFACE_APPLICATION).await
                {
                    let _ = tokio::time::timeout(
                        CALL_TIMEOUT,
                        app_proxy.get_property::<i32>("Id"),
                    )
                    .await;
                }
                fallback = Some(app);
            }
        }
        Ok(fallback)
    }

    async fn read_state_bits(conn: &zbus::Connection, oref: &AtspiRef) -> u64 {
        let Ok(proxy) = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACCESSIBLE).await
        else {
            return 0;
        };
        let Ok(Ok(states)) =
            tokio::time::timeout(CALL_TIMEOUT, proxy.call::<_, _, Vec<u32>>("GetState", &())).await
        else {
            return 0;
        };
        let low = u64::from(states.first().copied().unwrap_or(0));
        let high = u64::from(states.get(1).copied().unwrap_or(0));
        low | (high << 32)
    }

    async fn read_interfaces(conn: &zbus::Connection, oref: &AtspiRef) -> Vec<String> {
        let Ok(proxy) = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACCESSIBLE).await
        else {
            return Vec::new();
        };
        tokio::time::timeout(
            CALL_TIMEOUT,
            proxy.call::<_, _, Vec<String>>("GetInterfaces", &()),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default()
    }

    async fn read_name(conn: &zbus::Connection, oref: &AtspiRef) -> Option<String> {
        let proxy = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACCESSIBLE)
            .await
            .ok()?;
        let s = tokio::time::timeout(CALL_TIMEOUT, proxy.get_property::<String>("Name"))
            .await
            .ok()?
            .ok()?;
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    async fn read_role_name(conn: &zbus::Connection, oref: &AtspiRef) -> String {
        let Ok(proxy) = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACCESSIBLE).await
        else {
            return "unknown".to_string();
        };
        tokio::time::timeout(
            CALL_TIMEOUT,
            proxy.call::<_, _, String>("GetRoleName", &()),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_string())
    }

    async fn read_role_id(conn: &zbus::Connection, oref: &AtspiRef) -> u32 {
        let Ok(proxy) = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACCESSIBLE).await
        else {
            return 0;
        };
        tokio::time::timeout(CALL_TIMEOUT, proxy.call::<_, _, u32>("GetRole", &()))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(0)
    }

    async fn read_extents(
        conn: &zbus::Connection,
        oref: &AtspiRef,
        coord_type: u32,
    ) -> Option<[i32; 4]> {
        let proxy = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_COMPONENT)
            .await
            .ok()?;
        let (x, y, w, h) = tokio::time::timeout(
            CALL_TIMEOUT,
            proxy.call::<_, _, (i32, i32, i32, i32)>("GetExtents", &(coord_type,)),
        )
        .await
        .ok()?
        .ok()?;
        (w > 0 && h > 0).then_some([x, y, w, h])
    }

    async fn read_actions_list(conn: &zbus::Connection, oref: &AtspiRef) -> Vec<String> {
        let Ok(proxy) = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACTION).await
        else {
            return Vec::new();
        };
        let Ok(Ok(raw)) = tokio::time::timeout(
            CALL_TIMEOUT,
            proxy.call::<_, _, Vec<(String, String, String)>>("GetActions", &()),
        )
        .await
        else {
            return Vec::new();
        };
        raw.into_iter()
            .map(|(name, _, _)| name.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    async fn read_text_value(conn: &zbus::Connection, oref: &AtspiRef) -> Option<String> {
        let proxy = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_TEXT)
            .await
            .ok()?;
        let count = tokio::time::timeout(CALL_TIMEOUT, proxy.get_property::<i32>("CharacterCount"))
            .await
            .ok()?
            .ok()?;
        if count <= 0 {
            return None;
        }
        let end = count.min(4096);
        let text = tokio::time::timeout(
            CALL_TIMEOUT,
            proxy.call::<_, _, String>("GetText", &(0i32, end)),
        )
        .await
        .ok()?
        .ok()?;
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    async fn read_numeric_value(conn: &zbus::Connection, oref: &AtspiRef) -> Option<String> {
        let proxy = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_VALUE)
            .await
            .ok()?;
        let val = tokio::time::timeout(CALL_TIMEOUT, proxy.get_property::<f64>("CurrentValue"))
            .await
            .ok()?
            .ok()?;
        Some(val.to_string())
    }

    async fn choose_window_root(
        conn: &zbus::Connection,
        app_ref: &AtspiRef,
        window_title_hint: Option<&str>,
    ) -> EngineResult<AtspiRef> {
        let frames = get_children_raw(conn, app_ref).await?;
        if frames.is_empty() {
            return Ok(app_ref.clone());
        }
        let mut best: Option<(u8, AtspiRef)> = None;
        for frame in frames.into_iter().take(32) {
            let states = read_state_bits(conn, &frame).await;
            let name = read_name(conn, &frame).await.unwrap_or_default();
            let score = if window_title_hint.is_some_and(|t| !t.is_empty() && name == t) {
                4
            } else if (states & STATE_BIT_ACTIVE) != 0 {
                3
            } else if (states & STATE_BIT_SHOWING) != 0 {
                2
            } else {
                1
            };
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, frame));
            }
        }
        Ok(best.map(|(_, f)| f).unwrap_or_else(|| app_ref.clone()))
    }

    async fn walk_atspi_node(
        conn: &zbus::Connection,
        oref: &AtspiRef,
        pid: u32,
        depth: u32,
        max_depth: u32,
        visited: &mut usize,
        deadline: Instant,
    ) -> PlatformAxNode {
        *visited += 1;
        let role = read_role_name(conn, oref).await;
        let role_id = read_role_id(conn, oref).await;
        let name = read_name(conn, oref).await;
        let states = read_state_bits(conn, oref).await;
        let ifaces = read_interfaces(conn, oref).await;

        let has_iface = |iface: &str| ifaces.iter().any(|i| i == iface);
        let bounds = if has_iface(IFACE_COMPONENT) {
            match read_extents(conn, oref, ATSPI_COORD_SCREEN).await {
                Some(ext) => Some(ext),
                None => read_extents(conn, oref, ATSPI_COORD_WINDOW).await,
            }
        } else {
            None
        };

        let is_password = crate::platform_guards::is_atspi_password_role(role_id, &role);
        let value = if is_password {
            None
        } else if has_iface(IFACE_TEXT) {
            read_text_value(conn, oref).await
        } else if has_iface(IFACE_VALUE) {
            read_numeric_value(conn, oref).await
        } else {
            None
        };

        let mut actions = Vec::new();
        let mut custom_actions = Vec::new();
        let push_unique = |list: &mut Vec<String>, item: &str| {
            if !list.iter().any(|existing| existing == item) {
                list.push(item.to_string());
            }
        };
        if has_iface(IFACE_ACTION) {
            let raw_actions = read_actions_list(conn, oref).await;
            for act in raw_actions {
                if crate::platform_guards::is_whitelisted_press_action(&act) {
                    if act.trim().eq_ignore_ascii_case("toggle") {
                        push_unique(&mut actions, "toggle");
                    } else {
                        push_unique(&mut actions, "press");
                    }
                } else {
                    push_unique(&mut custom_actions, &act);
                }
            }
        }
        if has_iface(IFACE_EDITABLE_TEXT) || has_iface(IFACE_VALUE) {
            push_unique(&mut actions, "set_value");
        }
        if has_iface(IFACE_SELECTION) {
            push_unique(&mut actions, "select");
        }
        if has_iface(IFACE_COMPONENT) {
            push_unique(&mut actions, "focus");
        }

        let enabled = if states != 0 {
            Some((states & (STATE_BIT_ENABLED | STATE_BIT_SENSITIVE)) != 0)
        } else {
            None
        };
        let focused = (states != 0).then_some((states & STATE_BIT_FOCUSED) != 0);
        let selected = if (states & (STATE_BIT_CHECKED | STATE_BIT_SELECTED)) != 0 {
            Some(true)
        } else {
            None
        };

        let mut children = Vec::new();
        if !is_password && depth < max_depth && *visited < MAX_WALK_NODES && Instant::now() < deadline {
            if let Ok(kids) = get_children_raw(conn, oref).await {
                for kid in kids {
                    if *visited >= MAX_WALK_NODES || Instant::now() >= deadline {
                        break;
                    }
                    let child_node = Box::pin(walk_atspi_node(
                        conn,
                        &kid,
                        pid,
                        depth + 1,
                        max_depth,
                        visited,
                        deadline,
                    ))
                    .await;
                    children.push(child_node);
                }
            }
        }

        PlatformAxNode {
            element_id: format!("linux-atspi:{pid}:{}", oref.path),
            ax_path: oref.encode_ax_path(),
            role,
            name,
            value,
            enabled,
            selected,
            focused,
            bounds,
            actions,
            custom_actions,
            children,
        }
    }

    pub fn capture_window_ax_tree_atspi(
        pid: u32,
        window_id: u64,
        max_depth: u32,
    ) -> EngineResult<PlatformAxNode> {
        let title_hint = list_windows(Some(pid))
            .ok()
            .and_then(|wins| {
                wins.into_iter()
                    .find(|w| w.window_id == window_id)
                    .map(|w| w.title)
            })
            .filter(|t| !t.trim().is_empty());

        run_atspi_isolated(OP_TIMEOUT, move || async move {
            let conn = connect_atspi_bus().await?;
            let max_depth = max_depth.clamp(1, 16);

            // Cold-launched GTK / Qt6 apps can briefly expose 0 children right after launch;
            // retry up to 4× with 150ms backoff before reporting empty/missing.
            let mut app_ref = None;
            for attempt in 0..4u32 {
                if let Some(found) = resolve_app_for_pid(&conn, pid).await? {
                    let has_kids = get_children_raw(&conn, &found)
                        .await
                        .is_ok_and(|kids| !kids.is_empty());
                    app_ref = Some(found);
                    if has_kids || attempt == 3 {
                        break;
                    }
                }
                if attempt < 3 {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }

            let Some(app_ref) = app_ref else {
                if process_has_no_at_bridge(pid) {
                    return Err(RemoteEngineError::Unavailable(format!(
                        "[atspi_bridge_disabled] target pid {pid} runs with NO_AT_BRIDGE=1, \
                         which disables GTK/Electron/Chromium AT-SPI2 registration"
                    )));
                }
                return Err(RemoteEngineError::NotFound(format!(
                    "no AT-SPI2 accessible application found for pid {pid} (window_id={window_id})"
                )));
            };

            let win_ref = choose_window_root(&conn, &app_ref, title_hint.as_deref()).await?;
            let mut visited = 0usize;
            let deadline = Instant::now() + Duration::from_secs(9);
            let tree = walk_atspi_node(
                &conn, &win_ref, pid, 0, max_depth, &mut visited, deadline,
            )
            .await;

            if tree.children.is_empty() && process_has_no_at_bridge(pid) {
                return Err(RemoteEngineError::Unavailable(format!(
                    "[atspi_bridge_disabled] target pid {pid} runs with NO_AT_BRIDGE=1 and exposed an empty AT-SPI2 tree"
                )));
            }
            Ok(tree)
        })
    }

    async fn perform_atspi_object_action(
        conn: &zbus::Connection,
        oref: &AtspiRef,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let norm = action.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "AT-SPI2 action must not be empty".to_string(),
            ));
        }

        let ifaces = read_interfaces(conn, oref).await;
        let has_iface = |iface: &str| ifaces.iter().any(|i| i == iface);

        match norm.as_str() {
            "press" | "click" | "activate" | "toggle" | "confirm" => {
                if !has_iface(IFACE_ACTION) {
                    return Err(RemoteEngineError::Unavailable(format!(
                        "AT-SPI2 object '{}' does not expose org.a11y.atspi.Action",
                        oref.path
                    )));
                }
                let actions = read_actions_list(conn, oref).await;
                let idx = pick_atspi_action_index(&actions, &norm).ok_or_else(|| {
                    RemoteEngineError::Unavailable(format!(
                        "AT-SPI2 object '{}' exposes no whitelisted press action (available: {:?})",
                        oref.path, actions
                    ))
                })?;
                let proxy =
                    build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACTION).await?;
                match tokio::time::timeout(
                    CALL_TIMEOUT,
                    proxy.call::<_, _, bool>("DoAction", &(idx,)),
                )
                .await
                {
                    Ok(Ok(true)) => Ok(()),
                    Ok(Ok(false)) => Err(RemoteEngineError::Other(format!(
                        "AT-SPI2 Action.DoAction({idx}) returned false"
                    ))),
                    Ok(Err(err)) => Err(RemoteEngineError::Other(format!(
                        "AT-SPI2 Action.DoAction({idx}) failed: {err}"
                    ))),
                    // Modal dialog nested loop can stall the D-Bus reply AFTER the click already
                    // fired; surface Timeout rather than retrying/double-firing!
                    Err(_) => Err(RemoteEngineError::Timeout(
                        "AT-SPI2 Action.DoAction timed out after dispatch (modal may have opened)"
                            .to_string(),
                    )),
                }
            }
            "set_value" | "type" | "type_text" => {
                let text = value.unwrap_or("");
                if has_iface(IFACE_EDITABLE_TEXT) {
                    let proxy =
                        build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_EDITABLE_TEXT)
                            .await?;
                    let ok = tokio::time::timeout(
                        CALL_TIMEOUT,
                        proxy.call::<_, _, bool>("SetTextContents", &(text,)),
                    )
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or(false);
                    if ok {
                        return Ok(());
                    }
                    // Fallback: DeleteText + InsertText for toolkits rejecting SetTextContents.
                    let existing_len = read_text_value(conn, oref)
                        .await
                        .map_or(0i32, |s| s.chars().count() as i32);
                    if existing_len > 0 {
                        let _ = tokio::time::timeout(
                            CALL_TIMEOUT,
                            proxy.call::<_, _, bool>("DeleteText", &(0i32, existing_len)),
                        )
                        .await;
                    }
                    let char_len = text.chars().count() as i32;
                    let inserted = tokio::time::timeout(
                        CALL_TIMEOUT,
                        proxy.call::<_, _, bool>("InsertText", &(0i32, text, char_len)),
                    )
                    .await
                    .map_err(|_| {
                        RemoteEngineError::Timeout(
                            "AT-SPI2 EditableText.InsertText timed out".to_string(),
                        )
                    })?
                    .map_err(|e| {
                        RemoteEngineError::Other(format!(
                            "AT-SPI2 EditableText.InsertText failed: {e}"
                        ))
                    })?;
                    if inserted {
                        return Ok(());
                    }
                }
                if has_iface(IFACE_VALUE) {
                    if let Ok(num) = text.trim().parse::<f64>() {
                        let props = build_uncached_proxy(
                            conn,
                            &oref.bus,
                            &oref.path,
                            IFACE_DBUS_PROPS,
                        )
                        .await?;
                        tokio::time::timeout(
                            CALL_TIMEOUT,
                            props.call::<_, _, ()>(
                                "Set",
                                &(IFACE_VALUE, "CurrentValue", Value::F64(num)),
                            ),
                        )
                        .await
                        .map_err(|_| {
                            RemoteEngineError::Timeout(
                                "AT-SPI2 Value.CurrentValue set timed out".to_string(),
                            )
                        })?
                        .map_err(|e| {
                            RemoteEngineError::Other(format!(
                                "AT-SPI2 Value.CurrentValue set failed: {e}"
                            ))
                        })?;
                        return Ok(());
                    }
                }
                Err(RemoteEngineError::Unavailable(format!(
                    "AT-SPI2 object '{}' supports neither EditableText nor numeric Value",
                    oref.path
                )))
            }
            "focus" => {
                if !has_iface(IFACE_COMPONENT) {
                    return Err(RemoteEngineError::Unavailable(format!(
                        "AT-SPI2 object '{}' does not expose org.a11y.atspi.Component",
                        oref.path
                    )));
                }
                let proxy =
                    build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_COMPONENT).await?;
                let ok = tokio::time::timeout(
                    CALL_TIMEOUT,
                    proxy.call::<_, _, bool>("GrabFocus", &()),
                )
                .await
                .map_err(|_| {
                    RemoteEngineError::Timeout("AT-SPI2 Component.GrabFocus timed out".to_string())
                })?
                .map_err(|e| {
                    RemoteEngineError::Other(format!("AT-SPI2 Component.GrabFocus failed: {e}"))
                })?;
                if !ok {
                    return Err(RemoteEngineError::Other(
                        "AT-SPI2 Component.GrabFocus returned false".to_string(),
                    ));
                }
                let deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < deadline {
                    if (read_state_bits(conn, oref).await & STATE_BIT_FOCUSED) != 0 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Ok(())
            }
            "select" => {
                if has_iface(IFACE_SELECTION) {
                    let child_idx: i32 = value
                        .and_then(|v| v.trim().parse::<i32>().ok())
                        .unwrap_or(0);
                    let proxy =
                        build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_SELECTION).await?;
                    let ok = tokio::time::timeout(
                        CALL_TIMEOUT,
                        proxy.call::<_, _, bool>("SelectChild", &(child_idx,)),
                    )
                    .await
                    .map_err(|_| {
                        RemoteEngineError::Timeout(
                            "AT-SPI2 Selection.SelectChild timed out".to_string(),
                        )
                    })?
                    .map_err(|e| {
                        RemoteEngineError::Other(format!(
                            "AT-SPI2 Selection.SelectChild failed: {e}"
                        ))
                    })?;
                    if ok {
                        return Ok(());
                    }
                }
                if has_iface(IFACE_ACTION) {
                    let actions = read_actions_list(conn, oref).await;
                    if let Some(idx) = pick_atspi_action_index(&actions, "select") {
                        let proxy =
                            build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACTION).await?;
                        let ok = tokio::time::timeout(
                            CALL_TIMEOUT,
                            proxy.call::<_, _, bool>("DoAction", &(idx,)),
                        )
                        .await
                        .map_err(|_| {
                            RemoteEngineError::Timeout("AT-SPI2 Action.DoAction timed out".to_string())
                        })?
                        .map_err(|e| {
                            RemoteEngineError::Other(format!("AT-SPI2 Action.DoAction failed: {e}"))
                        })?;
                        if ok {
                            return Ok(());
                        }
                    }
                }
                Err(RemoteEngineError::Unavailable(format!(
                    "AT-SPI2 object '{}' supports neither Selection nor Action for 'select'",
                    oref.path
                )))
            }
            custom => {
                if has_iface(IFACE_ACTION) {
                    let actions = read_actions_list(conn, oref).await;
                    if let Some((idx, _)) = actions
                        .iter()
                        .enumerate()
                        .find(|(_, a)| a.eq_ignore_ascii_case(custom))
                    {
                        let proxy =
                            build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACTION).await?;
                        let ok = tokio::time::timeout(
                            CALL_TIMEOUT,
                            proxy.call::<_, _, bool>("DoAction", &(idx as i32,)),
                        )
                        .await
                        .map_err(|_| {
                            RemoteEngineError::Timeout(
                                "AT-SPI2 custom Action.DoAction timed out".to_string(),
                            )
                        })?
                        .map_err(|e| {
                            RemoteEngineError::Other(format!(
                                "AT-SPI2 custom Action.DoAction failed: {e}"
                            ))
                        })?;
                        if ok {
                            return Ok(());
                        }
                    }
                }
                Err(RemoteEngineError::InvalidArgument(format!(
                    "unsupported Linux AT-SPI2 semantic action '{custom}'"
                )))
            }
        }
    }

    fn pick_atspi_action_index(actions: &[String], requested: &str) -> Option<i32> {
        crate::platform_guards::pick_whitelisted_atspi_action_index(actions, requested)
    }

    pub fn perform_ax_path_action_atspi(
        target_pid: u32,
        window_id: Option<u64>,
        path: &str,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let path_owned = path.to_string();
        let action_owned = action.to_string();
        let value_owned = value.map(ToString::to_string);
        let title_hint = window_id.and_then(|wid| {
            list_windows(Some(target_pid))
                .ok()?
                .into_iter()
                .find(|w| w.window_id == wid)
                .map(|w| w.title)
                .filter(|t| !t.trim().is_empty())
        });

        run_atspi_isolated(OP_TIMEOUT, move || async move {
            let conn = connect_atspi_bus().await?;
            let target_ref = if let Some(direct) = AtspiRef::decode_ax_path(&path_owned) {
                direct
            } else {
                let app_ref = resolve_app_for_pid(&conn, target_pid)
                    .await?
                    .ok_or_else(|| {
                        RemoteEngineError::NotFound(format!(
                            "no AT-SPI2 application found for pid {target_pid}"
                        ))
                    })?;
                let mut cur = choose_window_root(&conn, &app_ref, title_hint.as_deref()).await?;
                if path_owned != "root" && !path_owned.is_empty() {
                    for seg in path_owned.split('.') {
                        let idx: usize = seg.parse().map_err(|_| {
                            RemoteEngineError::InvalidArgument(format!(
                                "invalid AT-SPI2 child index '{seg}'"
                            ))
                        })?;
                        let kids = get_children_raw(&conn, &cur).await?;
                        cur = kids.get(idx).cloned().ok_or_else(|| {
                            RemoteEngineError::NotFound(format!(
                                "AT-SPI2 child index {idx} out of bounds in path '{path_owned}'"
                            ))
                        })?;
                    }
                }
                cur
            };

            perform_atspi_object_action(&conn, &target_ref, &action_owned, value_owned.as_deref())
                .await
        })
    }

    fn rect_contains(bounds: [i32; 4], x: i32, y: i32) -> bool {
        let [bx, by, bw, bh] = bounds;
        bw > 0 && bh > 0 && x >= bx && y >= by && x < bx + bw && y < by + bh
    }

    fn role_is_coord_independent_atspi(role: &str, action: &str) -> bool {
        let low = role.to_ascii_lowercase();
        if matches!(action, "set_value" | "type" | "type_text") {
            return matches!(
                low.as_str(),
                "text" | "entry" | "password text" | "spin button" | "slider"
            );
        }
        matches!(
            low.as_str(),
            "push button"
                | "toggle button"
                | "check box"
                | "radio button"
                | "menu item"
                | "check menu item"
                | "radio menu item"
                | "link"
                | "page tab"
                | "list item"
                | "tree item"
                | "combo box"
        )
    }

    pub fn hit_test_and_perform_atspi(
        target_pid: u32,
        window_id: u64,
        screen_x: i32,
        screen_y: i32,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<bool> {
        let norm = action.trim().to_ascii_lowercase();
        if !matches!(
            norm.as_str(),
            "press" | "click" | "activate" | "toggle" | "select" | "set_value"
        ) {
            return Ok(false);
        }
        let value_owned = value.map(ToString::to_string);
        let win_hint = list_windows(Some(target_pid))
            .ok()
            .and_then(|wins| wins.into_iter().find(|w| w.window_id == window_id));
        let title_hint = win_hint
            .as_ref()
            .map(|w| w.title.clone())
            .filter(|t| !t.trim().is_empty());
        let win_origin = win_hint.as_ref().map(|w| (w.bounds[0], w.bounds[1]));

        run_atspi_isolated(Duration::from_millis(2500), move || async move {
            let Ok(conn) = connect_atspi_bus().await else {
                return Ok(false);
            };
            let Ok(Some(app_ref)) = resolve_app_for_pid(&conn, target_pid).await else {
                return Ok(false);
            };
            let Ok(frame) = choose_window_root(&conn, &app_ref, title_hint.as_deref()).await else {
                return Ok(false);
            };

            // Determine whether this toolkit reports screen coordinates (X11) or window-local
            // coordinates (Wayland / GTK4).
            let (coord_type, query_x, query_y) =
                if let Some(screen_rect) = read_extents(&conn, &frame, ATSPI_COORD_SCREEN).await {
                    if rect_contains(screen_rect, screen_x, screen_y) {
                        (ATSPI_COORD_SCREEN, screen_x, screen_y)
                    } else if let Some((ox, oy)) = win_origin {
                        (
                            ATSPI_COORD_WINDOW,
                            screen_x.saturating_sub(ox),
                            screen_y.saturating_sub(oy),
                        )
                    } else {
                        (ATSPI_COORD_SCREEN, screen_x, screen_y)
                    }
                } else if let Some((ox, oy)) = win_origin {
                    (
                        ATSPI_COORD_WINDOW,
                        screen_x.saturating_sub(ox),
                        screen_y.saturating_sub(oy),
                    )
                } else {
                    (ATSPI_COORD_SCREEN, screen_x, screen_y)
                };

            // Descend through Component.GetAccessibleAtPoint with child-bounds fallback.
            let mut chain = vec![frame.clone()];
            let mut current = frame;
            for _ in 0..24 {
                let mut next_ref: Option<AtspiRef> = None;
                if let Ok(comp) =
                    build_uncached_proxy(&conn, &current.bus, &current.path, IFACE_COMPONENT).await
                {
                    if let Ok(Ok((bus, path))) = tokio::time::timeout(
                        CALL_TIMEOUT,
                        comp.call::<_, _, (String, OwnedObjectPath)>(
                            "GetAccessibleAtPoint",
                            &(query_x, query_y, coord_type),
                        ),
                    )
                    .await
                    {
                        let path_str = path.to_string();
                        if !bus.is_empty()
                            && path_str != "/org/a11y/atspi/null"
                            && path_str != current.path
                        {
                            next_ref = Some(AtspiRef {
                                bus,
                                path: path_str,
                            });
                        }
                    }
                }
                if next_ref.is_none() {
                    if let Ok(kids) = get_children_raw(&conn, &current).await {
                        let mut smallest: Option<(i64, AtspiRef)> = None;
                        for kid in kids.into_iter().take(64) {
                            let states = read_state_bits(&conn, &kid).await;
                            if states != 0 && (states & STATE_BIT_SHOWING) == 0 {
                                continue;
                            }
                            if let Some(ext) = read_extents(&conn, &kid, coord_type).await {
                                if rect_contains(ext, query_x, query_y) {
                                    let area = i64::from(ext[2]) * i64::from(ext[3]);
                                    if smallest.as_ref().is_none_or(|(a, _)| area < *a) {
                                        smallest = Some((area, kid));
                                    }
                                }
                            }
                        }
                        next_ref = smallest.map(|(_, k)| k);
                    }
                }
                match next_ref {
                    Some(next) if !chain.iter().any(|seen| seen.path == next.path) => {
                        chain.push(next.clone());
                        current = next;
                    }
                    _ => break,
                }
            }

            // Walk back up from deepest hit to find a coord-independent actionable widget.
            for candidate in chain.iter().rev().take(4) {
                let role = read_role_name(&conn, candidate).await;
                if !role_is_coord_independent_atspi(&role, &norm) {
                    continue;
                }
                let states = read_state_bits(&conn, candidate).await;
                if states != 0 && (states & (STATE_BIT_ENABLED | STATE_BIT_SENSITIVE)) == 0 {
                    continue;
                }
                if perform_atspi_object_action(&conn, candidate, &norm, value_owned.as_deref())
                    .await
                    .is_ok()
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    // ── Read-Only Point Inspection Beneath Fabushi Overlay ─────────────────────

    fn fast_list_windows_for_point_inspect(
        deadline: Instant,
    ) -> Option<(Vec<PlatformWindowRecord>, bool)> {
        if non_empty_env("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            let hyprctl = find_binary_on_path("hyprctl")?;
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return None;
            }
            let out = run_bounded_probe_command(&hyprctl, &["clients", "-j"], rem, MAX_PROBE_BYTES)
                .ok()?;
            if out.timed_out || out.exit_code != Some(0) {
                return None;
            }
            let wins = parse_hyprctl_clients_json(&out.stdout).ok()?;
            return Some((wins, true));
        }

        if non_empty_env("DISPLAY").is_some() {
            if let Ok(wins) = list_windows_x11rb(None) {
                return Some((wins, false));
            }
        }
        None
    }

    fn select_topmost_window_at_point(
        windows: Vec<PlatformWindowRecord>,
        screen_x: f64,
        screen_y: f64,
        exclude_pid: u32,
        prefer_focused: bool,
    ) -> Option<(PlatformWindowRecord, [f32; 4])> {
        let mut candidates: Vec<(PlatformWindowRecord, [f32; 4])> = windows
            .into_iter()
            .filter(|w| w.pid != 0 && w.pid != exclude_pid && w.is_visible && !w.is_minimized)
            .filter_map(|w| {
                let b = normalize_bounds_f32([
                    w.bounds[0] as f32,
                    w.bounds[1] as f32,
                    w.bounds[2] as f32,
                    w.bounds[3] as f32,
                ])?;
                point_in_bounds(b, screen_x, screen_y).then_some((w, b))
            })
            .collect();

        if prefer_focused {
            if let Some(pos) = candidates.iter().position(|(w, _)| w.is_focused) {
                return Some(candidates.remove(pos));
            }
        }
        // X11 `_NET_CLIENT_LIST_STACKING` and `query_tree` are bottom-to-top, so the last
        // matching window is topmost in Z-order.
        candidates.pop()
    }

    async fn read_description_bounded(
        conn: &zbus::Connection,
        oref: &AtspiRef,
        deadline: Instant,
    ) -> Option<String> {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return None;
        }
        let proxy = build_uncached_proxy(conn, &oref.bus, &oref.path, IFACE_ACCESSIBLE)
            .await
            .ok()?;
        let s = tokio::time::timeout(rem, proxy.get_property::<String>("Description"))
            .await
            .ok()?
            .ok()?;
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn atspi_extents_to_screen_bounds(
        ext: [i32; 4],
        coord_type: u32,
        window_bounds: [f32; 4],
    ) -> Option<[f32; 4]> {
        let (ox, oy) = if coord_type == ATSPI_COORD_WINDOW {
            (window_bounds[0], window_bounds[1])
        } else {
            (0.0, 0.0)
        };
        normalize_bounds_f32([
            ext[0] as f32 + ox,
            ext[1] as f32 + oy,
            ext[2] as f32,
            ext[3] as f32,
        ])
    }

    /// Inspects the UI element at logical screen coordinates `(screen_x, screen_y)` beneath
    /// Fabushi's overlay on Linux by locating the topmost non-`exclude_pid` window and running
    /// a bounded (`<= 200ms`) AT-SPI2 `Component.GetAccessibleAtPoint` descent + ancestor walk.
    pub fn inspect_element_at_point(
        screen_x: f64,
        screen_y: f64,
        exclude_pid: u32,
    ) -> Option<PointInspectResult> {
        let deadline = Instant::now() + POINT_INSPECT_BUDGET;
        let (windows, prefer_focused) = fast_list_windows_for_point_inspect(deadline)?;
        let (win, window_bounds) =
            select_topmost_window_at_point(windows, screen_x, screen_y, exclude_pid, prefer_focused)?;

        let process_or_bundle = read_proc_exe(win.pid)
            .and_then(|p| {
                std::path::Path::new(&p)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(ToString::to_string)
            })
            .or_else(|| read_proc_comm(win.pid))
            .unwrap_or_else(|| win.app_name.clone());

        let rem = deadline.saturating_duration_since(Instant::now());
        if rem < Duration::from_millis(15) {
            return Some(fallback_window_result(
                win.app_name,
                process_or_bundle,
                win.pid,
                Some(win.window_id),
                win.title,
                window_bounds,
                false,
            ));
        }

        let target_pid = win.pid;
        let win_id = win.window_id;
        let app_name = win.app_name.clone();
        let proc_name = process_or_bundle.clone();
        let win_title = win.title.clone();
        let sx_i32 = screen_x.round() as i32;
        let sy_i32 = screen_y.round() as i32;
        let win_origin = (win.bounds[0], win.bounds[1]);

        let atspi_res = run_atspi_isolated_with_slack(rem, Duration::from_millis(30), move || async move {
            let conn = connect_atspi_bus().await?;
            let Some(app_ref) = resolve_app_for_pid(&conn, target_pid).await? else {
                return Ok(None);
            };
            let title_hint = (!win_title.trim().is_empty()).then_some(win_title.as_str());
            let frame = choose_window_root(&conn, &app_ref, title_hint).await?;

            let (coord_type, query_x, query_y) =
                if let Some(screen_rect) = read_extents(&conn, &frame, ATSPI_COORD_SCREEN).await {
                    if rect_contains(screen_rect, sx_i32, sy_i32) {
                        (ATSPI_COORD_SCREEN, sx_i32, sy_i32)
                    } else {
                        (
                            ATSPI_COORD_WINDOW,
                            sx_i32.saturating_sub(win_origin.0),
                            sy_i32.saturating_sub(win_origin.1),
                        )
                    }
                } else {
                    (
                        ATSPI_COORD_WINDOW,
                        sx_i32.saturating_sub(win_origin.0),
                        sy_i32.saturating_sub(win_origin.1),
                    )
                };

            let mut chain = vec![frame.clone()];
            let mut current = frame;
            for _ in 0..12 {
                let step_rem = deadline.saturating_duration_since(Instant::now());
                if step_rem.is_zero() {
                    break;
                }
                let mut next_ref: Option<AtspiRef> = None;
                if let Ok(comp) =
                    build_uncached_proxy(&conn, &current.bus, &current.path, IFACE_COMPONENT).await
                {
                    if let Ok(Ok((bus, path))) = tokio::time::timeout(
                        step_rem,
                        comp.call::<_, _, (String, OwnedObjectPath)>(
                            "GetAccessibleAtPoint",
                            &(query_x, query_y, coord_type),
                        ),
                    )
                    .await
                    {
                        let path_str = path.to_string();
                        if !bus.is_empty()
                            && path_str != "/org/a11y/atspi/null"
                            && path_str != current.path
                        {
                            next_ref = Some(AtspiRef {
                                bus,
                                path: path_str,
                            });
                        }
                    }
                }
                match next_ref {
                    Some(next) if !chain.iter().any(|seen| seen.path == next.path) => {
                        chain.push(next.clone());
                        current = next;
                    }
                    _ => break,
                }
            }

            let Some(leaf_ref) = chain.last() else {
                return Ok(None);
            };
            let role = read_role_name(&conn, leaf_ref).await;
            let role_id = read_role_id(&conn, leaf_ref).await;
            let name = read_name(&conn, leaf_ref).await.unwrap_or_default();
            let description = read_description_bounded(&conn, leaf_ref, deadline)
                .await
                .unwrap_or_default();
            let is_password = crate::platform_guards::is_atspi_password_role(role_id, &role);
            let value = if is_password || Instant::now() >= deadline {
                String::new()
            } else {
                read_text_value(&conn, leaf_ref).await.unwrap_or_default()
            };
            let bounds = read_extents(&conn, leaf_ref, coord_type)
                .await
                .and_then(|ext| atspi_extents_to_screen_bounds(ext, coord_type, window_bounds))
                .unwrap_or(window_bounds);

            let mut browser_url = sanitize_browser_url(&value)
                .or_else(|| sanitize_browser_url(&name));
            let mut snippet = [&name, &value, &description]
                .iter()
                .map(|s| sanitize_snippet(s, MAX_SNIPPET_CHARS))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            let mut ax_text = compose_ax_text(
                &[
                    ("name", name.as_str()),
                    ("value", value.as_str()),
                    ("description", description.as_str()),
                ],
                MAX_AX_TEXT_BYTES,
            );

            let mut ancestors: Vec<PointInspectAncestor> = Vec::new();
            let mut last_bounds = bounds;
            for anc_ref in chain[..chain.len().saturating_sub(1)].iter().rev() {
                if ancestors.len() >= MAX_ANCESTORS || Instant::now() >= deadline {
                    break;
                }
                let a_role = read_role_name(&conn, anc_ref).await;
                let a_name = read_name(&conn, anc_ref).await.unwrap_or_default();
                if browser_url.is_none() {
                    browser_url = sanitize_browser_url(&a_name);
                }
                let a_snippet = sanitize_snippet(&a_name, MAX_SNIPPET_CHARS);
                if snippet.is_empty() && !a_snippet.is_empty() {
                    snippet = a_snippet.clone();
                }
                if ax_text.is_empty() && !a_snippet.is_empty() {
                    ax_text = a_snippet.clone();
                }
                if let Some(a_bounds) = read_extents(&conn, anc_ref, coord_type)
                    .await
                    .and_then(|ext| atspi_extents_to_screen_bounds(ext, coord_type, window_bounds))
                {
                    if is_distinct_larger_ancestor(a_bounds, last_bounds) {
                        ancestors.push(PointInspectAncestor {
                            role: a_role,
                            snippet: a_snippet,
                            bounds: a_bounds,
                        });
                        last_bounds = a_bounds;
                    }
                }
            }

            let clean_window_title = sanitize_snippet(&win_title, MAX_SNIPPET_CHARS);
            if ancestors.len() < MAX_ANCESTORS
                && is_distinct_larger_ancestor(window_bounds, last_bounds)
            {
                ancestors.push(PointInspectAncestor {
                    role: "frame".to_string(),
                    snippet: clean_window_title.clone(),
                    bounds: window_bounds,
                });
            }
            if snippet.is_empty() {
                snippet = if clean_window_title.is_empty() {
                    sanitize_snippet(&app_name, MAX_SNIPPET_CHARS)
                } else {
                    clean_window_title.clone()
                };
            }
            if ax_text.is_empty() {
                ax_text = clean_window_title.clone();
            }

            Ok(Some(PointInspectResult {
                app_name,
                process_or_bundle: proc_name,
                pid: target_pid,
                window_id: Some(win_id),
                window_title: clean_window_title,
                browser_url,
                role,
                snippet,
                ax_text,
                bounds,
                window_bounds: Some(window_bounds),
                ancestors,
                ax_available: true,
            }))
        });

        match atspi_res {
            Ok(Some(result)) => Some(result),
            _ => Some(fallback_window_result(
                win.app_name,
                process_or_bundle,
                win.pid,
                Some(win.window_id),
                win.title,
                window_bounds,
                false,
            )),
        }
    }
}
