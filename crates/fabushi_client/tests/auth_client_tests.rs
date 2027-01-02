use fabushi_client::config::{ClientConfig, StoredSession};
use fabushi_client::net::http_client::{
    AlipayPollResponse, AlipayStartResponse, EmailRegisterRequest, EmailSendCodeRequest,
    EmailSendCodeResponse, HttpClient,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// --- Serialization & Model Tests ---

#[test]
fn test_alipay_start_response_serde_with_alias() {
    let raw = r#"{
        "attempt_id": "attempt_12345",
        "auth_url": "https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=123",
        "expires_at_ms": 1780000000000
    }"#;
    let res: AlipayStartResponse = serde_json::from_str(raw).expect("Deserialization failed");
    assert_eq!(res.attempt_id, "attempt_12345");
    assert_eq!(
        res.login_url,
        "https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=123"
    );
    assert_eq!(res.expires_at_ms, 1780000000000);
}

#[test]
fn test_alipay_poll_response_lifecycle_states() {
    // 1. Pending state
    let pending_json = r#"{"status": "pending"}"#;
    let poll_pending: AlipayPollResponse = serde_json::from_str(pending_json).unwrap();
    assert!(poll_pending.is_pending());
    assert!(!poll_pending.is_completed());
    assert!(!poll_pending.is_expired());
    assert!(poll_pending.token.is_none());
    assert!(poll_pending.user.is_none());

    // 2. Expired state
    let expired_json = r#"{"status": "expired"}"#;
    let poll_expired: AlipayPollResponse = serde_json::from_str(expired_json).unwrap();
    assert!(poll_expired.is_expired());
    assert!(!poll_expired.is_completed());

    // 3. Completed state
    let complete_json = r#"{
        "status": "complete",
        "token": "sess_token_alipay_999",
        "user": {
            "user_id": 200001,
            "username": "alipay_user_200001",
            "first_name": "支付宝用户",
            "last_name": null,
            "phone": null,
            "photo_url": null
        }
    }"#;
    let poll_complete: AlipayPollResponse = serde_json::from_str(complete_json).unwrap();
    assert!(poll_complete.is_completed());
    assert!(!poll_complete.is_pending());
    assert_eq!(poll_complete.token.as_deref(), Some("sess_token_alipay_999"));
    let user = poll_complete.user.expect("Expected user to be present");
    assert_eq!(user.user_id, 200001);
    assert_eq!(user.first_name, "支付宝用户");
}

#[test]
fn test_email_challenge_request_response_serde() {
    let req = EmailSendCodeRequest {
        email: "alice@example.com".to_string(),
    };
    let json_str = serde_json::to_string(&req).unwrap();
    let decoded: EmailSendCodeRequest = serde_json::from_str(&json_str).unwrap();
    assert_eq!(req, decoded);

    let res_json = r#"{
        "sent": true,
        "cooldown_seconds": 60,
        "expires_in_seconds": 600
    }"#;
    let res: EmailSendCodeResponse = serde_json::from_str(res_json).unwrap();
    assert!(res.sent);
    assert_eq!(res.cooldown_seconds, 60);
    assert_eq!(res.expires_in_seconds, 600);
}

#[test]
fn test_email_register_request_serde() {
    let reg = EmailRegisterRequest {
        email: "bob@example.com".to_string(),
        code: "654321".to_string(),
        username: "bob_master".to_string(),
        password: "SecurePassword123!".to_string(),
        first_name: "Bob".to_string(),
    };
    let reg_json = serde_json::to_string(&reg).unwrap();
    let reg_decoded: EmailRegisterRequest = serde_json::from_str(&reg_json).unwrap();
    assert_eq!(reg, reg_decoded);
}

// --- Live In-Memory Mock Server Integration Tests ---

