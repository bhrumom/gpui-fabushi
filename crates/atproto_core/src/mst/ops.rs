//! Partial-tree-safe MST node algorithms: classify, insert/split, delete/merge, covering proof.

use std::collections::BTreeMap;

use crate::cid::CidV1;
use crate::error::{AtprotoError, Result};
use crate::mst::tree::{MstEntry, MstNode};

/// Position of a lookup/split key relative to the entire key range of a subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyPosition {
    /// Strictly less than every key in the subtree.
    BeforeAll,
    /// Falls within the subtree's key range (straddles or matches).
    Inside,
    /// Strictly greater than every key in the subtree.
    AfterAll,
}

impl MstNode {
    /// Finds the index of the existing `Child` entry whose range covers `key`, if any.
    pub(crate) fn find_existing_child(&self, key: &[u8]) -> Option<usize> {
        let mut last_child: Option<usize> = None;
        for (idx, entry) in self.entries.iter().enumerate() {
            match entry {
                MstEntry::Child { .. } => last_child = Some(idx),
                MstEntry::Value { key: vk, .. } => {
                    if key <= vk.as_slice() {
                        return last_child;
                    }
                    last_child = None;
                }
            }
        }
        last_child
    }

    /// Classifies `key` relative to this subtree's key range without loading unrelated stubs.
    pub(crate) fn classify_key(&self, key: &[u8]) -> Result<KeyPosition> {
        if self.is_stub {
            return Err(AtprotoError::PartialTree);
        }
        if self.entries.is_empty() {
            return Ok(KeyPosition::BeforeAll);
        }
        if let Some(MstEntry::Value { key: first_k, .. }) = self.entries.first()
            && key < first_k.as_slice()
        {
            return Ok(KeyPosition::BeforeAll);
        }
        if let Some(MstEntry::Value { key: last_k, .. }) = self.entries.last()
            && key > last_k.as_slice()
        {
            return Ok(KeyPosition::AfterAll);
        }

        for (i, entry) in self.entries.iter().enumerate() {
            match entry {
                MstEntry::Value { key: vk, .. } => {
                    if key <= vk.as_slice() {
                        return Ok(KeyPosition::Inside);
                    }
                }
                MstEntry::Child { node, .. } => {
                    // Skip stub child if the immediately following Value is already < key.
                    if let Some(MstEntry::Value { key: next_k, .. }) = self.entries.get(i + 1)
                        && key > next_k.as_slice()
                    {
                        continue;
                    }
                    let child = node.as_deref().ok_or(AtprotoError::PartialTree)?;
                    match child.classify_key(key)? {
                        KeyPosition::BeforeAll => {
                            return Ok(if i == 0 {
                                KeyPosition::BeforeAll
                            } else {
                                KeyPosition::Inside
                            });
                        }
                        KeyPosition::Inside => return Ok(KeyPosition::Inside),
                        KeyPosition::AfterAll => {
                            if i + 1 == self.entries.len() {
                                return Ok(KeyPosition::AfterAll);
                            }
                        }
                    }
                }
            }
        }
        Ok(KeyPosition::AfterAll)
    }

    /// Finds where a new `Value(key)` belongs in `self.entries` and whether it splits a `Child`.
    pub(crate) fn find_insertion_index(&self, key: &[u8]) -> Result<(usize, bool)> {
        for (i, entry) in self.entries.iter().enumerate() {
            match entry {
                MstEntry::Value { key: vk, .. } => {
                    if key < vk.as_slice() {
                        return Ok((i, false));
                    }
                }
                MstEntry::Child { node, .. } => {
                    if let Some(MstEntry::Value { key: next_k, .. }) = self.entries.get(i + 1)
                        && key > next_k.as_slice()
                    {
                        continue;
                    }
                    let child = node.as_deref().ok_or(AtprotoError::PartialTree)?;
                    match child.classify_key(key)? {
                        KeyPosition::BeforeAll => return Ok((i, false)),
                        KeyPosition::Inside => return Ok((i, true)),
                        KeyPosition::AfterAll => {}
                    }
                }
            }
        }
        Ok((self.entries.len(), false))
    }

