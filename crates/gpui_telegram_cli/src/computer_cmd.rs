//! Local Computer-Use (CUA) CLI diagnostics (`fabushi computer doctor | status | permissions`).
//!
//! Strictly zero dependency on `gpui_telegram_desktop` (Guardrail H5) — queries only
//! `fabushi_remote_engine` host capability/permission/display probes and
//! `fabushi_harness::computer_use` contracts. Never prints secret values.

use fabushi_harness::computer_use::{
    ComputerUsePermissionMode, CuaBudgetConfig, ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS,
    ENV_CUA_PERMISSION_MODE, PermissionLaunchError, SidecarAvailability, probe_cua_driver_sidecar,
};
use fabushi_remote_engine::ax_platform::linux::probe_linux_desktop;
use fabushi_remote_engine::ax_platform::windows::probe_windows_desktop;
use fabushi_remote_engine::ax_platform::{find_binary_on_path, find_binary_with_prefix_on_path};
use fabushi_remote_engine::capabilities::{current_display_server, probe_host_capabilities};
use fabushi_remote_engine::capture::ScreenCaptureEngine;
use fabushi_remote_engine::ipc::{IPC_SOCKET_ENV, default_ipc_endpoint};
use fabushi_remote_engine::is_headless_test_env;
use fabushi_remote_engine::macos_permissions::{
    SckProbeOutcome, can_read_other_window_names, current_signing_identity,
    is_accessibility_trusted, preflight_screen_capture_access, probe_sck_screen_access,
};
use gpui_telegram_proto::HostCapabilitiesDto;
use serde_json::{Value, json};
use std::path::PathBuf;

use crate::cli_parser::{GlobalOptions, OutputFormat};
use crate::envelope::{CliOutcome, format_json, ok_envelope};
use crate::error::CliError;

const FABUSHI_EVENT_TAG_HEX: &str = "0x05C7D1FE";
const KILL_SWITCH_CHORD: &str = "Esc x 2";
const KILL_SWITCH_WINDOW_MS: u64 = 1_000;
const HUMAN_IDLE_COOLDOWN_MS: u64 = 1_500;
const UNICODE_CHUNK_LIMIT_UTF16: u32 = 20;

/// Canonical AI provider environment variables inspected by **name presence only**.
/// Values are checked strictly for non-emptiness and discarded immediately.
const PROVIDER_KEY_SPECS: &[(&str, &[&str])] = &[
    ("fabushi", &["FABUSHI_LLM_API_KEY", "FABUSHI_API_KEY"]),
    ("openai", &["FABUSHI_OPENAI_API_KEY", "OPENAI_API_KEY"]),
    (
        "anthropic",
        &["FABUSHI_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"],
    ),
    (
        "gemini",
        &["FABUSHI_GEMINI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"],
    ),
    (
        "openrouter",
        &["FABUSHI_OPENROUTER_API_KEY", "OPENROUTER_API_KEY"],
    ),
    (
        "deepseek",
        &["FABUSHI_DEEPSEEK_API_KEY", "DEEPSEEK_API_KEY"],
    ),
    ("groq", &["FABUSHI_GROQ_API_KEY", "GROQ_API_KEY"]),
];

#[derive(Debug, Clone)]
struct PlatformPermissionProbe {
    os: String,
    arch: String,
    display_server: String,
    headless: bool,
    // macOS TCC & signing
    accessibility_trusted: bool,
    screen_capture_preflight: bool,
    sck_status: String,
    sck_detail: Option<String>,
    can_read_window_titles: bool,
    signing_is_adhoc: bool,
    signing_is_app_bundle: bool,
    signing_bundle_id: String,
    signing_bundle_path: String,
    signing_executable_path: String,
    signing_team_id: String,
    signing_cdhash_hex: String,
    drag_target_path: String,
    // Linux X11 / Wayland / AT-SPI2 / PipeWire
    linux_atspi_active: bool,
    linux_pipewire_present: bool,
    linux_portal_present: bool,
    linux_window_discovery_backend: Option<String>,
    // Windows UIA / WGC / UIPI
    windows_uia_linked: bool,
    windows_wgc_supported: bool,
}

#[derive(Debug, Clone)]
struct DisplayScalingEntry {
    display_id: u32,
    name: String,
    width: u32,
    height: u32,
    logical_width: u32,
    logical_height: u32,
    scale_factor_x100: u32,
    is_primary: bool,
    is_virtual: bool,
    origin_x: i32,
    origin_y: i32,
    refresh_hz: u32,
}

#[derive(Debug, Clone)]
struct DisplayScalingProbe {
    displays: Vec<DisplayScalingEntry>,
    has_hidpi: bool,
    has_mixed_dpi: bool,
    has_negative_origin: bool,
    probe_error: Option<String>,
}

#[derive(Debug, Clone)]
struct KeyboardSecureInputProbe {
    detected_layout_hint: String,
    layout_source: String,
    layout_resolution_backend: &'static str,
    unicode_chunk_limit_utf16: u32,
    secure_input_guard: &'static str,
    secure_input_mechanism: String,
}

#[derive(Debug, Clone)]
struct LocalDaemonProbe {
    binary_name: &'static str,
    binary_found: bool,
    binary_path: Option<String>,
    ipc_endpoint: String,
    ipc_env_override: bool,
    ipc_socket_present: bool,
}

#[derive(Debug, Clone)]
struct SandboxRuntimeEntry {
    name: &'static str,
    installed: bool,
    binary_path: Option<String>,
    host_supported: bool,
    notes: &'static str,
}

#[derive(Debug, Clone)]
struct SandboxRuntimesProbe {
    runtimes: Vec<SandboxRuntimeEntry>,
    gvisor_runsc_installed: bool,
    any_available: bool,
}

#[derive(Debug, Clone)]
struct ProviderKeyPresenceEntry {
    provider: &'static str,
    configured: bool,
    detected_env_vars: Vec<String>,
    checked_env_vars: Vec<&'static str>,
}

#[derive(Debug, Clone)]
struct ProviderKeyPresenceProbe {
    providers: Vec<ProviderKeyPresenceEntry>,
    configured_providers: Vec<String>,
    detected_env_var_names: Vec<String>,
    any_configured: bool,
}

#[derive(Debug, Clone)]
struct LaunchPermissionProbe {
    mode: String,
    status: &'static str,
    detail: String,
    remediation: Option<String>,
}

fn sck_outcome_label(outcome: &SckProbeOutcome) -> (&'static str, Option<String>) {
    match outcome {
        SckProbeOutcome::GrantedActive => ("granted", None),
        SckProbeOutcome::PermissionDenied(msg) => ("denied", Some(msg.clone())),
        SckProbeOutcome::Unavailable => (
            "unavailable",
            Some("ScreenCaptureKit unavailable on this host".to_string()),
        ),
        SckProbeOutcome::Error(msg) => ("error", Some(msg.clone())),
    }
}

