//! ATProto Identifiers & Syntax (`BSKY-F01`).

pub mod at_identifier;
pub mod at_uri;
pub mod datetime;
pub mod did;
pub mod did_doc;
pub mod handle;
pub mod language;
pub mod nsid;
pub mod record_key;
pub mod tid;

pub use at_identifier::AtIdentifier;
pub use at_uri::AtUri;
pub use datetime::Datetime;
pub use did::Did;
pub use did_doc::{DidDocument, ServiceEndpoint, VerificationMethod};
pub use handle::{
    DISALLOWED_TLDS, Handle, HandleResolutionMethod, HandleResolutionOutcome, INVALID_HANDLE,
    parse_dns_txt_did, parse_https_well_known_did, resolve_handle_candidates,
    verify_handle_did_bidirectional,
};
pub use language::Language;
pub use nsid::{Nsid, NsidPattern};
pub use record_key::RecordKey;
pub use tid::{BASE32_SORTABLE, TID_ZERO, Tid, TidGenerator};
