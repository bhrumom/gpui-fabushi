//! `atproto_core`: Pure-Rust AT Protocol Core Primitives (`BSKY-F01`..`BSKY-F05`).
//!
//! Provides strictly spec-compliant implementations of:
//! - `syntax`: ATProto `Did`, `DidDocument`, `Handle` (+ DNS/HTTPS bidirectional verification),
//!   `AtIdentifier`, custom `AtUri`, `Nsid`/`NsidPattern`, `RecordKey`, monotonic `Tid`/`TidGenerator`,
//!   strict RFC 3339 `Datetime`, and BCP-47 `Language`.
//! - `cid`: Blessed DASL 36-byte `CidV1` (`dag-cbor` `0x71`, `raw` `0x55`, SHA-256, base32lower `b`).
//! - `cbor`: Float-forbidding deterministic DRISL-CBOR binary codec, ATProto JSON `$link`/`$bytes`
//!   bridge, and `serde` integration.
//! - `crypto`: `K256` & `P256` ECDSA with mandatory low-S normalization/rejection, malleable JWT
//!   verification, Multikey (`zQ3sh...`/`zDn...`), `did:key`, and read-only legacy 2019 keys.
//! - `mst`: Deterministic fanout-4 Merkle Search Tree (`MstTree`), covering proofs, DAG/cycle DoS
//!   guards, and Sync 1.1 inductive operation inversion verifier (`invert_ops_verify`).
//! - `repo`: Repository `CommitV3` (mandatory `prev` key), `CarV1Reader`/`CarV1Writer`, and `BlobRef`.
//! - `label`: Signed ATProto labels (`UnsignedLabel`/`SignedLabel`) strictly verified via `#atproto_label`.
//! - `richtext`: Unicode UAX #29 extended grapheme counter, byte/grapheme validators, and UTF-8
//!   byte-offset facet extraction & validation.
//! - `lexicon`: Typed validated Lexicon schemas for `com.atproto.*` (incl. 2-item DRISL-CBOR
//!   `subscribeRepos`/`subscribeLabels` wire framing & Jetstream JSON), `app.bsky.*`,
//!   `tools.ozone.*`, and `app.fabushi.{bot,creation}.*`.

pub mod cbor;
pub mod cid;
pub mod crypto;
pub mod encoding;
pub mod error;
pub mod label;
pub mod lexicon;
pub mod mst;
pub mod repo;
pub mod richtext;
pub mod syntax;

pub use cbor::{
    AtBytes, DrislDeserializer, DrislSerializer, DrislValue, decode_drisl_all,
    decode_drisl_stream_item, drisl_key_cmp, from_atproto_json, from_atproto_json_object,
    from_drisl_cbor, from_drisl_cbor_serde, from_drisl_value, to_atproto_json, to_drisl_cbor,
    to_drisl_cbor_serde, to_drisl_value,
};
pub use cid::{CID_V1_BYTE_LEN, CID_V1_STR_LEN, CidCodec, CidV1};
pub use crypto::{KeyCurve, SigningKey, VerifyingKey};
pub use error::{AtprotoError, HandleResolutionError, Result};
pub use label::{LABEL_VERSION_V1, MAX_LABEL_VAL_LEN, SignedLabel, UnsignedLabel};
pub use lexicon::{StrongRef, Validate, XrpcErrorBody};
pub use mst::{
    EMPTY_MST_ROOT_CID_STR, MAX_COMMIT_OPS, MstEntry, MstEntryData, MstNode, MstNodeData, MstTree,
    SyncCommitOp, common_prefix_len, invert_ops_verify, is_valid_mst_key, mst_key_depth,
    verify_commit_ops_inversion,
};
pub use repo::{
    BlobOrLegacy, BlobRef, COMMIT_VERSION_V3, CarV1Header, CarV1Reader, CarV1Writer, CommitV3,
    LegacyBlobRef, decode_uvarint, encode_uvarint,
};
pub use richtext::{
    ExtractedFacets, FacetMentionDraft, POST_MAX_BYTES, POST_MAX_GRAPHEMES, TAG_MAX_BYTES,
    TAG_MAX_GRAPHEMES, extract_facets, extract_facets_detailed, extract_facets_with_resolver,
    extract_mention_drafts, grapheme_len, slice_facet_text, validate_facets, validate_post_text,
    validate_text_limits,
};
pub use syntax::{
    AtIdentifier, AtUri, Datetime, Did, DidDocument, Handle, HandleResolutionMethod,
    HandleResolutionOutcome, INVALID_HANDLE, Language, Nsid, NsidPattern, RecordKey,
    ServiceEndpoint, Tid, TidGenerator, VerificationMethod, parse_dns_txt_did,
    parse_https_well_known_did, resolve_handle_candidates, verify_handle_did_bidirectional,
};