#[tokio::test]
async fn test_http_client_auth_methods_against_mock_server() {
    let scanned_flag = Arc::new(AtomicBool::new(false));
    let scanned_clone = scanned_flag.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(_) => break,
            };
            let flag = scanned_clone.clone();

            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = match stream.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");

                let (status_line, body) = if first_line.starts_with("POST /api/v1/auth/alipay/start") {
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"attempt_id":"att_mock_001","login_url":"https://auth.example.com/qr","expires_at_ms":1780000000000}"#,
                    )
                } else if first_line.starts_with("POST /api/v1/auth/alipay/simulate-scan") {
                    flag.store(true, Ordering::SeqCst);
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"status":"ok"}"#,
                    )
                } else if first_line.starts_with("GET /api/v1/auth/alipay/poll/att_mock_001") {
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"status":"complete","token":"token_secret_123","user":{"user_id":300001,"username":"alipay_hero","first_name":"Hero"}}"#,
                    )
                } else if first_line.starts_with("POST /api/v1/auth/email/send-code") {
                    if req_text.contains("dup@example.com") {
                        (
                            "HTTP/1.1 409 Conflict",
                            r#"{"error":"email_already_registered"}"#,
                        )
                    } else {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"sent":true,"cooldown_seconds":60,"expires_in_seconds":600}"#,
                        )
                    }
                } else if first_line.starts_with("POST /api/v1/auth/email/register") {
                    if req_text.contains("123456") {
                        (
                            "HTTP/1.1 201 Created",
                            r#"{"user_id":400001,"username":"email_tester","session_id":"sess_email_400001","token":"token_email_secret","first_name":"Tester","created_at":"2026-11-08T00:00:00Z","expires_at":"2026-12-08T00:00:00Z"}"#,
                        )
                    } else {
                        (
                            "HTTP/1.1 400 Bad Request",
                            r#"{"error":"invalid_code"}"#,
                        )
                    }
                } else {
                    (
                        "HTTP/1.1 404 Not Found",
                        r#"{"error":"not_found"}"#,
                    )
                };

                let resp = format!(
                    "{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status_line,
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });

    let client = HttpClient::new(format!("http://{}", addr));

    // 1. Alipay Start
    let start_res = client.alipay_start().await.expect("alipay_start failed");
    assert_eq!(start_res.attempt_id, "att_mock_001");
    assert_eq!(start_res.login_url, "https://auth.example.com/qr");

    // 2. Alipay Simulate Scan
    client
        .alipay_simulate_scan("att_mock_001")
        .await
        .expect("alipay_simulate_scan failed");
    assert!(scanned_flag.load(Ordering::SeqCst));

    // 3. Alipay Poll Completed
    let poll_res = client
        .alipay_poll("att_mock_001")
        .await
        .expect("alipay_poll failed");
    assert!(poll_res.is_completed());
    assert_eq!(poll_res.token.as_deref(), Some("token_secret_123"));
    let u = poll_res.user.expect("expected user");
    assert_eq!(u.user_id, 300001);
    assert_eq!(u.first_name, "Hero");

    // 4. Email Send Code Success
    let send_res = client
        .email_send_code("valid@example.com")
        .await
        .expect("email_send_code failed");
    assert!(send_res.sent);
    assert_eq!(send_res.cooldown_seconds, 60);

    // 5. Email Send Code Duplicate (409 Conflict)
    let dup_err = client.email_send_code("dup@example.com").await;
    assert!(dup_err.is_err(), "Expected 409 conflict error");

    // 6. Email Register
    let reg_req = EmailRegisterRequest {
        email: "valid@example.com".to_string(),
        code: "123456".to_string(),
        username: "email_tester".to_string(),
        password: "PassWord123!".to_string(),
        first_name: "Tester".to_string(),
    };
    let reg_res = client.email_register(&reg_req).await.expect("email_register failed");
    assert_eq!(reg_res.username, "email_tester");
    assert_eq!(reg_res.token, "token_email_secret");
}

// --- Non-Tokio Context & Session POSIX 0600 Mode ---

#[test]
fn test_auth_client_save_session_0600_mode() {
    let temp_dir = tempfile::tempdir().unwrap();
    unsafe {
        std::env::set_var("HOME", temp_dir.path());
    }

    let session = StoredSession {
        server_url: "http://127.0.0.1:8080".to_string(),
        user_id: 500001,
        username: "saved_user".to_string(),
        token: "secret_session_token_xyz".to_string(),
        session_id: "sess_500001".to_string(),
        created_at_ms: chrono::Utc::now().timestamp_millis(),
    };

    ClientConfig::save_session(&session).expect("save_session failed");
    let session_path = ClientConfig::get_session_path();
    assert!(session_path.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&session_path).unwrap();
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "Saved session must be strictly 0600");
    }

    let loaded = ClientConfig::load_session().expect("Failed to load saved session");
    assert_eq!(loaded, session);
}

