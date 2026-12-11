#![cfg(test)]

use super::*;

#[test]
fn probe_sandbox_capability_returns_structured_status() {
    let cap = probe_sandbox_capability();
    #[cfg(target_os = "macos")]
    {
        if Path::new("/usr/bin/sandbox-exec").is_file() {
            assert!(matches!(
                cap,
                SandboxCapability::Enforced {
                    backend: SandboxBackend::MacOsSeatbelt,
                    ..
                }
            ));
        }
    }
    let _ = cap.is_enforced();
}

#[cfg(unix)]
#[tokio::test]
async fn supervised_child_isolates_home_and_bounds_stdout() {
    let ws = tempfile::tempdir().expect("ws");
    let real_home = std::env::var("HOME").unwrap_or_default();

    // 1. Verify real HOME and LD_PRELOAD are never leaked/injected via extra_env.
    let mut spec = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "printf '%s|%s' \"$HOME\" \"${LD_PRELOAD:-}\""],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec.extra_env.push(("HOME".to_string(), real_home.clone()));
    spec.extra_env
        .push(("LD_PRELOAD".to_string(), "/tmp/evil.so".to_string()));
    let out = SupervisedChild::spawn(&spec)
        .expect("spawn")
        .wait_with_bounded_output()
        .await
        .expect("wait");
    assert_eq!(out.exit_code, Some(0));
    let combined = String::from_utf8_lossy(&out.stdout);
    let (child_home, ld_preload) = combined.split_once('|').expect("pipe delimiter");
    assert!(!child_home.is_empty());
    assert_ne!(child_home, real_home);
    assert!(
        ld_preload.is_empty(),
        "LD_PRELOAD must be blocked from extra_env"
    );

    // 2. Verify bounded stdout stops allocating beyond max_stdout_bytes.
    let mut flood_spec = SupervisedCommandSpec::new(
        "/bin/sh",
        [
            "-c",
            "dd if=/dev/zero bs=1024 count=64 2>/dev/null | tr '\\0' 'A'",
        ],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    flood_spec.max_stdout_bytes = 2048;
    let flood = SupervisedChild::spawn(&flood_spec)
        .expect("spawn flood")
        .wait_with_bounded_output()
        .await
        .expect("wait flood");
    assert_eq!(flood.stdout.len(), 2048);
    assert!(flood.stdout_truncated);
}

