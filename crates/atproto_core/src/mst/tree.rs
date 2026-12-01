//! Deterministic Merkle Search Tree (`MstTree`) with full & partial blockstore support.

use std::collections::{BTreeMap, HashSet};

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::mst::key::{common_prefix_len, mst_key_depth, validate_mst_key_bytes};
use crate::mst::node::{MstEntryData, MstNodeData, require_dag_cbor_cid};

const MAX_MST_DEPTH: u32 = 64;

/// Entry inside an in-memory `MstNode`: either a leaf key/value record link or a child subtree.
#[derive(Clone, Debug)]
pub enum MstEntry {
    Value {
        key: Vec<u8>,
        cid: CidV1,
    },
    Child {
        cid: Option<CidV1>,
        node: Option<Box<MstNode>>,
    },
}

/// An MST node supporting both loaded subtrees and lazy CID stubs (for Sync 1.1 partial CAR proofs).
#[derive(Clone, Debug)]
pub struct MstNode {
    pub height: u32,
    pub entries: Vec<MstEntry>,
    pub cid: Option<CidV1>,
    pub dirty: bool,
    pub is_stub: bool,
}

impl MstNode {
    pub(crate) fn empty_at(height: u32) -> Self {
        Self {
            height,
            entries: Vec::new(),
            cid: None,
            dirty: true,
            is_stub: false,
        }
    }

    pub(crate) fn stub(height: u32, cid: CidV1) -> Self {
        Self {
            height,
            entries: Vec::new(),
            cid: Some(cid),
            dirty: false,
            is_stub: true,
        }
    }

    /// Computes this node's CID and DRISL-CBOR bytes (recursively computing any dirty child CIDs).
    pub(crate) fn encode_single_node(&mut self) -> Result<(CidV1, Vec<u8>)> {
        if self.is_stub {
            return Err(AtprotoError::PartialTree);
        }

        let mut l: Option<CidV1> = None;
        let mut encoded_entries: Vec<MstEntryData> = Vec::new();
        let mut prev_key: Vec<u8> = Vec::new();

        // First pass: ensure all Child entries have up-to-date CIDs.
        for entry in &mut self.entries {
            if let MstEntry::Child { cid, node } = entry
                && (cid.is_none() || node.as_deref().is_some_and(|n| n.dirty))
            {
                let child = node.as_deref_mut().ok_or(AtprotoError::PartialTree)?;
                let child_cid = child.compute_cid()?;
                *cid = Some(child_cid);
            }
        }

        // Second pass: assemble `{l, e}` with prefix compression.
        let mut i = 0usize;
        if let Some(MstEntry::Child { cid: Some(c), .. }) = self.entries.first() {
            l = Some(*c);
            i = 1;
        }
        while i < self.entries.len() {
            let MstEntry::Value { key, cid } = &self.entries[i] else {
                return Err(AtprotoError::InvalidMstStructure(
                    "adjacent child pointers found during MST encoding".to_owned(),
                ));
            };
            let t = match self.entries.get(i + 1) {
                Some(MstEntry::Child { cid: Some(tc), .. }) => {
                    i += 2;
                    Some(*tc)
                }
                _ => {
                    i += 1;
                    None
                }
            };
            let p = common_prefix_len(&prev_key, key);
            let k = key[p..].to_vec();
            encoded_entries.push(MstEntryData {
                p: p as u64,
                k,
                v: *cid,
                t,
            });
            prev_key.clone_from(key);
        }

        let data = MstNodeData {
            l,
            e: encoded_entries,
        };
        let bytes = data.to_cbor()?;
        let cid = CidV1::cid_for_dag_cbor(&bytes);
        self.cid = Some(cid);
        self.dirty = false;
        Ok((cid, bytes))
    }

    pub(crate) fn compute_cid(&mut self) -> Result<CidV1> {
        if self.is_stub {
            return self.cid.ok_or(AtprotoError::PartialTree);
        }
        if !self.dirty
            && let Some(c) = self.cid
        {
            return Ok(c);
        }
        let (cid, _) = self.encode_single_node()?;
        Ok(cid)
    }