#[tokio::test]
async fn test_fabushi_alipay_web_auth_bridge_and_cli_session_sync() {
    use std::sync::atomic::AtomicUsize;

    let synced_uid = Arc::new(parking_lot::Mutex::new(String::new()));
    let synced_uid_clone = synced_uid.clone();
    let start_call_count = Arc::new(AtomicUsize::new(0));
    let start_call_clone = start_call_count.clone();
    let retry_cli_consumed = Arc::new(AtomicBool::new(false));
    let retry_cli_clone = retry_cli_consumed.clone();
    let retry_sync_attempts = Arc::new(AtomicUsize::new(0));
    let retry_sync_clone = retry_sync_attempts.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(_) => break,
            };
            let uid_store = synced_uid_clone.clone();
            let start_counter = start_call_clone.clone();
            let cli_consumed = retry_cli_clone.clone();
            let sync_attempts = retry_sync_clone.clone();

            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = match stream.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");

                let (status_line, body) = if first_line.starts_with("POST /api/v1/auth/alipay/start") {
                    let seq = start_counter.fetch_add(1, Ordering::SeqCst);
                    match seq {
                        0 => (
                            "HTTP/1.1 200 OK",
                            r#"{"attempt_id":"att_fb_999","auth_url":"https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=20210001&state=placeholder","expires_at_ms":1790000000000}"#,
                        ),
                        1 => (
                            "HTTP/1.1 200 OK",
                            r#"{"attempt_id":"att_fb_expired_404","auth_url":"https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=20210001&state=placeholder","expires_at_ms":1790000000000}"#,
                        ),
                        _ => (
                            "HTTP/1.1 200 OK",
                            r#"{"attempt_id":"att_fb_retry_once","auth_url":"https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=20210001&state=placeholder","expires_at_ms":1790000000000}"#,
                        ),
                    }
                } else if first_line.starts_with("GET /api/auth/alipay/login-url?platform=cli") {
                    let seq = start_counter.load(Ordering::SeqCst);
                    match seq {
                        1 => (
                            "HTTP/1.1 200 OK",
                            r#"{"authUrl":"https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=2021005193647715&scope=auth_user&redirect_uri=https%3A%2F%2Fapi.ombhrum.com%2Fapi%2Fauth%2Falipay%2Fcallback&state=fb_real_state_777","state":"fb_real_state_777","appId":"2021005193647715","platform":"web"}"#,
                        ),
                        2 => (
                            "HTTP/1.1 200 OK",
                            r#"{"authUrl":"https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=2021005193647715&state=fb_state_missing_404","state":"fb_state_missing_404","appId":"2021005193647715","platform":"web"}"#,
                        ),
                        _ => (
                            "HTTP/1.1 200 OK",
                            r#"{"authUrl":"https://openauth.alipay.com/oauth2/publicAppAuthorize.htm?app_id=2021005193647715&state=fb_state_onetime_888","state":"fb_state_onetime_888","appId":"2021005193647715","platform":"web"}"#,
                        ),
                    }
                } else if first_line.starts_with("GET /api/auth/alipay/cli-session?state=fb_real_state_777") {
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"success":true,"status":"complete","accessToken":"fb_jwt_token","username":"fabushi_alipay_master","user":{"id":88801,"username":"fabushi_alipay_master","alipayUserId":"2088102199998888","alipayNickname":"大乘行者"}}"#,
                    )
                } else if first_line.starts_with("GET /api/auth/alipay/cli-session?state=fb_state_missing_404") {
                    (
                        "HTTP/1.1 404 Not Found",
                        r#"{"error":"登录状态不存在或已过期"}"#,
                    )
                } else if first_line.starts_with("GET /api/auth/alipay/cli-session?state=fb_state_onetime_888") {
                    // Simulate Fabushi D1 atomic one-time state deletion: first call returns 200 complete, subsequent calls return 404
                    if !cli_consumed.swap(true, Ordering::SeqCst) {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"success":true,"status":"complete","accessToken":"fb_jwt_onetime","username":"onetime_user","user":{"id":88802,"username":"onetime_user","alipayUserId":"2088102177776666","alipayNickname":"般若行者"}}"#,
                        )
                    } else {
                        (
                            "HTTP/1.1 404 Not Found",
                            r#"{"error":"登录状态不存在或已过期"}"#,
                        )
                    }
                } else if first_line.starts_with("POST /api/v1/auth/alipay/simulate-scan") {
                    if req_text.contains("2088102199998888") {
                        *uid_store.lock() = "2088102199998888".to_string();
                        ("HTTP/1.1 200 OK", r#"{"status":"completed"}"#)
                    } else if req_text.contains("2088102177776666") {
                        let attempt_no = sync_attempts.fetch_add(1, Ordering::SeqCst);
                        if attempt_no == 0 {
                            // First simulate-scan fails transiently
                            ("HTTP/1.1 503 Service Unavailable", r#"{"error":"transient_failure"}"#)
                        } else {
                            ("HTTP/1.1 200 OK", r#"{"status":"completed"}"#)
                        }
                    } else {
                        ("HTTP/1.1 200 OK", r#"{"status":"completed"}"#)
                    }
                } else if first_line.starts_with("GET /api/v1/auth/alipay/poll/att_fb_999") {
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"status":"completed","session":{"user_id":88801,"username":"alipay_20881021","first_name":"大乘行者","session_id":"sess_fb_88801","token":"gpui_token_real_88801"}}"#,
                    )
                } else if first_line.starts_with("GET /api/v1/auth/alipay/poll/att_fb_retry_once") {
                    if sync_attempts.load(Ordering::SeqCst) >= 2 {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"status":"completed","session":{"user_id":88802,"username":"alipay_20881021","first_name":"般若行者","session_id":"sess_fb_88802","token":"gpui_token_onetime_88802"}}"#,
                        )
                    } else {
                        ("HTTP/1.1 200 OK", r#"{"status":"pending"}"#)
                    }
                } else {
                    ("HTTP/1.1 404 Not Found", r#"{"error":"not_found"}"#)
                };

                let resp = format!(
                    "{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status_line,
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });

    let base = format!("http://{}", addr);
    unsafe {
        std::env::set_var("FABUSHI_AUTH_BASE_URL", &base);
    }
    let client = HttpClient::new(base);

    // 1. Normal Fabushi Alipay OAuth URL upgrade + cli-session completion sync
    let start_res = client.alipay_start().await.expect("alipay_start must succeed");
    assert_eq!(start_res.attempt_id, "att_fb_999");
    assert!(
        start_res.login_url.contains("app_id=2021005193647715")
            && start_res.login_url.contains("state=fb_real_state_777"),
        "Must upgrade login_url to real Fabushi Alipay OAuth URL, got: {}",
        start_res.login_url
    );

    let poll_res = client
        .alipay_poll("att_fb_999")
        .await
        .expect("alipay_poll must succeed");
    assert!(poll_res.is_completed());
    assert_eq!(synced_uid.lock().as_str(), "2088102199998888");
    assert_eq!(poll_res.token.as_deref(), Some("gpui_token_real_88801"));

    // 2. Expired / 404 Fabushi cli-session state must return is_expired() immediately
    let start_expired = client.alipay_start().await.expect("second alipay_start must succeed");
    assert_eq!(start_expired.attempt_id, "att_fb_expired_404");
    let poll_expired = client
        .alipay_poll("att_fb_expired_404")
        .await
        .expect("alipay_poll on 404 state must return expired response");
    assert!(
        poll_expired.is_expired(),
        "HTTP 404 from Fabushi cli-session must be surfaced as expired, got status={}",
        poll_expired.status
    );

    // 3. One-time Fabushi cli-session token resilience when simulate-scan fails transiently on first try
    let start_retry = client.alipay_start().await.expect("third alipay_start must succeed");
    assert_eq!(start_retry.attempt_id, "att_fb_retry_once");
    let poll_retry = client
        .alipay_poll("att_fb_retry_once")
        .await
        .expect("alipay_poll with transient simulate-scan error must recover");
    unsafe {
        std::env::remove_var("FABUSHI_AUTH_BASE_URL");
    }
    assert!(
        poll_retry.is_completed(),
        "One-time Fabushi cli-session must not be lost on transient simulate-scan failure"
    );
    assert_eq!(
        poll_retry.token.as_deref(),
        Some("gpui_token_onetime_88802")
    );
    assert!(
        retry_sync_attempts.load(Ordering::SeqCst) >= 2,
        "Expected simulate-scan retry on transient 503 failure"
    );
}

