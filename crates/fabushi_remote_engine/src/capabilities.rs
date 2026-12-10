//! Honest, self-describing host capability probing for Computer-Use 2.0.

use crate::ax_platform::{
    DisplayServerKind, find_binary_on_path, find_binary_with_prefix_on_path,
};
use crate::codec::VideoCodecEngine;
use crate::focus_guard::FocusGuard;
use crate::is_headless_test_env;
use gpui_telegram_proto::{CapabilityEntryDto, HostCapabilitiesDto};
use std::collections::BTreeMap;

/// Detects the active host display server without fabricating capabilities.
pub fn current_display_server() -> DisplayServerKind {
    if is_headless_test_env() {
        return DisplayServerKind::Headless;
    }
    #[cfg(target_os = "macos")]
    {
        DisplayServerKind::Quartz
    }
    #[cfg(target_os = "linux")]
    {
        crate::ax_platform::linux::probe_linux_desktop().display_server
    }
    #[cfg(target_os = "windows")]
    {
        DisplayServerKind::Win32
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        DisplayServerKind::Unknown
    }
}

struct PlatformDesktopCaps {
    a11y: CapabilityEntryDto,
    background_input: CapabilityEntryDto,
    window_capture: CapabilityEntryDto,
    desktop_stream: CapabilityEntryDto,
    cursor_shape: CapabilityEntryDto,
    window_discovery: CapabilityEntryDto,
    single_window_capture_supported: bool,
    background_pixel_input_supported: bool,
    focus_restore_entry: CapabilityEntryDto,
    active_cua_backend: String,
}

/// Probes host OS, architecture, display server, accessibility, background input,
/// capture/streaming, hardware video, audio loopback, cursor shape, and local VM runtimes.
pub fn probe_host_capabilities(daemon_version: &str) -> HostCapabilitiesDto {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let headless = is_headless_test_env();
    let display_server = current_display_server();

    let desktop = probe_platform_desktop_caps(headless, display_server);
    let h264_hw = probe_h264_hw(headless);
    let audio_loopback = probe_audio_loopback();
    let local_vm = probe_local_vm_backends();

    let focus_auto_restore_supported = desktop.focus_restore_entry.supported;

    let mut features = BTreeMap::new();
    features.insert(
        "display_server".to_string(),
        CapabilityEntryDto {
            supported: !matches!(
                display_server,
                DisplayServerKind::Headless | DisplayServerKind::Unknown
            ),
            backend: Some(display_server.as_str().to_string()),
            limitation: if matches!(
                display_server,
                DisplayServerKind::Headless | DisplayServerKind::Unknown
            ) {
                Some("no interactive host display server detected".to_string())
            } else {
                None
            },
        },
    );
    features.insert(
        "window_discovery".to_string(),
        desktop.window_discovery.clone(),
    );
    features.insert(
        "single_window_capture".to_string(),
        CapabilityEntryDto {
            supported: desktop.single_window_capture_supported,
            backend: desktop.window_capture.backend.clone(),
            limitation: desktop.window_capture.limitation.clone(),
        },
    );
    features.insert("focus_restore".to_string(), desktop.focus_restore_entry);
    features.insert(
        "element_tokens".to_string(),
        CapabilityEntryDto {
            supported: true,
            backend: Some("session_scoped_lru_v2".to_string()),
            limitation: None,
        },
    );
    features.insert(
        "verify_state".to_string(),
        CapabilityEntryDto {
            supported: desktop.a11y.supported || desktop.window_discovery.supported,
            backend: Some("tri_state_predicate_poller".to_string()),
            limitation: if desktop.a11y.supported {
                None
            } else {
                Some("element-level predicates report Unknown until host accessibility backend is enabled".to_string())
            },
        },
    );
    let stream_caps = crate::capture::window_stream::probe_window_stream_capabilities();
    features.insert(
        "window_stream".to_string(),
        CapabilityEntryDto {
            supported: stream_caps.single_window_streaming_supported,
            backend: Some(stream_caps.backend_name),
            limitation: stream_caps.limitation,
        },
    );
    let overlay_caps = crate::cursor_overlay::probe_cursor_overlay_capabilities();
    features.insert(
        "cursor_overlay".to_string(),
        CapabilityEntryDto {
            supported: overlay_caps.supported,
            backend: overlay_caps.backend,
            limitation: overlay_caps.limitation,
        },
    );
    let ocr_caps = crate::grounding::probe_ocr_capabilities();
    features.insert(
        "visual_grounding".to_string(),
        CapabilityEntryDto {
            supported: true,
            backend: Some(if ocr_caps.supported {
                format!("ax_som_{}", ocr_caps.backend_name)
            } else {
                "ax_som_deterministic".to_string()
            }),
            limitation: ocr_caps.limitation,
        },
    );
    let ffmpeg_caps = crate::trajectory::probe_ffmpeg_availability();
    features.insert(
        "trajectory_ffmpeg".to_string(),
        CapabilityEntryDto {
            supported: ffmpeg_caps.available,
            backend: ffmpeg_caps
                .binary_path
                .map(|p| p.to_string_lossy().into_owned()),
            limitation: ffmpeg_caps.limitation,
        },
    );

    HostCapabilitiesDto {
        os,
        arch,
        daemon_version: daemon_version.to_string(),
        runtime_kind: if headless {
            "fabushi_remote_engine_headless".to_string()
        } else {
            "fabushi_remote_engine".to_string()
        },
        a11y: desktop.a11y,
        background_input: desktop.background_input,
        window_capture: desktop.window_capture,
        desktop_stream: desktop.desktop_stream,
        h264_hw,
        audio_loopback,
        cursor_shape: desktop.cursor_shape,
        local_vm,
        features,
        single_window_capture_supported: desktop.single_window_capture_supported,
        background_pixel_input_supported: desktop.background_pixel_input_supported,
        focus_auto_restore_supported,
        active_cua_backend: Some(desktop.active_cua_backend),
    }
}

