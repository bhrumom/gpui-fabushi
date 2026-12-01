//! Full AT Protocol Sync 1.1 `VerifyRepoCommit` and `#sync` cryptographic & MST verification pipeline.

use std::str::FromStr;

use chrono::Utc;

use atproto_core::cbor::{from_drisl_cbor, to_atproto_json};
use atproto_core::cid::CidV1;
use atproto_core::crypto::VerifyingKey;
use atproto_core::lexicon::com_atproto::sync::{
    CommitEvent, MAX_COMMIT_BLOCKS_BYTES, SyncEvent,
};
use atproto_core::mst::{
    EMPTY_MST_ROOT_CID_STR, MAX_COMMIT_OPS, MstTree, SyncCommitOp, verify_commit_ops_inversion,
};
use atproto_core::repo::{CarV1Reader, CommitV3};
use atproto_core::syntax::{DidDocument, Nsid, RecordKey};

use crate::error::{RelayError, RelayResult};
use crate::resolver::DidResolver;
use crate::security::{extract_url_host_authority, validate_pds_host};
use crate::store::RepoRecord;

/// Maximum permitted byte length of a single created/updated record block (`1,000,000` bytes).
pub const MAX_SINGLE_RECORD_BYTES: usize = 1_000_000;

/// Maximum allowed future clock skew for commit `rev` timestamps (`5` minutes in microseconds).
pub const MAX_FUTURE_REV_SKEW_US: i64 = 5 * 60 * 1_000_000;

/// Decoded and verified record mutation extracted from a validated Sync 1.1 `#commit` event.
#[derive(Clone, Debug)]
pub struct VerifiedCommitOp {
    pub action: String,
    pub collection: Nsid,
    pub rkey: RecordKey,
    pub cid: Option<CidV1>,
    pub record_json: Option<serde_json::Value>,
}

/// Output of full Sync 1.1 [`verify_repo_commit`].
#[derive(Clone, Debug)]
pub struct VerifiedCommit {
    pub commit: CommitV3,
    pub commit_cid: CidV1,
    pub did_doc: DidDocument,
    pub ops: Vec<VerifiedCommitOp>,
}

/// Output of `#sync` event verification.
#[derive(Clone, Debug)]
pub struct VerifiedSyncHead {
    pub commit: CommitV3,
    pub commit_cid: CidV1,
    pub did_doc: DidDocument,
}

