use super::*;

#[test]
fn server_fingerprint_is_deterministic_across_env_insertion_orders() {
    let mut cfg_a = StdioMcpServerConfig::new("node", ["server.js"]);
    cfg_a.env.insert("B".into(), "2".into());
    cfg_a.env.insert("A".into(), "1".into());

    let mut cfg_b = StdioMcpServerConfig::new("node", ["server.js"]);
    cfg_b.env.insert("A".into(), "1".into());
    cfg_b.env.insert("B".into(), "2".into());

    assert_eq!(
        compute_server_fingerprint(&cfg_a),
        compute_server_fingerprint(&cfg_b)
    );
}

#[test]
fn stdio_config_validate_fails_fast_on_empty_command_nul_bad_env_and_missing_cwd() {
    let empty_cmd = StdioMcpServerConfig::new("   ", Vec::<String>::new());
    let err = empty_cmd.validate().expect_err("empty command must fail");
    assert!(err.to_string().contains("Fix:"));

    let mut bad_env = StdioMcpServerConfig::new("node", ["server.js"]);
    bad_env.env.insert("1BAD-KEY".into(), "val".into());
    let err = bad_env.validate().expect_err("invalid env key must fail");
    assert!(err.to_string().contains("1BAD-KEY") && err.to_string().contains("Fix:"));

    let mut bad_cwd = StdioMcpServerConfig::new("node", ["server.js"]);
    bad_cwd.cwd = Some(PathBuf::from("/nonexistent/fabushi/mcp/cwd/path"));
    let err = bad_cwd.validate().expect_err("missing cwd must fail fast");
    assert!(err.to_string().contains("cwd") && err.to_string().contains("Fix:"));

    let nul_arg = StdioMcpServerConfig::new("node", ["bad\0arg"]);
    assert!(nul_arg.validate().is_err());
}

#[test]
fn stderr_ring_buffer_redacts_secrets_before_storing() {
    let mut ring = StderrRingBuffer::default();
    ring.push_line("fatal auth error: Authorization: Bearer super_secret_mcp_tok_999");
    ring.push_line("token=ghp_1234567890abcdef123456");
    let suffix = ring.format_error_suffix();
    assert!(!suffix.contains("super_secret_mcp_tok_999"), "leaked: {suffix}");
    assert!(!suffix.contains("ghp_1234567890abcdef123456"), "leaked: {suffix}");
    assert!(suffix.contains("[REDACTED]"));
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_pool_performs_mcp_handshake_deduplicates_and_captures_stderr() {
    let pool = StdioMcpPool::new();
    // Minimal POSIX shell JSON-RPC mock implementing `initialize`, `notifications/initialized`,
    // and `tools/list`, while emitting a diagnostic line on stderr.
    let mock_script = r#"
echo "mock-mcp-boot-diag" >&2
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n'
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"demo_ping"}]}}\n' "$id"
      ;;
  esac
done
"#;
    let cfg = StdioMcpServerConfig::new("/bin/sh", ["-c", mock_script]);

    // Step-1 fail-fast on empty logical_id or empty method before spawning anything.
    assert!(pool.call_jsonrpc("  ", &cfg, "tools/list", json!({})).await.is_err());
    assert!(pool.call_jsonrpc("srv-a", &cfg, "   ", json!({})).await.is_err());
    assert_eq!(pool.active_process_count().await, 0);

    let resp1 = pool
        .call_jsonrpc("srv-a", &cfg, "tools/list", json!({}))
        .await
        .expect("first tools/list");
    assert_eq!(resp1["tools"][0]["name"], "demo_ping");

    // Second logical ID with identical config deduplicates onto the exact same child process.
    let resp2 = pool
        .call_jsonrpc("srv-b", &cfg, "tools/list", json!({}))
        .await
        .expect("dedup tools/list");
    assert_eq!(resp2["tools"][0]["name"], "demo_ping");
    assert_eq!(pool.active_process_count().await, 1);

    tokio::time::sleep(Duration::from_millis(30)).await;
    let stderr = pool.stderr_tail("srv-a").await;
    assert!(stderr.iter().any(|l| l.contains("mock-mcp-boot-diag")));

    pool.shutdown_all().await;
    assert_eq!(pool.active_process_count().await, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_pool_attaches_stderr_on_crash_and_debounces_failed_start() {
    let pool = StdioMcpPool::new();
    let crash_cfg = StdioMcpServerConfig::new(
        "/bin/sh",
        ["-c", "echo 'fatal-boot-boom Authorization: Bearer sk-secret-12345678' >&2; exit 2"],
    );

    let err1 = pool
        .call_jsonrpc("bad-srv", &crash_cfg, "tools/list", json!({}))
        .await
        .expect_err("crash must fail handshake");
    let msg = err1.to_string();
    assert!(msg.contains("fatal-boot-boom"));
    assert!(!msg.contains("sk-secret-12345678"), "secret leaked in crash error: {msg}");
    assert!(msg.contains("[REDACTED]"));

    // Immediate retry hits 10s failed-start debounce cache.
    let err2 = pool
        .call_jsonrpc("bad-srv", &crash_cfg, "tools/list", json!({}))
        .await
        .expect_err("second call debounced");
    assert!(matches!(err2, StdioMcpError::FailedStartDebounced { .. }));
}
