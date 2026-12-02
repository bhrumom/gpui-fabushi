//! Atomic repository write engine: DRISL-CBOR & Lexicon validation, MST mutations,
//! blob reference extraction, CARv1 export/import, and Sync 1.1 proof slice generation.

use std::collections::BTreeMap;

use atproto_core::cbor::{DrislValue, from_atproto_json, from_drisl_cbor, to_atproto_json, to_drisl_cbor};
use atproto_core::cid::CidV1;
use atproto_core::crypto::{SigningKey, VerifyingKey};
use atproto_core::lexicon::Validate;
use atproto_core::lexicon::app_bsky::actor::{ProfileRecord, StatusRecord};
use atproto_core::lexicon::app_bsky::feed::{
    GeneratorRecord, LikeRecord, PostRecord, PostgateRecord, RepostRecord, ThreadgateRecord,
};
use atproto_core::lexicon::app_bsky::graph::{
    BlockRecord, FollowRecord, ListBlockRecord, ListItemRecord, ListRecord, StarterPackRecord,
    VerificationRecord,
};
use atproto_core::lexicon::com_atproto::repo::{ApplyWriteResult, CommitMeta};
use atproto_core::lexicon::com_atproto::sync::{MAX_COMMIT_BLOCKS_BYTES, RepoOp};
use atproto_core::lexicon::fabushi_bot::{BotDeclaration, CreationItem};
use atproto_core::mst::{MAX_COMMIT_OPS, MstTree};
use atproto_core::repo::{BlobOrLegacy, CarV1Reader, CarV1Writer, CommitV3};
use atproto_core::syntax::{AtUri, Datetime, Did, Nsid, RecordKey, Tid, TidGenerator};

use crate::error::{PdsError, PdsResult};
use crate::store::PdsStore;
use crate::store::repo::RecordWriteOp;

/// Single validated write request inside an atomic repository commit.
#[derive(Clone, Debug)]
pub enum RepoWriteSpec {
    Create {
        collection: Nsid,
        rkey: Option<RecordKey>,
        record: serde_json::Value,
        validate: Option<bool>,
    },
    Put {
        collection: Nsid,
        rkey: RecordKey,
        record: serde_json::Value,
        validate: Option<bool>,
        swap_record: Option<CidV1>,
    },
    Delete {
        collection: Nsid,
        rkey: RecordKey,
        swap_record: Option<CidV1>,
    },
}

/// Outcome of an atomic repository write transaction, ready for `#commit` firehose emission.
#[derive(Clone, Debug)]
pub struct CommitOutcome {
    pub commit_cid: CidV1,
    pub rev: Tid,
    pub since: Option<Tid>,
    pub prev_data: Option<CidV1>,
    pub car_blocks: Vec<u8>,
    pub ops: Vec<RepoOp>,
    pub results: Vec<ApplyWriteResult>,
    pub mutated: bool,
}

/// Validates an incoming JSON record against ATProto DRISL rules and known Lexicon schemas.
///
/// Returns `(canonical_json, drisl_cbor_bytes, record_cid, blob_cids, validation_status)`.
pub fn prepare_and_validate_record(
    collection: &Nsid,
    mut record: serde_json::Value,
    validate: Option<bool>,
) -> PdsResult<(serde_json::Value, Vec<u8>, CidV1, Vec<CidV1>, Option<String>)> {
    let should_validate = validate.unwrap_or(true);
    let Some(obj) = record.as_object_mut() else {
        return Err(PdsError::InvalidRequest(
            "record must be a JSON object".to_owned(),
        ));
    };

    match obj.get("$type").and_then(serde_json::Value::as_str) {
        Some(existing) if existing != collection.as_str() => {
            if should_validate {
                return Err(PdsError::InvalidRequest(format!(
                    "record $type '{existing}' does not match collection '{collection}'"
                )));
            }
        }
        None => {
            obj.insert(
                "$type".to_owned(),
                serde_json::Value::String(collection.as_str().to_owned()),
            );
        }
        Some(_) => {}
    }

    // Strict ATProto DRISL conversion (rejects floats, bad CIDs, non-finite numbers, invalid $bytes).
    let drisl_val = from_atproto_json(&record)?;
    let cbor_bytes = to_drisl_cbor(&drisl_val)?;
    if cbor_bytes.len() > 1_000_000 {
        return Err(PdsError::InvalidRequest(format!(
            "record DRISL-CBOR size {} exceeds 1,000,000 byte limit",
            cbor_bytes.len()
        )));
    }
    let cid = CidV1::cid_for_dag_cbor(&cbor_bytes);
    let blob_cids = extract_blob_cids(&drisl_val);

    let validation_status = if should_validate {
        let known = validate_known_lexicon(collection.as_str(), &record)?;
        Some(if known { "valid" } else { "unknown" }.to_owned())
    } else {
        None
    };

    Ok((record, cbor_bytes, cid, blob_cids, validation_status))
}