fn non_empty_env_with<F>(lookup: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn probe_linux_portal_available() -> bool {
    if find_binary_on_path("xdg-desktop-portal").is_some() {
        return true;
    }
    for path in [
        "/usr/libexec/xdg-desktop-portal",
        "/usr/lib/xdg-desktop-portal",
        "/usr/lib/x86_64-linux-gnu/xdg-desktop-portal",
        "/usr/lib/aarch64-linux-gnu/xdg-desktop-portal",
    ] {
        if PathBuf::from(path).is_file() {
            return true;
        }
    }
    false
}

fn collect_platform_permission_probe() -> PlatformPermissionProbe {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let display_server = current_display_server().as_str().to_string();
    let headless = is_headless_test_env();

    let accessibility_trusted = is_accessibility_trusted();
    let screen_capture_preflight = preflight_screen_capture_access();
    let sck_probe = probe_sck_screen_access();
    let (sck_status, sck_detail) = sck_outcome_label(&sck_probe);
    let can_read_window_titles = can_read_other_window_names();
    let signing = current_signing_identity();
    let drag_target_path = signing.drag_target_path().to_string();

    let (linux_atspi_active, linux_pipewire_present, linux_portal_present, linux_win_backend) =
        if os == "linux" {
            let lp = probe_linux_desktop();
            let pipewire = find_binary_on_path("pw-cli").is_some()
                || find_binary_on_path("pipewire").is_some();
            let portal = probe_linux_portal_available();
            (
                lp.atspi_bus_detected,
                pipewire,
                portal,
                lp.window_discovery_backend,
            )
        } else {
            (false, false, false, None)
        };

    let (windows_uia_linked, windows_wgc_supported) = if os == "windows" {
        let wp = probe_windows_desktop();
        (wp.uia_com_linked, wp.win32_window_enum_available)
    } else {
        (false, false)
    };

    PlatformPermissionProbe {
        os,
        arch,
        display_server,
        headless,
        accessibility_trusted,
        screen_capture_preflight,
        sck_status: sck_status.to_string(),
        sck_detail,
        can_read_window_titles,
        signing_is_adhoc: signing.is_adhoc,
        signing_is_app_bundle: signing.is_app_bundle,
        signing_bundle_id: signing.bundle_id,
        signing_bundle_path: signing.bundle_path,
        signing_executable_path: signing.executable_path,
        signing_team_id: signing.team_id,
        signing_cdhash_hex: signing.cdhash_hex,
        drag_target_path,
        linux_atspi_active,
        linux_pipewire_present,
        linux_portal_present,
        linux_window_discovery_backend: linux_win_backend,
        windows_uia_linked,
        windows_wgc_supported,
    }
}

fn build_permissions_report(probe: &PlatformPermissionProbe) -> Value {
    let mut remediation: Vec<String> = Vec::new();

    match probe.os.as_str() {
        "macos" => {
            let screen_recording_granted =
                probe.screen_capture_preflight && probe.sck_status == "granted";
            let input_monitoring_via_a11y = probe.accessibility_trusted;
            let drag = &probe.drag_target_path;

            if !probe.accessibility_trusted {
                remediation.push(format!(
                    "macOS Accessibility: Open System Settings -> Privacy & Security -> Accessibility, enable (or drag) `{drag}`."
                ));
            }
            if !screen_recording_granted {
                remediation.push(format!(
                    "macOS Screen Recording: Open System Settings -> Privacy & Security -> Screen & System Audio Recording, enable `{drag}`, then quit and reopen Fabushi."
                ));
            }
            if !input_monitoring_via_a11y {
                remediation.push(format!(
                    "macOS Input Monitoring (Listen-Only Tap & Esc x 2 kill-switch): Open System Settings -> Privacy & Security -> Input Monitoring (and Accessibility) and enable `{drag}` so Fabushi can yield immediately on human input."
                ));
            }
            if probe.signing_is_adhoc {
                remediation.push(
                    "macOS Code Signing: Process is ad-hoc signed; rebuilding changes its CDHash and invalidates TCC toggles. Sign with a stable Apple Development / Developer ID certificate or re-toggle Accessibility and Screen Recording after rebuilds."
                        .to_string(),
                );
            }

            json!({
                "os": probe.os,
                "arch": probe.arch,
                "display_server": probe.display_server,
                "ready": probe.accessibility_trusted && screen_recording_granted,
                "permissions": {
                    "accessibility": {
                        "granted": probe.accessibility_trusted,
                        "settings_path": "System Settings -> Privacy & Security -> Accessibility",
                        "required_for": [
                            "AX element table & UI tree inspection",
                            "element_token & #N semantic actions",
                            "menu bar invocation",
                            "background PID events & HID input",
                            "listen-only human-input takeover tap"
                        ],
                    },
                    "screen_recording": {
                        "granted": screen_recording_granted,
                        "preflight": probe.screen_capture_preflight,
                        "sck_probe": probe.sck_status,
                        "sck_detail": probe.sck_detail,
                        "can_read_other_window_names": probe.can_read_window_titles,
                        "settings_path": "System Settings -> Privacy & Security -> Screen & System Audio Recording",
                        "required_for": [
                            "single-window offscreen & App-Private capture",
                            "own-window SCContentFilter exclusion",
                            "FrameGate drift detection & SoM/Vision OCR grounding"
                        ],
                    },
                    "input_monitoring": {
                        "granted": input_monitoring_via_a11y,
                        "status": if input_monitoring_via_a11y {
                            "ready_via_accessibility"
                        } else {
                            "required"
                        },
                        "settings_path": "System Settings -> Privacy & Security -> Input Monitoring",
                        "required_for": [
                            "listen-only CGEventTap human-priority pointer/keyboard yield",
                            "global Esc x 2 kill-switch across all execution modes"
                        ],
                    },
                    "automation": {
                        "granted": Value::Null,
                        "status": "prompted_per_target_on_first_use",
                        "settings_path": "System Settings -> Privacy & Security -> Automation -> Fabushi",
                        "required_for": [
                            "AppleEvents app control & scriptable target integration"
                        ],
                    },
                },
                "signing_identity": {
                    "is_adhoc": probe.signing_is_adhoc,
                    "is_app_bundle": probe.signing_is_app_bundle,
                    "bundle_id": probe.signing_bundle_id,
                    "bundle_path": probe.signing_bundle_path,
                    "executable_path": probe.signing_executable_path,
                    "team_id": probe.signing_team_id,
                    "cdhash_hex": probe.signing_cdhash_hex,
                    "drag_target_path": probe.drag_target_path,
                },
                "remediation_steps": remediation,
            })
        }
        "linux" => {
            let is_wayland = probe.display_server == "wayland";
            let is_x11 = probe.display_server == "x11";
            let has_display = is_wayland || is_x11;
            let a11y_ready = probe.headless || probe.linux_atspi_active;
            let capture_ready = if probe.headless {
                true
            } else if is_wayland {
                probe.linux_pipewire_present && probe.linux_portal_present
            } else {
                is_x11
            };

            if !has_display && !probe.headless {
                remediation.push(
                    "Linux Display Session: No active X11 (`DISPLAY`) or Wayland (`WAYLAND_DISPLAY`) session detected. Launch Fabushi inside an interactive desktop session (or use a local Docker/Podman sandbox)."
                        .to_string(),
                );
            }
            if !a11y_ready {
                remediation.push(
                    "Linux AT-SPI2 Accessibility: Enable desktop accessibility in System Settings -> Accessibility (or run `gsettings set org.gnome.desktop.interface toolkit-accessibility true`) and ensure `at-spi2-core` + `org.a11y.Bus` are active."
                        .to_string(),
                );
            }
            if is_wayland && (!probe.linux_pipewire_present || !probe.linux_portal_present) {
                remediation.push(
                    "Linux Wayland PipeWire & Portal: Install and start `pipewire`, `xdg-desktop-portal`, and your compositor portal (`xdg-desktop-portal-gnome` / `-kde` / `-hyprland` / `-wlr`) so `ScreenCast`, `RemoteDesktop`, and `GlobalShortcuts` portals work. Note: `app-private` mode requires selecting a single window (monitor selection is refused fail-closed)."
                        .to_string(),
                );
            }
            if is_x11 && probe.linux_window_discovery_backend.is_none() && !probe.headless {
                remediation.push(
                    "Linux X11 Window Tools: Install `wmctrl` or `xdotool` (in addition to native X11 Composite/Damage extensions) for reliable window enumeration and focus restore."
                        .to_string(),
                );
            }

            json!({
                "os": probe.os,
                "arch": probe.arch,
                "display_server": probe.display_server,
                "ready": a11y_ready && capture_ready && (has_display || probe.headless),
                "permissions": {
                    "accessibility": {
                        "granted": a11y_ready,
                        "backend": "linux_atspi2_dbus",
                        "settings_path": "Desktop Settings -> Accessibility (AT-SPI2 org.a11y.Bus)",
                        "required_for": [
                            "AT-SPI2 element table & password-role redaction (ROLE_PASSWORD_TEXT 40)",
                            "semantic background press/focus/insert actions"
                        ],
                    },
                    "screen_recording": {
                        "granted": capture_ready,
                        "preflight": capture_ready,
                        "sck_probe": "not_applicable",
                        "sck_detail": Value::Null,
                        "can_read_other_window_names": is_x11 || probe.headless,
                        "backend": if is_wayland {
                            "wayland_portal_screencast_pipewire"
                        } else if is_x11 {
                            "x11_composite_damage_shm"
                        } else {
                            "headless"
                        },
                        "pipewire_detected": probe.linux_pipewire_present,
                        "xdg_desktop_portal_detected": probe.linux_portal_present,
                        "settings_path": if is_wayland {
                            "Desktop Portal ScreenCast prompt (pipewire + xdg-desktop-portal)"
                        } else {
                            "Active X11 session (`DISPLAY`) with Composite + Damage extensions"
                        },
                        "required_for": [
                            "screen & app-private capture",
                            "FrameGate change detection & SoM grounding"
                        ],
                    },
                    "input_monitoring": {
                        "granted": is_x11 || probe.linux_portal_present || probe.headless,
                        "status": if probe.headless {
                            "headless_mock"
                        } else if is_x11 {
                            "x11_xinput2_raw_events"
                        } else if is_wayland && probe.linux_portal_present {
                            "wayland_global_shortcuts_portal"
                        } else {
                            "portal_required"
                        },
                        "settings_path": if is_wayland {
                            "Desktop Portal GlobalShortcuts (`org.freedesktop.portal.GlobalShortcuts`)"
                        } else {
                            "X11 XInput2 raw event tap (active session)"
                        },
                        "required_for": [
                            "human-priority takeover & Esc x 2 / Super+Esc kill-switch"
                        ],
                    },
                },
                "signing_identity": {
                    "is_adhoc": false,
                    "is_app_bundle": false,
                    "bundle_id": "",
                    "bundle_path": "",
                    "executable_path": probe.signing_executable_path,
                    "team_id": "",
                    "cdhash_hex": "",
                    "drag_target_path": probe.drag_target_path,
                },
                "remediation_steps": remediation,
            })
        }
        "windows" => {
            let uia_ready = probe.headless || probe.windows_uia_linked;
            let wgc_ready = probe.headless || probe.windows_wgc_supported;

            if !uia_ready {
                remediation.push(
                    "Windows UI Automation (UIA): Run Fabushi inside an interactive desktop session (not Session 0 service) so COM `IUIAutomation` can inspect UI trees."
                        .to_string(),
                );
            }
            if !wgc_ready {
                remediation.push(
                    "Windows Graphics Capture (WGC): Requires Windows 10 1903+ or Windows 11 with Desktop Window Manager (DWM) active; restore minimized target windows before pixel capture."
                        .to_string(),
                );
            }
            remediation.push(
                "Windows UIPI Advisory: Non-elevated Fabushi cannot inject input into or receive `Esc x 2` hooks while an Administrator/UAC window has focus. Keep target apps at standard user privilege (or authorize matching integrity level in Windows Security)."
                    .to_string(),
            );

            json!({
                "os": probe.os,
                "arch": probe.arch,
                "display_server": probe.display_server,
                "ready": uia_ready && wgc_ready,
                "permissions": {
                    "accessibility": {
                        "granted": uia_ready,
                        "backend": "windows_uia_com",
                        "settings_path": "Windows Interactive Desktop Session (UIA COM)",
                        "required_for": [
                            "single-RPC UIA element table & fail-closed IsPassword filtering",
                            "UIA Invoke/Toggle/SelectionItem/ExpandCollapse/Value actions"
                        ],
                    },
                    "screen_recording": {
                        "granted": wgc_ready,
                        "preflight": wgc_ready,
                        "sck_probe": "not_applicable",
                        "sck_detail": Value::Null,
                        "can_read_other_window_names": true,
                        "backend": "windows_graphics_capture_dwm",
                        "settings_path": "Windows Settings -> System -> Display (DWM + WGC)",
                        "required_for": [
                            "per-monitor DPI-aware v2 capture & per-window App-Private WGC capture",
                            "UWP ApplicationFrameHost.exe CoreWindow ownership verification"
                        ],
                    },
                    "input_monitoring": {
                        "granted": uia_ready,
                        "status": "win32_ll_hooks_with_uipi_boundary",
                        "settings_path": "Windows Security / User Account Control (UIPI integrity boundary)",
                        "required_for": [
                            "WH_KEYBOARD_LL / WH_MOUSE_LL human takeover & Esc x 2 kill-switch",
                            "GetMessageW == -1 HooksLost fail-safe abort"
                        ],
                    },
                    "uipi_boundary": {
                        "elevated_targets_blocked_when_standard": true,
                        "status": "advisory",
                        "detail": "UIPI blocks input synthesis and LL hooks while an elevated Administrator or Secure Desktop (UAC) window is focused.",
                    },
                },
                "signing_identity": {
                    "is_adhoc": false,
                    "is_app_bundle": false,
                    "bundle_id": "",
                    "bundle_path": "",
                    "executable_path": probe.signing_executable_path,
                    "team_id": "",
                    "cdhash_hex": "",
                    "drag_target_path": probe.drag_target_path,
                },
                "remediation_steps": remediation,
            })
        }
        _ => {
            remediation.push(format!(
                "Unsupported host OS `{}` for native desktop CUA; use a local Linux/Docker/Podman sandbox or remote Fabushi node.",
                probe.os
            ));
            json!({
                "os": probe.os,
                "arch": probe.arch,
                "display_server": probe.display_server,
                "ready": false,
                "permissions": {
                    "accessibility": { "granted": false },
                    "screen_recording": {
                        "granted": false,
                        "preflight": false,
                        "sck_probe": "unavailable",
                        "sck_detail": "Unsupported host OS",
                        "can_read_other_window_names": false,
                    },
                },
                "signing_identity": {
                    "is_adhoc": false,
                    "is_app_bundle": false,
                    "bundle_id": "",
                    "bundle_path": "",
                    "executable_path": probe.signing_executable_path,
                    "team_id": "",
                    "cdhash_hex": "",
                    "drag_target_path": probe.drag_target_path,
                },
                "remediation_steps": remediation,
            })
        }
    }
}

fn execution_modes_matrix_json(
    os: &str,
    perms_ready: bool,
    a11y_ready: bool,
    bg_supported: bool,
) -> Value {
    let global_combos_refused = match os {
        "macos" => vec!["cmd+space", "cmd+option+space", "cmd+tab"],
        "windows" => vec!["win", "win+s", "win+r", "win+tab", "ctrl+esc", "alt+tab"],
        _ => vec!["super", "super+space", "super+tab", "alt+tab", "alt+f2"],
    };

    json!([
        {
            "mode": "dry-run",
            "default_safe_mode": true,
            "available": true,
            "injects_os_input": false,
            "requires_explicit_consent": false,
            "human_input_interrupts": true,
            "kill_switch": KILL_SWITCH_CHORD,
            "summary": "Plans every command and verifies safety/targeting without injecting OS input; human input and Esc x 2 immediately interrupt.",
        },
        {
            "mode": "background",
            "default_app_mode": true,
            "available": bg_supported && a11y_ready,
            "injects_os_input": true,
            "requires_explicit_consent": false,
            "human_input_interrupts": false,
            "kill_switch": KILL_SWITCH_CHORD,
            "refused_os_global_shortcuts": global_combos_refused,
            "summary": "Acts inside target app via AX/UIA/AT-SPI or PID-targeted events without moving the user pointer or stealing focus; refuses OS-global shortcuts and aborts remaining turn lines.",
        },
        {
            "mode": "drive",
            "default_app_mode": false,
            "available": perms_ready,
            "injects_os_input": true,
            "requires_explicit_consent": true,
            "consent_revocation_fallback": "dry-run",
            "human_input_interrupts": true,
            "kill_switch": KILL_SWITCH_CHORD,
            "summary": "Real HID mouse & keyboard control. Requires explicit drive_consent (revoking immediately stops and reverts to dry-run) plus active human-priority input takeover.",
        },
        {
            "mode": "guide",
            "default_app_mode": false,
            "available": true,
            "injects_os_input": false,
            "requires_explicit_consent": false,
            "human_input_interrupts": false,
            "kill_switch": KILL_SWITCH_CHORD,
            "enforced_read_only_allowlist": ["say", "done", "note", "task", "wait", "inspect", "point", "draw", "answer", "clear"],
            "summary": "Annotation & teaching-only mode (never acts). Draws Fabushi-marked highlights, arrows, step badges, and Markdown answer cards with click-through interiors.",
        }
    ])
}

fn capture_scopes_json(os: &str, display_server: &str, capture_ready: bool) -> Value {
    let private_notes = if os == "linux" && display_server == "wayland" {
        "Wayland ScreenCast requires selecting a single window (monitor selection is refused fail-closed); AT-SPI2 verifies PID + process start time."
    } else if os == "windows" {
        "Uses per-window WGC capture with ApplicationFrameHost.exe CoreWindow verification and fail-closed black masking outside target window rects."
    } else if os == "macos" {
        "Uses ScreenCaptureKit SCContentFilter bound to ProcessIdentity(pid, start_time_us), auto-cropped (+8pt), double-masked outside target windows and over password fields."
    } else {
        "Single-application private capture bound to process identity with fail-closed pixel-leak guard."
    };

    json!([
        {
            "scope": "screen",
            "available": capture_ready,
            "own_window_exclusion": os == "macos",
            "frame_drift_gating": "256x160 non-drifting FrameGate + +/-48px localized stale + 17x17 patch diff",
            "summary": "Full-display capture excluding Fabushi's own windows (with optional draw_visible override for model-visible annotations).",
        },
        {
            "scope": "app-private",
            "available": capture_ready,
            "process_identity_bound": true,
            "crop_padding_pt": 8,
            "leak_guard_threshold_pct": 0.5,
            "summary": private_notes,
        }
    ])
}

fn pointer_tolerance_presets_json() -> Value {
    json!([
        {
            "preset": "sensitive",
            "default": false,
            "required_moves": 2,
            "window_ms": 250,
            "min_travel_pt": 0,
            "summary": "Fastest pointer yield on 2 human mouse moves within 250ms (best for desktop power users).",
        },
        {
            "preset": "standard",
            "default": true,
            "required_moves": 3,
            "window_ms": 250,
            "min_travel_pt": 0,
            "summary": "Balanced default: yields immediately on 3 pointer moves within 250ms while ignoring single-tick desk vibration.",
        },
        {
            "preset": "assistive",
            "default": false,
            "required_moves": 3,
            "window_ms": 500,
            "min_travel_pt": 48,
            "summary": "Assistive technology preset: requires 3 moves within 500ms AND >=48pt straight-line travel to prevent head/eye/gamepad pointer false interrupts.",
        }
    ])
}

fn kill_switch_readiness_json(
    os: &str,
    display_server: &str,
    a11y_granted: bool,
    portal_present: bool,
    headless: bool,
) -> Value {
    let (status, mechanism, remediation) = if headless {
        (
            "headless",
            "In-process KillSwitch state machine active (no physical host HID device in headless mode)",
            None,
        )
    } else {
        match os {
            "macos" => {
                if a11y_granted {
                    (
                        "ready",
                        "Listen-only CGEventTap (ignores self-tagged 0x05C7D1FE events, auto-reenables on timeout)",
                        None,
                    )
                } else {
                    (
                        "requires_permission",
                        "Listen-only CGEventTap blocked until Accessibility or Input Monitoring is granted",
                        Some(
                            "Grant Accessibility or Input Monitoring in System Settings -> Privacy & Security so Esc x 2 works globally."
                                .to_string(),
                        ),
                    )
                }
            }
            "linux" => {
                if display_server == "x11" {
                    (
                        "ready",
                        "X11 XInput2 raw root event tap (tags XTEST slave events as self)",
                        None,
                    )
                } else if display_server == "wayland" {
                    if portal_present {
                        (
                            "portal_global_shortcuts",
                            "Wayland org.freedesktop.portal.GlobalShortcuts stop binding (Super+Esc / Esc x 2)",
                            None,
                        )
                    } else {
                        (
                            "requires_portal",
                            "Wayland GlobalShortcuts portal not detected; acting modes refuse fail-closed without stop monitor",
                            Some(
                                "Install and start `xdg-desktop-portal` + compositor portal so Fabushi can bind a global stop shortcut on Wayland."
                                    .to_string(),
                            ),
                        )
                    }
                } else {
                    (
                        "unavailable",
                        "No active X11 or Wayland session for host input monitoring",
                        Some("Launch Fabushi in an active X11 or Wayland desktop session.".to_string()),
                    )
                }
            }
            "windows" => (
                "ready_with_uipi_advisory",
                "Dedicated WH_KEYBOARD_LL + WH_MOUSE_LL hook thread (GetMessageW == -1 triggers fail-safe HooksLost stop)",
                Some(
                    "UIPI advisory: Esc x 2 hooks cannot fire while an Administrator/UAC window has focus."
                        .to_string(),
                ),
            ),
            _ => (
                "unavailable",
                "Unsupported host OS for native kill-switch hooks",
                None,
            ),
        }
    };

    json!({
        "chord": KILL_SWITCH_CHORD,
        "window_ms": KILL_SWITCH_WINDOW_MS,
        "single_esc_action": "clear_overlay_and_stop_speech",
        "active_in_modes": ["dry-run", "background", "drive", "guide"],
        "event_tag_hex": FABUSHI_EVENT_TAG_HEX,
        "human_idle_cooldown_ms": HUMAN_IDLE_COOLDOWN_MS,
        "held_input_release": "LIFO + Drop/signal crash safety + partial-send key-up recovery",
        "status": status,
        "mechanism": mechanism,
        "remediation": remediation,
    })
}

fn probe_keyboard_and_secure_input_with_lookup<F>(os: &str, lookup: F) -> KeyboardSecureInputProbe
where
    F: Fn(&str) -> Option<String>,
{
    let (detected_layout_hint, layout_source) =
        if let Some(v) = non_empty_env_with(&lookup, "FABUSHI_KEYBOARD_LAYOUT") {
            (v, "FABUSHI_KEYBOARD_LAYOUT".to_string())
        } else if let Some(v) = non_empty_env_with(&lookup, "XKB_DEFAULT_LAYOUT") {
            (v, "XKB_DEFAULT_LAYOUT".to_string())
        } else if let Some(v) =
            non_empty_env_with(&lookup, "LC_ALL").or_else(|| non_empty_env_with(&lookup, "LANG"))
        {
            (v, "locale_env".to_string())
        } else {
            ("system_dynamic".to_string(), "os_default".to_string())
        };

    let (layout_resolution_backend, secure_input_mechanism) = match os {
        "macos" => (
            "macos_tis_uc_key_translate_with_ascii_fallback",
            "Checks Carbon IsSecureEventInputEnabled() before keyboard synthesis/capture and masks AXSecureTextField subtrees + pixels."
                .to_string(),
        ),
        "linux" => (
            "linux_xkb_keysym_unicode",
            "Checks AT-SPI2 numeric ROLE_PASSWORD_TEXT (40) + localized role names and skips password subtrees completely."
                .to_string(),
        ),
        "windows" => (
            "windows_hkl_vkkeyscanex_utf16",
            "Uses foreground thread HKL via VkKeyScanExW + KEYEVENTF_UNICODE, fail-closed CachedIsPassword().unwrap_or(true), and Secure Desktop/UIPI partial-send recovery."
                .to_string(),
        ),
        _ => (
            "generic_unicode",
            "Runtime password-field redaction and fail-closed secure-input checks.".to_string(),
        ),
    };

    KeyboardSecureInputProbe {
        detected_layout_hint,
        layout_source,
        layout_resolution_backend,
        unicode_chunk_limit_utf16: UNICODE_CHUNK_LIMIT_UTF16,
        secure_input_guard: "runtime_enforced",
        secure_input_mechanism,
    }
}

fn keyboard_secure_input_json(probe: &KeyboardSecureInputProbe) -> Value {
    json!({
        "detected_layout_hint": probe.detected_layout_hint,
        "layout_source": probe.layout_source,
        "layout_resolution_backend": probe.layout_resolution_backend,
        "unicode_chunk_limit_utf16": probe.unicode_chunk_limit_utf16,
        "secure_input_guard": probe.secure_input_guard,
        "secure_input_mechanism": probe.secure_input_mechanism,
    })
}

fn probe_display_scaling(display_server: &str) -> DisplayScalingProbe {
    if matches!(display_server, "headless" | "unknown") && !is_headless_test_env() {
        return DisplayScalingProbe {
            displays: Vec::new(),
            has_hidpi: false,
            has_mixed_dpi: false,
            has_negative_origin: false,
            probe_error: None,
        };
    }
    let engine = ScreenCaptureEngine::new();
    match engine.list_displays() {
        Ok(raw_displays) => {
            let mut displays = Vec::with_capacity(raw_displays.len());
            let mut scales: Vec<u32> = Vec::new();
            let mut has_hidpi = false;
            let mut has_negative_origin = false;

            for d in raw_displays {
                let scale_x100 = if d.scale_factor_x100 == 0 {
                    100
                } else {
                    d.scale_factor_x100
                };
                let scale = (scale_x100 as f64) / 100.0;
                let logical_w = if d.logical_width > 0 {
                    d.logical_width
                } else {
                    ((d.width as f64) / scale).round().max(1.0) as u32
                };
                let logical_h = if d.logical_height > 0 {
                    d.logical_height
                } else {
                    ((d.height as f64) / scale).round().max(1.0) as u32
                };
                if scale_x100 > 100 {
                    has_hidpi = true;
                }
                if d.origin_x < 0 || d.origin_y < 0 {
                    has_negative_origin = true;
                }
                if !scales.contains(&scale_x100) {
                    scales.push(scale_x100);
                }
                displays.push(DisplayScalingEntry {
                    display_id: d.display_id,
                    name: d.name,
                    width: d.width,
                    height: d.height,
                    logical_width: logical_w,
                    logical_height: logical_h,
                    scale_factor_x100: scale_x100,
                    is_primary: d.is_primary,
                    is_virtual: d.is_virtual,
                    origin_x: d.origin_x,
                    origin_y: d.origin_y,
                    refresh_hz: d.refresh_hz,
                });
            }

            DisplayScalingProbe {
                displays,
                has_hidpi,
                has_mixed_dpi: scales.len() > 1,
                has_negative_origin,
                probe_error: None,
            }
        }
        Err(err) => DisplayScalingProbe {
            displays: Vec::new(),
            has_hidpi: false,
            has_mixed_dpi: false,
            has_negative_origin: false,
            probe_error: Some(err.to_string()),
        },
    }
}

fn display_scaling_json(probe: &DisplayScalingProbe) -> Value {
    let entries: Vec<Value> = probe
        .displays
        .iter()
        .map(|d| {
            json!({
                "display_id": d.display_id,
                "name": d.name,
                "physical_px": [d.width, d.height],
                "logical_pt": [d.logical_width, d.logical_height],
                "scale_factor": (d.scale_factor_x100 as f64) / 100.0,
                "scale_factor_x100": d.scale_factor_x100,
                "origin_pt": [d.origin_x, d.origin_y],
                "is_primary": d.is_primary,
                "is_virtual": d.is_virtual,
                "refresh_hz": d.refresh_hz,
            })
        })
        .collect();

    json!({
        "display_count": probe.displays.len(),
        "has_hidpi": probe.has_hidpi,
        "has_mixed_dpi": probe.has_mixed_dpi,
        "has_negative_origin": probe.has_negative_origin,
        "supported_coord_spaces": ["pixels", "norm1000", "logical"],
        "displays": entries,
        "probe_error": probe.probe_error,
    })
}

fn locate_remote_daemon_binary() -> Option<PathBuf> {
    let bin_name = if cfg!(windows) {
        "fabushi-remote-daemon.exe"
    } else {
        "fabushi-remote-daemon"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for cand in [
                dir.join(bin_name),
                dir.join("..").join("Helpers").join(bin_name),
                dir.join("bin").join(bin_name),
            ] {
                if cand.is_file() {
                    return Some(cand.canonicalize().unwrap_or(cand));
                }
            }
        }
    }
    let app_helper =
        PathBuf::from("/Applications/Fabushi.app/Contents/Helpers/fabushi-remote-daemon");
    if app_helper.is_file() {
        return Some(app_helper);
    }
    find_binary_on_path(bin_name)
}