    fn export_recursive(&mut self, out: &mut BTreeMap<CidV1, Vec<u8>>) -> Result<CidV1> {
        if self.is_stub {
            return self.cid.ok_or(AtprotoError::PartialTree);
        }
        for entry in &mut self.entries {
            if let MstEntry::Child { cid, node } = entry
                && let Some(child) = node.as_deref_mut()
            {
                let child_cid = child.export_recursive(out)?;
                *cid = Some(child_cid);
            }
        }
        let (cid, bytes) = self.encode_single_node()?;
        out.insert(cid, bytes);
        Ok(cid)
    }

    fn get_recursive(&self, key: &[u8], target_height: u32) -> Result<Option<CidV1>> {
        if self.is_stub {
            return Err(AtprotoError::PartialTree);
        }
        if target_height > self.height {
            return Ok(None);
        }
        if target_height == self.height {
            for entry in &self.entries {
                if let MstEntry::Value { key: vk, cid } = entry {
                    match key.cmp(vk.as_slice()) {
                        std::cmp::Ordering::Equal => return Ok(Some(*cid)),
                        std::cmp::Ordering::Less => return Ok(None),
                        std::cmp::Ordering::Greater => {}
                    }
                }
            }
            return Ok(None);
        }
        let Some(child_idx) = self.find_existing_child(key) else {
            return Ok(None);
        };
        let MstEntry::Child { node, .. } = &self.entries[child_idx] else {
            unreachable!()
        };
        let child = node.as_deref().ok_or(AtprotoError::PartialTree)?;
        child.get_recursive(key, target_height)
    }

    fn list_recursive(&self, out: &mut Vec<(String, CidV1)>) -> Result<()> {
        if self.is_stub {
            return Err(AtprotoError::PartialTree);
        }
        for entry in &self.entries {
            match entry {
                MstEntry::Value { key, cid } => {
                    let s = std::str::from_utf8(key).map_err(|_| {
                        AtprotoError::InvalidMstStructure("non-UTF-8 key in MST".to_owned())
                    })?;
                    out.push((s.to_owned(), *cid));
                }
                MstEntry::Child { node, .. } => {
                    let child = node.as_deref().ok_or(AtprotoError::PartialTree)?;
                    child.list_recursive(out)?;
                }
            }
        }
        Ok(())
    }

    fn verify_recursive(
        &self,
        is_root: bool,
        prev_key: &mut Option<Vec<u8>>,
        depth: u32,
    ) -> Result<()> {
        if depth > MAX_MST_DEPTH {
            return Err(AtprotoError::InvalidMstStructure(
                "MST exceeds maximum nesting depth".to_owned(),
            ));
        }
        if self.is_stub {
            if is_root {
                return Err(AtprotoError::InvalidMstStructure(
                    "MST root cannot be an unloaded stub".to_owned(),
                ));
            }
            return Ok(());
        }
        if self.entries.is_empty() {
            if is_root && self.height == 0 {
                return Ok(());
            }
            return Err(AtprotoError::InvalidMstStructure(
                "empty non-root node or non-zero-height empty root".to_owned(),
            ));
        }
        if is_root && self.entries.len() == 1 && matches!(self.entries[0], MstEntry::Child { .. }) {
            return Err(AtprotoError::InvalidMstStructure(
                "MST root cannot be a single pointer-only child node".to_owned(),
            ));
        }

        let mut prev_was_child = false;
        for entry in &self.entries {
            match entry {
                MstEntry::Child { node, .. } => {
                    if prev_was_child {
                        return Err(AtprotoError::InvalidMstStructure(
                            "two consecutive child pointers in MST node".to_owned(),
                        ));
                    }
                    if self.height == 0 {
                        return Err(AtprotoError::InvalidMstStructure(
                            "height-0 MST node cannot contain child pointers".to_owned(),
                        ));
                    }
                    if let Some(child) = node.as_deref() {
                        if child.height + 1 != self.height {
                            return Err(AtprotoError::InvalidMstStructure(format!(
                                "child height {} != parent height {} - 1",
                                child.height, self.height
                            )));
                        }
                        child.verify_recursive(false, prev_key, depth + 1)?;
                    }
                    prev_was_child = true;
                }
                MstEntry::Value { key, .. } => {
                    validate_mst_key_bytes(key)?;
                    let actual_h = mst_key_depth(key);
                    if actual_h != self.height {
                        return Err(AtprotoError::InvalidMstStructure(format!(
                            "key depth {actual_h} != node height {}",
                            self.height
                        )));
                    }
                    if let Some(prev) = prev_key.as_ref()
                        && key.as_slice() <= prev.as_slice()
                    {
                        return Err(AtprotoError::InvalidMstStructure(
                            "MST keys are not strictly sorted in ascending byte order".to_owned(),
                        ));
                    }
                    *prev_key = Some(key.clone());
                    prev_was_child = false;
                }
            }
        }
        Ok(())
    }
}