fn probe_platform_desktop_caps(
    headless: bool,
    display_server: DisplayServerKind,
) -> PlatformDesktopCaps {
    let focus_restore_supported = FocusGuard::new().supports_focus_restore();

    if headless {
        return PlatformDesktopCaps {
            a11y: CapabilityEntryDto {
                supported: true,
                backend: Some("headless_test_fixture".to_string()),
                limitation: Some("running in headless test environment".to_string()),
            },
            background_input: CapabilityEntryDto {
                supported: true,
                backend: Some("headless_window_background".to_string()),
                limitation: Some(
                    "window-targeted semantic and pixel actions run in background; desktop-scoped raw actions require foreground"
                        .to_string(),
                ),
            },
            window_capture: CapabilityEntryDto {
                supported: true,
                backend: Some("headless_single_window_rgba".to_string()),
                limitation: None,
            },
            desktop_stream: CapabilityEntryDto {
                supported: true,
                backend: Some("headless_jpeg_abr".to_string()),
                limitation: None,
            },
            cursor_shape: CapabilityEntryDto {
                supported: true,
                backend: Some("headless_cursor".to_string()),
                limitation: None,
            },
            window_discovery: CapabilityEntryDto {
                supported: true,
                backend: Some("headless_window_fixture".to_string()),
                limitation: None,
            },
            single_window_capture_supported: true,
            background_pixel_input_supported: true,
            focus_restore_entry: CapabilityEntryDto {
                supported: focus_restore_supported,
                backend: None,
                limitation: Some(
                    "automatic host focus restoration is disabled in headless test mode"
                        .to_string(),
                ),
            },
            active_cua_backend: "Fabushi Native CUA 2.0 (Headless)".to_string(),
        };
    }

    #[cfg(target_os = "macos")]
    {
        let _ = display_server;
        let ax_trusted = crate::macos_permissions::is_accessibility_trusted();
        let sc_granted = crate::macos_permissions::preflight_screen_capture_access()
            || crate::macos_permissions::is_sck_live_verified();
        let bg_pixel = crate::input::macos_bg::supports_background_window_input();

        let a11y = CapabilityEntryDto {
            supported: ax_trusted,
            backend: Some("macos_ax_window_id".to_string()),
            limitation: if ax_trusted {
                None
            } else {
                Some(
                    "Accessibility permission required in System Settings > Privacy & Security"
                        .to_string(),
                )
            },
        };
        let background_input = CapabilityEntryDto {
            supported: ax_trusted || bg_pixel,
            backend: Some(if bg_pixel {
                "macos_skylight_ax_background".to_string()
            } else {
                "macos_ax_focus_guard".to_string()
            }),
            limitation: if bg_pixel && ax_trusted {
                Some(
                    "window-targeted AX and SkyLight PID/window background input active without focus steal or cursor warp; Canvas/Tk/VCL and Electron background scroll refuse honestly with foreground auto-restore"
                        .to_string(),
                )
            } else if ax_trusted {
                Some(
                    "semantic AX actions run in background with FocusGuard; raw pixel fallback requires foreground with auto-restore"
                        .to_string(),
                )
            } else {
                Some(
                    "Accessibility TCC permission required for background AX and SkyLight window input"
                        .to_string(),
                )
            },
        };
        let window_capture = CapabilityEntryDto {
            supported: sc_granted,
            backend: Some("screencapturekit_skylight_window".to_string()),
            limitation: if sc_granted {
                None
            } else {
                Some(
                    "Screen Recording permission required in System Settings > Privacy & Security"
                        .to_string(),
                )
            },
        };
        let desktop_stream = CapabilityEntryDto {
            supported: sc_granted,
            backend: Some("screencapturekit_jpeg_abr".to_string()),
            limitation: if sc_granted {
                None
            } else {
                Some("Screen Recording permission required for desktop streaming".to_string())
            },
        };
        let cursor_shape = CapabilityEntryDto {
            supported: true,
            backend: Some("cgevent_cursor_location".to_string()),
            limitation: Some(
                "cursor position is live via CGEvent; custom cursor bitmap shape reports default arrow"
                    .to_string(),
            ),
        };
        let window_discovery = CapabilityEntryDto {
            supported: true,
            backend: Some("cgwindowlist".to_string()),
            limitation: if crate::macos_permissions::can_read_other_window_names() {
                None
            } else {
                Some("window titles of other apps require Screen Recording permission".to_string())
            },
        };
        let focus_restore_entry = CapabilityEntryDto {
            supported: focus_restore_supported,
            backend: Some("macos_skylight_ax_cursor_restore".to_string()),
            limitation: if focus_restore_supported {
                None
            } else {
                Some(
                    "Accessibility trust required for automatic focus and cursor restoration"
                        .to_string(),
                )
            },
        };
        let active_cua_backend = if bg_pixel || ax_trusted {
            "Fabushi Native CUA 2.0 (Background)".to_string()
        } else {
            "Fabushi Native CUA 2.0".to_string()
        };
        PlatformDesktopCaps {
            a11y,
            background_input,
            window_capture,
            desktop_stream,
            cursor_shape,
            window_discovery,
            single_window_capture_supported: sc_granted,
            background_pixel_input_supported: bg_pixel,
            focus_restore_entry,
            active_cua_backend,
        }
    }

    #[cfg(target_os = "linux")]
    {
        let probe = crate::ax_platform::linux::probe_linux_desktop();
        let is_x11 = display_server == DisplayServerKind::X11;
        let has_display = matches!(
            display_server,
            DisplayServerKind::X11 | DisplayServerKind::Wayland
        );
        let bg_pixel = crate::input::linux_bg::supports_background_window_input();
        let cursor_live = is_x11 && crate::input::linux_bg::current_cursor_position().is_some();

        let a11y = CapabilityEntryDto {
            supported: probe.atspi_bus_detected,
            backend: if probe.atspi_bus_detected {
                Some("linux_atspi2_zbus".to_string())
            } else {
                None
            },
            limitation: if probe.atspi_bus_detected {
                None
            } else {
                probe.a11y_limitation.clone()
            },
        };
        let bg_backend = match (probe.atspi_bus_detected, bg_pixel) {
            (true, true) => Some("linux_atspi2_x11_sendevent".to_string()),
            (true, false) => Some("linux_atspi2_semantic".to_string()),
            (false, true) => Some("linux_x11_sendevent".to_string()),
            (false, false) => None,
        };
        let bg_limitation = match display_server {
            DisplayServerKind::X11 => Some(
                "AT-SPI2 semantic actions and XSendEvent-compatible X11 windows run in background; GTK3/4/Chromium/Electron raw pixel input refuses honestly with foreground auto-restore"
                    .to_string(),
            ),
            DisplayServerKind::Wayland => Some(
                if probe.atspi_bus_detected {
                    "AT-SPI2 semantic background actions are active on Wayland; raw background pixel/keyboard injection is blocked by the Wayland security model"
                        .to_string()
                } else {
                    "Wayland blocks unfocused raw background input and AT-SPI2 bus is not active on this session"
                        .to_string()
                },
            ),
            _ => probe.background_input_limitation.clone(),
        };
        let background_input = CapabilityEntryDto {
            supported: probe.atspi_bus_detected || bg_pixel,
            backend: bg_backend,
            limitation: bg_limitation,
        };
        let window_capture = CapabilityEntryDto {
            supported: has_display,
            backend: if is_x11 {
                Some("x11_shm_getimage".to_string())
            } else if display_server == DisplayServerKind::Wayland {
                Some("xcap_wayland".to_string())
            } else {
                None
            },
            limitation: if is_x11 {
                None
            } else if display_server == DisplayServerKind::Wayland {
                Some(
                    "Wayland blocks arbitrary single-window offscreen capture without a compositor/portal helper"
                        .to_string(),
                )
            } else {
                Some("no active X11 or Wayland display session detected".to_string())
            },
        };
        let desktop_stream = CapabilityEntryDto {
            supported: has_display,
            backend: if has_display {
                Some(format!("xcap_jpeg_abr_{}", display_server.as_str()))
            } else {
                None
            },
            limitation: if has_display {
                None
            } else {
                Some("no active X11 or Wayland display session detected".to_string())
            },
        };
        let cursor_shape = CapabilityEntryDto {
            supported: cursor_live,
            backend: cursor_live.then(|| "x11_query_pointer".to_string()),
            limitation: if cursor_live {
                Some(
                    "live X11 pointer coordinates active; custom cursor bitmap shape reports default arrow"
                        .to_string(),
                )
            } else {
                Some(
                    "native Linux cursor shape/position capture requires an active X11 display"
                        .to_string(),
                )
            },
        };
        let window_discovery = CapabilityEntryDto {
            supported: probe.window_discovery_backend.is_some(),
            backend: probe.window_discovery_backend.clone(),
            limitation: if probe.window_discovery_backend.is_some() {
                None
            } else {
                Some(format!(
                    "no supported window discovery tool found for '{}' (install wmctrl/xdotool on X11 or hyprctl on Hyprland)",
                    display_server.as_str()
                ))
            },
        };
        let focus_restore_entry = CapabilityEntryDto {
            supported: focus_restore_supported,
            backend: is_x11.then(|| "x11_ewmh_net_active_window".to_string()),
            limitation: if focus_restore_supported {
                None
            } else {
                Some(
                    "automatic prior-window focus and cursor restoration requires an X11 session"
                        .to_string(),
                )
            },
        };
        let active_cua_backend = if probe.atspi_bus_detected || bg_pixel {
            "Fabushi Native CUA 2.0 (Background)".to_string()
        } else {
            "Fabushi Native CUA 2.0".to_string()
        };
        PlatformDesktopCaps {
            a11y,
            background_input,
            window_capture,
            desktop_stream,
            cursor_shape,
            window_discovery,
            single_window_capture_supported: is_x11,
            background_pixel_input_supported: bg_pixel,
            focus_restore_entry,
            active_cua_backend,
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = display_server;
        let probe = crate::ax_platform::windows::probe_windows_desktop();
        let bg_pixel = crate::input::windows_bg::supports_background_window_input();
        let cursor_live = crate::input::windows_bg::current_cursor_position().is_some();

        let a11y = CapabilityEntryDto {
            supported: probe.uia_com_linked,
            backend: Some(if probe.uia_com_linked {
                "windows_uia_com".to_string()
            } else {
                "win32_enum_only".to_string()
            }),
            limitation: probe.a11y_limitation,
        };
        let background_input = CapabilityEntryDto {
            supported: probe.uia_com_linked || bg_pixel,
            backend: Some(if bg_pixel && probe.uia_com_linked {
                "windows_uia_postmessage_pen".to_string()
            } else if bg_pixel {
                "windows_postmessage_pen".to_string()
            } else {
                "windows_uia_com".to_string()
            }),
            limitation: if probe.uia_com_linked || bg_pixel {
                Some(
                    "UIA COM semantic actions (with focus-steal shield) and Win32 PostMessageW / unoccluded synthetic pen run in background; elevated UIPI targets and occluded Chromium/WPF windows refuse honestly with foreground auto-restore"
                        .to_string(),
                )
            } else {
                probe.background_input_limitation
            },
        };
        let window_capture = CapabilityEntryDto {
            supported: true,
            backend: Some("win32_printwindow_wgc_dwm".to_string()),
            limitation: Some(
                "minimized iconic windows refuse screenshot capture honestly while UIA tree inspection remains active"
                    .to_string(),
            ),
        };
        let desktop_stream = CapabilityEntryDto {
            supported: true,
            backend: Some("xcap_jpeg_abr_win32".to_string()),
            limitation: None,
        };
        let cursor_shape = CapabilityEntryDto {
            supported: cursor_live,
            backend: cursor_live.then(|| "win32_getcursorpos".to_string()),
            limitation: Some(
                "live Win32 pointer coordinates active; custom cursor bitmap shape reports default arrow"
                    .to_string(),
            ),
        };
        let window_discovery = CapabilityEntryDto {
            supported: probe.win32_window_enum_available,
            backend: Some("win32_enum_windows".to_string()),
            limitation: None,
        };
        let focus_restore_entry = CapabilityEntryDto {
            supported: focus_restore_supported,
            backend: Some("win32_foreground_cursor_restore".to_string()),
            limitation: None,
        };
        let active_cua_backend = if probe.uia_com_linked || bg_pixel {
            "Fabushi Native CUA 2.0 (Background)".to_string()
        } else {
            "Fabushi Native CUA 2.0".to_string()
        };
        PlatformDesktopCaps {
            a11y,
            background_input,
            window_capture,
            desktop_stream,
            cursor_shape,
            window_discovery,
            single_window_capture_supported: true,
            background_pixel_input_supported: bg_pixel,
            focus_restore_entry,
            active_cua_backend,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = display_server;
        let unsupported = CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: Some("unsupported host OS for native GUI automation".to_string()),
        };
        PlatformDesktopCaps {
            a11y: unsupported.clone(),
            background_input: unsupported.clone(),
            window_capture: unsupported.clone(),
            desktop_stream: unsupported.clone(),
            cursor_shape: unsupported.clone(),
            window_discovery: unsupported.clone(),
            single_window_capture_supported: false,
            background_pixel_input_supported: false,
            focus_restore_entry: unsupported,
            active_cua_backend: "Fabushi CUA Unavailable".to_string(),
        }
    }
}

fn probe_h264_hw(headless: bool) -> CapabilityEntryDto {
    if headless {
        return CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: Some("hardware H.264 encoder disabled in headless test mode".to_string()),
        };
    }

    #[cfg(target_os = "macos")]
    {
        let (h264, hevc) = VideoCodecEngine::new().videotoolbox_hardware_ready();
        CapabilityEntryDto {
            supported: h264,
            backend: Some(if hevc {
                "videotoolbox_h264_hevc".to_string()
            } else {
                "videotoolbox".to_string()
            }),
            limitation: Some(
                "VideoToolbox hardware probe reported availability; remote desktop transport currently uses adaptive JPEG framing"
                    .to_string(),
            ),
        }
    }

    #[cfg(target_os = "linux")]
    {
        let _ = VideoCodecEngine::new();
        let has_drm = std::path::Path::new("/dev/dri/renderD128").exists();
        let has_nv = find_binary_on_path("nvidia-smi").is_some();
        let backend = match (has_nv, has_drm) {
            (true, true) => Some("nvenc_vaapi_detected".to_string()),
            (true, false) => Some("nvenc_detected".to_string()),
            (false, true) => Some("vaapi_detected".to_string()),
            (false, false) => None,
        };
        CapabilityEntryDto {
            supported: false,
            backend,
            limitation: Some(
                "hardware H.264 bitstream encoder pipeline is not active on Linux; adaptive JPEG framing is active"
                    .to_string(),
            ),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = VideoCodecEngine::new();
        CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: Some(
                "hardware H.264 bitstream encoder pipeline is not active on this host; adaptive JPEG framing is active"
                    .to_string(),
            ),
        }
    }
}