/// Runs the complete Sync 1.1 `VerifyRepoCommit` pipeline (`indigo/cmd/relay/relay/verify.go`).
///
/// Validates CARv1 block hashes, size/op limits, Commit v3 structure & signature (with one-time
/// DID force-refresh retry), monotonic & bounded `rev`, authoritative PDS host matching, canonical
/// DRISL-CBOR record decoding (without rejecting unknown Lexicons), and strict Sync 1.1 MST
/// operation inversion.
#[allow(clippy::too_many_arguments)]
pub async fn verify_repo_commit(
    commit_evt: &CommitEvent,
    origin_host: &str,
    prev_repo: Option<&RepoRecord>,
    resolver: &DidResolver,
    did_doc_override: Option<&DidDocument>,
    enforce_pds_host_match: bool,
    dev_mode: bool,
    now_us: Option<i64>,
) -> RelayResult<VerifiedCommit> {
    // 1 & 2. Enforce CAR block slice and operation count limits.
    if commit_evt.blocks.as_slice().len() > MAX_COMMIT_BLOCKS_BYTES {
        return Err(RelayError::InvalidCommit(format!(
            "commit blocks length {} exceeds max {MAX_COMMIT_BLOCKS_BYTES} bytes",
            commit_evt.blocks.as_slice().len()
        )));
    }
    if commit_evt.ops.len() > MAX_COMMIT_OPS {
        return Err(RelayError::InvalidCommit(format!(
            "commit ops length {} exceeds max {MAX_COMMIT_OPS}",
            commit_evt.ops.len()
        )));
    }

    // 3 & 4. Parse CARv1 (verifying SHA-256 of EVERY block) and check root CID == commit_evt.commit.
    let (car_root, block_map) = CarV1Reader::read_with_single_root(commit_evt.blocks.as_slice())
        .map_err(|e| RelayError::InvalidCommit(format!("invalid CARv1 blocks: {e}")))?;
    if car_root != commit_evt.commit {
        return Err(RelayError::InvalidCommit(format!(
            "CAR root CID {car_root} does not match commit CID {}",
            commit_evt.commit
        )));
    }

    // 5 & 6. Decode CommitV3, verify structure, DID match, and rev match.
    let commit_bytes = block_map.get(&car_root).ok_or_else(|| {
        RelayError::InvalidCommit(format!("CAR missing root commit block {car_root}"))
    })?;
    let commit = CommitV3::from_cbor(commit_bytes)
        .map_err(|e| RelayError::InvalidCommit(format!("invalid CommitV3 CBOR: {e}")))?;
    commit
        .verify_structure()
        .map_err(|e| RelayError::InvalidCommit(format!("CommitV3 structure invalid: {e}")))?;

    if commit.did != commit_evt.repo {
        return Err(RelayError::InvalidCommit(format!(
            "commit DID '{}' does not match event repo '{}'",
            commit.did, commit_evt.repo
        )));
    }
    if commit.rev != commit_evt.rev {
        return Err(RelayError::InvalidCommit(format!(
            "commit rev '{}' does not match event rev '{}'",
            commit.rev, commit_evt.rev
        )));
    }

    // 7. Validate each op, single record <= 1MB, and valid DRISL-CBOR (accepting ANY NSID collection!).
    let mut sync_ops = Vec::with_capacity(commit_evt.ops.len());
    let mut verified_ops = Vec::with_capacity(commit_evt.ops.len());
    for op in &commit_evt.ops {
        op.validate()
            .map_err(|e| RelayError::InvalidCommit(format!("invalid repoOp: {e}")))?;
        let (col_str, rkey_str) = op.path.split_once('/').ok_or_else(|| {
            RelayError::InvalidCommit(format!("invalid repoOp path '{}'", op.path))
        })?;
        let collection = Nsid::parse(col_str)
            .map_err(|e| RelayError::InvalidCommit(format!("invalid collection '{col_str}': {e}")))?;
        let rkey = RecordKey::parse(rkey_str)
            .map_err(|e| RelayError::InvalidCommit(format!("invalid rkey '{rkey_str}': {e}")))?;

        match op.action.as_str() {
            "create" => {
                let cid = op.cid.ok_or_else(|| {
                    RelayError::InvalidCommit(format!("create op '{}' missing cid", op.path))
                })?;
                let rec_json = decode_verified_record_json(&block_map, &cid, &op.path)?;
                sync_ops.push(SyncCommitOp::Create {
                    path: op.path.clone(),
                    cid,
                });
                verified_ops.push(VerifiedCommitOp {
                    action: "create".to_owned(),
                    collection,
                    rkey,
                    cid: Some(cid),
                    record_json: Some(rec_json),
                });
            }
            "update" => {
                let cid = op.cid.ok_or_else(|| {
                    RelayError::InvalidCommit(format!("update op '{}' missing cid", op.path))
                })?;
                let prev = op.prev.ok_or_else(|| {
                    RelayError::InvalidCommit(format!(
                        "Sync 1.1 update op '{}' missing prev CID",
                        op.path
                    ))
                })?;
                let rec_json = decode_verified_record_json(&block_map, &cid, &op.path)?;
                sync_ops.push(SyncCommitOp::Update {
                    path: op.path.clone(),
                    cid,
                    prev,
                });
                verified_ops.push(VerifiedCommitOp {
                    action: "update".to_owned(),
                    collection,
                    rkey,
                    cid: Some(cid),
                    record_json: Some(rec_json),
                });
            }
            "delete" => {
                let prev = op.prev.ok_or_else(|| {
                    RelayError::InvalidCommit(format!(
                        "Sync 1.1 delete op '{}' missing prev CID",
                        op.path
                    ))
                })?;
                sync_ops.push(SyncCommitOp::Delete {
                    path: op.path.clone(),
                    prev,
                });
                verified_ops.push(VerifiedCommitOp {
                    action: "delete".to_owned(),
                    collection,
                    rkey,
                    cid: None,
                    record_json: None,
                });
            }
            other => {
                return Err(RelayError::InvalidCommit(format!(
                    "unsupported repoOp action '{other}'"
                )));
            }
        }
    }

    // 8. Check rev timestamp <= now + 5 minutes.
    let current_us = now_us.unwrap_or_else(|| Utc::now().timestamp_micros());
    let rev_us = commit.rev.timestamp_micros() as i64;
    if rev_us > current_us.saturating_add(MAX_FUTURE_REV_SKEW_US) {
        return Err(RelayError::FutureRev(format!(
            "commit rev '{}' timestamp {rev_us} exceeds 5-minute future skew limit",
            commit.rev
        )));
    }

    // 9. Enforce strictly monotonic rev when repo has prior revision.
    if let Some(prev_rev) = prev_repo.and_then(|r| r.rev.as_ref())
        && commit.rev <= *prev_rev
    {
        return Err(RelayError::NonMonotonicRev(format!(
            "commit rev '{}' is not strictly greater than previous rev '{prev_rev}'",
            commit.rev
        )));
    }

    // 10. Resolve DID doc, verify PDS host match + low-S ECDSA signature (with 1x force-refresh retry).
    let did_doc = verify_commit_authority_and_sig(
        &commit,
        origin_host,
        resolver,
        did_doc_override,
        enforce_pds_host_match,
        dev_mode,
    )
    .await?;

    // 11. Sync 1.1 MST operation inversion verification.
    if let Some(prev_data_cid) = prev_repo.and_then(|r| r.data_cid) {
        if commit_evt.prev_data != Some(prev_data_cid) {
            return Err(RelayError::InvalidCommit(format!(
                "prevData mismatch: expected Some({prev_data_cid}), got {:?}",
                commit_evt.prev_data
            )));
        }
        verify_commit_ops_inversion(&commit, prev_data_cid, &block_map, &sync_ops)
            .map_err(|e| RelayError::InvalidCommit(format!("MST inversion failed: {e}")))?;
    } else if sync_ops.is_empty() {
        if let Some(prev_data_cid) = commit_evt.prev_data {
            verify_commit_ops_inversion(&commit, prev_data_cid, &block_map, &sync_ops)
                .map_err(|e| RelayError::InvalidCommit(format!("MST inversion failed: {e}")))?;
        } else if commit.data.to_string() != EMPTY_MST_ROOT_CID_STR {
            MstTree::from_blocks(commit.data, &block_map).map_err(|e| {
                RelayError::InvalidCommit(format!("invalid initial MST root {}: {e}", commit.data))
            })?;
        }
    } else {
        let base_prev = match commit_evt.prev_data {
            Some(pd) => pd,
            None => CidV1::from_str(EMPTY_MST_ROOT_CID_STR)
                .expect("constant EMPTY_MST_ROOT_CID_STR is a valid CIDv1"),
        };
        verify_commit_ops_inversion(&commit, base_prev, &block_map, &sync_ops)
            .map_err(|e| RelayError::InvalidCommit(format!("initial MST inversion failed: {e}")))?;
    }

    Ok(VerifiedCommit {
        commit,
        commit_cid: car_root,
        did_doc,
        ops: verified_ops,
    })
}

