use std::fmt;

pub type EngineResult<T> = std::result::Result<T, RemoteEngineError>;

#[derive(Debug)]
pub enum RemoteEngineError {
    Unavailable(String),
    PermissionDenied(String),
    InvalidArgument(String),
    NotFound(String),
    Preempted(String),
    SessionRejected(String),
    NestedMuxBlocked(String),
    ChecksumMismatch { expected: String, actual: String },
    Timeout(String),
    Ipc(String),
    Io(std::io::Error),
    StaleElementToken {
        token: String,
        current_snapshots: Vec<String>,
        message: String,
    },
    UnsupportedDelivery(String),
    FrameMismatch {
        expected: u64,
        actual: Option<u64>,
        message: String,
    },
    InvalidPredicate(String),
    Other(String),
}

impl RemoteEngineError {
    /// Returns a stable machine-readable error code for IPC and API envelopes.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "unavailable",
            Self::PermissionDenied(_) => "permission_denied",
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::Preempted(_) => "preempted",
            Self::SessionRejected(_) => "session_rejected",
            Self::NestedMuxBlocked(_) => "nested_mux_blocked",
            Self::ChecksumMismatch { .. } => "checksum_mismatch",
            Self::Timeout(_) => "timeout",
            Self::Ipc(_) => "ipc_error",
            Self::Io(_) => "io_error",
            Self::StaleElementToken { .. } => "stale_element_token",
            Self::UnsupportedDelivery(_) => "unsupported_delivery",
            Self::FrameMismatch { .. } => "frame_mismatch",
            Self::InvalidPredicate(_) => "invalid_predicate",
            Self::Other(_) => "engine_error",
        }
    }

    /// Formats a structured background-delivery refusal carrying a canonical CUA refusal code
    /// (e.g. `background_unavailable`, `background_occluded`, `background_uipi_blocked`)
    /// plus an optional recovery escalation recommendation (e.g. `foreground`).
    pub fn background_refusal(
        code: impl AsRef<str>,
        reason: impl AsRef<str>,
        recommended_escalation: Option<&str>,
    ) -> Self {
        let code = code.as_ref().trim();
        let reason = reason.as_ref().trim();
        let escalation_hint = match recommended_escalation
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(esc) => format!(" (recommended_escalation={esc})"),
            None => String::new(),
        };
        if code.is_empty() {
            Self::UnsupportedDelivery(format!("{reason}{escalation_hint}"))
        } else {
            Self::UnsupportedDelivery(format!("[{code}] {reason}{escalation_hint}"))
        }
    }

    /// Extracts a canonical bracketed CUA refusal code (such as `background_unavailable` or
    /// `background_occluded`) when present on an `UnsupportedDelivery` or `Unavailable` error.
    pub fn refusal_code(&self) -> Option<&str> {
        let msg = match self {
            Self::UnsupportedDelivery(m) | Self::Unavailable(m) => m.as_str(),
            _ => return None,
        };
        let rest = msg.trim_start().strip_prefix('[')?;
        let end = rest.find(']')?;
        let code = rest[..end].trim();
        (!code.is_empty()).then_some(code)
    }

    /// Extracts a `recommended_escalation=<mode>` recovery hint when present on an error.
    pub fn recommended_escalation(&self) -> Option<&str> {
        let msg = match self {
            Self::UnsupportedDelivery(m) | Self::Unavailable(m) => m.as_str(),
            _ => return None,
        };
        let marker = "recommended_escalation=";
        let idx = msg.find(marker)?;
        let tail = &msg[idx + marker.len()..];
        let end = tail
            .find(|c: char| c == ')' || c.is_whitespace() || c == ',' || c == ';')
            .unwrap_or(tail.len());
        let esc = tail[..end].trim();
        (!esc.is_empty()).then_some(esc)
    }
}

impl fmt::Display for RemoteEngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => {
                write!(f, "remote engine feature unavailable on this host: {msg}")
            }
            Self::PermissionDenied(msg) => write!(f, "permission denied: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Preempted(msg) => {
                write!(f, "remote control preempted by local user or kill switch: {msg}")
            }
            Self::SessionRejected(msg) => write!(f, "remote session rejected: {msg}"),
            Self::NestedMuxBlocked(msg) => {
                write!(f, "nested fabushi mux session blocked (FABUSHI_IN_MUX=1): {msg}")
            }
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "checksum mismatch: expected {expected}, got {actual}")
            }
            Self::Timeout(msg) => write!(f, "operation timed out: {msg}"),
            Self::Ipc(msg) => write!(f, "local IPC error: {msg}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::StaleElementToken {
                token,
                current_snapshots,
                message,
            } => write!(
                f,
                "stale element token '{token}': {message} (current snapshots: [{}])",
                current_snapshots.join(", ")
            ),
            Self::UnsupportedDelivery(msg) => {
                write!(f, "unsupported input delivery mode: {msg}")
            }
            Self::FrameMismatch {
                expected,
                actual,
                message,
            } => {
                let actual_str = actual
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "<none>".to_string());
                write!(
                    f,
                    "frame mismatch (expected={expected}, actual={actual_str}): {message}"
                )
            }
            Self::InvalidPredicate(msg) => write!(f, "invalid verify predicate: {msg}"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RemoteEngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for RemoteEngineError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}
