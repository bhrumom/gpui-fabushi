//! `com.atproto.sync.*` binary 2-item DRISL-CBOR firehose framing, Jetstream JSON envelope & Sync XRPC.

use serde::{Deserialize, Serialize};

use crate::cbor::{
    AtBytes, decode_drisl_stream_item, from_drisl_value, to_drisl_cbor_serde,
};
use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::lexicon::Validate;
use crate::lexicon::com_atproto::server::AccountStatus;
use crate::mst::{MAX_COMMIT_OPS, is_valid_mst_key};
use crate::syntax::{Datetime, Did, Handle, Nsid, NsidPattern, RecordKey, Tid};

/// Frame header `op` discriminator for normal event messages (`1`).
pub const FIREHOSE_OP_MESSAGE: i64 = 1;

/// Frame header `op` discriminator for terminal protocol error frames (`-1`).
pub const FIREHOSE_OP_ERROR: i64 = -1;

/// Maximum CARv1 diff block slice size permitted in a Sync 1.1 `#commit` event (`2,000,000` bytes).
pub const MAX_COMMIT_BLOCKS_BYTES: usize = 2_000_000;

/// Maximum total binary WebSocket frame size accepted by firehose decoder (`5,000,000` bytes).
pub const MAX_FIREHOSE_FRAME_BYTES: usize = 5_000_000;

/// Maximum `wantedCollections` entries in a Jetstream filter (`100`).
pub const MAX_JETSTREAM_WANTED_COLLECTIONS: usize = 100;

/// Maximum `wantedDids` entries in a Jetstream filter (`10,000`).
pub const MAX_JETSTREAM_WANTED_DIDS: usize = 10_000;

/// First DRISL-CBOR item in a 2-item binary firehose WebSocket frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeReposFrameHeader {
    pub op: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<String>,
}

/// Second DRISL-CBOR item when frame header has `op == -1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeReposErrorFrame {
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Single repository write operation inside a `#commit` event (`com.atproto.sync.subscribeRepos#repoOp`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoOp {
    /// One of `"create"`, `"update"`, or `"delete"`.
    pub action: String,
    /// MST key `<collection>/<rkey>`.
    pub path: String,
    /// Tag-42 record CID for `create`/`update`; explicit `null` for `delete`.
    pub cid: Option<CidV1>,
    /// Sync 1.1 previous record CID for `update`/`delete` (inductive MST inversion).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<CidV1>,
}

impl RepoOp {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.sync.subscribeRepos#repoOp";
        if !is_valid_mst_key(&self.path) {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("invalid MST key path '{}'", self.path),
            ));
        }
        match self.action.as_str() {
            "create" | "update" => {
                if self.cid.is_none() {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        format!("repoOp action '{}' requires non-null cid", self.action),
                    ));
                }
            }
            "delete" => {
                if self.cid.is_some() {
                    return Err(AtprotoError::lexicon(
                        SCHEMA,
                        "repoOp action 'delete' must have null cid",
                    ));
                }
            }
            other => {
                return Err(AtprotoError::lexicon(
                    SCHEMA,
                    format!("unsupported repoOp action '{other}'"),
                ));
            }
        }
        Ok(())
    }
}

impl Validate for RepoOp {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// `#commit` firehose payload (`com.atproto.sync.subscribeRepos#commit`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitEvent {
    pub seq: i64,
    #[serde(default)]
    pub rebase: bool,
    #[serde(default)]
    pub too_big: bool,
    pub repo: Did,
    pub commit: CidV1,
    pub rev: Tid,
    /// Previous revision TID (nullable; serialized even when `None` per spec).
    pub since: Option<Tid>,
    /// CARv1 slice of commit + MST diff + record blocks (`<= 2,000,000` bytes).
    pub blocks: AtBytes,
    /// Up to `200` repository record mutations in this commit.
    pub ops: Vec<RepoOp>,
    /// Deprecated blob CID list (populated as `[]` for wire compatibility).
    #[serde(default)]
    pub blobs: Vec<CidV1>,
    /// Sync 1.1 previous MST root data CID for inductive MST inversion verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_data: Option<CidV1>,
    pub time: Datetime,
}

impl CommitEvent {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.sync.subscribeRepos#commit";
        if self.blocks.0.len() > MAX_COMMIT_BLOCKS_BYTES {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "commit blocks length {} exceeds max {MAX_COMMIT_BLOCKS_BYTES} bytes",
                    self.blocks.0.len()
                ),
            ));
        }
        if self.ops.len() > MAX_COMMIT_OPS {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "commit ops length {} exceeds max {MAX_COMMIT_OPS}",
                    self.ops.len()
                ),
            ));
        }
        for op in &self.ops {
            op.validate()?;
        }
        Ok(())
    }
}

