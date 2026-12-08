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
