//! `com.atproto.repo.*` CRUD, atomic writes, strong reference, and blob Lexicons.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::lexicon::Validate;
use crate::mst::MAX_COMMIT_OPS;
use crate::repo::BlobRef;
use crate::syntax::{AtIdentifier, AtUri, Did, Handle, Nsid, RecordKey, Tid};

/// Content-addressed strong reference to a specific record version (`com.atproto.repo.strongRef`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StrongRef {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
}

/// Commit metadata returned by repo write endpoints (`com.atproto.repo.defs#commitMeta`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitMeta {
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub rev: Tid,
}

/// Output of `com.atproto.repo.describeRepo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeRepoOutput {
    pub handle: Handle,
    pub did: Did,
    pub did_doc: serde_json::Value,
    pub collections: Vec<Nsid>,
    pub handle_is_correct: bool,
}

/// Input of `com.atproto.repo.createRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRecordInput {
    pub repo: AtIdentifier,
    pub collection: Nsid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rkey: Option<RecordKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<bool>,
    pub record: serde_json::Value,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub swap_commit: Option<CidV1>,
}

/// Output of `com.atproto.repo.createRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRecordOutput {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_status: Option<String>,
}

/// Input of `com.atproto.repo.putRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutRecordInput {
    pub repo: AtIdentifier,
    pub collection: Nsid,
    pub rkey: RecordKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<bool>,
    pub record: serde_json::Value,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub swap_record: Option<CidV1>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub swap_commit: Option<CidV1>,
}

/// Output of `com.atproto.repo.putRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutRecordOutput {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_status: Option<String>,
}

/// Input of `com.atproto.repo.deleteRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRecordInput {
    pub repo: AtIdentifier,
    pub collection: Nsid,
    pub rkey: RecordKey,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub swap_record: Option<CidV1>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub swap_commit: Option<CidV1>,
}

/// Output of `com.atproto.repo.deleteRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRecordOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitMeta>,
}

/// Output of `com.atproto.repo.getRecord`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetRecordOutput {
    pub uri: AtUri,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub cid: Option<CidV1>,
    pub value: serde_json::Value,
}

/// Record item returned by `com.atproto.repo.listRecords`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordEntry {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub value: serde_json::Value,
}

/// Output of `com.atproto.repo.listRecords`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRecordsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub records: Vec<RecordEntry>,
}

/// Individual atomic write operation inside `com.atproto.repo.applyWrites`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ApplyWriteOp {
    #[serde(rename = "com.atproto.repo.applyWrites#create")]
    Create {
        collection: Nsid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rkey: Option<RecordKey>,
        value: serde_json::Value,
    },
    #[serde(rename = "com.atproto.repo.applyWrites#update")]
    Update {
        collection: Nsid,
        rkey: RecordKey,
        value: serde_json::Value,
        #[serde(
            default,
            rename = "swapRecord",
            skip_serializing_if = "Option::is_none",
            with = "crate::cid::opt_cid_as_string"
        )]
        swap_record: Option<CidV1>,
    },
    #[serde(rename = "com.atproto.repo.applyWrites#delete")]
    Delete { collection: Nsid, rkey: RecordKey },
}

/// Input of `com.atproto.repo.applyWrites`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyWritesInput {
    pub repo: AtIdentifier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<bool>,
    pub writes: Vec<ApplyWriteOp>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::cid::opt_cid_as_string"
    )]
    pub swap_commit: Option<CidV1>,
}

impl ApplyWritesInput {
    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = "com.atproto.repo.applyWrites";
        if self.writes.is_empty() {
            return Err(AtprotoError::lexicon(SCHEMA, "writes must not be empty"));
        }
        if self.writes.len() > MAX_COMMIT_OPS {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "writes length {} exceeds max {MAX_COMMIT_OPS} commit ops",
                    self.writes.len()
                ),
            ));
        }
        Ok(())
    }
}

impl Validate for ApplyWritesInput {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Per-operation result inside `com.atproto.repo.applyWrites`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum ApplyWriteResult {
    #[serde(rename = "com.atproto.repo.applyWrites#createResult", rename_all = "camelCase")]
    CreateResult {
        uri: AtUri,
        #[serde(with = "crate::cid::cid_as_string")]
        cid: CidV1,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        validation_status: Option<String>,
    },
    #[serde(rename = "com.atproto.repo.applyWrites#updateResult", rename_all = "camelCase")]
    UpdateResult {
        uri: AtUri,
        #[serde(with = "crate::cid::cid_as_string")]
        cid: CidV1,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        validation_status: Option<String>,
    },
    #[serde(rename = "com.atproto.repo.applyWrites#deleteResult")]
    DeleteResult {},
}

/// Output of `com.atproto.repo.applyWrites`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyWritesOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<ApplyWriteResult>>,
}

/// Output of `com.atproto.repo.uploadBlob`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadBlobOutput {
    pub blob: BlobRef,
}

/// Missing blob entry returned by `com.atproto.repo.listMissingBlobs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordBlob {
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
    pub record_uri: AtUri,
}

/// Output of `com.atproto.repo.listMissingBlobs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListMissingBlobsOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub blobs: Vec<RecordBlob>,
}