#[tokio::test]
async fn test_email_send_code_handles_server_epoch_ms_fields_without_overflow() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let body = r#"{"ok":true,"expires_at_ms":1794179710238,"resend_after_ms":1794179170238,"debug_code":"654321"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let client = HttpClient::new(format!("http://{}", addr));
    let res = client
        .email_send_code("user@example.com")
        .await
        .expect("email_send_code must not overflow u32 when server returns expires_at_ms/resend_after_ms");
    assert!(res.sent);
    assert_eq!(res.cooldown_seconds, 60);
    assert_eq!(res.expires_in_seconds, 600);
    assert_eq!(res.debug_code.as_deref(), Some("654321"));
}

#[test]
fn test_alipay_poll_response_failed_and_cancelled_states() {
    let failed_json = r#"{
        "status": "failed",
        "error": "alipay_auth_failed",
        "message": "支付宝身份验证未完成，请刷新二维码重试"
    }"#;
    let poll_failed: AlipayPollResponse = serde_json::from_str(failed_json).unwrap();
    assert!(poll_failed.is_failed());
    assert!(poll_failed.is_terminal_failure());
    assert!(!poll_failed.is_cancelled());
    assert!(!poll_failed.is_expired());
    assert!(!poll_failed.is_pending());
    assert_eq!(
        poll_failed.message.as_deref(),
        Some("支付宝身份验证未完成，请刷新二维码重试")
    );
    assert_eq!(poll_failed.error.as_deref(), Some("alipay_auth_failed"));

    for cancelled_raw in [
        r#"{"status":"cancelled","message":"已取消支付宝授权"}"#,
        r#"{"status":"canceled","message":"Authorization canceled"}"#,
    ] {
        let poll_cancelled: AlipayPollResponse = serde_json::from_str(cancelled_raw).unwrap();
        assert!(poll_cancelled.is_cancelled());
        assert!(poll_cancelled.is_terminal_failure());
        assert!(!poll_cancelled.is_failed());
        assert!(!poll_cancelled.is_expired());
    }
}