    /// Inserts or updates `(key, val)` at `target_height <= self.height`. Returns previous CID if updated.
    pub(crate) fn insert_at_or_below(
        &mut self,
        key: &[u8],
        val: CidV1,
        target_height: u32,
    ) -> Result<Option<CidV1>> {
        if self.is_stub {
            return Err(AtprotoError::PartialTree);
        }

        if target_height < self.height {
            if let Some(child_idx) = self.find_existing_child(key) {
                let MstEntry::Child { cid, node } = &mut self.entries[child_idx] else {
                    unreachable!("find_existing_child always points to Child");
                };
                let child = node.as_deref_mut().ok_or(AtprotoError::PartialTree)?;
                let prev = child.insert_at_or_below(key, val, target_height)?;
                if prev != Some(val) {
                    *cid = None;
                    self.dirty = true;
                    self.cid = None;
                }
                return Ok(prev);
            }

            // No existing child covers `key`; find the exact slot without touching neighboring stubs.
            let insert_idx = self
                .entries
                .iter()
                .position(|e| matches!(e, MstEntry::Value { key: vk, .. } if key < vk.as_slice()))
                .unwrap_or(self.entries.len());

            let mut new_child = MstNode::empty_at(self.height - 1);
            let prev = new_child.insert_at_or_below(key, val, target_height)?;
            self.entries.insert(
                insert_idx,
                MstEntry::Child {
                    cid: None,
                    node: Some(Box::new(new_child)),
                },
            );
            self.dirty = true;
            self.cid = None;
            return Ok(prev);
        }

        // target_height == self.height
        for entry in &mut self.entries {
            if let MstEntry::Value { key: vk, cid } = entry
                && vk.as_slice() == key
            {
                let old = *cid;
                if old != val {
                    *cid = val;
                    self.dirty = true;
                    self.cid = None;
                }
                return Ok(Some(old));
            }
        }

        let (idx, needs_split) = self.find_insertion_index(key)?;
        if !needs_split {
            self.entries.insert(
                idx,
                MstEntry::Value {
                    key: key.to_vec(),
                    cid: val,
                },
            );
            self.dirty = true;
            self.cid = None;
            return Ok(None);
        }

        // Split the straddled child subtree around `key`.
        let MstEntry::Child { node, .. } = self.entries.remove(idx) else {
            unreachable!("needs_split always points to Child");
        };
        let child_box = node.ok_or(AtprotoError::PartialTree)?;
        let (left_opt, right_opt) = child_box.split(key)?;

        let mut cursor = idx;
        if let Some(left) = left_opt {
            self.entries.insert(
                cursor,
                MstEntry::Child {
                    cid: None,
                    node: Some(Box::new(left)),
                },
            );
            cursor += 1;
        }
        self.entries.insert(
            cursor,
            MstEntry::Value {
                key: key.to_vec(),
                cid: val,
            },
        );
        cursor += 1;
        if let Some(right) = right_opt {
            self.entries.insert(
                cursor,
                MstEntry::Child {
                    cid: None,
                    node: Some(Box::new(right)),
                },
            );
        }
        self.dirty = true;
        self.cid = None;
        Ok(None)
    }

