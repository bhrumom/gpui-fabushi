//! Unified error types for `atproto_core`.

use std::fmt;

/// Convenience result alias for `atproto_core`.
pub type Result<T> = std::result::Result<T, AtprotoError>;

/// Specific errors encountered during ATProto handle resolution verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleResolutionError {
    /// Handle uses a disallowed/non-resolvable TLD (e.g. `.local`, `.invalid`, `.test`).
    DisallowedTld(String),
    /// Multiple distinct `did=` DNS TXT records were returned for `_atproto.<handle>`.
    ConflictingDnsTxtRecords,
    /// A `did=` DNS TXT record contained an invalid DID.
    InvalidDnsTxtDid(String),
    /// HTTPS `/.well-known/atproto-did` body was invalid or oversized.
    InvalidWellKnownBody(String),
    /// Neither DNS TXT nor HTTPS well-known yielded a DID.
    NotFound,
    /// DID document `id` did not match the resolved DID.
    DidDocumentMismatch { expected: String, actual: String },
    /// DID document `alsoKnownAs` did not claim the handle bidirectionally.
    BrokenBidirectionalLink(String),
}

impl fmt::Display for HandleResolutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisallowedTld(v) => write!(f, "disallowed or non-resolvable handle TLD: {v}"),
            Self::ConflictingDnsTxtRecords => {
                f.write_str("conflicting did= DNS TXT records for handle")
            }
            Self::InvalidDnsTxtDid(v) => write!(f, "invalid DID in DNS TXT record: {v}"),
            Self::InvalidWellKnownBody(v) => {
                write!(f, "invalid HTTPS well-known atproto-did response: {v}")
            }
            Self::NotFound => {
                f.write_str("handle could not be resolved via DNS TXT or HTTPS well-known")
            }
            Self::DidDocumentMismatch { expected, actual } => {
                write!(f, "DID document id mismatch: expected {expected}, got {actual}")
            }
            Self::BrokenBidirectionalLink(v) => {
                write!(f, "DID document alsoKnownAs does not bidirectionally confirm handle {v}")
            }
        }
    }
}

impl std::error::Error for HandleResolutionError {}

/// Top-level error enum covering all `atproto_core` subsystems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtprotoError {
    /// Syntax or identifier validation error (`BSKY-F01`).
    Syntax { kind: &'static str, message: String },

    /// Handle resolution or bidirectional verification error (`BSKY-F01`).
    HandleResolution(HandleResolutionError),

    /// CIDv1 parsing, encoding, or validation error (`BSKY-F02`).
    Cid(String),

    /// DRISL-CBOR wire or codec error (`BSKY-F02`).
    Cbor(String),

    /// Floating-point values are forbidden in ATProto DRISL-CBOR and non-integer JSON (`BSKY-F02`).
    FloatsNotAllowed,

    /// Non-canonical DRISL-CBOR encoding (non-minimal int/length, unsorted/duplicate keys, indefinite length).
    NonCanonicalCbor(String),

    /// Integer outside signed 64-bit range supported by ATProto data model.
    IntegerOutOfRange,

    /// Unexpected trailing bytes after a single CBOR item.
    TrailingBytes,

    /// CBOR or JSON nesting exceeded security depth limit.
    DepthLimitExceeded,

    /// ATProto JSON bridge error (`BSKY-F02`).
    Json(String),

    /// Cryptographic key or signing error (`BSKY-F03`).
    Crypto(String),

    /// High-S malleable ECDSA signature rejected under strict verification (`BSKY-F03`).
    NonLowSSignature,

    /// Cryptographic signature verification failed (`BSKY-F03`).
    InvalidSignature,

    /// MST operation or Sync 1.1 verification error (`BSKY-F04`).
    Mst(String),

    /// Partial MST attempted to descend into an unloaded CID stub (`BSKY-F04`).
    PartialTree,

    /// Structural invariant violation in an MST (`BSKY-F04`).
    InvalidMstStructure(String),

    /// Duplicate/shared MST node CID detected (DAG or cycle DoS guard) (`BSKY-F04`).
    DuplicateMstNodeCid,

    /// Commit v3 validation or serialization error (`BSKY-F04`).
    Commit(String),

    /// CARv1 container framing or header error (`BSKY-F04`).
    Car(String),

    /// CARv1 block bytes failed SHA-256 verification against the block CID (`BSKY-F04`).
    CarHashMismatch { expected: String, actual: String },

    /// BlobRef / LegacyBlobRef parsing or validation error (`BSKY-F04`).
    Blob(String),

    /// SignedLabel validation or canonicalization error (`BSKY-F04`).
    Label(String),

    /// DID document lacks a dedicated `#atproto_label` verification method (`BSKY-F04`).
    MissingLabelSigningKey,

    /// RichText grapheme, byte-limit, or facet validation error (`BSKY-F05`).
    RichText(String),

    /// Typed Lexicon schema validation error (`BSKY-F05`).
    Lexicon {
        schema: &'static str,
        message: String,
    },

    /// 2-item DRISL-CBOR firehose wire framing or decoding error (`BSKY-F05`).
    Firehose(String),
}