/// Verifies a Sync 1.1 `#sync` head reset event (CARv1 commit block, signature, rev, PDS host).
pub async fn verify_sync_event(
    sync_evt: &SyncEvent,
    origin_host: &str,
    resolver: &DidResolver,
    did_doc_override: Option<&DidDocument>,
    enforce_pds_host_match: bool,
    dev_mode: bool,
    now_us: Option<i64>,
) -> RelayResult<VerifiedSyncHead> {
    if sync_evt.blocks.as_slice().len() > MAX_COMMIT_BLOCKS_BYTES {
        return Err(RelayError::InvalidCommit(format!(
            "sync blocks length {} exceeds max {MAX_COMMIT_BLOCKS_BYTES} bytes",
            sync_evt.blocks.as_slice().len()
        )));
    }
    let (car_root, block_map) = CarV1Reader::read_with_single_root(sync_evt.blocks.as_slice())
        .map_err(|e| RelayError::InvalidCommit(format!("invalid #sync CARv1 blocks: {e}")))?;
    let commit_bytes = block_map.get(&car_root).ok_or_else(|| {
        RelayError::InvalidCommit(format!("#sync CAR missing root commit block {car_root}"))
    })?;
    let commit = CommitV3::from_cbor(commit_bytes)
        .map_err(|e| RelayError::InvalidCommit(format!("invalid #sync CommitV3 CBOR: {e}")))?;
    commit
        .verify_structure()
        .map_err(|e| RelayError::InvalidCommit(format!("#sync CommitV3 structure invalid: {e}")))?;

    if commit.did != sync_evt.did {
        return Err(RelayError::InvalidCommit(format!(
            "#sync commit DID '{}' does not match event did '{}'",
            commit.did, sync_evt.did
        )));
    }
    if commit.rev != sync_evt.rev {
        return Err(RelayError::InvalidCommit(format!(
            "#sync commit rev '{}' does not match event rev '{}'",
            commit.rev, sync_evt.rev
        )));
    }

    let current_us = now_us.unwrap_or_else(|| Utc::now().timestamp_micros());
    let rev_us = commit.rev.timestamp_micros() as i64;
    if rev_us > current_us.saturating_add(MAX_FUTURE_REV_SKEW_US) {
        return Err(RelayError::FutureRev(format!(
            "#sync rev '{}' timestamp {rev_us} exceeds 5-minute future skew limit",
            commit.rev
        )));
    }

    let did_doc = verify_commit_authority_and_sig(
        &commit,
        origin_host,
        resolver,
        did_doc_override,
        enforce_pds_host_match,
        dev_mode,
    )
    .await?;

    Ok(VerifiedSyncHead {
        commit,
        commit_cid: car_root,
        did_doc,
    })
}