fn validate_known_lexicon(collection: &str, record: &serde_json::Value) -> PdsResult<bool> {
    fn parse_and_validate<T>(val: &serde_json::Value) -> PdsResult<bool>
    where
        T: serde::de::DeserializeOwned + Validate,
    {
        let parsed: T = serde_json::from_value(val.clone())
            .map_err(|e| PdsError::InvalidRequest(format!("invalid record schema: {e}")))?;
        parsed.validate()?;
        Ok(true)
    }

    fn parse_only<T>(val: &serde_json::Value) -> PdsResult<bool>
    where
        T: serde::de::DeserializeOwned,
    {
        let _: T = serde_json::from_value(val.clone())
            .map_err(|e| PdsError::InvalidRequest(format!("invalid record schema: {e}")))?;
        Ok(true)
    }

    match collection {
        PostRecord::COLLECTION => parse_and_validate::<PostRecord>(record),
        LikeRecord::COLLECTION => parse_only::<LikeRecord>(record),
        RepostRecord::COLLECTION => parse_only::<RepostRecord>(record),
        GeneratorRecord::COLLECTION => parse_and_validate::<GeneratorRecord>(record),
        ThreadgateRecord::COLLECTION => parse_and_validate::<ThreadgateRecord>(record),
        PostgateRecord::COLLECTION => parse_and_validate::<PostgateRecord>(record),
        ProfileRecord::COLLECTION => parse_and_validate::<ProfileRecord>(record),
        StatusRecord::COLLECTION => parse_and_validate::<StatusRecord>(record),
        FollowRecord::COLLECTION => parse_only::<FollowRecord>(record),
        BlockRecord::COLLECTION => parse_only::<BlockRecord>(record),
        ListRecord::COLLECTION => parse_and_validate::<ListRecord>(record),
        ListItemRecord::COLLECTION => parse_only::<ListItemRecord>(record),
        ListBlockRecord::COLLECTION => parse_only::<ListBlockRecord>(record),
        StarterPackRecord::COLLECTION => parse_and_validate::<StarterPackRecord>(record),
        VerificationRecord::COLLECTION => parse_and_validate::<VerificationRecord>(record),
        BotDeclaration::COLLECTION => parse_and_validate::<BotDeclaration>(record),
        CreationItem::COLLECTION => parse_and_validate::<CreationItem>(record),
        _ => Ok(false),
    }
}

/// Recursively walks a DRISL value and extracts all referenced ATProto blob CIDs.
pub fn extract_blob_cids(value: &DrislValue) -> Vec<CidV1> {
    let mut out = Vec::new();
    collect_blobs_recursive(value, &mut out);
    out.sort();
    out.dedup();
    out
}

fn collect_blobs_recursive(value: &DrislValue, out: &mut Vec<CidV1>) {
    if let Ok(blob) = BlobOrLegacy::from_drisl_value(value) {
        out.push(blob.cid());
        return;
    }
    match value {
        DrislValue::Array(items) => {
            for item in items {
                collect_blobs_recursive(item, out);
            }
        }
        DrislValue::Map(map) => {
            for v in map.values() {
                collect_blobs_recursive(v, out);
            }
        }
        _ => {}
    }
}

/// Builds the initial empty repository commit (`CommitV3` with `prev: null`, empty MST root, CARv1 slice).
pub fn build_empty_repo_commit(
    did: &Did,
    rev: Tid,
    signing_key: &SigningKey,
) -> PdsResult<(CidV1, CidV1, BTreeMap<CidV1, Vec<u8>>, Vec<u8>)> {
    let mut empty_mst = MstTree::new();
    let (data_cid, mut blocks) = empty_mst.export_blocks()?;
    let mut commit = CommitV3::new_unsigned(did.clone(), data_cid, rev, None);
    commit.sign(signing_key)?;
    let commit_bytes = commit.to_cbor()?;
    let commit_cid = CidV1::cid_for_dag_cbor(&commit_bytes);
    blocks.insert(commit_cid, commit_bytes.clone());

    let mut car = CarV1Writer::new(vec![commit_cid]);
    for (cid, bytes) in &blocks {
        car.add_block(*cid, bytes.clone());
    }
    let car_bytes = car.finish()?;
    Ok((commit_cid, data_cid, blocks, car_bytes))
}

