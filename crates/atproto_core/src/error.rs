//! Unified error types for `atproto_core`.

use thiserror::Error;

/// Convenience result alias for `atproto_core`.
pub type Result<T> = std::result::Result<T, AtprotoError>;

/// Specific errors encountered during ATProto handle resolution verification.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HandleResolutionError {
    /// Handle uses a disallowed/non-resolvable TLD (e.g. `.local`, `.invalid`, `.test`).
    #[error("disallowed or non-resolvable handle TLD: {0}")]
    DisallowedTld(String),
    /// Multiple distinct `did=` DNS TXT records were returned for `_atproto.<handle>`.
    #[error("conflicting did= DNS TXT records for handle")]
    ConflictingDnsTxtRecords,
    /// A `did=` DNS TXT record contained an invalid DID.
    #[error("invalid DID in DNS TXT record: {0}")]
    InvalidDnsTxtDid(String),
    /// HTTPS `/.well-known/atproto-did` body was invalid or oversized.
    #[error("invalid HTTPS well-known atproto-did response: {0}")]
    InvalidWellKnownBody(String),
    /// Neither DNS TXT nor HTTPS well-known yielded a DID.
    #[error("handle could not be resolved via DNS TXT or HTTPS well-known")]
    NotFound,
    /// DID document `id` did not match the resolved DID.
    #[error("DID document id mismatch: expected {expected}, got {actual}")]
    DidDocumentMismatch { expected: String, actual: String },
    /// DID document `alsoKnownAs` did not claim the handle bidirectionally.
    #[error("DID document alsoKnownAs does not bidirectionally confirm handle {0}")]
    BrokenBidirectionalLink(String),
}

/// Top-level error enum covering all `atproto_core` subsystems.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AtprotoError {
    /// Syntax or identifier validation error (`BSKY-F01`).
    #[error("syntax error ({kind}): {message}")]
    Syntax { kind: &'static str, message: String },

    /// Handle resolution or bidirectional verification error (`BSKY-F01`).
    #[error("handle resolution error: {0}")]
    HandleResolution(#[from] HandleResolutionError),

    /// CIDv1 parsing, encoding, or validation error (`BSKY-F02`).
    #[error("CID error: {0}")]
    Cid(String),

    /// DRISL-CBOR wire or codec error (`BSKY-F02`).
    #[error("DRISL-CBOR error: {0}")]
    Cbor(String),

    /// Floating-point values are forbidden in ATProto DRISL-CBOR and non-integer JSON (`BSKY-F02`).
    #[error("floating-point values are not allowed in ATProto data model")]
    FloatsNotAllowed,

    /// Non-canonical DRISL-CBOR encoding (non-minimal int/length, unsorted/duplicate keys, indefinite length).
    #[error("non-canonical DRISL-CBOR: {0}")]
    NonCanonicalCbor(String),

    /// Integer outside signed 64-bit range supported by ATProto data model.
    #[error("integer out of signed 64-bit range")]
    IntegerOutOfRange,

    /// Unexpected trailing bytes after a single CBOR item.
    #[error("unexpected trailing bytes after CBOR item")]
    TrailingBytes,

    /// CBOR or JSON nesting exceeded security depth limit.
    #[error("data model nesting depth limit exceeded")]
    DepthLimitExceeded,

    /// ATProto JSON bridge error (`BSKY-F02`).
    #[error("ATProto JSON error: {0}")]
    Json(String),

    /// Cryptographic key or signing error (`BSKY-F03`).
    #[error("crypto error: {0}")]
    Crypto(String),

    /// High-S malleable ECDSA signature rejected under strict verification (`BSKY-F03`).
    #[error("ECDSA signature is not low-S normalized")]
    NonLowSSignature,

    /// Cryptographic signature verification failed (`BSKY-F03`).
    #[error("invalid cryptographic signature")]
    InvalidSignature,

    /// MST operation or Sync 1.1 verification error (`BSKY-F04`).
    #[error("MST error: {0}")]
    Mst(String),

    /// Partial MST attempted to descend into an unloaded CID stub (`BSKY-F04`).
    #[error("partial MST missing required subtree block")]
    PartialTree,

    /// Structural invariant violation in an MST (`BSKY-F04`).
    #[error("invalid MST structure: {0}")]
    InvalidMstStructure(String),

    /// Duplicate/shared MST node CID detected (DAG or cycle DoS guard) (`BSKY-F04`).
    #[error("duplicate MST node CID detected (DAG/cycle forbidden)")]
    DuplicateMstNodeCid,

    /// Commit v3 validation or serialization error (`BSKY-F04`).
    #[error("commit error: {0}")]
    Commit(String),

    /// CARv1 container framing or header error (`BSKY-F04`).
    #[error("CARv1 error: {0}")]
    Car(String),

    /// CARv1 block bytes failed SHA-256 verification against the block CID (`BSKY-F04`).
    #[error("CARv1 block hash mismatch: expected {expected}, computed {actual}")]
    CarHashMismatch { expected: String, actual: String },

    /// BlobRef / LegacyBlobRef parsing or validation error (`BSKY-F04`).
    #[error("blob error: {0}")]
    Blob(String),

    /// SignedLabel validation or canonicalization error (`BSKY-F04`).
    #[error("label error: {0}")]
    Label(String),

    /// DID document lacks a dedicated `#atproto_label` verification method (`BSKY-F04`).
    #[error("DID document missing required #atproto_label signing key")]
    MissingLabelSigningKey,

    /// RichText grapheme, byte-limit, or facet validation error (`BSKY-F05`).
    #[error("rich text error: {0}")]
    RichText(String),

    /// Typed Lexicon schema validation error (`BSKY-F05`).
    #[error("lexicon validation error ({schema}): {message}")]
    Lexicon {
        schema: &'static str,
        message: String,
    },

    /// 2-item DRISL-CBOR firehose wire framing or decoding error (`BSKY-F05`).
    #[error("firehose framing error: {0}")]
    Firehose(String),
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