/// Deterministic ATProto Merkle Search Tree (supporting full and partial CAR-slice trees).
#[derive(Clone, Debug)]
pub struct MstTree {
    pub(crate) root: MstNode,
}

impl MstTree {
    /// Creates an empty MST (`{e: [], l: null}` at height `0`).
    pub fn new() -> Self {
        Self {
            root: MstNode::empty_at(0),
        }
    }

    /// Builds a deterministic MST from a key -> record CID map.
    pub fn from_map<I, K>(entries: I) -> Result<Self>
    where
        I: IntoIterator<Item = (K, CidV1)>,
        K: AsRef<str>,
    {
        let mut tree = Self::new();
        for (k, cid) in entries {
            tree.put(k.as_ref().as_bytes(), cid)?;
        }
        Ok(tree)
    }

    /// Loads a full or partial MST from `root_cid` and a blockstore map.
    ///
    /// Rejects duplicate/shared MST node CIDs (DAG/cycle DoS guard) and verifies all MST
    /// structural invariants (`verify_structure()`).
    pub fn from_blocks(root_cid: CidV1, blocks: &BTreeMap<CidV1, Vec<u8>>) -> Result<Self> {
        require_dag_cbor_cid(root_cid, "MST root")?;
        if !blocks.contains_key(&root_cid) {
            return Err(AtprotoError::PartialTree);
        }

        let mut visited: HashSet<CidV1> = HashSet::new();
        let (mut root, inferred_height) = load_node_recursive(root_cid, blocks, &mut visited, 0)?;

        let root_height = match inferred_height {
            Some(h) => h,
            None if root.entries.is_empty() => 0,
            None => {
                return Err(AtprotoError::InvalidMstStructure(
                    "unable to determine height of non-empty MST root".to_owned(),
                ));
            }
        };
        assign_heights_top_down(&mut root, root_height)?;

        let tree = Self { root };
        tree.verify_structure()?;
        Ok(tree)
    }

    /// Returns the height of the MST root (`0` for empty tree).
    pub fn height(&self) -> u32 {
        self.root.height
    }

    /// Looks up the record CID for `key` (returns `Err(PartialTree)` if path hits an unloaded stub).
    pub fn get(&self, key: &[u8]) -> Result<Option<CidV1>> {
        validate_mst_key_bytes(key)?;
        if self.root.is_stub {
            return Err(AtprotoError::PartialTree);
        }
        if self.root.entries.is_empty() {
            return Ok(None);
        }
        let h = mst_key_depth(key);
        self.root.get_recursive(key, h)
    }

    /// Inserts or updates `(key, cid)`, returning the previous CID if the key already existed.
    pub fn put(&mut self, key: &[u8], cid: CidV1) -> Result<Option<CidV1>> {
        validate_mst_key_bytes(key)?;
        require_dag_cbor_cid(cid, "MST record value")?;
        if self.root.is_stub {
            return Err(AtprotoError::PartialTree);
        }

        let target_h = mst_key_depth(key);
        if self.root.entries.is_empty() {
            self.root.height = target_h;
            self.root.entries.push(MstEntry::Value {
                key: key.to_vec(),
                cid,
            });
            self.root.dirty = true;
            self.root.cid = None;
            return Ok(None);
        }

        while target_h > self.root.height {
            let old_root = std::mem::replace(&mut self.root, MstNode::empty_at(0));
            let new_h = old_root.height + 1;
            self.root = MstNode {
                height: new_h,
                entries: vec![MstEntry::Child {
                    cid: old_root.cid,
                    node: Some(Box::new(old_root)),
                }],
                cid: None,
                dirty: true,
                is_stub: false,
            };
        }

        let res = self.root.insert_at_or_below(key, cid, target_h);
        if res.is_err() {
            self.trim_top();
        }
        res
    }

