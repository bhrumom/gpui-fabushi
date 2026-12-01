//! Sync 1.1 inductive MST operation inversion verifier (`invert_ops_verify`).

use std::collections::{BTreeMap, HashSet};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::mst::key::is_valid_mst_key;
use crate::mst::tree::MstTree;
use crate::repo::commit::CommitV3;

/// Maximum permitted operations in a single Sync 1.1 commit (`indigo` Relay `MaxCommitOps`).
pub const MAX_COMMIT_OPS: usize = 200;

/// A single repository mutation operation in a Sync 1.1 `#commit` event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncCommitOp {
    /// Creates a new record at `path` with block CID `cid` (must not previously exist).
    Create { path: String, cid: CidV1 },
    /// Updates an existing record at `path` from `prev` to `cid` (`cid != prev`).
    Update {
        path: String,
        cid: CidV1,
        prev: CidV1,
    },
    /// Deletes an existing record at `path` whose previous CID was `prev`.
    Delete { path: String, prev: CidV1 },
}

impl SyncCommitOp {
    /// Returns the `<collection>/<rkey>` path of this operation.
    pub fn path(&self) -> &str {
        match self {
            Self::Create { path, .. }
            | Self::Update { path, .. }
            | Self::Delete { path, .. } => path,
        }
    }

    fn is_delete(&self) -> bool {
        matches!(self, Self::Delete { .. })
    }
}

/// Verifies a Sync 1.1 commit's MST diff proof by inverting all operations on the partial MST
/// loaded from `(new_data_cid, blocks)` and checking that the inverted root equals `prev_data_cid`.
///
/// Enforces:
/// - `ops.len() <= MAX_COMMIT_OPS` (200)
/// - No duplicate operation paths and valid MST key syntax
/// - Forward state validation against `new_data_cid`
/// - Deterministic inversion ordering (`Delete` ops first, then ascending path)
/// - Strict DAG/cycle rejection and MST structural validation on load
/// - Exact root equality `inverted_root == prev_data_cid`
pub fn invert_ops_verify(
    new_data_cid: CidV1,
    prev_data_cid: CidV1,
    blocks: &BTreeMap<CidV1, Vec<u8>>,
    ops: &[SyncCommitOp],
) -> Result<()> {
    if ops.len() > MAX_COMMIT_OPS {
        return Err(AtprotoError::Mst(format!(
            "commit op count {} exceeds Sync 1.1 maximum {MAX_COMMIT_OPS}",
            ops.len()
        )));
    }

    let mut seen_paths: HashSet<&str> = HashSet::with_capacity(ops.len());
    for op in ops {
        let path = op.path();
        if !is_valid_mst_key(path) {
            return Err(AtprotoError::Mst(format!(
                "invalid MST path in commit op: '{path}'"
            )));
        }
        if !seen_paths.insert(path) {
            return Err(AtprotoError::Mst(format!(
                "duplicate path '{path}' in Sync 1.1 commit ops"
            )));
        }
        if let SyncCommitOp::Update { cid, prev, .. } = op
            && cid == prev
        {
            return Err(AtprotoError::Mst(format!(
                "no-op update at '{path}' has cid == prev"
            )));
        }
    }

    let mut tree = MstTree::from_blocks(new_data_cid, blocks)?;

    // Forward validation: confirm post-commit MST reflects every claimed op.
    for op in ops {
        let current = tree.get(op.path().as_bytes())?;
        match op {
            SyncCommitOp::Create { path, cid } => {
                if current != Some(*cid) {
                    return Err(AtprotoError::Mst(format!(
                        "forward check failed for create '{path}': expected {cid}, got {current:?}"
                    )));
                }
            }
            SyncCommitOp::Update { path, cid, .. } => {
                if current != Some(*cid) {
                    return Err(AtprotoError::Mst(format!(
                        "forward check failed for update '{path}': expected {cid}, got {current:?}"
                    )));
                }
            }
            SyncCommitOp::Delete { path, .. } => {
                if current.is_some() {
                    return Err(AtprotoError::Mst(format!(
                        "forward check failed for delete '{path}': key still present in new MST"
                    )));
                }
            }
        }
    }

    // Normalize inversion order: Delete ops first (re-insertions), then ascending path order.
    let mut ordered: Vec<&SyncCommitOp> = ops.iter().collect();
    ordered.sort_by(|a, b| {
        b.is_delete()
            .cmp(&a.is_delete())
            .then_with(|| a.path().as_bytes().cmp(b.path().as_bytes()))
    });

    // Apply inverted operations to recover the pre-commit MST.
    for op in ordered {
        match op {
            SyncCommitOp::Delete { path, prev } => {
                let existing = tree.put(path.as_bytes(), *prev)?;
                if existing.is_some() {
                    return Err(AtprotoError::Mst(format!(
                        "inversion conflict for delete '{path}': key unexpectedly existed"
                    )));
                }
            }
            SyncCommitOp::Update { path, cid, prev } => {
                let existing = tree.put(path.as_bytes(), *prev)?;
                if existing != Some(*cid) {
                    return Err(AtprotoError::Mst(format!(
                        "inversion conflict for update '{path}': expected {cid}, got {existing:?}"
                    )));
                }
            }
            SyncCommitOp::Create { path, cid } => {
                let removed = tree.delete(path.as_bytes())?;
                if removed != Some(*cid) {
                    return Err(AtprotoError::Mst(format!(
                        "inversion conflict for create '{path}': expected {cid}, got {removed:?}"
                    )));
                }
            }
        }
    }

    let inverted_root = tree.root_cid()?;
    if inverted_root != prev_data_cid {
        return Err(AtprotoError::Mst(format!(
            "Sync 1.1 inversion root mismatch: computed {inverted_root}, expected prevData {prev_data_cid}"
        )));
    }
    Ok(())
}

/// High-level Sync 1.1 commit inversion verifier combining `CommitV3`, blockstore, and `ops`.
///
/// Validates `commit.verify_structure()`, verifies all `Create`/`Update` record blocks present
/// in `blocks` match their CIDs, and runs `invert_ops_verify` against `prev_data_cid`.
pub fn verify_commit_ops_inversion(
    commit: &CommitV3,
    prev_data_cid: CidV1,
    blocks: &BTreeMap<CidV1, Vec<u8>>,
    ops: &[SyncCommitOp],
) -> Result<()> {
    commit.verify_structure()?;
    for op in ops {
        if let SyncCommitOp::Create { path, cid } | SyncCommitOp::Update { path, cid, .. } = op
            && let Some(rec_bytes) = blocks.get(cid)
            && !cid.verify_bytes(rec_bytes)
        {
            return Err(AtprotoError::Mst(format!(
                "record block hash mismatch for op '{path}' ({cid})"
            )));
        }
    }
    invert_ops_verify(commit.data, prev_data_cid, blocks, ops)
}