#[cfg(unix)]
#[tokio::test]
async fn supervised_child_timeout_kills_entire_process_tree() {
    let ws = tempfile::tempdir().expect("ws");
    let mut spec = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "sleep 30 & echo $!; wait"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec.total_timeout = Duration::from_millis(350);

    let out = SupervisedChild::spawn(&spec)
        .expect("spawn tree")
        .wait_with_bounded_output()
        .await
        .expect("wait tree");
    assert_eq!(out.timed_out, Some(TimeoutReason::Total));

    let grandchild_pid: libc::pid_t = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("grandchild pid printed");
    // Allow brief kernel reap time then verify grandchild was killed via killpg.
    tokio::time::sleep(Duration::from_millis(80)).await;
    // SAFETY: kill(pid, 0) only probes process existence without sending a signal.
    let alive = unsafe { libc::kill(grandchild_pid, 0) } == 0;
    assert!(
        !alive,
        "grandchild process {grandchild_pid} leaked after killpg"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn supervised_child_enforces_first_byte_timeout() {
    let ws = tempfile::tempdir().expect("ws");
    let mut spec = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "sleep 5; echo late"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec.first_byte_timeout = Some(Duration::from_millis(200));
    spec.total_timeout = Duration::from_secs(5);

    let out = SupervisedChild::spawn(&spec)
        .expect("spawn first byte")
        .wait_with_bounded_output()
        .await
        .expect("wait first byte");
    assert_eq!(out.timed_out, Some(TimeoutReason::FirstByte));
    assert!(out.stdout.is_empty());
}

/// Top-5 Corner #4 regression: a silent hung child that closes stderr (or BOTH stdout & stderr)
/// without writing any bytes MUST still trigger `TimeoutReason::FirstByte` instead of silently
/// bypassing `first_byte_timeout` and hanging until `total_timeout`.
#[cfg(unix)]
#[tokio::test]
async fn closed_pipe_without_bytes_cannot_bypass_first_byte_timeout() {
    let ws = tempfile::tempdir().expect("ws");

    // Case 1: closes stderr immediately (`exec 2>&-`), writes nothing, hangs.
    let mut spec_close_err = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "exec 2>&-; sleep 10"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec_close_err.first_byte_timeout = Some(Duration::from_millis(180));
    spec_close_err.total_timeout = Duration::from_secs(10);
    let out1 = SupervisedChild::spawn(&spec_close_err)
        .expect("spawn close stderr")
        .wait_with_bounded_output()
        .await
        .expect("wait close stderr");
    assert_eq!(out1.timed_out, Some(TimeoutReason::FirstByte));
    assert!(
        out1.elapsed < Duration::from_secs(2),
        "closed stderr bypassed first_byte_timeout (elapsed {:?})",
        out1.elapsed
    );

    // Case 2: closes BOTH stdout and stderr immediately, hangs.
    let mut spec_close_both = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "exec 1>&- 2>&-; sleep 10"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec_close_both.first_byte_timeout = Some(Duration::from_millis(180));
    spec_close_both.total_timeout = Duration::from_secs(10);
    let out2 = SupervisedChild::spawn(&spec_close_both)
        .expect("spawn close both")
        .wait_with_bounded_output()
        .await
        .expect("wait close both");
    assert_eq!(out2.timed_out, Some(TimeoutReason::FirstByte));
    assert!(out2.elapsed < Duration::from_secs(2));

    // Case 3: clean fast zero-byte exit (`true`) MUST NOT falsely time out.
    let mut spec_clean = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "exit 0"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec_clean.first_byte_timeout = Some(Duration::from_millis(500));
    let out3 = SupervisedChild::spawn(&spec_clean)
        .expect("spawn clean")
        .wait_with_bounded_output()
        .await
        .expect("wait clean");
    assert_eq!(out3.timed_out, None);
    assert_eq!(out3.exit_code, Some(0));
}

/// Top-5 Corner #4 regression: if an exiting child leaves a descendant holding stdout open past
/// the drain timeout, already-captured diagnostics MUST be preserved (never silently wiped to `[]`)
/// and the orphaned descendant MUST be killed.
#[cfg(unix)]
#[tokio::test]
async fn drain_timeout_preserves_captured_output_and_kills_pipe_holding_descendant() {
    let ws = tempfile::tempdir().expect("ws");
    // Print diagnostic banner + background grandchild PID that keeps stdout open, then exit leader.
    let mut spec = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "sleep 30 & printf 'DIAG:%s\\n' \"$!\"; exit 0"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    spec.total_timeout = Duration::from_secs(10);

    let out = SupervisedChild::spawn(&spec)
        .expect("spawn orphan pipe holder")
        .wait_with_bounded_output()
        .await
        .expect("wait orphan pipe holder");
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout_truncated, "timed-out drain must flag truncation");
    let text = String::from_utf8_lossy(&out.stdout);
    let pid_str = text
        .trim()
        .strip_prefix("DIAG:")
        .expect("captured diagnostics must be preserved on drain timeout");
    let grandchild_pid: libc::pid_t = pid_str.parse().expect("valid grandchild pid");

    tokio::time::sleep(Duration::from_millis(80)).await;
    // SAFETY: kill(pid, 0) only probes process existence.
    let alive = unsafe { libc::kill(grandchild_pid, 0) } == 0;
    assert!(
        !alive,
        "pipe-holding grandchild {grandchild_pid} leaked after drain timeout"
    );
}

#[test]
fn spawn_rejects_invalid_cwd_zero_timeout_and_nul_program() {
    let ws = tempfile::tempdir().expect("ws");
    let mut bad_cwd = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "echo hi"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    bad_cwd.cwd = ws.path().join("does-not-exist");
    assert!(matches!(
        SupervisedChild::spawn(&bad_cwd),
        Err(SandboxError::SpawnFailed { .. })
    ));

    let mut zero_to = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", "echo hi"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    zero_to.total_timeout = Duration::ZERO;
    assert!(matches!(
        SupervisedChild::spawn(&zero_to),
        Err(SandboxError::SpawnFailed { .. })
    ));

    let nul_prog = SupervisedCommandSpec::new(
        "/bin/sh\0evil",
        ["-c", "echo hi"],
        ws.path(),
        SandboxProfile::UnsandboxedApproved,
    );
    assert!(matches!(
        SupervisedChild::spawn(&nul_prog),
        Err(SandboxError::SpawnFailed { .. })
    ));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_seatbelt_readonly_blocks_workspace_writes() {
    if !probe_sandbox_capability().is_enforced() {
        return;
    }
    let ws = tempfile::tempdir().expect("ws");
    let target = ws.path().join("should_not_exist.txt");
    let spec = SupervisedCommandSpec::new(
        "/bin/sh",
        ["-c", &format!("echo blocked > '{}'", target.display())],
        ws.path(),
        SandboxProfile::ReadOnly,
    );
    let out = SupervisedChild::spawn(&spec)
        .expect("spawn seatbelt")
        .wait_with_bounded_output()
        .await
        .expect("wait seatbelt");
    assert_ne!(out.exit_code, Some(0));
    assert!(!target.exists());
}

#[test]
fn seatbelt_and_bwrap_mask_protected_plugin_directories_and_entitlements_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().join("workspace");
    let home = dir.path().join("isolated-home");
    let protected_app = dir.path().join("apps").join("com.fabushi.global-dharma");
    let ent_file = dir.path().join("apps").join("entitlements.json");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&protected_app).unwrap();
    std::fs::write(&ent_file, b"{}").unwrap();

    let denied = vec![protected_app.clone(), ent_file.clone()];
    let sbpl = build_seatbelt_profile_with_denied_reads(
        SandboxProfile::WorkspaceWrite,
        &ws,
        &home,
        &denied,
    )
    .expect("seatbelt profile");
    assert!(
        sbpl.contains("(deny file-read* (subpath \"") && sbpl.contains("com.fabushi.global-dharma"),
        "Seatbelt profile must deny file-read* for protected app directory:\n{sbpl}"
    );
    assert!(
        sbpl.contains("(deny file-read* (literal \"") && sbpl.contains("entitlements.json"),
        "Seatbelt profile must deny file-read* for entitlements.json:\n{sbpl}"
    );

    let bwrap_args = bwrap_denied_read_args(&denied);
    assert!(
        bwrap_args
            .windows(2)
            .any(|w| w[0] == "--tmpfs" && w[1].contains("com.fabushi.global-dharma")),
        "bwrap args must mask protected app directory with --tmpfs: {bwrap_args:?}"
    );
    assert!(
        bwrap_args.windows(3).any(|w| {
            w[0] == "--ro-bind" && w[1] == "/dev/null" && w[2].contains("entitlements.json")
        }),
        "bwrap args must mask entitlements.json with /dev/null: {bwrap_args:?}"
    );
}