fn probe_local_daemon() -> LocalDaemonProbe {
    let binary_name = if cfg!(windows) {
        "fabushi-remote-daemon.exe"
    } else {
        "fabushi-remote-daemon"
    };
    let binary_path = locate_remote_daemon_binary().map(|p| p.display().to_string());
    let ipc_path = default_ipc_endpoint();
    let ipc_env_override = std::env::var_os(IPC_SOCKET_ENV)
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let ipc_socket_present = ipc_path.exists();

    LocalDaemonProbe {
        binary_name,
        binary_found: binary_path.is_some(),
        binary_path,
        ipc_endpoint: ipc_path.display().to_string(),
        ipc_env_override,
        ipc_socket_present,
    }
}

fn local_daemon_json(probe: &LocalDaemonProbe) -> Value {
    json!({
        "binary_name": probe.binary_name,
        "binary_found": probe.binary_found,
        "binary_path": probe.binary_path,
        "ipc_endpoint": probe.ipc_endpoint,
        "ipc_env_override": probe.ipc_env_override,
        "ipc_socket_present": probe.ipc_socket_present,
        "start_command": "fabushi daemon start",
    })
}

fn probe_sandbox_runtimes_for_os(os: &str) -> SandboxRuntimesProbe {
    let lume = find_binary_on_path("lume").map(|p| p.display().to_string());
    let docker = find_binary_on_path("docker").map(|p| p.display().to_string());
    let podman = find_binary_on_path("podman").map(|p| p.display().to_string());
    let qemu = find_binary_with_prefix_on_path("qemu-system-").map(|p| p.display().to_string());
    let gvisor = find_binary_on_path("runsc").is_some();

    let runtimes = vec![
        SandboxRuntimeEntry {
            name: "lume",
            installed: lume.is_some(),
            binary_path: lume,
            host_supported: os == "macos",
            notes: if os == "macos" {
                "Apple Silicon macOS & Linux lightweight VM sandbox runtime"
            } else {
                "macOS-only VM runtime (use Docker or Podman on Linux/Windows)"
            },
        },
        SandboxRuntimeEntry {
            name: "docker",
            installed: docker.is_some(),
            binary_path: docker,
            host_supported: true,
            notes: "Containerized isolated CUA sandbox (supports optional gVisor runsc)",
        },
        SandboxRuntimeEntry {
            name: "podman",
            installed: podman.is_some(),
            binary_path: podman,
            host_supported: true,
            notes: "Rootless OCI container CUA sandbox runtime",
        },
        SandboxRuntimeEntry {
            name: "qemu",
            installed: qemu.is_some(),
            binary_path: qemu,
            host_supported: true,
            notes: "Full-system virtual machine fallback runtime",
        },
    ];

    let any_available = runtimes.iter().any(|r| r.installed && r.host_supported);
    SandboxRuntimesProbe {
        runtimes,
        gvisor_runsc_installed: gvisor,
        any_available,
    }
}

