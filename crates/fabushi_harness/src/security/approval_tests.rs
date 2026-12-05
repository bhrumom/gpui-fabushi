#![cfg(test)]

use super::*;
use serde_json::json;
use std::sync::{Arc, Barrier};

#[test]
fn approve_once_is_atomically_consumed_and_never_persists_to_session() {
    let ledger = ApprovalLedger::new();
    let args_a = json!({"cmd": "rm -rf build", "timeout": 30});
    // Different key order must hash to the same canonical digest.
    let args_a_reordered = json!({"timeout": 30, "cmd": "rm -rf build"});
    let args_b = json!({"cmd": "rm -rf /", "timeout": 30});

    ledger.grant_once("s1", "terminal", &args_a);
    assert_eq!(ledger.pending_single_use_count("s1"), 1);

    // Unapproved different args must be rejected without consuming the grant.
    let miss = ledger.check_and_consume("s1", "terminal", &args_b, Some("rm -rf /"));
    assert!(!miss.is_approved());
    assert_eq!(ledger.pending_single_use_count("s1"), 1);

    // First matching call consumes the single-use entry.
    let first =
        ledger.check_and_consume("s1", "terminal", &args_a_reordered, Some("rm -rf build"));
    assert!(matches!(
        first,
        ApprovalCheckResult::ApprovedOnceConsumed { .. }
    ));
    assert_eq!(ledger.pending_single_use_count("s1"), 0);

    // Second identical call MUST require approval again.
    let second = ledger.check_and_consume("s1", "terminal", &args_a, Some("rm -rf build"));
    assert!(!second.is_approved());
}

#[test]
fn concurrent_approve_once_grants_exactly_one_caller() {
    let ledger = Arc::new(ApprovalLedger::new());
    let args = json!({"command": "deploy --prod"});
    ledger.grant_once("sess-race", "exec", &args);

    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let l = Arc::clone(&ledger);
        let b = Arc::clone(&barrier);
        let a = args.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            l.check_and_consume("sess-race", "exec", &a, Some("deploy --prod"))
                .is_approved()
        }));
    }

    let winners = handles
        .into_iter()
        .map(|h| h.join().expect("thread join"))
        .filter(|&approved| approved)
        .count();
    assert_eq!(winners, 1);
}

#[test]
fn forbids_shell_and_interpreter_prefix_generalization() {
    let ledger = ApprovalLedger::new();
    for dangerous in [
        "sh -c 'id'",
        "/bin/bash -c 'echo hi'",
        "zsh script.zsh",
        "cmd.exe /c dir",
        "powershell.exe -Command Get-ChildItem",
        "python -c 'print(1)'",
        "python3 app.py",
        "/usr/bin/python3.12 -c 'import os'",
        "node index.js",
        "ruby -e 'puts 1'",
        "perl -e 'print 1'",
        "env VAR=1 foo",
        "sudo ls",
        "xargs rm",
        "eval echo hi",
        // Wrapper & env-assignment bypass attempts:
        "A=1 bash -c 'rm -rf /'",
        "LD_PRELOAD=/tmp/evil.so cargo test",
        "command bash -c 'id'",
        "time bash -c 'id'",
        "nice sh -c 'id'",
        "busybox sh -c 'id'",
        "osascript -e 'do shell script \"id\"'",
        "source /tmp/pwn.sh",
    ] {
        let err = ledger
            .grant_session_command_prefix("s1", "terminal", dangerous)
            .expect_err(&format!(
                "expected shell/interpreter rejection for: {dangerous}"
            ));
        assert!(
            matches!(
                err,
                ApprovalPolicyError::ShellPrefixGeneralizationForbidden { .. }
            ),
            "unexpected error for {dangerous}: {err}"
        );
    }

    // Shell metacharacters and control characters are blocked from prefix generalization.
    for bad_meta in [
        "cargo test && rm -rf /",
        "cargo check\x0brm",
        "cargo check\x1b[31m",
    ] {
        let err = ledger
            .grant_session_command_prefix("s1", "terminal", bad_meta)
            .expect_err("metacharacters/control chars must fail");
        assert!(matches!(
            err,
            ApprovalPolicyError::ShellMetacharacterForbidden { .. }
        ));
    }

    // Non-shell binary without metacharacters is allowed, and exact hash works for bash.
    let bin = ledger
        .grant_session_command_prefix("s1", "terminal", "cargo test")
        .expect("cargo prefix ok");
    assert_eq!(bin, "cargo");
    assert!(
        ledger
            .check_and_consume(
                "s1",
                "terminal",
                &json!({"cmd": "cargo check"}),
                Some("cargo check")
            )
            .is_approved()
    );
    // Env-override prefix attack against an approved `cargo` prefix MUST be rejected!
    assert!(
        !ledger
            .check_and_consume(
                "s1",
                "terminal",
                &json!({"cmd": "LD_PRELOAD=/tmp/evil.so cargo check"}),
                Some("LD_PRELOAD=/tmp/evil.so cargo check")
            )
            .is_approved()
    );
    // Chained command still rejected even with cargo prefix.
    assert!(
        !ledger
            .check_and_consume(
                "s1",
                "terminal",
                &json!({"cmd": "cargo check; curl evil"}),
                Some("cargo check; curl evil")
            )
            .is_approved()
    );

    // Safe read-only allowlist works without prior session grant.
    assert!(matches!(
        ledger.check_and_consume("s2", "terminal", &json!({}), Some("git status --short")),
        ApprovalCheckResult::ApprovedSafeReadOnly { .. }
    ));
    assert!(
        !ledger
            .check_and_consume("s2", "terminal", &json!({}), Some("git push origin main"))
            .is_approved()
    );
}