/// Applies an atomic batch of repository writes (`create`, `put`, `delete`), computes the signed
/// `CommitV3` and Sync 1.1 CARv1 diff proof slice, and commits to SQLite in one transaction.
pub fn apply_atomic_writes(
    store: &PdsStore,
    did: &Did,
    signing_key: &SigningKey,
    tid_gen: &TidGenerator,
    writes: Vec<RepoWriteSpec>,
    swap_commit: Option<CidV1>,
) -> PdsResult<CommitOutcome> {
    if writes.is_empty() {
        return Err(PdsError::InvalidRequest("writes must not be empty".to_owned()));
    }
    if writes.len() > MAX_COMMIT_OPS {
        return Err(PdsError::InvalidRequest(format!(
            "writes count {} exceeds Sync 1.1 max {MAX_COMMIT_OPS}",
            writes.len()
        )));
    }

    let root = store
        .get_repo_root(did)?
        .ok_or_else(|| PdsError::RepoNotFound(format!("repository for '{did}' not found")))?;

    if let Some(expected_commit) = swap_commit
        && root.commit_cid != expected_commit
    {
        return Err(PdsError::InvalidSwap(format!(
            "swapCommit mismatch: current head is {}, expected {expected_commit}",
            root.commit_cid
        )));
    }

    let existing_blocks = store.load_all_repo_blocks(did)?;
    let mut old_tree = MstTree::from_blocks(root.data_cid, &existing_blocks)?;
    let mut new_tree = old_tree.clone();

    let mut new_record_blocks: BTreeMap<CidV1, Vec<u8>> = BTreeMap::new();
    let mut tx_writes: Vec<RecordWriteOp> = Vec::new();
    let mut repo_ops: Vec<RepoOp> = Vec::new();
    let mut results: Vec<ApplyWriteResult> = Vec::new();
    let mut mutated = false;

    for spec in writes {
        match spec {
            RepoWriteSpec::Create {
                collection,
                rkey,
                record,
                validate,
            } => {
                let resolved_rkey = match rkey {
                    Some(rk) => rk,
                    None => RecordKey::parse(tid_gen.next_tid().as_str())?,
                };
                let path = format!("{collection}/{resolved_rkey}");
                if new_tree.get(path.as_bytes())?.is_some() {
                    return Err(PdsError::InvalidRequest(format!(
                        "record already exists at '{path}'"
                    )));
                }
                let (canonical_json, cbor_bytes, rec_cid, blob_cids, validation_status) =
                    prepare_and_validate_record(&collection, record, validate)?;
                if validate != Some(false) {
                    for blob_cid in &blob_cids {
                        if store.get_blob_with_bytes(did, blob_cid)?.is_none() {
                            return Err(PdsError::InvalidRequest(format!(
                                "referenced blob '{blob_cid}' has not been uploaded"
                            )));
                        }
                    }
                }
                new_tree.put(path.as_bytes(), rec_cid)?;
                new_record_blocks.insert(rec_cid, cbor_bytes);
                tx_writes.push(RecordWriteOp::Upsert {
                    collection: collection.clone(),
                    rkey: resolved_rkey.clone(),
                    cid: rec_cid,
                    record_json: canonical_json,
                    blob_cids,
                });
                repo_ops.push(RepoOp {
                    action: "create".to_owned(),
                    path,
                    cid: Some(rec_cid),
                    prev: None,
                });
                let uri = AtUri::new(did.clone().into(), Some(collection), Some(resolved_rkey))?;
                results.push(ApplyWriteResult::CreateResult {
                    uri,
                    cid: rec_cid,
                    validation_status,
                });
                mutated = true;
            }
            RepoWriteSpec::Put {
                collection,
                rkey,
                record,
                validate,
                swap_record,
            } => {
                let path = format!("{collection}/{rkey}");
                let existing_cid = new_tree.get(path.as_bytes())?;
                if let Some(expected_rec) = swap_record
                    && existing_cid != Some(expected_rec)
                {
                    return Err(PdsError::InvalidSwap(format!(
                        "swapRecord mismatch for '{path}': expected {expected_rec}, got {existing_cid:?}"
                    )));
                }
                let (canonical_json, cbor_bytes, rec_cid, blob_cids, validation_status) =
                    prepare_and_validate_record(&collection, record, validate)?;
                if validate != Some(false) {
                    for blob_cid in &blob_cids {
                        if store.get_blob_with_bytes(did, blob_cid)?.is_none() {
                            return Err(PdsError::InvalidRequest(format!(
                                "referenced blob '{blob_cid}' has not been uploaded"
                            )));
                        }
                    }
                }
                let uri = AtUri::new(did.clone().into(), Some(collection.clone()), Some(rkey.clone()))?;
                if existing_cid == Some(rec_cid) {
                    results.push(ApplyWriteResult::UpdateResult {
                        uri,
                        cid: rec_cid,
                        validation_status,
                    });
                    continue;
                }
                new_tree.put(path.as_bytes(), rec_cid)?;
                new_record_blocks.insert(rec_cid, cbor_bytes);
                tx_writes.push(RecordWriteOp::Upsert {
                    collection,
                    rkey,
                    cid: rec_cid,
                    record_json: canonical_json,
                    blob_cids,
                });
                if let Some(prev_cid) = existing_cid {
                    repo_ops.push(RepoOp {
                        action: "update".to_owned(),
                        path,
                        cid: Some(rec_cid),
                        prev: Some(prev_cid),
                    });
                    results.push(ApplyWriteResult::UpdateResult {
                        uri,
                        cid: rec_cid,
                        validation_status,
                    });
                } else {
                    repo_ops.push(RepoOp {
                        action: "create".to_owned(),
                        path,
                        cid: Some(rec_cid),
                        prev: None,
                    });
                    results.push(ApplyWriteResult::CreateResult {
                        uri,
                        cid: rec_cid,
                        validation_status,
                    });
                }
                mutated = true;
            }
            RepoWriteSpec::Delete {
                collection,
                rkey,
                swap_record,
            } => {
                let path = format!("{collection}/{rkey}");
                let existing_cid = new_tree.get(path.as_bytes())?;
                if let Some(expected_rec) = swap_record
                    && existing_cid != Some(expected_rec)
                {
                    return Err(PdsError::InvalidSwap(format!(
                        "swapRecord mismatch for delete '{path}': expected {expected_rec}, got {existing_cid:?}"
                    )));
                }
                if let Some(prev_cid) = existing_cid {
                    new_tree.delete(path.as_bytes())?;
                    tx_writes.push(RecordWriteOp::Delete { collection, rkey });
                    repo_ops.push(RepoOp {
                        action: "delete".to_owned(),
                        path,
                        cid: None,
                        prev: Some(prev_cid),
                    });
                    mutated = true;
                }
                results.push(ApplyWriteResult::DeleteResult {});
            }
        }
    }

    if !mutated {
        return Ok(CommitOutcome {
            commit_cid: root.commit_cid,
            rev: root.rev,
            since: None,
            prev_data: None,
            car_blocks: Vec::new(),
            ops: Vec::new(),
            results,
            mutated: false,
        });
    }

    let new_data_cid = new_tree.root_cid()?;
    let new_rev = next_monotonic_rev(tid_gen, &root.rev);
    let mut commit = CommitV3::new_unsigned(did.clone(), new_data_cid, new_rev.clone(), None);
    commit.sign(signing_key)?;
    let commit_bytes = commit.to_cbor()?;
    let commit_cid = CidV1::cid_for_dag_cbor(&commit_bytes);

    // Build Sync 1.1 minimal diff + covering proof block set so `verify_commit_ops_inversion` succeeds.
    let diff_mst_blocks = new_tree.diff_against(&mut old_tree)?;
    let mut persist_blocks = diff_mst_blocks.clone();
    persist_blocks.insert(commit_cid, commit_bytes.clone());
    for (rcid, rbytes) in &new_record_blocks {
        persist_blocks.insert(*rcid, rbytes.clone());
    }

    let mut car_block_map = diff_mst_blocks;
    for op in &repo_ops {
        let proof = new_tree.covering_proof(op.path.as_bytes())?;
        car_block_map.extend(proof);
    }
    car_block_map.insert(commit_cid, commit_bytes);
    for (rcid, rbytes) in new_record_blocks {
        car_block_map.insert(rcid, rbytes);
    }

    let mut car_writer = CarV1Writer::new(vec![commit_cid]);
    for (cid, bytes) in car_block_map {
        car_writer.add_block(cid, bytes);
    }
    let car_blocks = car_writer.finish()?;
    if car_blocks.len() > MAX_COMMIT_BLOCKS_BYTES {
        return Err(PdsError::InvalidRequest(format!(
            "commit diff CARv1 size {} exceeds Sync 1.1 max {MAX_COMMIT_BLOCKS_BYTES}",
            car_blocks.len()
        )));
    }

    let indexed_at = Datetime::now();
    store.apply_repo_commit_tx(
        did,
        &new_rev,
        &commit_cid,
        &new_data_cid,
        &persist_blocks,
        &tx_writes,
        &indexed_at,
    )?;

    Ok(CommitOutcome {
        commit_cid,
        rev: new_rev,
        since: Some(root.rev),
        prev_data: Some(root.data_cid),
        car_blocks,
        ops: repo_ops,
        results,
        mutated: true,
    })
}

