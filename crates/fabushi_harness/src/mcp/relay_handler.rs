//! HTTP/1.1 connection handler for [`super::tool_relay::LoopbackToolRelay`].

use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::relay_http::{
    is_valid_loopback_host_header, read_http_request_head, write_simple_response_with_headers,
};
use super::tool_relay::{
    BotRelayGrant, LoopbackToolRelayConfig, RelayError, RelayState, RelayToolAuth,
    RelayToolRegistration,
};
use crate::engine::p0::bounded_diag_snippet;
use crate::security::http_client::SafeHttpClient;
use crate::security::policy::HttpPolicyError;

pub(super) async fn handle_connection(
    stream: TcpStream,
    state: Arc<Mutex<RelayState>>,
    cfg: Arc<LoopbackToolRelayConfig>,
    http_client: Arc<SafeHttpClient>,
) -> Result<(), RelayError> {
    let started = Instant::now();
    let fallback_req_id = format!("rly_{}", uuid::Uuid::new_v4().simple());
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    // Bounded header read under timeout.
    let parsed = tokio::time::timeout(
        cfg.header_read_timeout,
        read_http_request_head(&mut reader, cfg.max_header_bytes),
    )
    .await;

    let head = match parsed {
        Ok(Ok(head)) => head,
        Ok(Err(RelayError::LineTooLong { limit })) => {
            tracing::warn!(
                request_id = %fallback_req_id,
                limit,
                status = 413,
                phase = "relay_parse_head",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "relay_header_too_large",
                "Rejected oversized loopback relay HTTP header"
            );
            write_simple_response_with_headers(
                &mut write_half,
                413,
                "Payload Too Large",
                &fallback_req_id,
                &[],
                &format!("Header exceeded {limit} byte limit"),
            )
            .await?;
            return Ok(());
        }
        Ok(Err(RelayError::MalformedRequest(reason))) => {
            tracing::warn!(
                request_id = %fallback_req_id,
                status = 400,
                phase = "relay_parse_head",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "relay_malformed_request",
                error = %bounded_diag_snippet(&reason, 200),
                "Rejected malformed loopback relay HTTP request"
            );
            write_simple_response_with_headers(
                &mut write_half,
                400,
                "Bad Request",
                &fallback_req_id,
                &[],
                &reason,
            )
            .await?;
            return Ok(());
        }
        Ok(Err(_)) | Err(_) => {
            write_simple_response_with_headers(
                &mut write_half,
                400,
                "Bad Request",
                &fallback_req_id,
                &[],
                "Malformed or timed-out HTTP/1.1 request head. Fix: send complete HTTP/1.1 headers within timeout",
            )
            .await?;
            return Ok(());
        }
    };

    let req_id = head.request_id.clone().unwrap_or(fallback_req_id);

    // Gate 1: Reject ANY Origin header.
    if head.has_origin {
        tracing::warn!(
            request_id = %req_id,
            status = 403,
            phase = "relay_origin_gate",
            elapsed_ms = started.elapsed().as_millis() as u64,
            error_code = "relay_origin_forbidden",
            "Blocked browser-originated request to loopback tool relay"
        );
        write_simple_response_with_headers(
            &mut write_half,
            403,
            "Forbidden",
            &req_id,
            &[],
            "Not allowed.",
        )
        .await?;
        return Ok(());
    }

    // Gate 2: Require single valid loopback Host header.
    if head.host_count != 1
        || !head
            .host
            .as_deref()
            .is_some_and(is_valid_loopback_host_header)
    {
        tracing::warn!(
            request_id = %req_id,
            host_count = head.host_count,
            status = 403,
            phase = "relay_host_gate",
            elapsed_ms = started.elapsed().as_millis() as u64,
            error_code = "relay_invalid_host",
            "Blocked loopback relay request with missing, duplicate, or non-loopback Host header"
        );
        write_simple_response_with_headers(
            &mut write_half,
            403,
            "Forbidden",
            &req_id,
            &[],
            "Not allowed.",
        )
        .await?;
        return Ok(());
    }

    // Gate 3: Allow ONLY POST, GET, DELETE.
    if !matches!(head.method.as_str(), "POST" | "GET" | "DELETE") {
        write_simple_response_with_headers(
            &mut write_half,
            405,
            "Method Not Allowed",
            &req_id,
            &[("Allow", "GET, POST, DELETE")],
            "Method not allowed. Fix: use GET, POST, or DELETE",
        )
        .await?;
        return Ok(());
    }

    // Gate 4: Constant-time Bearer verification.
    let Some(bearer) = head
        .authorization
        .as_deref()
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        write_simple_response_with_headers(
            &mut write_half,
            401,
            "Unauthorized",
            &req_id,
            &[("WWW-Authenticate", "Bearer")],
            "Missing bearer token. Fix: pass `Authorization: Bearer <bot_grant_token>`",
        )
        .await?;
        return Ok(());
    };

    let tool_handle = head
        .path
        .trim_start_matches('/')
        .split(['/', '?'])
        .next()
        .unwrap_or("")
        .to_string();

    let auth_result: Result<
        (
            BotRelayGrant,
            CancellationToken,
            RelayToolRegistration,
            Arc<Semaphore>,
        ),
        (u16, &'static str, &'static str, &'static str),
    > = {
        let mut guard = state.lock();
        if let Some((grant, cancel)) = guard.authenticate_token(bearer) {
            if cancel.is_cancelled() {
                Err((
                    401,
                    "Unauthorized",
                    "Bot grant revoked",
                    "relay_grant_revoked",
                ))
            } else if head.mcp_session_id.as_deref().is_some_and(|sess_id| {
                !guard.verify_or_bind_session(sess_id, &grant.bot_id, &tool_handle)
            }) {
                Err((
                    403,
                    "Forbidden",
                    "mcp-session-id belongs to another bot",
                    "relay_session_hijack_blocked",
                ))
            } else {
                let tool_allowed =
                    grant.allow_all_tools || grant.allowed_tools.contains(&tool_handle);
                match guard.tools.get(&tool_handle).cloned() {
                    Some(tool_reg)
                        if tool_allowed
                            && (tool_reg.allow_all_folders
                                || tool_reg.allowed_folders.contains(&grant.folder)) =>
                    {
                        match guard.admit_owner(&grant.owner_id, &cfg) {
                            Some(sem) => Ok((grant, cancel, tool_reg, sem)),
                            None => Err((
                                429,
                                "Too Many Requests",
                                "Rate limited",
                                "relay_rate_limited",
                            )),
                        }
                    }
                    _ => Err((404, "Not Found", "CREDENTIAL_ENDED", "relay_tool_denied")),
                }
            }
        } else {
            Err((
                401,
                "Unauthorized",
                "Invalid bearer token",
                "relay_invalid_bearer",
            ))
        }
    };

    let (grant, cancel, tool_reg, sem) = match auth_result {
        Ok(tuple) => tuple,
        Err((status, reason, body, error_code)) => {
            tracing::warn!(
                request_id = %req_id,
                tool = %tool_handle,
                method = %head.method,
                status,
                phase = "relay_authorize",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code,
                "Loopback relay rejected request at authorization gate"
            );
            let extra: &[(&str, &str)] = match status {
                401 => &[("WWW-Authenticate", "Bearer")],
                429 => &[("Retry-After", "1")],
                _ => &[],
            };
            write_simple_response_with_headers(
                &mut write_half,
                status,
                reason,
                &req_id,
                extra,
                body,
            )
            .await?;
            return Ok(());
        }
    };

    let Ok(_permit) = sem.try_acquire_owned() else {
        tracing::warn!(
            request_id = %req_id,
            bot_id = %grant.bot_id,
            owner_id = %grant.owner_id,
            tool = %tool_handle,
            status = 429,
            phase = "relay_concurrency",
            elapsed_ms = started.elapsed().as_millis() as u64,
            error_code = "relay_concurrency_limited",
            "Loopback relay owner concurrency cap exceeded"
        );
        write_simple_response_with_headers(
            &mut write_half,
            429,
            "Too Many Requests",
            &req_id,
            &[("Retry-After", "1")],
            "Concurrency limit exceeded; retry shortly",
        )
        .await?;
        return Ok(());
    };

    // Bounded, timed streaming body read (avoids upfront 4 MiB allocation & Slowloris hangs).
    if head.content_length > cfg.max_body_bytes {
        write_simple_response_with_headers(
            &mut write_half,
            413,
            "Payload Too Large",
            &req_id,
            &[],
            &format!("Body exceeded {} byte limit", cfg.max_body_bytes),
        )
        .await?;
        return Ok(());
    }
    let mut body = Vec::with_capacity(head.content_length.min(16 * 1024));
    if head.content_length > 0 {
        let mut limited = (&mut reader).take(head.content_length as u64);
        match tokio::time::timeout(cfg.body_read_timeout, limited.read_to_end(&mut body)).await {
            Ok(Ok(n)) if n == head.content_length => {}
            Ok(Ok(_)) => {
                write_simple_response_with_headers(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &req_id,
                    &[],
                    "Incomplete body: stream ended before Content-Length bytes were received",
                )
                .await?;
                return Ok(());
            }
            Ok(Err(_)) => {
                write_simple_response_with_headers(
                    &mut write_half,
                    400,
                    "Bad Request",
                    &req_id,
                    &[],
                    "Body read failed",
                )
                .await?;
                return Ok(());
            }
            Err(_) => {
                write_simple_response_with_headers(
                    &mut write_half,
                    408,
                    "Request Timeout",
                    &req_id,
                    &[],
                    "Body read timeout",
                )
                .await?;
                return Ok(());
            }
        }
    }

    // Gate 8: Forward via shared pooled SafeHttpClient.
    let method = match head.method.as_str() {
        "GET" => Method::GET,
        "DELETE" => Method::DELETE,
        _ => Method::POST,
    };
    let mut upstream_headers = HeaderMap::new();
    if let RelayToolAuth::StaticHeaders(headers) = &tool_reg.auth {
        for (k, v) in headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                upstream_headers.insert(name, val);
            }
        }
    }
    if let Some(sess_id) = head.mcp_session_id {
        if let Ok(val) = HeaderValue::from_str(&sess_id) {
            upstream_headers.insert(HeaderName::from_static("mcp-session-id"), val);
        }
    }
    if let Ok(val) = HeaderValue::from_str(&req_id) {
        upstream_headers.insert(HeaderName::from_static("x-request-id"), val);
    }
    let body_opt = if matches!(method, Method::POST) {
        Some(body)
    } else {
        None
    };

    let upstream_res = tokio::select! {
        _ = cancel.cancelled() => {
            tracing::warn!(
                request_id = %req_id,
                bot_id = %grant.bot_id,
                owner_id = %grant.owner_id,
                tool = %tool_handle,
                status = 499,
                phase = "relay_forward_cancelled",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "relay_bot_revoked",
                "Aborted in-flight upstream relay call after bot revocation"
            );
            write_simple_response_with_headers(&mut write_half, 499, "Client Closed Request", &req_id, &[], "Bot revoked").await?;
            return Ok(());
        }
        res = http_client.send_once(
            method,
            &tool_reg.upstream_url,
            Some(upstream_headers),
            body_opt,
            cfg.max_body_bytes,
        ) => res,
    };

    match upstream_res {
        Ok(resp) => {
            let status = resp.status.as_u16();
            let reason = resp.status.canonical_reason().unwrap_or("OK");
            tracing::info!(
                request_id = %req_id,
                bot_id = %grant.bot_id,
                owner_id = %grant.owner_id,
                tool = %tool_handle,
                method = %head.method,
                status,
                response_bytes = resp.body.len(),
                phase = "relay_forward_complete",
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Completed loopback tool relay upstream call"
            );
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nX-Request-Id: {req_id}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp.body.len()
            );
            write_half.write_all(header.as_bytes()).await?;
            write_half.write_all(&resp.body).await?;
            write_half.flush().await?;
        }
        Err(HttpPolicyError::UrlNotPublic { .. } | HttpPolicyError::NonPublicResolvedIp { .. }) => {
            tracing::warn!(
                request_id = %req_id,
                bot_id = %grant.bot_id,
                owner_id = %grant.owner_id,
                tool = %tool_handle,
                status = 403,
                phase = "relay_forward_ssrf",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "relay_upstream_ssrf_blocked",
                "Blocked upstream relay target via SafeHttpPolicy"
            );
            write_simple_response_with_headers(
                &mut write_half,
                403,
                "Forbidden",
                &req_id,
                &[],
                "Upstream blocked by SafeHttpPolicy",
            )
            .await?;
        }
        Err(HttpPolicyError::ResponseTooLarge { .. }) => {
            tracing::warn!(
                request_id = %req_id,
                bot_id = %grant.bot_id,
                owner_id = %grant.owner_id,
                tool = %tool_handle,
                status = 502,
                phase = "relay_forward_body",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "relay_upstream_response_too_large",
                "Upstream relay response exceeded byte cap"
            );
            write_simple_response_with_headers(
                &mut write_half,
                502,
                "Bad Gateway",
                &req_id,
                &[],
                "Upstream response exceeded size limit",
            )
            .await?;
        }
        Err(err) => {
            tracing::error!(
                request_id = %req_id,
                bot_id = %grant.bot_id,
                owner_id = %grant.owner_id,
                tool = %tool_handle,
                status = 502,
                phase = "relay_forward_error",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "relay_upstream_failed",
                error = %bounded_diag_snippet(&err.to_string(), 240),
                "Loopback tool relay upstream request failed"
            );
            write_simple_response_with_headers(
                &mut write_half,
                502,
                "Bad Gateway",
                &req_id,
                &[],
                "Upstream request failed",
            )
            .await?;
        }
    }
    Ok(())
}