fn decode_verified_record_json(
    block_map: &std::collections::BTreeMap<CidV1, Vec<u8>>,
    cid: &CidV1,
    path: &str,
) -> RelayResult<serde_json::Value> {
    let rec_bytes = block_map.get(cid).ok_or_else(|| {
        RelayError::InvalidCommit(format!("CAR missing record block {cid} for op '{path}'"))
    })?;
    if rec_bytes.len() > MAX_SINGLE_RECORD_BYTES {
        return Err(RelayError::InvalidCommit(format!(
            "record block {cid} at '{path}' length {} exceeds max {MAX_SINGLE_RECORD_BYTES} bytes",
            rec_bytes.len()
        )));
    }
    let drisl_val = from_drisl_cbor(rec_bytes).map_err(|e| {
        RelayError::InvalidCommit(format!(
            "record block {cid} at '{path}' is not valid DRISL-CBOR: {e}"
        ))
    })?;
    Ok(to_atproto_json(&drisl_val))
}

async fn verify_commit_authority_and_sig(
    commit: &CommitV3,
    origin_host: &str,
    resolver: &DidResolver,
    did_doc_override: Option<&DidDocument>,
    enforce_pds_host_match: bool,
    dev_mode: bool,
) -> RelayResult<DidDocument> {
    if let Some(doc) = did_doc_override {
        doc.validate_id(&commit.did)
            .map_err(|e| RelayError::InvalidCommit(format!("DID doc id mismatch: {e}")))?;
        check_pds_host_and_signature(commit, doc, origin_host, enforce_pds_host_match, dev_mode)?;
        return Ok(doc.clone());
    }

    let doc = resolver.resolve(&commit.did, false).await?;
    match check_pds_host_and_signature(commit, &doc, origin_host, enforce_pds_host_match, dev_mode)
    {
        Ok(()) => Ok(doc),
        Err(_first_err) => {
            // One-time force refresh on key rotation or PDS migration mismatch.
            let refreshed = resolver.resolve(&commit.did, true).await?;
            check_pds_host_and_signature(
                commit,
                &refreshed,
                origin_host,
                enforce_pds_host_match,
                dev_mode,
            )?;
            Ok(refreshed)
        }
    }
}

fn check_pds_host_and_signature(
    commit: &CommitV3,
    did_doc: &DidDocument,
    origin_host: &str,
    enforce_pds_host_match: bool,
    dev_mode: bool,
) -> RelayResult<()> {
    if enforce_pds_host_match
        && let Some(pds_ep) = did_doc.pds_endpoint()
    {
        let doc_host = extract_url_host_authority(pds_ep).ok_or_else(|| {
            RelayError::InvalidCommit(format!("invalid #atproto_pds serviceEndpoint '{pds_ep}'"))
        })?;
        let expected_host = validate_pds_host(origin_host, dev_mode)
            .unwrap_or_else(|_| origin_host.trim().to_ascii_lowercase());
        if doc_host != expected_host {
            return Err(RelayError::InvalidCommit(format!(
                "authoritative PDS host '{doc_host}' in DID doc does not match origin host '{expected_host}'"
            )));
        }
    }

    let vm = did_doc.atproto_signing_key().ok_or_else(|| {
        RelayError::InvalidCommit(format!(
            "DID document for '{}' missing #atproto signing verification method",
            commit.did
        ))
    })?;
    let vk = VerifyingKey::from_verification_method(vm).map_err(|e| {
        RelayError::InvalidCommit(format!(
            "invalid #atproto signing key in DID doc for '{}': {e}",
            commit.did
        ))
    })?;
    commit.verify(&vk).map_err(|e| {
        RelayError::InvalidCommit(format!(
            "commit signature verification failed for '{}': {e}",
            commit.did
        ))
    })
}
