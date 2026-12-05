use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

async fn raw_http_call(addr: SocketAddr, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect relay");
    stream.write_all(request).await.expect("write req");
    stream.flush().await.expect("flush req");
    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp).await;
    String::from_utf8_lossy(&resp).into_owned()
}

#[tokio::test]
async fn bounded_line_reader_aborts_immediately_without_oom() {
    let oversized = vec![b'A'; 128 * 1024];
    let mut reader = BufReader::new(oversized.as_slice());
    let err = read_line_bounded(&mut reader, 1024)
        .await
        .expect_err("must reject oversized line");
    assert!(matches!(err, RelayError::LineTooLong { limit: 1024 }));
}

#[tokio::test]
async fn relay_enforces_origin_host_bearer_session_isolation_fail_closed_and_ssrf_gates() {
    let relay = LoopbackToolRelay::start(LoopbackToolRelayConfig {
        max_header_bytes: 2048,
        ..Default::default()
    })
    .await
    .expect("start relay");

    // SSRF upstream rejected at registration.
    let ssrf_err = relay
        .register_tool(RelayToolRegistration {
            tool_handle: "internal".into(),
            upstream_url: "http://169.254.169.254/latest/meta-data/".into(),
            allowed_folders: HashSet::new(),
            allow_all_folders: false,
            auth: RelayToolAuth::None,
        })
        .expect_err("SSRF upstream must fail");
    assert!(matches!(
        ssrf_err,
        RelayError::UpstreamPolicyRejected { .. }
    ));

    relay
        .register_tool(RelayToolRegistration {
            tool_handle: "github".into(),
            upstream_url: "https://api.github.com/mcp".into(),
            allowed_folders: ["ws-a".to_string()].into_iter().collect(),
            allow_all_folders: false,
            auth: RelayToolAuth::None,
        })
        .expect("register public tool");

    relay
        .register_bot_grant(BotRelayGrant {
            bot_id: "bot-a".into(),
            owner_id: "owner-a".into(),
            token: "tok-secret-a".into(),
            folder: "ws-a".into(),
            allowed_tools: ["github".to_string()].into_iter().collect(),
            allow_all_tools: false,
        })
        .expect("grant bot-a");
    relay
        .register_bot_grant(BotRelayGrant {
            bot_id: "bot-b".into(),
            owner_id: "owner-b".into(),
            token: "tok-secret-b".into(),
            folder: "ws-a".into(),
            allowed_tools: ["github".to_string()].into_iter().collect(),
            allow_all_tools: false,
        })
        .expect("grant bot-b");
    relay
        .register_bot_grant(BotRelayGrant {
            bot_id: "bot-empty".into(),
            owner_id: "owner-empty".into(),
            token: "tok-secret-empty".into(),
            folder: "ws-a".into(),
            allowed_tools: HashSet::new(),
            allow_all_tools: false,
        })
        .expect("grant bot-empty");

    let addr = relay.addr();

    // 1. Oversized header rejected with 413 and X-Request-Id correlation header.
    let huge_hdr = format!(
        "POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: {}\r\n\r\n",
        "X".repeat(4096)
    );
    let r_413 = raw_http_call(addr, huge_hdr.as_bytes()).await;
    assert!(
        r_413.starts_with("HTTP/1.1 413"),
        "expected 413, got: {r_413}"
    );
    assert!(r_413.contains("X-Request-Id:"));

    // 2. Origin header rejected with 403.
    let r_origin = raw_http_call(
        addr,
        b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\n\r\n",
    )
    .await;
    assert!(r_origin.starts_with("HTTP/1.1 403"));

    // 3. Invalid Bearer rejected with 401 + WWW-Authenticate: Bearer.
    let r_401 = raw_http_call(
        addr,
        b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer wrong\r\nX-Request-Id: req-test-401\r\n\r\n",
    )
    .await;
    assert!(r_401.starts_with("HTTP/1.1 401"));
    assert!(r_401.contains("WWW-Authenticate: Bearer"));
    assert!(r_401.contains("X-Request-Id: req-test-401"));

    // 4. Empty allowed_tools is FAIL-CLOSED (returns 404 CREDENTIAL_ENDED).
    let r_empty = raw_http_call(
        addr,
        b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok-secret-empty\r\n\r\n",
    )
    .await;
    assert!(
        r_empty.starts_with("HTTP/1.1 404"),
        "expected 404 fail-closed, got: {r_empty}"
    );

    // 5. Cross-bot mcp-session-id hijacking blocked with 403.
    {
        let mut guard = relay.state.lock();
        assert!(guard.verify_or_bind_session("sess-shared-1", "bot-a", "github"));
    }
    let r_hijack = raw_http_call(
        addr,
        b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok-secret-b\r\nMcp-Session-Id: sess-shared-1\r\n\r\n",
    )
    .await;
    assert!(
        r_hijack.starts_with("HTTP/1.1 403"),
        "expected 403, got: {r_hijack}"
    );

    // 6. Disallowed method returns 405 with Allow header.
    let r_405 = raw_http_call(
        addr,
        b"PUT /github HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    )
    .await;
    assert!(r_405.starts_with("HTTP/1.1 405"));
    assert!(r_405.contains("Allow: GET, POST, DELETE"));

    // 7. Transfer-Encoding smuggling attempt rejected fail-fast with 400 + actionable message.
    let r_smuggle = raw_http_call(
        addr,
        b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
    )
    .await;
    assert!(
        r_smuggle.starts_with("HTTP/1.1 400"),
        "expected 400 on Transfer-Encoding, got: {r_smuggle}"
    );
    assert!(r_smuggle.contains("Content-Length"));

    relay.shutdown().await;
}

#[tokio::test]
async fn relay_fails_fast_on_invalid_config_grant_and_tool_registration() {
    // Zero rate limit fails fast before binding.
    let cfg_err = LoopbackToolRelay::start(LoopbackToolRelayConfig {
        per_owner_rate_limit: 0,
        ..Default::default()
    })
    .await
    .err()
    .expect("zero rate limit must fail");
    assert!(cfg_err.to_string().contains("per_owner_rate_limit"));

    let relay = LoopbackToolRelay::start(LoopbackToolRelayConfig::default())
        .await
        .expect("start relay");

    // Missing specific field in grant is named clearly.
    let grant_err = relay
        .register_bot_grant(BotRelayGrant {
            bot_id: "bot-1".into(),
            owner_id: "owner-1".into(),
            token: "   ".into(),
            folder: "ws".into(),
            allowed_tools: HashSet::new(),
            allow_all_tools: false,
        })
        .expect_err("blank token must fail");
    assert!(matches!(grant_err, RelayError::InvalidGrant));

    // Invalid tool handle containing '/' fails fast.
    let handle_err = relay
        .register_tool(RelayToolRegistration {
            tool_handle: "bad/handle".into(),
            upstream_url: "https://api.github.com/mcp".into(),
            allowed_folders: HashSet::new(),
            allow_all_folders: true,
            auth: RelayToolAuth::None,
        })
        .expect_err("slash in tool_handle must fail");
    assert!(handle_err.to_string().contains("tool_handle"));

    // Invalid static header name fails fast at registration instead of silently dropping at runtime.
    let mut bad_headers = BTreeMap::new();
    bad_headers.insert("Bad Header Name\r\n".into(), "value".into());
    let hdr_err = relay
        .register_tool(RelayToolRegistration {
            tool_handle: "github".into(),
            upstream_url: "https://api.github.com/mcp".into(),
            allowed_folders: HashSet::new(),
            allow_all_folders: true,
            auth: RelayToolAuth::StaticHeaders(bad_headers),
        })
        .expect_err("invalid static header must fail fast");
    assert!(hdr_err.to_string().contains("StaticHeaders"));

    relay.shutdown().await;
}