    /// Deletes `key` from the MST, collapsing pointer-only root layers and resetting empty root to height `0`.
    pub fn delete(&mut self, key: &[u8]) -> Result<Option<CidV1>> {
        validate_mst_key_bytes(key)?;
        if self.root.is_stub {
            return Err(AtprotoError::PartialTree);
        }
        if self.root.entries.is_empty() {
            return Ok(None);
        }
        let target_h = mst_key_depth(key);
        if target_h > self.root.height {
            return Ok(None);
        }
        let removed = self.root.remove_at_or_below(key, target_h)?;
        if removed.is_some() {
            self.trim_top();
        }
        Ok(removed)
    }

    fn trim_top(&mut self) {
        while !self.root.is_stub && self.root.entries.len() == 1 {
            if !matches!(self.root.entries[0], MstEntry::Child { .. }) {
                break;
            }
            let MstEntry::Child { cid, node } = self.root.entries.remove(0) else {
                unreachable!()
            };
            match node {
                Some(child) => self.root = *child,
                None => {
                    let stub_cid = cid.expect("unloaded child must hold CID");
                    let stub_h = self.root.height.saturating_sub(1);
                    self.root = MstNode::stub(stub_h, stub_cid);
                    break;
                }
            }
        }
        if !self.root.is_stub && self.root.entries.is_empty() {
            self.root.height = 0;
            self.root.cid = None;
            self.root.dirty = true;
        }
    }

    /// Lists all `(key, cid)` pairs in ascending lexicographical byte order.
    pub fn list(&self) -> Result<Vec<(String, CidV1)>> {
        let mut out = Vec::new();
        self.root.list_recursive(&mut out)?;
        Ok(out)
    }

    /// Computes and caches the deterministic DRISL-CBOR root CID of this MST.
    pub fn root_cid(&mut self) -> Result<CidV1> {
        self.root.compute_cid()
    }

    /// Exports all loaded MST node blocks (`CidV1 -> DRISL-CBOR bytes`) and returns `(root_cid, blocks)`.
    pub fn export_blocks(&mut self) -> Result<(CidV1, BTreeMap<CidV1, Vec<u8>>)> {
        let mut blocks = BTreeMap::new();
        let root_cid = self.root.export_recursive(&mut blocks)?;
        Ok((root_cid, blocks))
    }

    /// Collects the Sync 1.1 covering proof blocks for `key` (path + adjacent left/right sibling spines).
    pub fn covering_proof(&mut self, key: &[u8]) -> Result<BTreeMap<CidV1, Vec<u8>>> {
        validate_mst_key_bytes(key)?;
        let mut out = BTreeMap::new();
        self.root.collect_covering_proof(key, &mut out)?;
        Ok(out)
    }

    /// Computes the set of MST node blocks present in `self` that were not present in `old_tree`.
    pub fn diff_against(&mut self, old_tree: &mut MstTree) -> Result<BTreeMap<CidV1, Vec<u8>>> {
        let (_, old_blocks) = old_tree.export_blocks()?;
        let (_, new_blocks) = self.export_blocks()?;
        Ok(new_blocks
            .into_iter()
            .filter(|(cid, _)| !old_blocks.contains_key(cid))
            .collect())
    }

    /// Verifies all ATProto MST structural invariants (heights, sort order, non-empty children, no adjacent children).
    pub fn verify_structure(&self) -> Result<()> {
        let mut prev_key = None;
        self.root.verify_recursive(true, &mut prev_key, 0)
    }
}

impl Default for MstTree {
    fn default() -> Self {
        Self::new()
    }
}