#[tokio::test]
async fn test_alipay_start_fallback_uses_oauth_callback_and_poll_preserves_terminal_statuses() {
    use std::sync::atomic::AtomicUsize;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let start_counter = Arc::new(AtomicUsize::new(0));
    let start_counter_srv = start_counter.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let start_counter_srv = start_counter_srv.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");

                let (status_line, body) = if first_line.starts_with("POST /api/auth/oauth/start") {
                    let idx = start_counter_srv.fetch_add(1, Ordering::SeqCst);
                    if idx == 0 {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"attemptId":"up_fail_1","authorizationUrl":"https://api.ombhrum.com/api/internal/auth-provider/alipay/authorize?state=fbs_11112222333344445555666677778888","expiresAt":1899999999000}"#.to_string(),
                        )
                    } else {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"attemptId":"up_cancel_2","authorizationUrl":"https://api.ombhrum.com/api/internal/auth-provider/alipay/authorize?state=fbs_aaaa2222333344445555666677778888","expiresAt":1899999999000}"#.to_string(),
                        )
                    }
                } else if first_line.starts_with("GET /api/auth/oauth/attempts/up_fail_1") {
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"status":"failed","message":"支付宝授权未完成，请重试"}"#.to_string(),
                    )
                } else if first_line.starts_with("GET /api/auth/oauth/attempts/up_cancel_2") {
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"status":"cancelled","message":"用户取消了支付宝授权"}"#.to_string(),
                    )
                } else {
                    ("HTTP/1.1 404 Not Found", r#"{"error":"not_found"}"#.to_string())
                };

                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });

    let gateway_base = format!("http://{}", addr);
    // Point fallback gateway at our local mock server and use an unreachable non-127.0.0.1 primary
    // address so primary alipay_start fails fast and falls back to the canonical OAuth gateway.
    unsafe {
        std::env::set_var("FABUSHI_CLOUD_GATEWAY_URL", &gateway_base);
    }
    let client = HttpClient::new("http://127.0.0.2:1".to_string());

    let start_fail = client
        .alipay_start()
        .await
        .expect("fallback alipay_start should succeed");
    assert_eq!(start_fail.attempt_id, "fbs_direct_up_fail_1");
    assert!(
        start_fail.login_url.contains("api%2Fauth%2Foauth%2Fcallback"),
        "fallback login_url must target /api/auth/oauth/callback, got: {}",
        start_fail.login_url
    );
    assert!(
        !start_fail.login_url.contains("api%2Fauth%2Falipay%2Fcallback")
            && !start_fail.login_url.contains("workers.dev"),
        "fallback login_url must never use /api/auth/alipay/callback or workers.dev: {}",
        start_fail.login_url
    );
    let state_idx = start_fail
        .login_url
        .find("state=fbs_11112222333344445555666677778888")
        .expect("state must appear in fallback login_url");
    let redirect_idx = start_fail
        .login_url
        .find("redirect_uri=")
        .expect("redirect_uri must appear in fallback login_url");
    assert!(
        state_idx < redirect_idx,
        "state must precede redirect_uri: {}",
        start_fail.login_url
    );

    let poll_fail = client
        .alipay_poll(&start_fail.attempt_id)
        .await
        .expect("fallback alipay_poll on failed attempt should return failed status");
    assert!(
        poll_fail.is_failed(),
        "expected failed status, got: {}",
        poll_fail.status
    );
    assert_eq!(
        poll_fail.message.as_deref(),
        Some("支付宝授权未完成，请重试")
    );

    let start_cancel = client
        .alipay_start()
        .await
        .expect("second fallback alipay_start should succeed");
    assert_eq!(start_cancel.attempt_id, "fbs_direct_up_cancel_2");
    let poll_cancel = client
        .alipay_poll(&start_cancel.attempt_id)
        .await
        .expect("fallback alipay_poll on cancelled attempt should return cancelled status");
    unsafe {
        std::env::remove_var("FABUSHI_CLOUD_GATEWAY_URL");
    }
    assert!(
        poll_cancel.is_cancelled(),
        "expected cancelled status, got: {}",
        poll_cancel.status
    );
    assert_eq!(
        poll_cancel.message.as_deref(),
        Some("用户取消了支付宝授权")
    );
}