fn next_monotonic_rev(tid_gen: &TidGenerator, prev_rev: &Tid) -> Tid {
    let candidate = tid_gen.next_tid();
    if candidate.as_str() > prev_rev.as_str() {
        candidate
    } else {
        TidGenerator::from_last_tid(prev_rev).next_tid()
    }
}

/// Exports a repository as a CARv1 archive (`com.atproto.sync.getRepo`).
pub fn export_repo_car(store: &PdsStore, did: &Did, _since: Option<&Tid>) -> PdsResult<Vec<u8>> {
    let root = store
        .get_repo_root(did)?
        .ok_or_else(|| PdsError::RepoNotFound(format!("repository for '{did}' not found")))?;
    let all_blocks = store.load_all_repo_blocks(did)?;
    let commit_bytes = all_blocks
        .get(&root.commit_cid)
        .ok_or_else(|| PdsError::BlockNotFound(format!("commit block {} missing", root.commit_cid)))?
        .clone();

    let mut tree = MstTree::from_blocks(root.data_cid, &all_blocks)?;
    let (_, mst_blocks) = tree.export_blocks()?;
    let entries = tree.list()?;

    let mut car = CarV1Writer::new(vec![root.commit_cid]);
    car.add_block(root.commit_cid, commit_bytes);
    for (cid, bytes) in mst_blocks {
        car.add_block(cid, bytes);
    }
    for (_, rec_cid) in entries {
        if let Some(rec_bytes) = all_blocks.get(&rec_cid) {
            car.add_block(rec_cid, rec_bytes.clone());
        }
    }
    Ok(car.finish()?)
}