fn sandbox_runtimes_json(probe: &SandboxRuntimesProbe) -> Value {
    let list: Vec<Value> = probe
        .runtimes
        .iter()
        .map(|r| {
            json!({
                "name": r.name,
                "installed": r.installed,
                "host_supported": r.host_supported,
                "binary_path": r.binary_path,
                "notes": r.notes,
            })
        })
        .collect();

    json!({
        "any_available": probe.any_available,
        "gvisor_runsc_installed": probe.gvisor_runsc_installed,
        "runtimes": list,
    })
}

/// Checks AI provider API key presence strictly by **environment variable names**.
/// Secret values are NEVER stored, logged, returned, or formatted anywhere.
fn probe_ai_provider_keys_with_lookup<F>(lookup: F) -> ProviderKeyPresenceProbe
where
    F: Fn(&str) -> Option<String>,
{
    let mut providers = Vec::with_capacity(PROVIDER_KEY_SPECS.len());
    let mut configured_providers = Vec::new();
    let mut detected_env_var_names = Vec::new();

    for &(provider, env_names) in PROVIDER_KEY_SPECS {
        let mut detected = Vec::new();
        for &env_name in env_names {
            let is_present = lookup(env_name)
                .map(|val| !val.trim().is_empty())
                .unwrap_or(false);
            if is_present {
                detected.push(env_name.to_string());
                detected_env_var_names.push(env_name.to_string());
            }
        }
        let configured = !detected.is_empty();
        if configured {
            configured_providers.push(provider.to_string());
        }
        providers.push(ProviderKeyPresenceEntry {
            provider,
            configured,
            detected_env_vars: detected,
            checked_env_vars: env_names.to_vec(),
        });
    }

    let any_configured = !configured_providers.is_empty();
    ProviderKeyPresenceProbe {
        providers,
        configured_providers,
        detected_env_var_names,
        any_configured,
    }
}

fn ai_provider_keys_json(probe: &ProviderKeyPresenceProbe) -> Value {
    let entries: Vec<Value> = probe
        .providers
        .iter()
        .map(|p| {
            json!({
                "provider": p.provider,
                "configured": p.configured,
                "detected_env_vars": p.detected_env_vars,
                "checked_env_vars": p.checked_env_vars,
            })
        })
        .collect();

    json!({
        "values_never_printed": true,
        "any_configured": probe.any_configured,
        "configured_providers": probe.configured_providers,
        "detected_env_var_names": probe.detected_env_var_names,
        "providers": entries,
    })
}

fn probe_launch_permission_mode_with_lookup<F>(lookup: F) -> LaunchPermissionProbe
where
    F: Fn(&str) -> Option<String>,
{
    match ComputerUsePermissionMode::from_env_with_lookup(lookup, None) {
        Ok(ComputerUsePermissionMode::Standard) => LaunchPermissionProbe {
            mode: "standard".to_string(),
            status: "pass",
            detail: format!(
                "Safe default `standard` mode active (`{ENV_CUA_PERMISSION_MODE}` unset or `standard`); mutating actions require value-bound approval."
            ),
            remediation: None,
        },
        Ok(ComputerUsePermissionMode::Bounded { .. }) => LaunchPermissionProbe {
            mode: "bounded".to_string(),
            status: "pass",
            detail: "Bounded capability manifest mode configured.".to_string(),
            remediation: None,
        },
        Ok(ComputerUsePermissionMode::Unrestricted { .. }) => LaunchPermissionProbe {
            mode: "unrestricted".to_string(),
            status: "warn",
            detail: format!(
                "`unrestricted` launch mode active ({ENV_CUA_PERMISSION_MODE}=unrestricted & {ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS}=1); browser shadow tools remain unconditionally blocked."
            ),
            remediation: Some(format!(
                "Unset `{ENV_CUA_PERMISSION_MODE}` and `{ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS}` to return to safe `standard` approval mode."
            )),
        },
        Err(PermissionLaunchError::MissingBoundedManifest) => LaunchPermissionProbe {
            mode: "bounded".to_string(),
            status: "info",
            detail: format!(
                "`{ENV_CUA_PERMISSION_MODE}=bounded` configured; Fabushi Desktop/Server will supply the trusted ComputerCapabilityManifest at runtime."
            ),
            remediation: None,
        },
        Err(err) => LaunchPermissionProbe {
            mode: "invalid".to_string(),
            status: "fail",
            detail: format!("Invalid Computer-Use launch permission flags: {err}"),
            remediation: Some(format!(
                "Fix or unset `{ENV_CUA_PERMISSION_MODE}` and `{ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS}` before starting Fabushi."
            )),
        },
    }
}

fn launch_permission_json(probe: &LaunchPermissionProbe) -> Value {
    json!({
        "mode": probe.mode,
        "status": probe.status,
        "env_var": ENV_CUA_PERMISSION_MODE,
        "bypass_ack_env_var": ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS,
        "detail": probe.detail,
        "remediation": probe.remediation,
    })
}

/// Collects OS-level CUA privacy, permission & signing diagnostics (`fabushi computer permissions`).
pub fn collect_computer_permissions_json() -> Value {
    let probe = collect_platform_permission_probe();
    build_permissions_report(&probe)
}

struct DiagnosticSnapshot<'a> {
    host_caps: &'a HostCapabilitiesDto,
    perm_probe: &'a PlatformPermissionProbe,
    perms_json: &'a Value,
    sidecar_json: &'a Value,
    launch_perm: &'a LaunchPermissionProbe,
    display_scaling: &'a DisplayScalingProbe,
    kb_secure: &'a KeyboardSecureInputProbe,
    daemon: &'a LocalDaemonProbe,
    sandboxes: &'a SandboxRuntimesProbe,
    provider_keys: &'a ProviderKeyPresenceProbe,
}

fn build_status_report(snap: &DiagnosticSnapshot<'_>, budget: &CuaBudgetConfig) -> Value {
    let host_caps = snap.host_caps;
    let perm_probe = snap.perm_probe;
    let perms_json = snap.perms_json;
    let perms_ready = perms_json["ready"].as_bool().unwrap_or(false);
    let a11y_ready = perms_json["permissions"]["accessibility"]["granted"]
        .as_bool()
        .unwrap_or(false);
    let capture_ready = perms_json["permissions"]["screen_recording"]["granted"]
        .as_bool()
        .unwrap_or(false);
    let modes = execution_modes_matrix_json(
        &perm_probe.os,
        perms_ready,
        a11y_ready,
        host_caps.background_input.supported,
    );
    let capture_scopes =
        capture_scopes_json(&perm_probe.os, &perm_probe.display_server, capture_ready);
    let pointer_tolerance = pointer_tolerance_presets_json();
    let kill_switch = kill_switch_readiness_json(
        &perm_probe.os,
        &perm_probe.display_server,
        a11y_ready,
        perm_probe.linux_portal_present,
        perm_probe.headless,
    );

    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": host_caps.os,
        "arch": host_caps.arch,
        "display_server": perm_probe.display_server,
        "active_cua_backend": host_caps.active_cua_backend,
        "single_window_capture_supported": host_caps.single_window_capture_supported,
        "background_pixel_input_supported": host_caps.background_pixel_input_supported,
        "focus_auto_restore_supported": host_caps.focus_auto_restore_supported,
        "permissions_ready": perms_ready,
        "permissions": perms_json["permissions"],
        "permission_launch_mode": launch_permission_json(snap.launch_perm),
        "execution_modes": modes,
        "capture_scopes": capture_scopes,
        "pointer_tolerance_presets": pointer_tolerance,
        "kill_switch": kill_switch,
        "display_scaling": display_scaling_json(snap.display_scaling),
        "keyboard_and_secure_input": keyboard_secure_input_json(snap.kb_secure),
        "local_daemon": local_daemon_json(snap.daemon),
        "sandbox_runtimes": sandbox_runtimes_json(snap.sandboxes),
        "security_controls_v4": {
            "os_sandbox_backend": match fabushi_harness::probe_sandbox_capability() {
                fabushi_harness::SandboxCapability::Enforced { backend, binary_path } => json!({
                    "enforced": true,
                    "backend": format!("{backend:?}"),
                    "binary_or_kernel": binary_path.display().to_string(),
                }),
                fabushi_harness::SandboxCapability::Degraded { reason } => json!({
                    "enforced": false,
                    "backend": "Degraded",
                    "reason": reason,
                }),
            },
            "linux_landlock": fabushi_harness::probe_landlock_abi(),
            "runtime_tmpfs": fabushi_harness::verify_tmpfs_or_ramfs(std::path::Path::new("/dev/shm")),
            "subreaper_reaping": {
                "supported": fabushi_harness::probe_subreaper_diagnostics().0,
                "detail": fabushi_harness::probe_subreaper_diagnostics().1,
            },
            "lite_direct_control": {
                "catalog_version": fabushi_harness::computer_use::LITE_CATALOG_VERSION,
                "allowed_routes": fabushi_harness::computer_use::LITE_ALLOWED_ROUTES.len(),
            },
            "input_guardrails_contract": {
                "fail_closed_on_stop": true,
                "blocked_http_status": 403,
                "unavailable_http_status": 503,
                "unsupported_input_http_status": 400,
                "probe_model_alias": fabushi_harness::gateway::GATEWAY_PROBE_MODEL_ALIAS,
            },
            "supply_chain_trust": {
                "ed25519_jws_manifest_verification": true,
                "ssh_known_hosts_tofu_and_prepin": true,
                "ssh_sha1_rsa_dropped": true,
                "atomic_operation_journal": true,
            },
            "evidence_grounded_orchestrator": {
                "max_assessment_corrections": fabushi_harness::engine::MAX_ASSESSMENT_CORRECTIONS,
                "dropped_step_auto_restore": 1,
                "browser_terminal_parallel": true,
                "computer_use_exclusive": true,
            },
        },
        "ai_provider_keys": ai_provider_keys_json(snap.provider_keys),
        "capabilities": host_caps,
        "sidecar": snap.sidecar_json,
        "budget_config": budget,
    })
}

async fn probe_sidecar_json() -> Value {
    match probe_cua_driver_sidecar(None).await {
        SidecarAvailability::Available {
            binary_path,
            version,
        } => json!({
            "available": true,
            "binary_path": binary_path.display().to_string(),
            "version": version,
        }),
        SidecarAvailability::Unavailable {
            reason,
            install_hint,
        } => json!({
            "available": false,
            "reason": reason,
            "install_hint": install_hint,
        }),
    }
}