impl Validate for CommitEvent {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Sync 1.1 `#sync` repository head reset payload (`com.atproto.sync.subscribeRepos#sync`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEvent {
    pub seq: i64,
    pub did: Did,
    pub blocks: AtBytes,
    pub rev: Tid,
    pub time: Datetime,
}

/// `#identity` handle/DID update payload (`com.atproto.sync.subscribeRepos#identity`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityEvent {
    pub seq: i64,
    pub did: Did,
    pub time: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<Handle>,
}

/// `#account` activation/takedown/suspension status payload (`com.atproto.sync.subscribeRepos#account`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEvent {
    pub seq: i64,
    pub did: Did,
    pub time: Datetime,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
}

/// `#info` informational stream message (e.g. `OutdatedCursor`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoEvent {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Typed `com.atproto.sync.subscribeRepos` event message (`op == 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubscribeReposMessage {
    Commit(CommitEvent),
    Sync(SyncEvent),
    Identity(IdentityEvent),
    Account(AccountEvent),
    Info(InfoEvent),
}

impl SubscribeReposMessage {
    /// Returns the wire frame header discriminator string `t`.
    pub fn frame_type(&self) -> &'static str {
        match self {
            Self::Commit(_) => "#commit",
            Self::Sync(_) => "#sync",
            Self::Identity(_) => "#identity",
            Self::Account(_) => "#account",
            Self::Info(_) => "#info",
        }
    }
}

/// Decoded binary firehose WebSocket frame (either a typed event message or an error frame).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirehoseFrame {
    Message(SubscribeReposMessage),
    Error(SubscribeReposErrorFrame),
}

/// Encodes a [`SubscribeReposMessage`] as an exact 2-item concatenated DRISL-CBOR wire frame.
pub fn encode_firehose_frame(msg: &SubscribeReposMessage) -> Result<Vec<u8>> {
    let header = SubscribeReposFrameHeader {
        op: FIREHOSE_OP_MESSAGE,
        t: Some(msg.frame_type().to_owned()),
    };
    let mut out = to_drisl_cbor_serde(&header)?;
    let body = match msg {
        SubscribeReposMessage::Commit(evt) => {
            evt.validate()?;
            to_drisl_cbor_serde(evt)?
        }
        SubscribeReposMessage::Sync(evt) => to_drisl_cbor_serde(evt)?,
        SubscribeReposMessage::Identity(evt) => to_drisl_cbor_serde(evt)?,
        SubscribeReposMessage::Account(evt) => to_drisl_cbor_serde(evt)?,
        SubscribeReposMessage::Info(evt) => to_drisl_cbor_serde(evt)?,
    };
    out.extend_from_slice(&body);
    if out.len() > MAX_FIREHOSE_FRAME_BYTES {
        return Err(AtprotoError::Firehose(format!(
            "encoded firehose frame {} bytes exceeds max {MAX_FIREHOSE_FRAME_BYTES}",
            out.len()
        )));
    }
    Ok(out)
}

/// Encodes a [`SubscribeReposErrorFrame`] (`op: -1`) as an exact 2-item concatenated DRISL-CBOR wire frame.
pub fn encode_firehose_error(err: &SubscribeReposErrorFrame) -> Result<Vec<u8>> {
    let header = SubscribeReposFrameHeader {
        op: FIREHOSE_OP_ERROR,
        t: None,
    };
    let mut out = to_drisl_cbor_serde(&header)?;
    let body = to_drisl_cbor_serde(err)?;
    out.extend_from_slice(&body);
    Ok(out)
}

/// Strictly decodes a 2-item concatenated DRISL-CBOR `subscribeRepos` binary wire frame.
///
/// Rejects empty inputs, frames exceeding [`MAX_FIREHOSE_FRAME_BYTES`], frames with only 1 item,
/// frames with 3 or more items (trailing bytes), unknown `op` codes, or unknown `#type` tags.
pub fn decode_firehose_frame(bytes: &[u8]) -> Result<FirehoseFrame> {
    if bytes.is_empty() {
        return Err(AtprotoError::Firehose("empty firehose frame".to_owned()));
    }
    if bytes.len() > MAX_FIREHOSE_FRAME_BYTES {
        return Err(AtprotoError::Firehose(format!(
            "firehose frame {} bytes exceeds max {MAX_FIREHOSE_FRAME_BYTES}",
            bytes.len()
        )));
    }
    let (header_val, after_header) = decode_drisl_stream_item(bytes)?;
    if after_header.is_empty() {
        return Err(AtprotoError::Firehose(
            "firehose frame must contain exactly 2 DRISL-CBOR items, found 1".to_owned(),
        ));
    }
    let (payload_val, trailing) = decode_drisl_stream_item(after_header)?;
    if !trailing.is_empty() {
        return Err(AtprotoError::Firehose(format!(
            "firehose frame must contain exactly 2 DRISL-CBOR items, found {} trailing bytes",
            trailing.len()
        )));
    }

    let header: SubscribeReposFrameHeader = from_drisl_value(header_val)?;
    match header.op {
        FIREHOSE_OP_MESSAGE => {
            let tag = header.t.as_deref().ok_or_else(|| {
                AtprotoError::Firehose("message frame header (op=1) missing 't' field".to_owned())
            })?;
            let msg = match tag {
                "#commit" => {
                    let evt: CommitEvent = from_drisl_value(payload_val)?;
                    evt.validate()?;
                    SubscribeReposMessage::Commit(evt)
                }
                "#sync" => SubscribeReposMessage::Sync(from_drisl_value(payload_val)?),
                "#identity" => SubscribeReposMessage::Identity(from_drisl_value(payload_val)?),
                "#account" => SubscribeReposMessage::Account(from_drisl_value(payload_val)?),
                "#info" => SubscribeReposMessage::Info(from_drisl_value(payload_val)?),
                other => {
                    return Err(AtprotoError::Firehose(format!(
                        "unknown subscribeRepos frame type '{other}'"
                    )));
                }
            };
            Ok(FirehoseFrame::Message(msg))
        }
        FIREHOSE_OP_ERROR => {
            if header.t.is_some() {
                return Err(AtprotoError::Firehose(
                    "error frame header (op=-1) must not include 't'".to_owned(),
                ));
            }
            let err: SubscribeReposErrorFrame = from_drisl_value(payload_val)?;
            Ok(FirehoseFrame::Error(err))
        }
        other => Err(AtprotoError::Firehose(format!(
            "unsupported firehose frame op {other} (expected 1 or -1)"
        ))),
    }
}