fn load_node_recursive(
    cid: CidV1,
    blocks: &BTreeMap<CidV1, Vec<u8>>,
    visited: &mut HashSet<CidV1>,
    depth: u32,
) -> Result<(MstNode, Option<u32>)> {
    if depth > MAX_MST_DEPTH {
        return Err(AtprotoError::InvalidMstStructure(
            "MST exceeds maximum load depth".to_owned(),
        ));
    }
    if !visited.insert(cid) {
        return Err(AtprotoError::DuplicateMstNodeCid);
    }

    let bytes = blocks.get(&cid).ok_or(AtprotoError::PartialTree)?;
    if !cid.verify_bytes(bytes) {
        let actual = CidV1::cid_for_dag_cbor(bytes);
        return Err(AtprotoError::CarHashMismatch {
            expected: cid.to_string(),
            actual: actual.to_string(),
        });
    }

    let node_data = MstNodeData::from_cbor(bytes)?;
    let mut entries = Vec::new();
    let mut inferred_height: Option<u32> = None;

    if let Some(left_cid) = node_data.l {
        let (child_entry, child_h) = load_child(left_cid, blocks, visited, depth + 1)?;
        if let Some(ch) = child_h {
            merge_height(&mut inferred_height, ch + 1)?;
        }
        entries.push(child_entry);
    }

    let mut prev_key: Vec<u8> = Vec::new();
    for (idx, item) in node_data.e.into_iter().enumerate() {
        let p = item.p as usize;
        if idx == 0 && p != 0 {
            return Err(AtprotoError::InvalidMstStructure(
                "first MST node entry must have prefix length p == 0".to_owned(),
            ));
        }
        if p > prev_key.len() {
            return Err(AtprotoError::InvalidMstStructure(format!(
                "MST entry prefix length {p} exceeds previous key length {}",
                prev_key.len()
            )));
        }
        let mut full_key = Vec::with_capacity(p + item.k.len());
        full_key.extend_from_slice(&prev_key[..p]);
        full_key.extend_from_slice(&item.k);
        validate_mst_key_bytes(&full_key)?;
        if idx > 0 && full_key <= prev_key {
            return Err(AtprotoError::InvalidMstStructure(
                "MST node entries are not strictly ascending".to_owned(),
            ));
        }

        let key_h = mst_key_depth(&full_key);
        merge_height(&mut inferred_height, key_h)?;
        entries.push(MstEntry::Value {
            key: full_key.clone(),
            cid: item.v,
        });
        prev_key = full_key;

        if let Some(right_cid) = item.t {
            let (child_entry, child_h) = load_child(right_cid, blocks, visited, depth + 1)?;
            if let Some(ch) = child_h {
                merge_height(&mut inferred_height, ch + 1)?;
            }
            entries.push(child_entry);
        }
    }

    Ok((
        MstNode {
            height: inferred_height.unwrap_or(0),
            entries,
            cid: Some(cid),
            dirty: false,
            is_stub: false,
        },
        inferred_height,
    ))
}

fn load_child(
    child_cid: CidV1,
    blocks: &BTreeMap<CidV1, Vec<u8>>,
    visited: &mut HashSet<CidV1>,
    depth: u32,
) -> Result<(MstEntry, Option<u32>)> {
    if blocks.contains_key(&child_cid) {
        let (child_node, child_h) = load_node_recursive(child_cid, blocks, visited, depth)?;
        Ok((
            MstEntry::Child {
                cid: Some(child_cid),
                node: Some(Box::new(child_node)),
            },
            child_h,
        ))
    } else {
        // Also record unloaded stub CIDs in `visited` to reject shared-stub diamond DAGs!
        if !visited.insert(child_cid) {
            return Err(AtprotoError::DuplicateMstNodeCid);
        }
        Ok((
            MstEntry::Child {
                cid: Some(child_cid),
                node: None,
            },
            None,
        ))
    }
}

fn merge_height(slot: &mut Option<u32>, candidate: u32) -> Result<()> {
    match *slot {
        None => {
            *slot = Some(candidate);
            Ok(())
        }
        Some(existing) if existing == candidate => Ok(()),
        Some(existing) => Err(AtprotoError::InvalidMstStructure(format!(
            "inconsistent MST node height: expected {existing}, found {candidate}"
        ))),
    }
}

fn assign_heights_top_down(node: &mut MstNode, height: u32) -> Result<()> {
    node.height = height;
    for entry in &mut node.entries {
        if let MstEntry::Child { node: Some(child), .. } = entry {
            if height == 0 {
                return Err(AtprotoError::InvalidMstStructure(
                    "MST child present beneath height-0 node".to_owned(),
                ));
            }
            assign_heights_top_down(child, height - 1)?;
        }
    }
    Ok(())
}