fn probe_audio_loopback() -> CapabilityEntryDto {
    #[cfg(target_os = "macos")]
    {
        CapabilityEntryDto {
            supported: false,
            backend: Some("coreaudio_mute_guard".to_string()),
            limitation: Some(
                "CoreAudio host speaker mute guard is active; system audio loopback capture requires a virtual loopback device or ScreenCaptureKit audio stream"
                    .to_string(),
            ),
        }
    }
    #[cfg(target_os = "linux")]
    {
        let backend = if find_binary_on_path("pw-cli").is_some() {
            Some("pipewire_detected".to_string())
        } else if find_binary_on_path("pactl").is_some() {
            Some("pulseaudio_detected".to_string())
        } else {
            None
        };
        CapabilityEntryDto {
            supported: false,
            backend,
            limitation: Some(
                "Linux system audio loopback capture stream is not active in this build".to_string(),
            ),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: Some(
                "system audio loopback capture stream is not active on this host".to_string(),
            ),
        }
    }
}

fn probe_local_vm_backends() -> CapabilityEntryDto {
    let mut backends = Vec::new();
    if find_binary_on_path("lume").is_some() {
        backends.push("lume");
    }
    if find_binary_on_path("docker").is_some() {
        backends.push("docker");
    }
    if find_binary_on_path("podman").is_some() {
        backends.push("podman");
    }
    if find_binary_with_prefix_on_path("qemu-system-").is_some() {
        backends.push("qemu");
    }

    if backends.is_empty() {
        CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: Some(
                "none of lume, docker, podman, or qemu-system-* were found on PATH".to_string(),
            ),
        }
    } else {
        CapabilityEntryDto {
            supported: true,
            backend: Some(backends.join(",")),
            limitation: None,
        }
    }
}