/// Exports specific CID blocks as a CARv1 archive (`com.atproto.sync.getBlocks`).
pub fn export_blocks_car(store: &PdsStore, did: &Did, cids: &[CidV1]) -> PdsResult<Vec<u8>> {
    if cids.is_empty() {
        return Err(PdsError::InvalidRequest("cids must not be empty".to_owned()));
    }
    let mut car = CarV1Writer::new(cids.to_vec());
    for cid in cids {
        let bytes = store
            .get_repo_block(did, cid)?
            .ok_or_else(|| PdsError::BlockNotFound(format!("block {cid} not found in repo {did}")))?;
        car.add_block(*cid, bytes);
    }
    Ok(car.finish()?)
}

/// Exports a Sync 1.1 CARv1 Merkle proof for `(collection, rkey)` (`com.atproto.sync.getRecord`).
pub fn export_record_proof_car(
    store: &PdsStore,
    did: &Did,
    collection: &Nsid,
    rkey: &RecordKey,
) -> PdsResult<Vec<u8>> {
    let root = store
        .get_repo_root(did)?
        .ok_or_else(|| PdsError::RepoNotFound(format!("repository for '{did}' not found")))?;
    let all_blocks = store.load_all_repo_blocks(did)?;
    let commit_bytes = all_blocks
        .get(&root.commit_cid)
        .ok_or_else(|| PdsError::BlockNotFound(format!("commit block {} missing", root.commit_cid)))?
        .clone();

    let mut tree = MstTree::from_blocks(root.data_cid, &all_blocks)?;
    let path = format!("{collection}/{rkey}");
    let proof_blocks = tree.covering_proof(path.as_bytes())?;
    let record_cid = tree.get(path.as_bytes())?;

    let mut car = CarV1Writer::new(vec![root.commit_cid]);
    car.add_block(root.commit_cid, commit_bytes);
    for (cid, bytes) in proof_blocks {
        car.add_block(cid, bytes);
    }
    if let Some(rcid) = record_cid
        && let Some(rbytes) = all_blocks.get(&rcid)
    {
        car.add_block(rcid, rbytes.clone());
    }
    Ok(car.finish()?)
}

