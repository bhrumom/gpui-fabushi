//! Local Computer-Use 2.0 (CUA) CLI diagnostics (`fabushi computer doctor | status | permissions`).
//!
//! Strictly zero dependency on `gpui_telegram_desktop` — queries only `fabushi_remote_engine`
//! host capability & permission probes and `fabushi_harness::computer_use` contracts.

use fabushi_harness::computer_use::{
    CuaBudgetConfig, SidecarAvailability, probe_cua_driver_sidecar,
};
use fabushi_remote_engine::capabilities::{current_display_server, probe_host_capabilities};
use fabushi_remote_engine::macos_permissions::{
    SckProbeOutcome, can_read_other_window_names, current_signing_identity,
    is_accessibility_trusted, preflight_screen_capture_access, probe_sck_screen_access,
};
use serde_json::{Value, json};

use crate::cli_parser::{GlobalOptions, OutputFormat};
use crate::envelope::{CliOutcome, format_json, ok_envelope};
use crate::error::CliError;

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

/// Collects OS-level CUA privacy & signing diagnostics (`fabushi computer permissions`).
pub fn collect_computer_permissions_json() -> Value {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let accessibility_trusted = is_accessibility_trusted();
    let screen_capture_preflight = preflight_screen_capture_access();
    let sck_probe = probe_sck_screen_access();
    let (sck_status, sck_detail) = sck_outcome_label(&sck_probe);
    let can_read_window_titles = can_read_other_window_names();
    let signing = current_signing_identity();

    let screen_recording_granted =
        screen_capture_preflight && matches!(sck_probe, SckProbeOutcome::GrantedActive);

    let mut remediation = Vec::new();
    if os == "macos" {
        let drag_target = signing.drag_target_path();
        if !accessibility_trusted {
            remediation.push(format!(
                "Enable Accessibility in System Settings -> Privacy & Security -> Accessibility for `{drag_target}`."
            ));
        }
        if !screen_recording_granted {
            remediation.push(format!(
                "Enable Screen & System Audio Recording in System Settings -> Privacy & Security -> Screen Recording for `{drag_target}`, then restart Fabushi."
            ));
        }
        if signing.is_adhoc {
            remediation.push(
                "Process is ad-hoc signed; rebuilding changes its CDHash and requires re-toggling macOS TCC entries unless signed with a stable Apple Development / Developer ID certificate."
                    .to_string(),
            );
        }
    }

    json!({
        "os": os,
        "arch": arch,
        "display_server": current_display_server().as_str(),
        "ready": accessibility_trusted && screen_recording_granted,
        "permissions": {
            "accessibility": {
                "granted": accessibility_trusted,
                "required_for": ["AX/UI tree inspection", "element_token actions", "menu bar invocation", "HID/keyboard input"],
            },
            "screen_recording": {
                "granted": screen_recording_granted,
                "preflight": screen_capture_preflight,
                "sck_probe": sck_status,
                "sck_detail": sck_detail,
                "can_read_other_window_names": can_read_window_titles,
                "required_for": ["single-window offscreen capture", "SoM screenshots", "Vision OCR grounding"],
            },
        },
        "signing_identity": {
            "is_adhoc": signing.is_adhoc,
            "is_app_bundle": signing.is_app_bundle,
            "bundle_id": signing.bundle_id,
            "bundle_path": signing.bundle_path,
            "executable_path": signing.executable_path,
            "team_id": signing.team_id,
            "cdhash_hex": signing.cdhash_hex,
            "drag_target_path": signing.drag_target_path(),
        },
        "remediation_steps": remediation,
    })
}

/// Collects full CUA capability & runtime status (`fabushi computer status`).
pub async fn collect_computer_status_json() -> Value {
    let host_caps = probe_host_capabilities(env!("CARGO_PKG_VERSION"));
    let sidecar_avail = probe_cua_driver_sidecar(None).await;
    let sidecar_json = match &sidecar_avail {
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
    };
    let perms = collect_computer_permissions_json();
    let budget = CuaBudgetConfig::from_env();

    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": host_caps.os,
        "arch": host_caps.arch,
        "display_server": current_display_server().as_str(),
        "active_cua_backend": host_caps.active_cua_backend,
        "single_window_capture_supported": host_caps.single_window_capture_supported,
        "background_pixel_input_supported": host_caps.background_pixel_input_supported,
        "focus_auto_restore_supported": host_caps.focus_auto_restore_supported,
        "permissions_ready": perms["ready"],
        "permissions": perms["permissions"],
        "capabilities": host_caps,
        "sidecar": sidecar_json,
        "budget_config": budget,
    })
}

