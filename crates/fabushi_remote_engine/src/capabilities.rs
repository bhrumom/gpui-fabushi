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

/// Probes host OS, architecture, display server, accessibility, background input,
/// capture/streaming, hardware video, audio loopback, cursor shape, and local VM runtimes.
pub fn probe_host_capabilities(daemon_version: &str) -> HostCapabilitiesDto {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let headless = is_headless_test_env();
    let display_server = current_display_server();

    let (a11y, background_input, window_capture, desktop_stream, cursor_shape, window_discovery) =
        probe_platform_desktop_caps(headless, display_server);
    let h264_hw = probe_h264_hw(headless);
    let audio_loopback = probe_audio_loopback();
    let local_vm = probe_local_vm_backends();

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
    features.insert("window_discovery".to_string(), window_discovery.clone());
    features.insert(
        "focus_restore".to_string(),
        CapabilityEntryDto {
            supported: FocusGuard::new().supports_focus_restore(),
            backend: if cfg!(target_os = "macos") && !headless {
                Some("macos_ax_frontmost".to_string())
            } else {
                None
            },
            limitation: if cfg!(target_os = "macos") && !headless {
                None
            } else {
                Some("automatic prior-focus restoration is only active on live macOS hosts with Accessibility trust".to_string())
            },
        },
    );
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
            supported: a11y.supported || window_discovery.supported,
            backend: Some("tri_state_predicate_poller".to_string()),
            limitation: if a11y.supported {
                None
            } else {
                Some("element-level predicates report Unknown until host accessibility backend is enabled".to_string())
            },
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
        a11y,
        background_input,
        window_capture,
        desktop_stream,
        h264_hw,
        audio_loopback,
        cursor_shape,
        local_vm,
        features,
    }
}

fn probe_platform_desktop_caps(
    headless: bool,
    display_server: DisplayServerKind,
) -> (
    CapabilityEntryDto,
    CapabilityEntryDto,
    CapabilityEntryDto,
    CapabilityEntryDto,
    CapabilityEntryDto,
    CapabilityEntryDto,
) {
    if headless {
        return (
            CapabilityEntryDto {
                supported: true,
                backend: Some("headless_test_fixture".to_string()),
                limitation: Some("running in headless test environment".to_string()),
            },
            CapabilityEntryDto {
                supported: true,
                backend: Some("headless_semantic_only".to_string()),
                limitation: Some(
                    "semantic element_token actions execute in background; raw pixel actions require foreground"
                        .to_string(),
                ),
            },
            CapabilityEntryDto {
                supported: true,
                backend: Some("headless_rgba".to_string()),
                limitation: None,
            },
            CapabilityEntryDto {
                supported: true,
                backend: Some("headless_jpeg_abr".to_string()),
                limitation: None,
            },
            CapabilityEntryDto {
                supported: true,
                backend: Some("headless_cursor".to_string()),
                limitation: None,
            },
            CapabilityEntryDto {
                supported: true,
                backend: Some("headless_window_fixture".to_string()),
                limitation: None,
            },
        );
    }

    #[cfg(target_os = "macos")]
    {
        let _ = display_server;
        let ax_trusted = crate::macos_permissions::is_accessibility_trusted();
        let sc_granted = crate::macos_permissions::preflight_screen_capture_access()
            || crate::macos_permissions::is_sck_live_verified();

        let a11y = CapabilityEntryDto {
            supported: ax_trusted,
            backend: Some("macos_ax".to_string()),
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
            supported: ax_trusted,
            backend: Some("macos_ax_focus_guard".to_string()),
            limitation: if ax_trusted {
                Some(
                    "semantic AX actions run in background with FocusGuard; raw pixel CGEvent HID actions require foreground focus"
                        .to_string(),
                )
            } else {
                Some("Accessibility TCC permission required for background AX actions".to_string())
            },
        };
        let window_capture = CapabilityEntryDto {
            supported: sc_granted,
            backend: Some("screencapturekit".to_string()),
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
        (
            a11y,
            background_input,
            window_capture,
            desktop_stream,
            cursor_shape,
            window_discovery,
        )
    }

    #[cfg(target_os = "linux")]
    {
        let probe = crate::ax_platform::linux::probe_linux_desktop();
        let has_display = matches!(
            display_server,
            DisplayServerKind::X11 | DisplayServerKind::Wayland
        );
        let a11y = CapabilityEntryDto {
            supported: false,
            backend: if probe.atspi_bus_detected {
                Some("atspi2_bus_detected".to_string())
            } else {
                None
            },
            limitation: probe.a11y_limitation.clone(),
        };
        let background_input = CapabilityEntryDto {
            supported: false,
            backend: probe.window_discovery_backend.clone(),
            limitation: probe.background_input_limitation.clone(),
        };
        let window_capture = CapabilityEntryDto {
            supported: has_display,
            backend: if has_display {
                Some(format!("xcap_{}", display_server.as_str()))
            } else {
                None
            },
            limitation: if has_display {
                if display_server == DisplayServerKind::Wayland {
                    Some("Wayland screen capture requires xdg-desktop-portal PipeWire consent".to_string())
                } else {
                    None
                }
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
            supported: false,
            backend: None,
            limitation: Some(
                "native Linux cursor shape/position capture is not active on this host".to_string(),
            ),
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
        (
            a11y,
            background_input,
            window_capture,
            desktop_stream,
            cursor_shape,
            window_discovery,
        )
    }

    #[cfg(target_os = "windows")]
    {
        let _ = display_server;
        let probe = crate::ax_platform::windows::probe_windows_desktop();
        let a11y = CapabilityEntryDto {
            supported: probe.uia_com_linked,
            backend: Some("win32_enum_only".to_string()),
            limitation: probe.a11y_limitation,
        };
        let background_input = CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: probe.background_input_limitation,
        };
        let window_capture = CapabilityEntryDto {
            supported: true,
            backend: Some("xcap_win32".to_string()),
            limitation: None,
        };
        let desktop_stream = CapabilityEntryDto {
            supported: true,
            backend: Some("xcap_jpeg_abr_win32".to_string()),
            limitation: None,
        };
        let cursor_shape = CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: Some("native Win32 cursor shape capture is not active".to_string()),
        };
        let window_discovery = CapabilityEntryDto {
            supported: probe.win32_window_enum_available,
            backend: Some("win32_enum_windows".to_string()),
            limitation: None,
        };
        (
            a11y,
            background_input,
            window_capture,
            desktop_stream,
            cursor_shape,
            window_discovery,
        )
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = display_server;
        let unsupported = CapabilityEntryDto {
            supported: false,
            backend: None,
            limitation: Some("unsupported host OS for native GUI automation".to_string()),
        };
        (
            unsupported.clone(),
            unsupported.clone(),
            unsupported.clone(),
            unsupported.clone(),
            unsupported.clone(),
            unsupported,
        )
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