/// Imports a CARv1 repository snapshot (`com.atproto.repo.importRepo`), re-signing with the
/// account's PDS signing key and returning `(commit_meta, sync_event_car_blocks)`.
pub fn import_repo_car(
    store: &PdsStore,
    did: &Did,
    signing_key: &SigningKey,
    tid_gen: &TidGenerator,
    car_bytes: &[u8],
) -> PdsResult<(CommitMeta, Vec<u8>)> {
    let (root_cid, imported_blocks) = CarV1Reader::read_with_single_root(car_bytes)?;
    let root_bytes = imported_blocks
        .get(&root_cid)
        .ok_or_else(|| PdsError::InvalidRequest("CAR root block missing".to_owned()))?;
    let imported_commit = CommitV3::from_cbor(root_bytes)?;
    if imported_commit.did == *did {
        imported_commit
            .verify(&signing_key.verifying_key())
            .map_err(|e| PdsError::InvalidRequest(format!("invalid imported commit signature: {e}")))?;
    } else if let Some(src_acct) = store.get_account_by_did(&imported_commit.did)? {
        let src_vk = VerifyingKey::from_multikey(&src_acct.signing_key_multikey)
            .map_err(|e| PdsError::InvalidRequest(format!("invalid source account verifying key: {e}")))?;
        imported_commit
            .verify(&src_vk)
            .map_err(|e| PdsError::InvalidRequest(format!("invalid imported commit signature: {e}")))?;
    } else if imported_commit.sig.as_ref().map_or(0, Vec::len) != 64 {
        return Err(PdsError::InvalidRequest(
            "imported commit signature must be 64 bytes".to_owned(),
        ));
    }

    let mut tree = MstTree::from_blocks(imported_commit.data, &imported_blocks)?;
    let (data_cid, mut new_blocks) = tree.export_blocks()?;
    let entries = tree.list()?;

    let mut write_ops = Vec::with_capacity(entries.len());
    for (path, rec_cid) in entries {
        let Some((col_str, rkey_str)) = path.split_once('/') else {
            return Err(PdsError::InvalidRequest(format!(
                "invalid MST path '{path}' in imported repo"
            )));
        };
        let collection = Nsid::parse(col_str)?;
        let rkey = RecordKey::parse(rkey_str)?;
        let rec_bytes = imported_blocks.get(&rec_cid).ok_or_else(|| {
            PdsError::InvalidRequest(format!("missing record block {rec_cid} for '{path}'"))
        })?;
        let drisl = from_drisl_cbor(rec_bytes)?;
        let blob_cids = extract_blob_cids(&drisl);
        let record_json = to_atproto_json(&drisl);
        new_blocks.insert(rec_cid, rec_bytes.clone());
        write_ops.push(RecordWriteOp::Upsert {
            collection,
            rkey,
            cid: rec_cid,
            record_json,
            blob_cids,
        });
    }

    let prev_rev = store.get_repo_root(did)?.map(|r| r.rev);
    let new_rev = match prev_rev {
        Some(prev) => next_monotonic_rev(tid_gen, &prev),
        None => tid_gen.next_tid(),
    };
    let mut new_commit = CommitV3::new_unsigned(did.clone(), data_cid, new_rev.clone(), None);
    new_commit.sign(signing_key)?;
    let commit_bytes = new_commit.to_cbor()?;
    let commit_cid = CidV1::cid_for_dag_cbor(&commit_bytes);
    new_blocks.insert(commit_cid, commit_bytes.clone());

    let indexed_at = Datetime::now();
    store.replace_repo_tx(
        did,
        &new_rev,
        &commit_cid,
        &data_cid,
        &new_blocks,
        &write_ops,
        &indexed_at,
    )?;

    let mut sync_car = CarV1Writer::new(vec![commit_cid]);
    sync_car.add_block(commit_cid, commit_bytes);
    let sync_blocks = sync_car.finish()?;

    Ok((
        CommitMeta {
            cid: commit_cid,
            rev: new_rev,
        },
        sync_blocks,
    ))
}