mod egress_guard_integration_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::extract::State;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use fabushi_client::net::billing_client::BillingClient;
    use fabushi_client::{
        BillingPaymentRail, BillingPlanId, CheckoutRequest, ClientConfig, ClientProxyConfig, EgressGuardConfig,
        EgressGuardMode, EgressIpKind, HttpClient, LoginRequest, RegisterRequest,
        ResidentialProxyConfig, TelegramClient,
    };
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[derive(Clone)]
    struct MockEgressState {
        probe_payload: Arc<parking_lot::RwLock<Value>>,
        login_hits: Arc<AtomicUsize>,
        register_hits: Arc<AtomicUsize>,
        checkout_hits: Arc<AtomicUsize>,
        health_hits: Arc<AtomicUsize>,
    }

    async fn spawn_mock_backend(initial_probe: Value) -> (String, MockEgressState) {
        let state = MockEgressState {
            probe_payload: Arc::new(parking_lot::RwLock::new(initial_probe)),
            login_hits: Arc::new(AtomicUsize::new(0)),
            register_hits: Arc::new(AtomicUsize::new(0)),
            checkout_hits: Arc::new(AtomicUsize::new(0)),
            health_hits: Arc::new(AtomicUsize::new(0)),
        };
        let app_state = state.clone();
        let router = Router::new()
            .route(
                "/mock-ipinfo",
                get(|State(st): State<MockEgressState>| async move {
                    let body = st.probe_payload.read().clone();
                    Json(body)
                }),
            )
            .route(
                "/health",
                get(|State(st): State<MockEgressState>| async move {
                    st.health_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"ok": true}))
                }),
            )
            .route(
                "/api/v1/auth/login",
                post(|State(st): State<MockEgressState>| async move {
                    st.login_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "user_id": 100001,
                        "username": "bhrumom",
                        "session_id": "sess_res_1",
                        "token": "tok_res_1",
                        "first_name": "Bhrum"
                    }))
                }),
            )
            .route(
                "/api/v1/auth/register",
                post(|State(st): State<MockEgressState>| async move {
                    st.register_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "user_id": 100002,
                        "username": "new_user",
                        "session_id": "sess_res_2",
                        "token": "tok_res_2"
                    }))
                }),
            )
            .route(
                "/api/v1/billing/checkout/subscription",
                post(|State(st): State<MockEgressState>| async move {
                    st.checkout_hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "order_id": "ord_sub_1",
                        "rail": "stripe",
                        "checkout_url": "https://checkout.stripe.com/c/pay/cs_test_123"
                    }))
                }),
            )
            .with_state(app_state);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}"), state)
    }

    /// Spawns a real RFC 1928 + RFC 1929 authenticated SOCKS5 server forwarding TCP to target.
    async fn spawn_mock_socks5_residential_proxy(
        expected_user: &'static str,
        expected_pass: &'static str,
    ) -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind socks5");
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_loop = Arc::clone(&accepted);

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let counter = Arc::clone(&accepted_loop);
                tokio::spawn(async move {
                    let mut hdr = [0u8; 2];
                    if stream.read_exact(&mut hdr).await.is_err() || hdr[0] != 0x05 {
                        return;
                    }
                    let mut methods = vec![0u8; hdr[1] as usize];
                    if stream.read_exact(&mut methods).await.is_err() {
                        return;
                    }
                    if !methods.contains(&0x02) {
                        let _ = stream.write_all(&[0x05, 0xFF]).await;
                        return;
                    }
                    if stream.write_all(&[0x05, 0x02]).await.is_err() {
                        return;
                    }
                    let mut ver_ulen = [0u8; 2];
                    if stream.read_exact(&mut ver_ulen).await.is_err() || ver_ulen[0] != 0x01 {
                        return;
                    }
                    let mut ubytes = vec![0u8; ver_ulen[1] as usize];
                    if stream.read_exact(&mut ubytes).await.is_err() {
                        return;
                    }
                    let mut plen = [0u8; 1];
                    if stream.read_exact(&mut plen).await.is_err() {
                        return;
                    }
                    let mut pbytes = vec![0u8; plen[0] as usize];
                    if stream.read_exact(&mut pbytes).await.is_err() {
                        return;
                    }
                    if ubytes != expected_user.as_bytes() || pbytes != expected_pass.as_bytes() {
                        let _ = stream.write_all(&[0x01, 0x01]).await;
                        return;
                    }
                    if stream.write_all(&[0x01, 0x00]).await.is_err() {
                        return;
                    }
                    let mut cmd = [0u8; 4];
                    if stream.read_exact(&mut cmd).await.is_err() || cmd[1] != 0x01 {
                        return;
                    }
                    let host = match cmd[3] {
                        0x01 => {
                            let mut ip = [0u8; 4];
                            if stream.read_exact(&mut ip).await.is_err() {
                                return;
                            }
                            std::net::Ipv4Addr::from(ip).to_string()
                        }
                        0x03 => {
                            let mut dlen = [0u8; 1];
                            if stream.read_exact(&mut dlen).await.is_err() {
                                return;
                            }
                            let mut dom = vec![0u8; dlen[0] as usize];
                            if stream.read_exact(&mut dom).await.is_err() {
                                return;
                            }
                            String::from_utf8_lossy(&dom).to_string()
                        }
                        _ => return,
                    };
                    let mut pbuf = [0u8; 2];
                    if stream.read_exact(&mut pbuf).await.is_err() {
                        return;
                    }
                    let target_port = u16::from_be_bytes(pbuf);
                    let Ok(mut upstream) = TcpStream::connect((host.as_str(), target_port)).await
                    else {
                        let _ = stream
                            .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                            .await;
                        return;
                    };
                    counter.fetch_add(1, Ordering::SeqCst);
                    if stream
                        .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                });
            }
        });

        (port, accepted)
    }

    /// Spawns a 1st-hop HTTP CONNECT proxy (simulating `127.0.0.1:18081` local_proxy.py on Muse VM).
    async fn spawn_mock_first_hop_http_connect_proxy() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http proxy");
        let port = listener.local_addr().unwrap().port();
        let connect_tunnels = Arc::new(AtomicUsize::new(0));
        let tunnels_loop = Arc::clone(&connect_tunnels);

        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let counter = Arc::clone(&tunnels_loop);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut b = [0u8; 1024];
                    loop {
                        let Ok(n) = client.read(&mut b).await else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&b[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let hdr = String::from_utf8_lossy(&buf);
                    let first = hdr.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    if parts.next() != Some("CONNECT") {
                        let _ = client
                            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")
                            .await;
                        return;
                    }
                    let Some(authority) = parts.next() else { return };
                    let Ok(mut upstream) = TcpStream::connect(authority).await else {
                        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                        return;
                    };
                    counter.fetch_add(1, Ordering::SeqCst);
                    if client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                });
            }
        });

        (port, connect_tunnels)
    }

    #[tokio::test]
    async fn datacenter_fastly_exit_blocks_login_register_and_card_checkout_fail_closed() {
        let (base_url, mock_state) = spawn_mock_backend(json!({
            "ip": "87.81.226.74",
            "city": "New York City",
            "region": "New York",
            "country": "US",
            "org": "AS394192 Fastly, Inc."
        }))
        .await;

        let guard_cfg = EgressGuardConfig {
            mode: EgressGuardMode::ResidentialSensitive,
            probe_ttl_secs: 60,
            probe_url_override: Some(format!("{base_url}/mock-ipinfo")),
            enforce_on_loopback_targets: true,
        };

        let http = HttpClient::new_with_egress(
            base_url.clone(),
            Duration::from_secs(5),
            None,
            None,
            None,
            None,
            guard_cfg,
        );

        let snap = http.probe_egress_now().await.expect("probe must return snapshot");
        assert_eq!(snap.kind, EgressIpKind::Datacenter);
        assert_eq!(snap.asn.as_deref(), Some("AS394192"));

        // Non-sensitive health check remains permitted in ResidentialSensitive mode.
        assert!(http.check_health().await.expect("health allowed"));
        assert_eq!(mock_state.health_hits.load(Ordering::SeqCst), 1);

        // Login MUST be blocked fail-closed BEFORE sending credentials to the server.
        let login_err = http
            .login(&LoginRequest {
                username: "bhrumom".into(),
                password: "secret".into(),
                device_name: "test".into(),
            })
            .await
            .expect_err("datacenter exit must block login");
        let msg = login_err.to_string();
        assert!(msg.contains("AS394192"), "error must report detected ASN: {msg}");
        assert!(msg.contains("87.81.226.74"), "error must report detected IP: {msg}");
        assert_eq!(
            mock_state.login_hits.load(Ordering::SeqCst),
            0,
            "zero login packets may hit server when blocked by Egress Guard"
        );

        // Registration MUST be blocked fail-closed.
        let reg_err = http
            .register(&RegisterRequest {
                username: "new_user".into(),
                password: "secret".into(),
                first_name: "New".into(),
                device_name: "test".into(),
            })
            .await
            .expect_err("datacenter exit must block register");
        assert!(reg_err.to_string().contains("auth.register"));
        assert_eq!(mock_state.register_hits.load(Ordering::SeqCst), 0);

        // Billing subscription / card checkout MUST be blocked fail-closed.
        let billing = BillingClient::new(http.clone()).with_token("tok_existing");
        let bill_err = billing
            .checkout_subscription(&CheckoutRequest {
                plan_id: Some(BillingPlanId::GoPlus),
                rail: BillingPaymentRail::Stripe,
                seat_count: None,
                amount_usd_micros: None,
                currency: None,
                duration_days: None,
                idempotency_key: None,
                success_url: None,
                cancel_url: None,
            })
            .await
            .expect_err("datacenter exit must block checkout");
        assert_eq!(bill_err.api_code(), Some("egress_guard_blocked"));
        assert_eq!(mock_state.checkout_hits.load(Ordering::SeqCst), 0);

        // Switching to ResidentialStrictAll blocks even non-sensitive check_health!
        http.set_egress_guard_config(EgressGuardConfig {
            mode: EgressGuardMode::ResidentialStrictAll,
            probe_ttl_secs: 60,
            probe_url_override: Some(format!("{base_url}/mock-ipinfo")),
            enforce_on_loopback_targets: true,
        });
        let strict_health_err = http
            .check_health()
            .await
            .expect_err("strict_all must block all requests on datacenter exit");
        assert!(strict_health_err.to_string().contains("AS394192"));
        assert_eq!(mock_state.health_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn chained_external_socks5_residential_proxy_succeeds_and_never_falls_back_when_down() {
        let (base_url, mock_state) = spawn_mock_backend(json!({
            "ip": "71.83.142.19",
            "city": "Los Angeles",
            "region": "California",
            "country": "US",
            "org": "AS20115 Charter Communications Inc"
        }))
        .await;

        let (first_hop_port, first_hop_tunnels) = spawn_mock_first_hop_http_connect_proxy().await;
        let (socks_port, socks_tunnels) =
            spawn_mock_socks5_residential_proxy("res_user", "res_pass_99").await;

        let res_cfg = ResidentialProxyConfig::from_urls(
            &format!("socks5://res_user:res_pass_99@127.0.0.1:{socks_port}"),
            Some(&format!("http://127.0.0.1:{first_hop_port}")),
        )
        .expect("valid chained residential config");

        let client_cfg = ClientConfig {
            server_url: base_url.clone(),
            http_timeout_secs: 5,
            max_reconnect_attempts: 0,
            proxy: Some(ClientProxyConfig::http("127.0.0.1", first_hop_port)),
            residential_proxy: Some(res_cfg),
            egress_guard: EgressGuardConfig {
                mode: EgressGuardMode::ResidentialStrictAll,
                probe_ttl_secs: 60,
                probe_url_override: Some(format!("{base_url}/mock-ipinfo")),
                enforce_on_loopback_targets: true,
            },
            ..Default::default()
        };

        let tg = TelegramClient::new(client_cfg);
        let probe = tg
            .http_client
            .probe_egress_now()
            .await
            .expect("probe through chained socks5");
        assert_eq!(probe.kind, EgressIpKind::Residential);
        assert_eq!(probe.asn.as_deref(), Some("AS20115"));

        // Login succeeds strictly through 1st-hop CONNECT -> 2nd-hop SOCKS5 residential proxy.
        let auth = tg
            .login(&LoginRequest {
                username: "bhrumom".into(),
                password: "pw".into(),
                device_name: "vm".into(),
            })
            .await
            .expect("login allowed on verified residential exit");
        assert_eq!(auth.username, "bhrumom");
        assert!(first_hop_tunnels.load(Ordering::SeqCst) >= 2);
        assert!(socks_tunnels.load(Ordering::SeqCst) >= 2);
        let hits_before_failure = mock_state.login_hits.load(Ordering::SeqCst);
        assert_eq!(hits_before_failure, 1);

        // Now point residential_proxy to an unreachable port (or wrong credentials) while keeping
        // the working 1st-hop proxy alive: MUST fail-closed with ZERO fallback to 1st-hop or direct!
        let dead_res = ResidentialProxyConfig::from_urls(
            "socks5://res_user:wrong_pass@127.0.0.1:1",
            Some(&format!("http://127.0.0.1:{first_hop_port}")),
        )
        .expect("parse dead residential proxy");
        tg.apply_residential_proxy(Some(dead_res))
            .expect("bridge updates to dead upstream");

        let fail_err = tg
            .login(&LoginRequest {
                username: "bhrumom".into(),
                password: "pw".into(),
                device_name: "vm".into(),
            })
            .await
            .expect_err("dead residential proxy must fail-closed without fallback");
        assert!(
            fail_err.to_string().contains("Fail-Closed")
                || fail_err.to_string().contains("fail-closed"),
            "unexpected error: {fail_err}"
        );
        assert_eq!(
            mock_state.login_hits.load(Ordering::SeqCst),
            hits_before_failure,
            "zero requests may leak directly or via first-hop datacenter proxy when residential proxy fails"
        );
    }
}