/// Runs end-to-end CUA host readiness diagnostics (`fabushi computer doctor`).
pub async fn collect_computer_doctor_json() -> Value {
    let status = collect_computer_status_json().await;
    let perms = collect_computer_permissions_json();
    let host_caps = probe_host_capabilities(env!("CARGO_PKG_VERSION"));
    let display = current_display_server();

    let mut checks: Vec<Value> = Vec::new();
    let mut blockers = 0usize;
    let mut warnings = 0usize;

    let mut push_check = |id: &str, label: &str, level: &str, detail: String| {
        if level == "fail" {
            blockers += 1;
        } else if level == "warn" {
            warnings += 1;
        }
        checks.push(json!({
            "id": id,
            "label": label,
            "status": level,
            "detail": detail,
        }));
    };

    // 1. Display server
    if matches!(display.as_str(), "headless" | "unknown") {
        push_check(
            "display_server",
            "Display server",
            "warn",
            format!("Detected `{}` (headless/CI mode; interactive GUI unavailable)", display.as_str()),
        );
    } else {
        push_check(
            "display_server",
            "Display server",
            "pass",
            format!("Active display server: {}", display.as_str()),
        );
    }

    // 2. Accessibility permission & backend
    let a11y_granted = perms["permissions"]["accessibility"]["granted"]
        .as_bool()
        .unwrap_or(false);
    if !a11y_granted {
        push_check(
            "accessibility_permission",
            "Accessibility permission",
            "fail",
            "Accessibility permission is NOT granted — AX tree, element_token, menu bar, and HID input are blocked.".to_string(),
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
        );
    }

    // 3. Screen Recording / Single-Window Capture
    let sr_granted = perms["permissions"]["screen_recording"]["granted"]
        .as_bool()
        .unwrap_or(false);
    if !sr_granted {
        push_check(
            "screen_recording",
            "Screen Recording permission",
            "fail",
            format!(
                "Screen Recording NOT granted (sck_probe={}). Single-window & SoM capture will fail.",
                perms["permissions"]["screen_recording"]["sck_probe"]
                    .as_str()
                    .unwrap_or("unknown")
            ),
        );
    } else if host_caps.single_window_capture_supported {
        push_check(
            "screen_recording",
            "Single-window capture",
            "pass",
            format!(
                "Granted & active ({})",
                host_caps
                    .window_capture
                    .backend
                    .as_deref()
                    .unwrap_or("native")
            ),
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
                .unwrap_or_else(|| "Single-window capture unavailable in current environment".to_string()),
        );
    }

    // 4. Background input & FocusGuard auto-restore
    if host_caps.background_input.supported && host_caps.focus_auto_restore_supported {
        push_check(
            "input_delivery",
            "Input delivery & FocusGuard",
            "pass",
            format!(
                "Background input ({}) + FocusGuard auto-restore ready",
                host_caps
                    .background_input
                    .backend
                    .as_deref()
                    .unwrap_or("native")
            ),
        );
    } else {
        push_check(
            "input_delivery",
            "Input delivery & FocusGuard",
            "warn",
            host_caps
                .background_input
                .limitation
                .clone()
                .unwrap_or_else(|| "Background input or FocusGuard limited on this host".to_string()),
        );
    }

    // 5. Visual Grounding / OCR / SoM
    if let Some(grounding) = host_caps.features.get("visual_grounding") {
        push_check(
            "visual_grounding",
            "Visual grounding & SoM OCR",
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
        );
    }

    // 6. Optional cua-driver sidecar
    if status["sidecar"]["available"].as_bool() == Some(true) {
        push_check(
            "cua_driver_sidecar",
            "Optional cua-driver sidecar",
            "pass",
            format!(
                "Available at {}",
                status["sidecar"]["binary_path"].as_str().unwrap_or("PATH")
            ),
        );
    } else {
        push_check(
            "cua_driver_sidecar",
            "Optional cua-driver sidecar",
            "info",
            "Not installed (native Rust CUA runtime handles desktop control directly).".to_string(),
        );
    }

    // 7. Local VM / Container sandboxes
    push_check(
        "local_vm",
        "Local VM / Container sandbox",
        if host_caps.local_vm.supported {
            "pass"
        } else {
            "info"
        },
        host_caps
            .local_vm
            .backend
            .clone()
            .or(host_caps.local_vm.limitation.clone())
            .unwrap_or_else(|| "No local VM runtime detected".to_string()),
    );

    let overall_status = if blockers > 0 {
        "blocked"
    } else if warnings > 0 {
        "degraded"
    } else {
        "ready"
    };

    json!({
        "status": overall_status,
        "healthy": blockers == 0,
        "blockers": blockers,
        "warnings": warnings,
        "os": host_caps.os,
        "arch": host_caps.arch,
        "display_server": display.as_str(),
        "active_cua_backend": host_caps.active_cua_backend,
        "checks": checks,
        "remediation_steps": perms["remediation_steps"],
    })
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
    if let Some(checks) = val.get("checks").and_then(Value::as_array) {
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
        "status" => (collect_computer_status_json().await, None),
        "permissions" | "perms" => (collect_computer_permissions_json(), None),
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
         Local Computer-Use 2.0 (CUA) host diagnostics (runs locally without requiring server auth):\n\
         \n\
         Subcommands:\n\
           doctor        Run full CUA host readiness checklist (permissions, display, AX, SoM/OCR, FocusGuard, sidecar, VM)\n\
           status        Show probed host capabilities, active CUA backend, budget limits, and sidecar status\n\
           permissions   Inspect OS Accessibility / Screen Recording permissions and macOS signing identity\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_cli_with_args;

    #[tokio::test]
    async fn cli_computer_doctor_status_and_permissions_work_offline_without_auth() {
        for sub in ["doctor", "status", "permissions"] {
            let args = vec!["computer".to_string(), sub.to_string()];
            let out = run_cli_with_args(&args)
                .await
                .unwrap_or_else(|e| panic!("fabushi computer {sub} failed: {e}"));
            let parsed: Value = serde_json::from_str(&out)
                .unwrap_or_else(|e| panic!("expected valid JSON for {sub}: {e}\n{out}"));
            assert_eq!(parsed["success"], true, "expected success=true for {sub}: {parsed}");
            assert!(parsed["data"].is_object());
        }

        let text_out = run_cli_with_args(&[
            "computer".into(),
            "doctor".into(),
            "--format".into(),
            "text".into(),
        ])
        .await
        .expect("computer doctor text mode");
        assert!(text_out.contains("Fabushi Computer Doctor"));
        assert!(text_out.contains("Display server"));
    }
}