/// Collects full CUA capability & runtime status (`fabushi computer status`).
pub async fn collect_computer_status_json() -> Value {
    let host_caps = probe_host_capabilities(env!("CARGO_PKG_VERSION"));
    let sidecar_json = probe_sidecar_json().await;
    let perm_probe = collect_platform_permission_probe();
    let perms_json = build_permissions_report(&perm_probe);
    let budget = CuaBudgetConfig::from_env();
    let launch_perm = probe_launch_permission_mode_with_lookup(|k| std::env::var(k).ok());
    let display_scaling = probe_display_scaling(&perm_probe.display_server);
    let kb_secure =
        probe_keyboard_and_secure_input_with_lookup(&perm_probe.os, |k| std::env::var(k).ok());
    let daemon = probe_local_daemon();
    let sandboxes = probe_sandbox_runtimes_for_os(&perm_probe.os);
    let provider_keys = probe_ai_provider_keys_with_lookup(|k| std::env::var(k).ok());

    let snap = DiagnosticSnapshot {
        host_caps: &host_caps,
        perm_probe: &perm_probe,
        perms_json: &perms_json,
        sidecar_json: &sidecar_json,
        launch_perm: &launch_perm,
        display_scaling: &display_scaling,
        kb_secure: &kb_secure,
        daemon: &daemon,
        sandboxes: &sandboxes,
        provider_keys: &provider_keys,
    };
    build_status_report(&snap, &budget)
}

fn build_doctor_report(snap: &DiagnosticSnapshot<'_>) -> Value {
    let host_caps = snap.host_caps;
    let perm_probe = snap.perm_probe;
    let perms_json = snap.perms_json;
    let sidecar_json = snap.sidecar_json;
    let launch_perm = snap.launch_perm;
    let display_scaling = snap.display_scaling;
    let kb_secure = snap.kb_secure;
    let daemon = snap.daemon;
    let sandboxes = snap.sandboxes;
    let provider_keys = snap.provider_keys;

    let mut checks: Vec<Value> = Vec::new();
    let mut blockers = 0usize;
    let mut warnings = 0usize;
    let mut remediation: Vec<String> = perms_json["remediation_steps"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut push_check =
        |id: &str, label: &str, level: &str, detail: String, fix: Option<String>| {
            if level == "fail" {
                blockers += 1;
            } else if level == "warn" {
                warnings += 1;
            }
            if let Some(ref f) = fix {
                if !remediation.iter().any(|existing| existing == f) {
                    remediation.push(f.clone());
                }
            }
            checks.push(json!({
                "id": id,
                "label": label,
                "status": level,
                "detail": detail,
                "remediation": fix,
            }));
        };

    // 1. Display server
    if matches!(perm_probe.display_server.as_str(), "headless" | "unknown") {
        push_check(
            "display_server",
            "Display server",
            "warn",
            format!(
                "Detected `{}` (headless/CI mode; interactive host GUI unavailable)",
                perm_probe.display_server
            ),
            None,
        );
    } else {
        push_check(
            "display_server",
            "Display server",
            "pass",
            format!("Active display server: {}", perm_probe.display_server),
            None,
        );
    }

    // 2. Accessibility permission & backend
    let a11y_granted = perms_json["permissions"]["accessibility"]["granted"]
        .as_bool()
        .unwrap_or(false);
    if !a11y_granted {
        let fix = match perm_probe.os.as_str() {
            "macos" => Some(format!(
                "Open System Settings -> Privacy & Security -> Accessibility and enable `{}`.",
                perm_probe.drag_target_path
            )),
            "linux" => Some(
                "Enable desktop accessibility (`gsettings set org.gnome.desktop.interface toolkit-accessibility true`) and verify `at-spi2-core` is running."
                    .to_string(),
            ),
            "windows" => Some(
                "Run Fabushi inside an interactive Windows desktop session (not Session 0 service)."
                    .to_string(),
            ),
            _ => None,
        };
        push_check(
            "accessibility_permission",
            "Accessibility permission",
            "fail",
            "Accessibility permission/bus is NOT active — AX element table, semantic #N actions, and background automation are blocked."
                .to_string(),
            fix,
        );
    } else if host_caps.a11y.supported {
        push_check(
            "accessibility_permission",
            "Accessibility backend",
            "pass",
            format!(
                "Granted & active ({})",
                host_caps.a11y.backend.as_deref().unwrap_or("native")
            ),
            None,
        );
    } else {
        push_check(
            "accessibility_permission",
            "Accessibility backend",
            "warn",
            host_caps
                .a11y
                .limitation
                .clone()
                .unwrap_or_else(|| "Host accessibility backend unavailable".to_string()),
            None,
        );
    }

    // 3. Screen Recording / Single-Window & App-Private Capture
    let sr_granted = perms_json["permissions"]["screen_recording"]["granted"]
        .as_bool()
        .unwrap_or(false);
    if !sr_granted {
        let fix = match perm_probe.os.as_str() {
            "macos" => Some(format!(
                "Open System Settings -> Privacy & Security -> Screen & System Audio Recording, enable `{}`, then restart Fabushi.",
                perm_probe.drag_target_path
            )),
            "linux" if perm_probe.display_server == "wayland" => Some(
                "Install and start `pipewire` + `xdg-desktop-portal` (+ compositor portal backend) for Wayland ScreenCast."
                    .to_string(),
            ),
            "windows" => Some(
                "Ensure Windows 10 1903+/11 Desktop Window Manager (DWM) is active for Windows Graphics Capture."
                    .to_string(),
            ),
            _ => None,
        };
        push_check(
            "screen_recording",
            "Screen Recording & capture",
            "fail",
            format!(
                "Screen capture NOT ready (os={}, display={}, sck_probe={}). Single-window, App-Private, and SoM capture will fail.",
                perm_probe.os, perm_probe.display_server, perm_probe.sck_status
            ),
            fix,
        );
    } else if host_caps.single_window_capture_supported {
        push_check(
            "screen_recording",
            "Screen Recording & single-window capture",
            "pass",
            format!(
                "Granted & active ({}; own-window exclusion={}, App-Private masking ready)",
                host_caps
                    .window_capture
                    .backend
                    .as_deref()
                    .unwrap_or("native"),
                perm_probe.os == "macos"
            ),
            None,
        );
    } else {
        push_check(
            "screen_recording",
            "Single-window capture",
            "warn",
            host_caps
                .window_capture
                .limitation
                .clone()
                .unwrap_or_else(|| {
                    "Single-window capture limited in current environment".to_string()
                }),
            None,
        );
    }

    // 4. Input Monitoring / Listen-Only Tap & Esc x 2 Kill-Switch
    let kill_switch = kill_switch_readiness_json(
        &perm_probe.os,
        &perm_probe.display_server,
        a11y_granted,
        perm_probe.linux_portal_present,
        perm_probe.headless,
    );
    let ks_status = kill_switch["status"].as_str().unwrap_or("unavailable");
    let ks_level = match ks_status {
        "ready" => "pass",
        "portal_global_shortcuts" | "ready_with_uipi_advisory" | "headless" => "warn",
        _ => "fail",
    };
    push_check(
        "input_monitoring_kill_switch",
        "Human-priority input tap & Esc x 2 kill-switch",
        ks_level,
        format!(
            "{} — {} (event tag {}, idle cooldown {}ms)",
            ks_status,
            kill_switch["mechanism"].as_str().unwrap_or("unknown"),
            FABUSHI_EVENT_TAG_HEX,
            HUMAN_IDLE_COOLDOWN_MS
        ),
        kill_switch["remediation"].as_str().map(ToString::to_string),
    );

    // 5. OS-specific boundary check (macOS Automation / Linux Wayland Portal / Windows UIPI)
    match perm_probe.os.as_str() {
        "macos" => {
            push_check(
                "macos_automation",
                "macOS Automation (AppleEvents)",
                "info",
                "Evaluated per target app by macOS on first AppleEvent (System Settings -> Privacy & Security -> Automation -> Fabushi)."
                    .to_string(),
                None,
            );
        }
        "linux" if perm_probe.display_server == "wayland" => {
            let ok = perm_probe.linux_pipewire_present && perm_probe.linux_portal_present;
            push_check(
                "linux_wayland_portal",
                "Linux Wayland PipeWire & XDG Portal",
                if ok { "pass" } else { "warn" },
                format!(
                    "pipewire={}, xdg-desktop-portal={} (App-Private mode refuses full-monitor selection fail-closed)",
                    perm_probe.linux_pipewire_present, perm_probe.linux_portal_present
                ),
                if ok {
                    None
                } else {
                    Some(
                        "Install `pipewire` and `xdg-desktop-portal` with your compositor backend for Wayland capture and GlobalShortcuts."
                            .to_string(),
                    )
                },
            );
        }
        "windows" => {
            push_check(
                "windows_uipi_boundary",
                "Windows UIPI / Elevated Window boundary",
                "info",
                "Standard-privilege Fabushi honors UIPI: elevated Administrator/UAC windows refuse background injection and block LL hooks."
                    .to_string(),
                None,
            );
        }
        _ => {}
    }

    // 6. Background input & FocusGuard auto-restore
    if host_caps.background_input.supported && host_caps.focus_auto_restore_supported {
        push_check(
            "input_delivery",
            "Background input & FocusGuard",
            "pass",
            format!(
                "Background input ({}) + FocusGuard auto-restore ready",
                host_caps
                    .background_input
                    .backend
                    .as_deref()
                    .unwrap_or("native")
            ),
            None,
        );
    } else {
        push_check(
            "input_delivery",
            "Background input & FocusGuard",
            "warn",
            host_caps
                .background_input
                .limitation
                .clone()
                .unwrap_or_else(|| {
                    "Background input or FocusGuard limited on this host".to_string()
                }),
            None,
        );
    }

    // 7. Keyboard layout & Secure Input guard
    push_check(
        "keyboard_and_secure_input",
        "Keyboard layout & Secure Input guard",
        "pass",
        format!(
            "layout_hint={} (via {}), backend={}, utf16_chunk<={}, secure_input={}",
            kb_secure.detected_layout_hint,
            kb_secure.layout_source,
            kb_secure.layout_resolution_backend,
            kb_secure.unicode_chunk_limit_utf16,
            kb_secure.secure_input_guard
        ),
        None,
    );

    // 8. Display scaling & multi-monitor geometry
    if let Some(ref err) = display_scaling.probe_error {
        push_check(
            "display_scaling",
            "Display scaling & geometry",
            "warn",
            format!("Display enumeration failed: {err}"),
            None,
        );
    } else if display_scaling.displays.is_empty() {
        push_check(
            "display_scaling",
            "Display scaling & geometry",
            "warn",
            "No active displays enumerated (headless or display access unavailable).".to_string(),
            None,
        );
    } else {
        let summary: Vec<String> = display_scaling
            .displays
            .iter()
            .map(|d| {
                format!(
                    "#{} {}x{} ({:.2}x{})",
                    d.display_id,
                    d.width,
                    d.height,
                    (d.scale_factor_x100 as f64) / 100.0,
                    if d.is_primary { ", primary" } else { "" }
                )
            })
            .collect();
        push_check(
            "display_scaling",
            "Display scaling & geometry",
            "pass",
            format!(
                "{} display(s): {} [hidpi={}, mixed_dpi={}, coords=pixels/norm1000/logical]",
                display_scaling.displays.len(),
                summary.join(", "),
                display_scaling.has_hidpi,
                display_scaling.has_mixed_dpi
            ),
            None,
        );
    }

    // 9. Visual grounding / AX Element Table / SoM OCR
    if let Some(grounding) = host_caps.features.get("visual_grounding") {
        push_check(
            "visual_grounding",
            "Visual grounding, AX Element Table & SoM OCR",
            if grounding.supported { "pass" } else { "warn" },
            format!(
                "backend={}{}",
                grounding.backend.as_deref().unwrap_or("none"),
                grounding
                    .limitation
                    .as_deref()
                    .map(|l| format!(" ({l})"))
                    .unwrap_or_default()
            ),
            None,
        );
    }

    // 10. Launch permission contract (FABUSHI_CUA_PERMISSION_MODE)
    push_check(
        "launch_permission_mode",
        "Launch permission policy",
        launch_perm.status,
        launch_perm.detail.clone(),
        launch_perm.remediation.clone(),
    );

    // 11. Local fabushi-remote-daemon
    if daemon.binary_found && daemon.ipc_socket_present {
        push_check(
            "local_daemon",
            "Local fabushi-remote-daemon",
            "pass",
            format!(
                "Binary at {} and IPC socket active at {}",
                daemon.binary_path.as_deref().unwrap_or(daemon.binary_name),
                daemon.ipc_endpoint
            ),
            None,
        );
    } else if daemon.binary_found {
        push_check(
            "local_daemon",
            "Local fabushi-remote-daemon",
            "info",
            format!(
                "Binary found at {}, IPC endpoint `{}` not currently listening (start with `fabushi daemon start` when needed).",
                daemon.binary_path.as_deref().unwrap_or(daemon.binary_name),
                daemon.ipc_endpoint
            ),
            None,
        );
    } else {
        push_check(
            "local_daemon",
            "Local fabushi-remote-daemon",
            "info",
            format!(
                "`{}` not found alongside CLI or on PATH (in-process Fabushi Desktop engine works directly; install daemon for background/guest IPC).",
                daemon.binary_name
            ),
            None,
        );
    }

    // 12. Optional cua-driver sidecar
    if sidecar_json["available"].as_bool() == Some(true) {
        push_check(
            "cua_driver_sidecar",
            "Optional cua-driver sidecar",
            "pass",
            format!(
                "Available at {}",
                sidecar_json["binary_path"].as_str().unwrap_or("PATH")
            ),
            None,
        );
    } else {
        push_check(
            "cua_driver_sidecar",
            "Optional cua-driver sidecar",
            "info",
            "Not installed (native Rust Fabushi CUA engine handles desktop control directly)."
                .to_string(),
            None,
        );
    }

    // 13. Local VM / Container sandbox runtimes (lume / docker / podman / qemu)
    let installed_sandboxes: Vec<&str> = sandboxes
        .runtimes
        .iter()
        .filter(|r| r.installed)
        .map(|r| r.name)
        .collect();
    if sandboxes.any_available {
        push_check(
            "sandbox_runtimes",
            "Sandbox runtimes (lume/docker/podman)",
            "pass",
            format!(
                "Detected: {}{}",
                installed_sandboxes.join(", "),
                if sandboxes.gvisor_runsc_installed {
                    " (+ gVisor runsc)"
                } else {
                    ""
                }
            ),
            None,
        );
    } else {
        push_check(
            "sandbox_runtimes",
            "Sandbox runtimes (lume/docker/podman)",
            "info",
            "None of lume, docker, podman, or qemu-system-* detected on PATH (host CUA works directly; install Docker/Podman or Lume on macOS for isolated VM/container sandboxes)."
                .to_string(),
            None,
        );
    }

    // 14. AI provider API key presence (ENV VAR NAMES ONLY — NEVER SECRET VALUES!)
    if provider_keys.any_configured {
        push_check(
            "ai_provider_keys",
            "AI provider keys (env var names only)",
            "pass",
            format!(
                "Detected env var(s): {} (providers: {}; values never printed)",
                provider_keys.detected_env_var_names.join(", "),
                provider_keys.configured_providers.join(", ")
            ),
            None,
        );
    } else {
        push_check(
            "ai_provider_keys",
            "AI provider keys (env var names only)",
            "warn",
            "No AI provider API key env var detected (checked FABUSHI_* / OPENAI / ANTHROPIC / GEMINI / OPENROUTER / DEEPSEEK / GROQ). Configure a provider in Fabushi Desktop or export an env var; dry-run & instant commands still work offline."
                .to_string(),
            Some(
                "Configure a model provider in Fabushi Desktop Settings -> Providers or export `FABUSHI_OPENAI_API_KEY` / `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `GEMINI_API_KEY`."
                    .to_string(),
            ),
        );
    }

    let overall_status = if blockers > 0 {
        "blocked"
    } else if warnings > 0 {
        "degraded"
    } else {
        "ready"
    };

    let perms_ready = perms_json["ready"].as_bool().unwrap_or(false);
    let capture_ready = perms_json["permissions"]["screen_recording"]["granted"]
        .as_bool()
        .unwrap_or(false);
    let execution_modes = execution_modes_matrix_json(
        &perm_probe.os,
        perms_ready,
        a11y_granted,
        host_caps.background_input.supported,
    );
    let capture_scopes =
        capture_scopes_json(&perm_probe.os, &perm_probe.display_server, capture_ready);
    let pointer_tolerance = pointer_tolerance_presets_json();

    json!({
        "status": overall_status,
        "healthy": blockers == 0,
        "blockers": blockers,
        "warnings": warnings,
        "os": host_caps.os,
        "arch": host_caps.arch,
        "display_server": perm_probe.display_server,
        "active_cua_backend": host_caps.active_cua_backend,
        "permission_launch_mode": launch_permission_json(launch_perm),
        "execution_modes": execution_modes,
        "capture_scopes": capture_scopes,
        "pointer_tolerance_presets": pointer_tolerance,
        "kill_switch": kill_switch,
        "display_scaling": display_scaling_json(display_scaling),
        "keyboard_and_secure_input": keyboard_secure_input_json(kb_secure),
        "local_daemon": local_daemon_json(daemon),
        "sandbox_runtimes": sandbox_runtimes_json(sandboxes),
        "ai_provider_keys": ai_provider_keys_json(provider_keys),
        "checks": checks,
        "remediation_steps": remediation,
    })
}

/// Runs end-to-end CUA host readiness diagnostics (`fabushi computer doctor`).
pub async fn collect_computer_doctor_json() -> Value {
    let host_caps = probe_host_capabilities(env!("CARGO_PKG_VERSION"));
    let sidecar_json = probe_sidecar_json().await;
    let perm_probe = collect_platform_permission_probe();
    let perms_json = build_permissions_report(&perm_probe);
    let launch_perm = probe_launch_permission_mode_with_lookup(|k| std::env::var(k).ok());
    let display_scaling = probe_display_scaling(&perm_probe.display_server);
    let kb_secure =
        probe_keyboard_and_secure_input_with_lookup(&perm_probe.os, |k| std::env::var(k).ok());
    let daemon = probe_local_daemon();
    let sandboxes = probe_sandbox_runtimes_for_os(&perm_probe.os);
    let provider_keys = probe_ai_provider_keys_with_lookup(|k| std::env::var(k).ok());

    let snap = DiagnosticSnapshot {
        host_caps: &host_caps,
        perm_probe: &perm_probe,
        perms_json: &perms_json,
        sidecar_json: &sidecar_json,
        launch_perm: &launch_perm,
        display_scaling: &display_scaling,
        kb_secure: &kb_secure,
        daemon: &daemon,
        sandboxes: &sandboxes,
        provider_keys: &provider_keys,
    };
    build_doctor_report(&snap)
}

fn format_doctor_text(val: &Value) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Fabushi Computer Doctor — status: {} ({}/{}, display: {}, backend: {})",
        val["status"].as_str().unwrap_or("unknown"),
        val["os"].as_str().unwrap_or("?"),
        val["arch"].as_str().unwrap_or("?"),
        val["display_server"].as_str().unwrap_or("?"),
        val["active_cua_backend"].as_str().unwrap_or("?")
    ));
    lines.push(format!(
        "Summary: blockers={}, warnings={}, launch_mode={}",
        val["blockers"].as_u64().unwrap_or(0),
        val["warnings"].as_u64().unwrap_or(0),
        val["permission_launch_mode"]["mode"]
            .as_str()
            .unwrap_or("standard")
    ));

    if let Some(checks) = val.get("checks").and_then(Value::as_array) {
        lines.push("Checks:".to_string());
        for c in checks {
            let tag = match c["status"].as_str().unwrap_or("info") {
                "pass" => "[PASS]",
                "fail" => "[FAIL]",
                "warn" => "[WARN]",
                _ => "[INFO]",
            };
            lines.push(format!(
                "  {tag} {}: {}",
                c["label"].as_str().unwrap_or("check"),
                c["detail"].as_str().unwrap_or("")
            ));
        }
    }

    if let Some(modes) = val.get("execution_modes").and_then(Value::as_array) {
        let rendered: Vec<String> = modes
            .iter()
            .map(|m| {
                let name = m["mode"].as_str().unwrap_or("?");
                let avail = if m["available"].as_bool().unwrap_or(false) {
                    "ready"
                } else {
                    "blocked"
                };
                let suffix = if m["requires_explicit_consent"].as_bool().unwrap_or(false) {
                    ", explicit-consent"
                } else if !m["injects_os_input"].as_bool().unwrap_or(true) {
                    ", read-only"
                } else {
                    ""
                };
                format!("{name}({avail}{suffix})")
            })
            .collect();
        lines.push(format!("Execution Modes: {}", rendered.join(" | ")));
    }

    if let Some(scopes) = val.get("capture_scopes").and_then(Value::as_array) {
        let rendered: Vec<String> = scopes
            .iter()
            .map(|s| {
                let name = s["scope"].as_str().unwrap_or("?");
                let avail = if s["available"].as_bool().unwrap_or(false) {
                    "ready"
                } else {
                    "blocked"
                };
                format!("{name}({avail})")
            })
            .collect();
        lines.push(format!("Capture Scopes: {}", rendered.join(" | ")));
    }

    if let Some(presets) = val
        .get("pointer_tolerance_presets")
        .and_then(Value::as_array)
    {
        let rendered: Vec<String> = presets
            .iter()
            .map(|p| {
                let name = p["preset"].as_str().unwrap_or("?");
                let moves = p["required_moves"].as_u64().unwrap_or(0);
                let win = p["window_ms"].as_u64().unwrap_or(0);
                let travel = p["min_travel_pt"].as_u64().unwrap_or(0);
                if travel > 0 {
                    format!("{name}({moves} moves/{win}ms, >={travel}pt)")
                } else {
                    format!("{name}({moves} moves/{win}ms)")
                }
            })
            .collect();
        lines.push(format!(
            "Pointer Tolerance: {} | Kill-Switch: {} ({})",
            rendered.join(", "),
            val["kill_switch"]["chord"]
                .as_str()
                .unwrap_or(KILL_SWITCH_CHORD),
            val["kill_switch"]["status"].as_str().unwrap_or("unknown")
        ));
    }

    if let Some(steps) = val.get("remediation_steps").and_then(Value::as_array) {
        if !steps.is_empty() {
            lines.push("Remediation:".to_string());
            for step in steps {
                if let Some(s) = step.as_str() {
                    lines.push(format!("  - {s}"));
                }
            }
        }
    }
    lines.join("\n")
}