/// Discriminator for Jetstream JSON event envelopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JetstreamEventKind {
    Commit,
    Identity,
    Account,
}

/// Commit payload inside a Jetstream JSON event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JetstreamCommit {
    pub rev: Tid,
    /// `"create"`, `"update"`, or `"delete"`.
    pub operation: String,
    pub collection: Nsid,
    pub rkey: RecordKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<serde_json::Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub cid: Option<CidV1>,
}

/// Identity payload inside a Jetstream JSON event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JetstreamIdentity {
    pub did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<Handle>,
    pub seq: i64,
    pub time: Datetime,
}

/// Account status payload inside a Jetstream JSON event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JetstreamAccount {
    pub active: bool,
    pub did: Did,
    pub seq: i64,
    pub time: Datetime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
}

/// Classic Jetstream JSON WebSocket event envelope (`ws://.../subscribe`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JetstreamEvent {
    pub did: Did,
    pub time_us: i64,
    pub kind: JetstreamEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<JetstreamCommit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<JetstreamIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<JetstreamAccount>,
}

/// Dynamic subscriber filter payload for Jetstream `options_update` client frames.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JetstreamOptionsUpdatePayload {
    #[serde(default)]
    pub wanted_collections: Vec<NsidPattern>,
    #[serde(default)]
    pub wanted_dids: Vec<Did>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_message_size_bytes: Option<u64>,
}

/// Client-to-server Jetstream `options_update` WebSocket message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JetstreamOptionsUpdate {
    #[serde(rename = "type")]
    pub message_type: String,
    pub payload: JetstreamOptionsUpdatePayload,
}

impl JetstreamOptionsUpdate {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "jetstream.options_update";
        if self.message_type != "options_update" {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "expected type 'options_update', got '{}'",
                    self.message_type
                ),
            ));
        }
        if self.payload.wanted_collections.len() > MAX_JETSTREAM_WANTED_COLLECTIONS {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "wantedCollections {} exceeds max {MAX_JETSTREAM_WANTED_COLLECTIONS}",
                    self.payload.wanted_collections.len()
                ),
            ));
        }
        if self.payload.wanted_dids.len() > MAX_JETSTREAM_WANTED_DIDS {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "wantedDids {} exceeds max {MAX_JETSTREAM_WANTED_DIDS}",
                    self.payload.wanted_dids.len()
                ),
            ));
        }
        Ok(())
    }
}

impl Validate for JetstreamOptionsUpdate {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Output of `com.atproto.sync.getLatestCommit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetLatestCommitOutput {
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub rev: Tid,
}

/// Output of `com.atproto.sync.getRepoStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetRepoStatusOutput {
    pub did: Did,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<Tid>,
}

/// Repository reference returned in `com.atproto.sync.listRepos`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoRef {
    pub did: Did,
    #[serde(with = "crate::cid::cid_as_string")]
    pub head: CidV1,
    pub rev: Tid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AccountStatus>,
}

/// Output of `com.atproto.sync.listRepos`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListReposOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub repos: Vec<RepoRef>,
}

/// Output of `com.atproto.sync.listBlobs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListBlobsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(with = "crate::lexicon::vec_cid_as_string")]
    pub cids: Vec<CidV1>,
}

/// Relay host status (`com.atproto.sync.defs#hostStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostStatus {
    Active,
    Idle,
    Offline,
    Throttled,
    Banned,
}

/// Host entry returned in `com.atproto.sync.listHosts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    pub hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<HostStatus>,
}

/// Output of `com.atproto.sync.listHosts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListHostsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub hosts: Vec<HostInfo>,
}

/// Input of `com.atproto.sync.requestCrawl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestCrawlInput {
    pub hostname: String,
}
