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
    Other(String),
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