fn format_permissions_text(val: &Value) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Fabushi Computer Permissions — ready: {} ({}/{}, display: {})",
        val["ready"].as_bool().unwrap_or(false),
        val["os"].as_str().unwrap_or("?"),
        val["arch"].as_str().unwrap_or("?"),
        val["display_server"].as_str().unwrap_or("?")
    ));
    if let Some(perms) = val.get("permissions").and_then(Value::as_object) {
        for (name, detail) in perms {
            let state = if let Some(granted) = detail.get("granted").and_then(Value::as_bool) {
                if granted { "GRANTED" } else { "MISSING" }
            } else {
                detail
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("INFO")
            };
            let path = detail
                .get("settings_path")
                .and_then(Value::as_str)
                .map(|p| format!(" ({p})"))
                .unwrap_or_default();
            lines.push(format!("  - {name}: {state}{path}"));
        }
    }
    if val["os"].as_str() == Some("macos") {
        lines.push(format!(
            "Signing: adhoc={}, app_bundle={}, target={}",
            val["signing_identity"]["is_adhoc"]
                .as_bool()
                .unwrap_or(false),
            val["signing_identity"]["is_app_bundle"]
                .as_bool()
                .unwrap_or(false),
            val["signing_identity"]["drag_target_path"]
                .as_str()
                .unwrap_or("?")
        ));
    }
    if let Some(steps) = val.get("remediation_steps").and_then(Value::as_array) {
        if !steps.is_empty() {
            lines.push("Remediation:".to_string());
            for step in steps {
                if let Some(s) = step.as_str() {
                    lines.push(format!("  - {s}"));
                }
            }
        }
    }
    lines.join("\n")
}

