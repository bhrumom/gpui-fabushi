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
    pub content_length: usize,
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
        .map_err(|_| RelayError::UnexpectedEof)?
        .trim_end_matches(['\r', '\n']);
    let mut parts = req_line.split_whitespace();
    let method = parts.next().ok_or(RelayError::UnexpectedEof)?.to_string();
    let path = parts.next().ok_or(RelayError::UnexpectedEof)?.to_string();
    let _version = parts.next().ok_or(RelayError::UnexpectedEof)?;

    let mut head = ParsedRequestHead {
        method,
        path,
        host: None,
        host_count: 0,
        has_origin: false,
        authorization: None,
        mcp_session_id: None,
        content_length: 0,
    };

    for _ in 0..MAX_REQUEST_HEADERS {
        let line = read_line_bounded(reader, remaining)
            .await?
            .ok_or(RelayError::UnexpectedEof)?;
        remaining = remaining.saturating_sub(line.len());
        let text = std::str::from_utf8(&line)
            .map_err(|_| RelayError::UnexpectedEof)?
            .trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            return Ok(head);
        }
        let Some((name, value)) = text.split_once(':') else {
            return Err(RelayError::UnexpectedEof);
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
            "content-length" => {
                head.content_length = val
                    .parse::<usize>()
                    .map_err(|_| RelayError::UnexpectedEof)?;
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

pub(crate) async fn write_simple_response<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    body: &str,
) -> Result<(), RelayError> {
    let payload = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}
