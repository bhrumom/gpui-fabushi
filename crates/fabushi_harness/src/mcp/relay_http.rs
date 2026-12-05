//! Bounded HTTP/1.1 head parsing and loopback host validation for [`super::tool_relay`].

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt};

use super::tool_relay::{MAX_REQUEST_HEADERS, RelayError};

/// True bounded line reader that scans buffer slices without ever calling unbounded `read_until`.
///
/// Immediately returns [`RelayError::LineTooLong`] if the line exceeds `max_bytes`, preventing OOM.
pub async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, RelayError> {
    let mut out = Vec::with_capacity(max_bytes.min(1024));
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if out.is_empty() {
                return Ok(None);
            }
            return Ok(Some(out));
        }

        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                return Err(RelayError::LineTooLong { limit: max_bytes });
            }
            out.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            return Ok(Some(out));
        }

        let len = chunk.len();
        if out.len().saturating_add(len) > max_bytes {
            return Err(RelayError::LineTooLong { limit: max_bytes });
        }
        out.extend_from_slice(chunk);
        reader.consume(len);
    }
}

pub(crate) struct ParsedRequestHead {
    pub method: String,
    pub path: String,
    pub host: Option<String>,
    pub host_count: usize,
    pub has_origin: bool,
    pub authorization: Option<String>,
    pub mcp_session_id: Option<String>,
    pub request_id: Option<String>,
    pub content_length: usize,
}

fn sanitize_inbound_request_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

pub(crate) async fn read_http_request_head<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_total_bytes: usize,
) -> Result<ParsedRequestHead, RelayError> {
    let mut remaining = max_total_bytes;
    let first_line = read_line_bounded(reader, remaining)
        .await?
        .ok_or(RelayError::UnexpectedEof)?;
    remaining = remaining.saturating_sub(first_line.len());

    let req_line = std::str::from_utf8(&first_line)
        .map_err(|_| {
            RelayError::MalformedRequest(
                "HTTP request line is not valid UTF-8. Fix: send ASCII HTTP/1.1 request line `<METHOD> <PATH> HTTP/1.1`".into(),
            )
        })?
        .trim_end_matches(['\r', '\n']);
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| {
            RelayError::MalformedRequest(
                "missing HTTP method in request line. Fix: use `POST /<tool_handle> HTTP/1.1`"
                    .into(),
            )
        })?
        .to_string();
    let path = parts
        .next()
        .ok_or_else(|| {
            RelayError::MalformedRequest(
                "missing request path in request line. Fix: use `POST /<tool_handle> HTTP/1.1`"
                    .into(),
            )
        })?
        .to_string();
    let version = parts.next().ok_or_else(|| {
        RelayError::MalformedRequest(
            "missing HTTP version in request line. Fix: use `HTTP/1.1`".into(),
        )
    })?;
    if !version.starts_with("HTTP/1.") {
        return Err(RelayError::MalformedRequest(format!(
            "unsupported HTTP version `{version}`. Fix: use `HTTP/1.1`"
        )));
    }

    let mut head = ParsedRequestHead {
        method,
        path,
        host: None,
        host_count: 0,
        has_origin: false,
        authorization: None,
        mcp_session_id: None,
        request_id: None,
        content_length: 0,
    };
    let mut seen_content_length: Option<usize> = None;

    for _ in 0..MAX_REQUEST_HEADERS {
        let line = read_line_bounded(reader, remaining)
            .await?
            .ok_or(RelayError::UnexpectedEof)?;
        remaining = remaining.saturating_sub(line.len());
        let text = std::str::from_utf8(&line)
            .map_err(|_| {
                RelayError::MalformedRequest(
                    "HTTP header line is not valid UTF-8. Fix: send valid ASCII HTTP headers"
                        .into(),
                )
            })?
            .trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            return Ok(head);
        }
        let Some((name, value)) = text.split_once(':') else {
            return Err(RelayError::MalformedRequest(
                "malformed HTTP header missing `:` separator. Fix: format headers as `Name: Value`"
                    .into(),
            ));
        };
        let lower = name.trim().to_ascii_lowercase();
        let val = value.trim().to_string();
        match lower.as_str() {
            "origin" => head.has_origin = true,
            "host" => {
                head.host_count += 1;
                head.host = Some(val);
            }
            "authorization" => head.authorization = Some(val),
            "mcp-session-id" => head.mcp_session_id = Some(val),
            "x-request-id" => head.request_id = sanitize_inbound_request_id(&val),
            "transfer-encoding" => {
                return Err(RelayError::MalformedRequest(
                    "Transfer-Encoding is not supported on loopback relay. Fix: send an explicit `Content-Length` header instead of chunked encoding".into(),
                ));
            }
            "content-length" => {
                let parsed_len = val.parse::<usize>().map_err(|_| {
                    RelayError::MalformedRequest(format!(
                        "invalid Content-Length `{val}` (expected non-negative integer bytes). Fix: set `Content-Length` to the exact byte length of the request body"
                    ))
                })?;
                if let Some(prev) = seen_content_length {
                    if prev != parsed_len {
                        return Err(RelayError::MalformedRequest(format!(
                            "conflicting duplicate Content-Length headers ({prev} vs {parsed_len}). Fix: send exactly one `Content-Length` header"
                        )));
                    }
                }
                seen_content_length = Some(parsed_len);
                head.content_length = parsed_len;
            }
            _ => {}
        }
    }

    Err(RelayError::LineTooLong {
        limit: max_total_bytes,
    })
}

pub(crate) fn is_valid_loopback_host_header(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.contains('@') || trimmed.contains('/') {
        return false;
    }
    let host_only = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((v6, _)) = rest.split_once(']') else {
            return false;
        };
        format!("[{v6}]")
    } else {
        trimmed.split(':').next().unwrap_or("").to_string()
    };
    browser_policy::is_strict_loopback_ip(&host_only) || host_only.eq_ignore_ascii_case("localhost")
}

pub(crate) async fn write_simple_response_with_headers<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    request_id: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> Result<(), RelayError> {
    let mut extra = String::new();
    for (k, v) in extra_headers {
        extra.push_str(k);
        extra.push_str(": ");
        extra.push_str(v);
        extra.push_str("\r\n");
    }
    let payload = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nX-Request-Id: {request_id}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}