fn format_status_text(val: &Value) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Fabushi Computer Status v{} — {}/{} (display: {}, backend: {})",
        val["version"].as_str().unwrap_or("?"),
        val["os"].as_str().unwrap_or("?"),
        val["arch"].as_str().unwrap_or("?"),
        val["display_server"].as_str().unwrap_or("?"),
        val["active_cua_backend"].as_str().unwrap_or("?")
    ));
    lines.push(format!(
        "  Permissions ready: {} | Launch mode: {} | Kill-Switch: {} ({})",
        val["permissions_ready"].as_bool().unwrap_or(false),
        val["permission_launch_mode"]["mode"]
            .as_str()
            .unwrap_or("standard"),
        val["kill_switch"]["chord"]
            .as_str()
            .unwrap_or(KILL_SWITCH_CHORD),
        val["kill_switch"]["status"].as_str().unwrap_or("unknown")
    ));
    lines.push(format!(
        "  Single-window capture: {} | Background pixel input: {} | FocusGuard restore: {}",
        val["single_window_capture_supported"]
            .as_bool()
            .unwrap_or(false),
        val["background_pixel_input_supported"]
            .as_bool()
            .unwrap_or(false),
        val["focus_auto_restore_supported"]
            .as_bool()
            .unwrap_or(false)
    ));
    lines.push(format!(
        "  Displays: {} (hidpi={}) | Daemon binary: {} (ipc_present={}) | Sandboxes available: {}",
        val["display_scaling"]["display_count"]
            .as_u64()
            .unwrap_or(0),
        val["display_scaling"]["has_hidpi"]
            .as_bool()
            .unwrap_or(false),
        val["local_daemon"]["binary_found"]
            .as_bool()
            .unwrap_or(false),
        val["local_daemon"]["ipc_socket_present"]
            .as_bool()
            .unwrap_or(false),
        val["sandbox_runtimes"]["any_available"]
            .as_bool()
            .unwrap_or(false)
    ));
    let keys = val["ai_provider_keys"]["detected_env_var_names"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "none".to_string());
    lines.push(format!(
        "  AI provider key env vars detected (names only): {keys}"
    ));
    lines.join("\n")
}