    /// Splits this subtree around `split_key` into `(left_lt, right_gt)`, preserving untouched stubs.
    pub(crate) fn split(self, split_key: &[u8]) -> Result<(Option<MstNode>, Option<MstNode>)> {
        if self.is_stub {
            return Err(AtprotoError::PartialTree);
        }
        let height = self.height;
        let len = self.entries.len();
        let next_value_lt: Vec<bool> = (0..len)
            .map(|i| {
                matches!(
                    self.entries.get(i + 1),
                    Some(MstEntry::Value { key, .. }) if key.as_slice() < split_key
                )
            })
            .collect();

        let mut left_entries = Vec::new();
        let mut right_entries = Vec::new();

        for (i, entry) in self.entries.into_iter().enumerate() {
            match entry {
                MstEntry::Value { key, cid } => {
                    if key.as_slice() < split_key {
                        left_entries.push(MstEntry::Value { key, cid });
                    } else {
                        right_entries.push(MstEntry::Value { key, cid });
                    }
                }
                MstEntry::Child { cid, node } => {
                    if !right_entries.is_empty() {
                        right_entries.push(MstEntry::Child { cid, node });
                    } else if next_value_lt[i] {
                        left_entries.push(MstEntry::Child { cid, node });
                    } else {
                        let child_box = node.ok_or(AtprotoError::PartialTree)?;
                        match child_box.classify_key(split_key)? {
                            KeyPosition::AfterAll => {
                                left_entries.push(MstEntry::Child {
                                    cid,
                                    node: Some(child_box),
                                });
                            }
                            KeyPosition::BeforeAll => {
                                right_entries.push(MstEntry::Child {
                                    cid,
                                    node: Some(child_box),
                                });
                            }
                            KeyPosition::Inside => {
                                let (l_opt, r_opt) = child_box.split(split_key)?;
                                if let Some(l) = l_opt {
                                    left_entries.push(MstEntry::Child {
                                        cid: None,
                                        node: Some(Box::new(l)),
                                    });
                                }
                                if let Some(r) = r_opt {
                                    right_entries.push(MstEntry::Child {
                                        cid: None,
                                        node: Some(Box::new(r)),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        let left_node = if left_entries.is_empty() {
            None
        } else {
            Some(MstNode {
                height,
                entries: left_entries,
                cid: None,
                dirty: true,
                is_stub: false,
            })
        };
        let right_node = if right_entries.is_empty() {
            None
        } else {
            Some(MstNode {
                height,
                entries: right_entries,
                cid: None,
                dirty: true,
                is_stub: false,
            })
        };
        Ok((left_node, right_node))
    }

    /// Removes `key` at `target_height <= self.height`. Returns removed CID if present.
    pub(crate) fn remove_at_or_below(
        &mut self,
        key: &[u8],
        target_height: u32,
    ) -> Result<Option<CidV1>> {
        if self.is_stub {
            return Err(AtprotoError::PartialTree);
        }

        if target_height < self.height {
            let Some(child_idx) = self.find_existing_child(key) else {
                return Ok(None);
            };
            let (removed, child_empty) = {
                let MstEntry::Child { cid, node } = &mut self.entries[child_idx] else {
                    unreachable!("find_existing_child always points to Child");
                };
                let child = node.as_deref_mut().ok_or(AtprotoError::PartialTree)?;
                let removed = child.remove_at_or_below(key, target_height)?;
                if removed.is_some() {
                    *cid = None;
                }
                (removed, child.entries.is_empty())
            };
            if removed.is_some() {
                if child_empty {
                    self.entries.remove(child_idx);
                }
                self.dirty = true;
                self.cid = None;
            }
            return Ok(removed);
        }

        // target_height == self.height
        let Some(idx) = self
            .entries
            .iter()
            .position(|e| matches!(e, MstEntry::Value { key: vk, .. } if vk.as_slice() == key))
        else {
            return Ok(None);
        };

        let merges_children = idx > 0
            && idx + 1 < self.entries.len()
            && matches!(self.entries[idx - 1], MstEntry::Child { .. })
            && matches!(self.entries[idx + 1], MstEntry::Child { .. });

        if merges_children {
            // Verify both adjacent children are loaded before mutating.
            let left_loaded = matches!(self.entries[idx - 1], MstEntry::Child { node: Some(_), .. });
            let right_loaded = matches!(self.entries[idx + 1], MstEntry::Child { node: Some(_), .. });
            if !left_loaded || !right_loaded {
                return Err(AtprotoError::PartialTree);
            }

            let MstEntry::Child {
                node: Some(right_node),
                ..
            } = self.entries.remove(idx + 1)
            else {
                unreachable!()
            };
            let MstEntry::Value { cid: removed_cid, .. } = self.entries.remove(idx) else {
                unreachable!()
            };
            let MstEntry::Child {
                node: Some(left_node),
                ..
            } = self.entries.remove(idx - 1)
            else {
                unreachable!()
            };

            let merged = merge_nodes(*left_node, *right_node)?;
            self.entries.insert(
                idx - 1,
                MstEntry::Child {
                    cid: None,
                    node: Some(Box::new(merged)),
                },
            );
            self.dirty = true;
            self.cid = None;
            Ok(Some(removed_cid))
        } else {
            let MstEntry::Value { cid: removed_cid, .. } = self.entries.remove(idx) else {
                unreachable!()
            };
            self.dirty = true;
            self.cid = None;
            Ok(Some(removed_cid))
        }
    }

    /// Collects the Sync 1.1 covering proof blocks for `key`:
    /// `proof_for_key(key) ∪ left_sibling_spine ∪ right_sibling_spine`.
    pub(crate) fn collect_covering_proof(
        &mut self,
        key: &[u8],
        out: &mut BTreeMap<CidV1, Vec<u8>>,
    ) -> Result<()> {
        let (cid, bytes) = self.encode_single_node()?;
        out.insert(cid, bytes);

        let mut last_child: Option<usize> = None;
        for i in 0..self.entries.len() {
            match &self.entries[i] {
                MstEntry::Child { .. } => {
                    last_child = Some(i);
                }
                MstEntry::Value { key: vk, .. } => {
                    match key.cmp(vk.as_slice()) {
                        std::cmp::Ordering::Equal => {
                            // Found exact key: walk rightmost spine of left child and leftmost spine of right child.
                            if i > 0
                                && let MstEntry::Child { node, .. } = &mut self.entries[i - 1]
                            {
                                let left = node.as_deref_mut().ok_or(AtprotoError::PartialTree)?;
                                left.walk_rightmost_spine(out)?;
                            }
                            if i + 1 < self.entries.len()
                                && let MstEntry::Child { node, .. } = &mut self.entries[i + 1]
                            {
                                let right = node.as_deref_mut().ok_or(AtprotoError::PartialTree)?;
                                right.walk_leftmost_spine(out)?;
                            }
                            return Ok(());
                        }
                        std::cmp::Ordering::Less => {
                            if let Some(ci) = last_child {
                                if let MstEntry::Child { node: Some(c), .. } =
                                    &mut self.entries[ci]
                                {
                                    c.collect_covering_proof(key, out)?;
                                } else {
                                    return Err(AtprotoError::PartialTree);
                                }
                            }
                            return Ok(());
                        }
                        std::cmp::Ordering::Greater => {
                            last_child = None;
                        }
                    }
                }
            }
        }

        if let Some(ci) = last_child {
            if let MstEntry::Child { node: Some(c), .. } = &mut self.entries[ci] {
                c.collect_covering_proof(key, out)?;
            } else {
                return Err(AtprotoError::PartialTree);
            }
        }
        Ok(())
    }

    fn walk_rightmost_spine(&mut self, out: &mut BTreeMap<CidV1, Vec<u8>>) -> Result<()> {
        let (cid, bytes) = self.encode_single_node()?;
        out.insert(cid, bytes);
        if let Some(MstEntry::Child { node, .. }) = self.entries.last_mut() {
            let child = node.as_deref_mut().ok_or(AtprotoError::PartialTree)?;
            child.walk_rightmost_spine(out)?;
        }
        Ok(())
    }

    fn walk_leftmost_spine(&mut self, out: &mut BTreeMap<CidV1, Vec<u8>>) -> Result<()> {
        let (cid, bytes) = self.encode_single_node()?;
        out.insert(cid, bytes);
        if let Some(MstEntry::Child { node, .. }) = self.entries.first_mut() {
            let child = node.as_deref_mut().ok_or(AtprotoError::PartialTree)?;
            child.walk_leftmost_spine(out)?;
        }
        Ok(())
    }
}

fn merge_nodes(mut left: MstNode, mut right: MstNode) -> Result<MstNode> {
    let touches_children = matches!(left.entries.last(), Some(MstEntry::Child { .. }))
        && matches!(right.entries.first(), Some(MstEntry::Child { .. }));

    if touches_children {
        let left_loaded = matches!(left.entries.last(), Some(MstEntry::Child { node: Some(_), .. }));
        let right_loaded = matches!(right.entries.first(), Some(MstEntry::Child { node: Some(_), .. }));
        if !left_loaded || !right_loaded {
            return Err(AtprotoError::PartialTree);
        }
        let Some(MstEntry::Child {
            node: Some(left_child),
            ..
        }) = left.entries.pop()
        else {
            unreachable!()
        };
        let MstEntry::Child {
            node: Some(right_child),
            ..
        } = right.entries.remove(0)
        else {
            unreachable!()
        };
        let merged_child = merge_nodes(*left_child, *right_child)?;
        left.entries.push(MstEntry::Child {
            cid: None,
            node: Some(Box::new(merged_child)),
        });
    }

    left.entries.append(&mut right.entries);
    left.dirty = true;
    left.cid = None;
    Ok(left)
}