impl fmt::Display for AtprotoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { kind, message } => write!(f, "syntax error ({kind}): {message}"),
            Self::HandleResolution(err) => write!(f, "handle resolution error: {err}"),
            Self::Cid(v) => write!(f, "CID error: {v}"),
            Self::Cbor(v) => write!(f, "DRISL-CBOR error: {v}"),
            Self::FloatsNotAllowed => {
                f.write_str("floating-point values are not allowed in ATProto data model")
            }
            Self::NonCanonicalCbor(v) => write!(f, "non-canonical DRISL-CBOR: {v}"),
            Self::IntegerOutOfRange => f.write_str("integer out of signed 64-bit range"),
            Self::TrailingBytes => f.write_str("unexpected trailing bytes after CBOR item"),
            Self::DepthLimitExceeded => f.write_str("data model nesting depth limit exceeded"),
            Self::Json(v) => write!(f, "ATProto JSON error: {v}"),
            Self::Crypto(v) => write!(f, "crypto error: {v}"),
            Self::NonLowSSignature => f.write_str("ECDSA signature is not low-S normalized"),
            Self::InvalidSignature => f.write_str("invalid cryptographic signature"),
            Self::Mst(v) => write!(f, "MST error: {v}"),
            Self::PartialTree => f.write_str("partial MST missing required subtree block"),
            Self::InvalidMstStructure(v) => write!(f, "invalid MST structure: {v}"),
            Self::DuplicateMstNodeCid => {
                f.write_str("duplicate MST node CID detected (DAG/cycle forbidden)")
            }
            Self::Commit(v) => write!(f, "commit error: {v}"),
            Self::Car(v) => write!(f, "CARv1 error: {v}"),
            Self::CarHashMismatch { expected, actual } => {
                write!(f, "CARv1 block hash mismatch: expected {expected}, computed {actual}")
            }
            Self::Blob(v) => write!(f, "blob error: {v}"),
            Self::Label(v) => write!(f, "label error: {v}"),
            Self::MissingLabelSigningKey => {
                f.write_str("DID document missing required #atproto_label signing key")
            }
            Self::RichText(v) => write!(f, "rich text error: {v}"),
            Self::Lexicon { schema, message } => {
                write!(f, "lexicon validation error ({schema}): {message}")
            }
            Self::Firehose(v) => write!(f, "firehose framing error: {v}"),
        }
    }
}

impl std::error::Error for AtprotoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::HandleResolution(err) => Some(err),
            _ => None,
        }
    }
}

impl From<HandleResolutionError> for AtprotoError {
    fn from(err: HandleResolutionError) -> Self {
        Self::HandleResolution(err)
    }
}

impl AtprotoError {
    /// Helper to construct a `Syntax` error.
    pub fn syntax(kind: &'static str, message: impl Into<String>) -> Self {
        Self::Syntax {
            kind,
            message: message.into(),
        }
    }

    /// Helper to construct a `Lexicon` validation error.
    pub fn lexicon(schema: &'static str, message: impl Into<String>) -> Self {
        Self::Lexicon {
            schema,
            message: message.into(),
        }
    }
}