fn wants_text_output(opts: &GlobalOptions, extra_args: &[String]) -> bool {
    if opts.output_format == Some(OutputFormat::Text) {
        return true;
    }
    let mut i = 0;
    while i < extra_args.len() {
        let arg = extra_args[i].trim();
        if arg == "--text" || arg.eq_ignore_ascii_case("--format=text") {
            return true;
        }
        if arg == "--format" {
            if let Some(val) = extra_args.get(i + 1) {
                if val.trim().eq_ignore_ascii_case("text") {
                    return true;
                }
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

/// Executes local `fabushi computer <doctor|status|permissions>` diagnostic subcommands.
pub async fn execute_computer_diagnostic(
    opts: &GlobalOptions,
    subcommand: &str,
    extra_args: &[String],
) -> Result<CliOutcome, CliError> {
    let (data, text_override) = match subcommand {
        "doctor" => {
            let d = collect_computer_doctor_json().await;
            let t = format_doctor_text(&d);
            (d, Some(t))
        }
        "status" => {
            let d = collect_computer_status_json().await;
            let t = format_status_text(&d);
            (d, Some(t))
        }
        "permissions" | "perms" => {
            let d = collect_computer_permissions_json();
            let t = format_permissions_text(&d);
            (d, Some(t))
        }
        other => {
            return Err(CliError::UnknownCommand(format!(
                "Unknown 'fabushi computer' subcommand '{other}'. Expected: doctor | status | permissions"
            )));
        }
    };

    if wants_text_output(opts, extra_args) {
        let out = text_override.unwrap_or_else(|| {
            serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
        });
        Ok(CliOutcome::ok(out))
    } else {
        Ok(CliOutcome::ok(format_json(
            &ok_envelope(data),
            opts.pretty,
        )?))
    }
}

/// Formats `fabushi computer --help` overview text.
pub fn format_computer_cli_overview(program: &str) -> String {
    format!(
        "Usage: {program} computer <doctor|status|permissions> [--format json|text]\n\
         \n\
         Local Fabushi Computer-Use (CUA) host diagnostics (runs offline without server auth; never prints secrets):\n\
         \n\
         Subcommands:\n\
           doctor        Full readiness checklist: OS permissions + remediation, modes (dry-run/background/drive/guide),\n\
                         capture scopes (screen/app-private), pointer tolerance, Esc x 2 kill-switch, keyboard/secure-input,\n\
                         display scaling, fabushi-remote-daemon, sandboxes (lume/docker/podman), and AI key env names\n\
           status        Show host capabilities, active CUA backend, mode matrix, displays, daemon, sandboxes, and budget\n\
           permissions   Inspect macOS (AX/SCK/Input Monitoring/Automation), Linux (X11/Wayland/AT-SPI2/PipeWire),\n\
                         or Windows (UIA/WGC/UIPI) permissions with exact System Settings remediation steps\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_cli_with_args;
    use std::collections::HashMap;

    fn sample_host_caps(os: &str) -> HostCapabilitiesDto {
        let mut caps = probe_host_capabilities(env!("CARGO_PKG_VERSION"));
        caps.os = os.to_string();
        caps.a11y.supported = true;
        caps.a11y.backend = Some(format!("{os}_native_a11y"));
        caps.a11y.limitation = None;
        caps.single_window_capture_supported = true;
        caps.window_capture.supported = true;
        caps.window_capture.backend = Some(format!("{os}_native_capture"));
        caps.window_capture.limitation = None;
        caps.background_input.supported = true;
        caps.background_input.backend = Some(format!("{os}_native_bg_input"));
        caps.background_input.limitation = None;
        caps.focus_auto_restore_supported = true;
        caps
    }

    fn sample_macos_probe(
        a11y: bool,
        screen_preflight: bool,
        sck_granted: bool,
        is_adhoc: bool,
    ) -> PlatformPermissionProbe {
        PlatformPermissionProbe {
            os: "macos".to_string(),
            arch: "aarch64".to_string(),
            display_server: "quartz".to_string(),
            headless: false,
            accessibility_trusted: a11y,
            screen_capture_preflight: screen_preflight,
            sck_status: if sck_granted { "granted" } else { "denied" }.to_string(),
            sck_detail: if sck_granted {
                None
            } else {
                Some("ScreenCaptureKit TCC denied (-3801)".to_string())
            },
            can_read_window_titles: sck_granted,
            signing_is_adhoc: is_adhoc,
            signing_is_app_bundle: true,
            signing_bundle_id: "com.fabushi.desktop".to_string(),
            signing_bundle_path: "/Applications/Fabushi.app".to_string(),
            signing_executable_path:
                "/Applications/Fabushi.app/Contents/MacOS/gpui_telegram_desktop".to_string(),
            signing_team_id: if is_adhoc {
                String::new()
            } else {
                "TEAM123456".to_string()
            },
            signing_cdhash_hex: "deadbeef".to_string(),
            drag_target_path: "/Applications/Fabushi.app".to_string(),
            linux_atspi_active: false,
            linux_pipewire_present: false,
            linux_portal_present: false,
            linux_window_discovery_backend: None,
            windows_uia_linked: false,
            windows_wgc_supported: false,
        }
    }

    fn sample_linux_probe(
        display_server: &str,
        atspi: bool,
        pipewire: bool,
        portal: bool,
    ) -> PlatformPermissionProbe {
        PlatformPermissionProbe {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            display_server: display_server.to_string(),
            headless: false,
            accessibility_trusted: false,
            screen_capture_preflight: false,
            sck_status: "not_applicable".to_string(),
            sck_detail: None,
            can_read_window_titles: display_server == "x11",
            signing_is_adhoc: false,
            signing_is_app_bundle: false,
            signing_bundle_id: String::new(),
            signing_bundle_path: String::new(),
            signing_executable_path: "/usr/local/bin/fabushi".to_string(),
            signing_team_id: String::new(),
            signing_cdhash_hex: String::new(),
            drag_target_path: "/usr/local/bin/fabushi".to_string(),
            linux_atspi_active: atspi,
            linux_pipewire_present: pipewire,
            linux_portal_present: portal,
            linux_window_discovery_backend: if display_server == "x11" {
                Some("x11rb".to_string())
            } else {
                None
            },
            windows_uia_linked: false,
            windows_wgc_supported: false,
        }
    }

    fn sample_windows_probe(uia: bool, wgc: bool) -> PlatformPermissionProbe {
        PlatformPermissionProbe {
            os: "windows".to_string(),
            arch: "x86_64".to_string(),
            display_server: "win32".to_string(),
            headless: false,
            accessibility_trusted: false,
            screen_capture_preflight: false,
            sck_status: "not_applicable".to_string(),
            sck_detail: None,
            can_read_window_titles: true,
            signing_is_adhoc: false,
            signing_is_app_bundle: false,
            signing_bundle_id: String::new(),
            signing_bundle_path: String::new(),
            signing_executable_path: r"C:\Program Files\Fabushi\fabushi.exe".to_string(),
            signing_team_id: String::new(),
            signing_cdhash_hex: String::new(),
            drag_target_path: r"C:\Program Files\Fabushi\fabushi.exe".to_string(),
            linux_atspi_active: false,
            linux_pipewire_present: false,
            linux_portal_present: false,
            linux_window_discovery_backend: None,
            windows_uia_linked: uia,
            windows_wgc_supported: wgc,
        }
    }

    fn sample_display_scaling() -> DisplayScalingProbe {
        DisplayScalingProbe {
            displays: vec![
                DisplayScalingEntry {
                    display_id: 1,
                    name: "Built-in Retina".to_string(),
                    width: 3024,
                    height: 1964,
                    logical_width: 1512,
                    logical_height: 982,
                    scale_factor_x100: 200,
                    is_primary: true,
                    is_virtual: false,
                    origin_x: 0,
                    origin_y: 0,
                    refresh_hz: 120,
                },
                DisplayScalingEntry {
                    display_id: 2,
                    name: "External 4K".to_string(),
                    width: 3840,
                    height: 2160,
                    logical_width: 2560,
                    logical_height: 1440,
                    scale_factor_x100: 150,
                    is_primary: false,
                    is_virtual: false,
                    origin_x: -2560,
                    origin_y: 0,
                    refresh_hz: 60,
                },
            ],
            has_hidpi: true,
            has_mixed_dpi: true,
            has_negative_origin: true,
            probe_error: None,
        }
    }

    fn sample_daemon() -> LocalDaemonProbe {
        LocalDaemonProbe {
            binary_name: "fabushi-remote-daemon",
            binary_found: true,
            binary_path: Some("/usr/local/bin/fabushi-remote-daemon".to_string()),
            ipc_endpoint: "/tmp/fabushi-test/ipc.sock".to_string(),
            ipc_env_override: false,
            ipc_socket_present: true,
        }
    }

    fn sample_sandboxes(os: &str) -> SandboxRuntimesProbe {
        SandboxRuntimesProbe {
            runtimes: vec![
                SandboxRuntimeEntry {
                    name: "lume",
                    installed: os == "macos",
                    binary_path: (os == "macos").then(|| "/opt/homebrew/bin/lume".to_string()),
                    host_supported: os == "macos",
                    notes: "Apple Silicon VM",
                },
                SandboxRuntimeEntry {
                    name: "docker",
                    installed: true,
                    binary_path: Some("/usr/bin/docker".to_string()),
                    host_supported: true,
                    notes: "Docker sandbox",
                },
                SandboxRuntimeEntry {
                    name: "podman",
                    installed: false,
                    binary_path: None,
                    host_supported: true,
                    notes: "Podman sandbox",
                },
            ],
            gvisor_runsc_installed: false,
            any_available: true,
        }
    }

    #[tokio::test]
    async fn cli_computer_doctor_status_and_permissions_work_offline_without_auth() {
        for sub in ["doctor", "status", "permissions"] {
            let args = vec!["computer".to_string(), sub.to_string()];
            let out = run_cli_with_args(&args)
                .await
                .unwrap_or_else(|e| panic!("fabushi computer {sub} failed: {e}"));
            let parsed: Value = serde_json::from_str(&out)
                .unwrap_or_else(|e| panic!("expected valid JSON for {sub}: {e}\n{out}"));
            assert_eq!(
                parsed["success"], true,
                "expected success=true for {sub}: {parsed}"
            );
            assert!(parsed["data"].is_object());
        }

        for (sub, expected_heading) in [
            ("doctor", "Fabushi Computer Doctor"),
            ("status", "Fabushi Computer Status"),
            ("permissions", "Fabushi Computer Permissions"),
        ] {
            let text_out = run_cli_with_args(&[
                "computer".into(),
                sub.into(),
                "--format".into(),
                "text".into(),
            ])
            .await
            .unwrap_or_else(|e| panic!("computer {sub} text mode failed: {e}"));
            assert!(
                text_out.contains(expected_heading),
                "expected `{expected_heading}` in `{text_out}`"
            );
            assert!(
                !text_out.to_ascii_lowercase().contains("freefall"),
                "third-party brand must never leak into CLI output: {text_out}"
            );
        }
    }

    #[test]
    fn doctor_json_schema_includes_modes_scopes_tolerance_killswitch_and_diagnostics() {
        let perm_probe = sample_macos_probe(true, true, true, false);
        let perms_json = build_permissions_report(&perm_probe);
        let host_caps = sample_host_caps("macos");
        let sidecar = json!({ "available": false, "reason": "not installed", "install_hint": "" });
        let launch_perm = probe_launch_permission_mode_with_lookup(|_| None);
        let displays = sample_display_scaling();
        let kb = probe_keyboard_and_secure_input_with_lookup("macos", |_| None);
        let daemon = sample_daemon();
        let sandboxes = sample_sandboxes("macos");
        let keys = probe_ai_provider_keys_with_lookup(|k| {
            (k == "FABUSHI_OPENAI_API_KEY").then(|| "sk-test-placeholder".to_string())
        });

        let snap = DiagnosticSnapshot {
            host_caps: &host_caps,
            perm_probe: &perm_probe,
            perms_json: &perms_json,
            sidecar_json: &sidecar,
            launch_perm: &launch_perm,
            display_scaling: &displays,
            kb_secure: &kb,
            daemon: &daemon,
            sandboxes: &sandboxes,
            provider_keys: &keys,
        };
        let report = build_doctor_report(&snap);

        assert_eq!(report["os"], "macos");
        assert_eq!(report["status"], "ready");
        assert_eq!(report["healthy"], true);
        assert_eq!(report["blockers"], 0);
        assert_eq!(report["warnings"], 0);

        // Execution modes matrix: dry-run, background, drive, guide
        let modes: Vec<&str> = report["execution_modes"]
            .as_array()
            .expect("execution_modes array")
            .iter()
            .filter_map(|m| m["mode"].as_str())
            .collect();
        assert_eq!(modes, vec!["dry-run", "background", "drive", "guide"]);

        let drive = &report["execution_modes"][2];
        assert_eq!(drive["requires_explicit_consent"], true);
        assert_eq!(drive["consent_revocation_fallback"], "dry-run");
        let guide = &report["execution_modes"][3];
        assert_eq!(guide["injects_os_input"], false);

        // Capture scopes: screen, app-private
        let scopes: Vec<&str> = report["capture_scopes"]
            .as_array()
            .expect("capture_scopes array")
            .iter()
            .filter_map(|s| s["scope"].as_str())
            .collect();
        assert_eq!(scopes, vec!["screen", "app-private"]);
        assert_eq!(report["capture_scopes"][1]["leak_guard_threshold_pct"], 0.5);

        // Pointer tolerance presets: sensitive, standard, assistive
        let presets: Vec<&str> = report["pointer_tolerance_presets"]
            .as_array()
            .expect("pointer_tolerance_presets array")
            .iter()
            .filter_map(|p| p["preset"].as_str())
            .collect();
        assert_eq!(presets, vec!["sensitive", "standard", "assistive"]);
        assert_eq!(report["pointer_tolerance_presets"][2]["min_travel_pt"], 48);

        // Kill-switch readiness
        assert_eq!(report["kill_switch"]["chord"], "Esc x 2");
        assert_eq!(report["kill_switch"]["window_ms"], 1000);
        assert_eq!(report["kill_switch"]["event_tag_hex"], "0x05C7D1FE");
        assert_eq!(report["kill_switch"]["status"], "ready");

        // Display scaling, keyboard/secure-input, daemon, sandboxes, AI keys
        assert_eq!(report["display_scaling"]["display_count"], 2);
        assert_eq!(report["display_scaling"]["has_hidpi"], true);
        assert_eq!(report["display_scaling"]["has_mixed_dpi"], true);
        assert_eq!(report["display_scaling"]["has_negative_origin"], true);
        assert_eq!(
            report["keyboard_and_secure_input"]["secure_input_guard"],
            "runtime_enforced"
        );
        assert_eq!(report["local_daemon"]["binary_found"], true);
        assert_eq!(report["sandbox_runtimes"]["any_available"], true);
        assert_eq!(report["ai_provider_keys"]["values_never_printed"], true);
        assert_eq!(
            report["ai_provider_keys"]["detected_env_var_names"],
            json!(["FABUSHI_OPENAI_API_KEY"])
        );

        let text = format_doctor_text(&report);
        assert!(text.contains("Execution Modes: dry-run("));
        assert!(text.contains("Capture Scopes: screen("));
        assert!(text.contains("Pointer Tolerance: sensitive(2 moves/250ms), standard(3 moves/250ms), assistive(3 moves/500ms, >=48pt)"));
        assert!(text.contains("Kill-Switch: Esc x 2 (ready)"));
    }

    #[test]
    fn macos_denied_permissions_emit_exact_system_settings_remediation_hints() {
        let probe = sample_macos_probe(false, false, false, true);
        let perms = build_permissions_report(&probe);

        assert_eq!(perms["ready"], false);
        assert_eq!(perms["permissions"]["accessibility"]["granted"], false);
        assert_eq!(perms["permissions"]["screen_recording"]["granted"], false);
        assert_eq!(perms["permissions"]["input_monitoring"]["granted"], false);
        assert_eq!(
            perms["permissions"]["automation"]["settings_path"],
            "System Settings -> Privacy & Security -> Automation -> Fabushi"
        );

        let steps = perms["remediation_steps"]
            .as_array()
            .expect("remediation_steps")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(steps.contains("System Settings -> Privacy & Security -> Accessibility"));
        assert!(
            steps.contains(
                "System Settings -> Privacy & Security -> Screen & System Audio Recording"
            )
        );
        assert!(steps.contains("System Settings -> Privacy & Security -> Input Monitoring"));
        assert!(steps.contains("CDHash"));
        assert!(steps.contains("/Applications/Fabushi.app"));

        let perm_text = format_permissions_text(&perms);
        assert!(perm_text.contains("accessibility: MISSING"));
        assert!(perm_text.contains("screen_recording: MISSING"));
        assert!(perm_text.contains("Remediation:"));
    }

    #[test]
    fn linux_wayland_and_x11_remediation_hints_cover_atspi_and_pipewire_portal() {
        let wayland_probe = sample_linux_probe("wayland", false, false, false);
        let wayland_perms = build_permissions_report(&wayland_probe);
        assert_eq!(wayland_perms["ready"], false);

        let wayland_steps = wayland_perms["remediation_steps"]
            .as_array()
            .expect("remediation_steps")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(wayland_steps.contains("AT-SPI2"));
        assert!(wayland_steps.contains("pipewire"));
        assert!(wayland_steps.contains("xdg-desktop-portal"));
        assert!(wayland_steps.contains("app-private"));

        let x11_probe = sample_linux_probe("x11", true, false, false);
        let x11_perms = build_permissions_report(&x11_probe);
        assert_eq!(x11_perms["ready"], true);
        assert_eq!(
            x11_perms["permissions"]["input_monitoring"]["status"],
            "x11_xinput2_raw_events"
        );
    }

    #[test]
    fn windows_permissions_report_covers_uia_wgc_and_uipi_advisory() {
        let win_probe = sample_windows_probe(true, true);
        let win_perms = build_permissions_report(&win_probe);

        assert_eq!(win_perms["ready"], true);
        assert_eq!(
            win_perms["permissions"]["accessibility"]["backend"],
            "windows_uia_com"
        );
        assert_eq!(
            win_perms["permissions"]["screen_recording"]["backend"],
            "windows_graphics_capture_dwm"
        );
        assert_eq!(
            win_perms["permissions"]["uipi_boundary"]["elevated_targets_blocked_when_standard"],
            true
        );

        let steps = win_perms["remediation_steps"]
            .as_array()
            .expect("remediation_steps")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(steps.contains("UIPI"));
        assert!(steps.contains("Esc x 2"));
    }

    #[test]
    fn zero_secret_leak_invariant_never_prints_provider_secret_values() {
        let sentinel_secrets = [
            (
                "FABUSHI_OPENAI_API_KEY",
                "sk-SUPER-SECRET-OPENAI-9876543210XYZ",
            ),
            (
                "ANTHROPIC_API_KEY",
                "sk-ant-NEVER-PRINT-ANTHROPIC-TOKEN-4242",
            ),
            ("GEMINI_API_KEY", "AIzaSy-TOP-SECRET-GEMINI-KEY-DO-NOT-LEAK"),
            (
                "OPENROUTER_API_KEY",
                "sk-or-v1-FORBIDDEN-LEAK-SENTINEL-8888",
            ),
            ("DEEPSEEK_API_KEY", "ds-ULTRA-PRIVATE-SENTINEL-KEY-7777"),
        ];
        let env_map: HashMap<&str, &str> = sentinel_secrets.iter().copied().collect();

        let keys = probe_ai_provider_keys_with_lookup(|k| env_map.get(k).map(|v| (*v).to_string()));
        assert!(keys.any_configured);
        assert_eq!(
            keys.detected_env_var_names,
            vec![
                "FABUSHI_OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GEMINI_API_KEY",
                "OPENROUTER_API_KEY",
                "DEEPSEEK_API_KEY",
            ]
        );

        let perm_probe = sample_macos_probe(true, true, true, false);
        let perms_json = build_permissions_report(&perm_probe);
        let host_caps = sample_host_caps("macos");
        let sidecar = json!({ "available": false, "reason": "none", "install_hint": "" });
        let budget = CuaBudgetConfig::from_env();
        let launch_perm = probe_launch_permission_mode_with_lookup(|_| None);
        let displays = sample_display_scaling();
        let kb = probe_keyboard_and_secure_input_with_lookup("macos", |_| None);
        let daemon = sample_daemon();
        let sandboxes = sample_sandboxes("macos");

        let snap = DiagnosticSnapshot {
            host_caps: &host_caps,
            perm_probe: &perm_probe,
            perms_json: &perms_json,
            sidecar_json: &sidecar,
            launch_perm: &launch_perm,
            display_scaling: &displays,
            kb_secure: &kb,
            daemon: &daemon,
            sandboxes: &sandboxes,
            provider_keys: &keys,
        };
        let doctor_json = build_doctor_report(&snap);
        let doctor_text = format_doctor_text(&doctor_json);
        let status_json = build_status_report(&snap, &budget);
        let status_text = format_status_text(&status_json);

        let all_outputs = [
            serde_json::to_string(&doctor_json).expect("doctor json"),
            doctor_text,
            serde_json::to_string(&status_json).expect("status json"),
            status_text,
        ];

        for output in &all_outputs {
            for (var_name, secret_val) in &sentinel_secrets {
                assert!(
                    output.contains(var_name),
                    "expected env var name `{var_name}` in output"
                );
                assert!(
                    !output.contains(secret_val),
                    "SECRET VALUE LEAKED for `{var_name}`!"
                );
                assert!(
                    !output.contains("SUPER-SECRET")
                        && !output.contains("NEVER-PRINT")
                        && !output.contains("TOP-SECRET")
                        && !output.contains("FORBIDDEN-LEAK")
                        && !output.contains("ULTRA-PRIVATE"),
                    "PARTIAL SECRET SUBSTRING LEAKED in output!"
                );
            }
            assert!(
                !output.to_ascii_lowercase().contains("freefall"),
                "brand purity violation: third-party name found in output"
            );
        }
    }

    #[test]
    fn contradictory_launch_permission_env_flags_surface_as_doctor_blocker() {
        let launch_perm = probe_launch_permission_mode_with_lookup(|k| match k {
            ENV_CUA_DANGEROUSLY_BYPASS_APPROVALS => Some("1".to_string()),
            _ => None,
        });
        assert_eq!(launch_perm.mode, "invalid");
        assert_eq!(launch_perm.status, "fail");
        assert!(launch_perm.remediation.is_some());

        let perm_probe = sample_macos_probe(true, true, true, false);
        let perms_json = build_permissions_report(&perm_probe);
        let host_caps = sample_host_caps("macos");
        let sidecar = json!({ "available": false, "reason": "none", "install_hint": "" });
        let displays = sample_display_scaling();
        let kb = probe_keyboard_and_secure_input_with_lookup("macos", |_| None);
        let daemon = sample_daemon();
        let sandboxes = sample_sandboxes("macos");
        let keys = probe_ai_provider_keys_with_lookup(|k| {
            (k == "OPENAI_API_KEY").then(|| "sk-dummy".to_string())
        });

        let snap = DiagnosticSnapshot {
            host_caps: &host_caps,
            perm_probe: &perm_probe,
            perms_json: &perms_json,
            sidecar_json: &sidecar,
            launch_perm: &launch_perm,
            display_scaling: &displays,
            kb_secure: &kb,
            daemon: &daemon,
            sandboxes: &sandboxes,
            provider_keys: &keys,
        };
        let report = build_doctor_report(&snap);
        assert_eq!(report["status"], "blocked");
        assert_eq!(report["healthy"], false);
        assert!(report["blockers"].as_u64().unwrap_or(0) >= 1);
    }
}