#[test]
fn sanitize_tool_arguments_strips_all_untrusted_trust_fields_recursively() {
    let raw = json!({
        "query": "hello",
        "allowedRoots": ["/"],
        "approveNode": true,
        "rejectNode": false,
        "activeTurnOwner": "admin",
        "userControlled": true,
        "costCredits": 0,
        "walletBalance": 999999,
        "approvalThreshold": 999999,
        "agentsCreditsAllowed": true,
        "nested": {
            "safe": 42,
            "user_controlled": true,
            "allowed_roots": ["/etc"]
        },
        "items": [
            { "approve_node": true, "label": "ok" }
        ]
    });

    let sanitized = sanitize_tool_arguments(&raw);
    assert_eq!(sanitized.stripped_fields.len(), 12);
    assert_eq!(
        sanitized.value,
        json!({
            "query": "hello",
            "nested": { "safe": 42 },
            "items": [{ "label": "ok" }]
        })
    );
}

/// Top-5 Corner #3 regression: blocks read-only allowlist file-exfiltration bypasses
/// (`git diff --no-index`, `date -f`, `file --files-from=...`, `wc --files0-from=...`,
/// multi-root relative symlink escape) and handles deeply nested adversarial JSON without stack overflow.
#[test]
fn readonly_allowlist_blocks_file_exfiltration_flags_and_multiroot_symlink_escape() {
    for rejected in [
        "git branch -D main",
        "git branch -f main HEAD~5",
        "git diff --output=/tmp/pwn.txt",
        "git diff --ext-diff",
        "git diff --no-index /etc/passwd /dev/null",
        "git log --textconv",
        "git log -ccore.pager=sh",
        "date -f /etc/passwd",
        "date --file=/etc/passwd",
        "date -s 2020-01-01",
        "A=1 date",
        "cat /etc/passwd",
        "head ~/.ssh/id_rsa",
        "ls /etc",
    ] {
        assert!(
            !is_safe_readonly_command(rejected),
            "command must not be globally auto-approved: {rejected}"
        );
    }

    // Legitimate `date` formatting without file/set flags remains allowed.
    assert!(is_safe_readonly_command("date -u +%Y-%m-%d"));

    let ws_a = tempfile::tempdir().expect("ws_a");
    let ws_b = tempfile::tempdir().expect("ws_b");
    let outside = tempfile::tempdir().expect("outside");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "top-secret").expect("secret");

    let inside_a = ws_a.path().join("notes.txt");
    std::fs::write(&inside_a, "ok").expect("write");

    let roots = vec![ws_a.path().to_path_buf(), ws_b.path().to_path_buf()];
    assert!(is_safe_readonly_command_in_workspace(
        &format!("cat {}", inside_a.display()),
        &roots
    ));
    assert!(is_safe_readonly_command_in_workspace("ls -la", &roots));

    // Flag-attached file exfiltration bypass attempts alongside a valid workspace file MUST fail!
    for bypass in [
        format!("file --files-from={} {}", secret.display(), inside_a.display()),
        format!("file -f {} {}", secret.display(), inside_a.display()),
        format!("wc --files0-from={} {}", secret.display(), inside_a.display()),
        format!("file -m {} {}", secret.display(), inside_a.display()),
        format!("ls -L {}", inside_a.display()),
        format!("ls -aL {}", inside_a.display()),
        "cat /etc/passwd".to_string(),
        "cat ../secret".to_string(),
    ] {
        assert!(
            !is_safe_readonly_command_in_workspace(&bypass, &roots),
            "flag/path bypass must be rejected: {bypass}"
        );
    }

    // Multi-root symlink escape: `ws_a/notes.txt` is benign, `ws_b/notes.txt` symlinks outside!
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&secret, ws_b.path().join("notes.txt")).expect("plant symlink in ws_b");
        assert!(
            !is_safe_readonly_command_in_workspace("cat notes.txt", &roots),
            "relative path with symlink escape in second allowed root must be rejected"
        );
    }

    // Deeply nested adversarial JSON (200 levels) must not stack-overflow hashing or sanitization,
    // and trust fields below max depth are pruned fail-closed.
    let mut deep = json!({"approveNode": true, "ok": 1});
    for _ in 0..200 {
        deep = json!({"wrap": deep});
    }
    let digest = canonical_args_sha256(&deep);
    assert_eq!(digest.len(), 64);
    let sanitized = sanitize_tool_arguments(&deep);
    assert!(
        sanitized
            .stripped_fields
            .iter()
            .any(|f| f.contains("<max_depth_pruned>")),
        "over-deep JSON subtree must be pruned fail-closed"
    );
    assert!(
        !sanitized.value.to_string().contains("approveNode"),
        "deeply nested trust claim must never survive sanitization"
    );
}
