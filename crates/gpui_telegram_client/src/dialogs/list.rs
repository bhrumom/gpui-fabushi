//! Upstream:
//! - Telegram/SourceFiles/dialogs/dialogs_list.h:L1-L106
//! - Telegram/SourceFiles/dialogs/dialogs_list.cpp:L1-L270
//! - Telegram/SourceFiles/dialogs/dialogs_common.h:L26-36

use crate::dialogs::entry::DialogEntryData;
use crate::dialogs::key::DialogKey;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SortMode {
    #[default]
    Date = 0,
    Name = 1,
    Add = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PositionChange {
    pub from: i32,
    pub to: i32,
    pub height: i32,
}

/// Representation of a single dialog item row in a list.
/// Upstream: `dialogs_row.h:L84-162`, `dialogs_row.cpp:L396-436`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DialogRowItem {
    pub key: DialogKey,
    pub entry: DialogEntryData,
    pub top: i32,
    pub height: i32,
    pub index: usize,
    pub sort_key: u64,
}

impl DialogRowItem {
    pub fn new(key: DialogKey, entry: DialogEntryData, index: usize, top: i32) -> Self {
        let sort_key = entry.compute_sort_position(false);
        let mut row = Self {
            key,
            entry,
            top,
            height: 62,
            index,
            sort_key,
        };
        row.recount_height(0.0);
        row
    }

    /// Recount row height based on style and narrow mode ratio.
    /// Upstream: `dialogs_row.cpp:L424-432`
    pub fn recount_height(&mut self, narrow_ratio: f64) {
        let base_height = if self.entry.is_forum {
            if self.entry.has_filter_tags { 96 } else { 80 }
        } else if self.entry.has_filter_tags {
            72
        } else {
            62
        };

        self.height = if base_height == 62 {
            62
        } else {
            // anim::interpolate(st.height, defaultDialogRow.height, narrowRatio)
            let diff = (62 - base_height) as f64 * narrow_ratio;
            (base_height as f64 + diff).round() as i32
        };
    }
}

/// Dialogs list maintaining sorted rows, coordinates, and an O(1) key->index secondary index.
/// Upstream: `dialogs_list.h:L17-104`, `dialogs_list.cpp:L16-268`
#[derive(Debug, Clone, Default)]
pub struct DialogsList {
    pub sort_mode: SortMode,
    pub filter_id: i32,
    pub date_order_version: u64,
    pub narrow_ratio: f64,
    pub frozen: bool,
    rows: Vec<DialogRowItem>,
    key_to_idx: HashMap<DialogKey, usize>,
    pending_adjust: HashSet<DialogKey>,
    bulk_sort_pending: bool,
}

impl DialogsList {
    pub fn new(sort_mode: SortMode, filter_id: i32) -> Self {
        Self {
            sort_mode,
            filter_id,
            date_order_version: 0,
            narrow_ratio: 0.0,
            frozen: false,
            rows: Vec::new(),
            key_to_idx: HashMap::new(),
            pending_adjust: HashSet::new(),
            bulk_sort_pending: false,
        }
    }

    pub fn size(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn rows(&self) -> &[DialogRowItem] {
        &self.rows
    }

    pub fn rows_mut(&mut self) -> &mut [DialogRowItem] {
        &mut self.rows
    }

    pub fn height(&self) -> i32 {
        self.rows
            .last()
            .map(|r| r.top + r.height)
            .unwrap_or(0)
    }

    pub fn index_of(&self, key: &DialogKey) -> Option<usize> {
        self.key_to_idx.get(key).copied()
    }

    pub fn contains(&self, key: &DialogKey) -> bool {
        self.key_to_idx.contains_key(key)
    }

    pub fn get_row(&self, key: &DialogKey) -> Option<&DialogRowItem> {
        let &idx = self.key_to_idx.get(key)?;
        self.rows.get(idx)
    }

    pub fn get_row_mut(&mut self, key: &DialogKey) -> Option<&mut DialogRowItem> {
        let &idx = self.key_to_idx.get(key)?;
        self.rows.get_mut(idx)
    }

    pub fn clear(&mut self) {
        self.frozen = false;
        self.pending_adjust.clear();
        self.bulk_sort_pending = false;
        self.key_to_idx.clear();
        self.rows.clear();
    }

    fn rebuild_layout_and_index(&mut self) {
        self.key_to_idx.clear();
        self.key_to_idx.reserve(self.rows.len());
        let mut top = 0;
        for (i, row) in self.rows.iter_mut().enumerate() {
            row.index = i;
            row.top = top;
            top += row.height;
            self.key_to_idx.insert(row.key, i);
        }
    }

    /// Add a dialog to the end and adjust by date if in date sort mode.
    /// Uses O(1) `key_to_idx` duplicate lookup and O(log N) binary search placement.
    /// Upstream: `dialogs_list.cpp:L27-41`
    pub fn add_to_end(&mut self, entry: DialogEntryData) -> usize {
        let key = DialogKey::History(entry.id);
        if let Some(&pos) = self.key_to_idx.get(&key) {
            return pos;
        }
        let top = self.height();
        let index = self.rows.len();
        let row = DialogRowItem::new(key, entry, index, top);
        self.rows.push(row);
        self.key_to_idx.insert(key, index);

        if self.sort_mode == SortMode::Date {
            return self.adjust_by_date_returning_index(index);
        }
        index
    }

    /// Adjust row position by date key using O(log N) `partition_point` + minimal slice rotation.
    /// Upstream: `dialogs_list.cpp:L84-120`
    pub fn adjust_by_date(&mut self, index: usize) {
        let _ = self.adjust_by_date_returning_index(index);
    }

    fn adjust_by_date_returning_index(&mut self, index: usize) -> usize {
        if index >= self.rows.len() {
            return index;
        }
        if self.frozen {
            if !self.bulk_sort_pending {
                if self.pending_adjust.len() >= 4 {
                    self.pending_adjust.clear();
                    self.bulk_sort_pending = true;
                } else {
                    self.pending_adjust.insert(self.rows[index].key);
                }
            }
            return index;
        }

        let key_sort = self.rows[index].sort_key;
        // Forward movement: lower sort_key than following item (descending order).
        if index + 1 < self.rows.len() && self.rows[index + 1].sort_key > key_sort {
            let offset = self.rows[index + 2..].partition_point(|r| r.sort_key > key_sort);
            let before = index + 2 + offset;
            self.rotate(index, index + 1, before);
            before - 1
        } else if index > 0 && self.rows[index - 1].sort_key < key_sort {
            // Backward movement: higher sort_key than preceding item (descending order).
            let after = self.rows[..index].partition_point(|r| r.sort_key > key_sort);
            self.rotate(after, index, index + 1);
            after
        } else {
            index
        }
    }

    /// Adjust row position by alphabetical name sort key using O(1) key lookup + O(log N) binary search.
    /// Upstream: `dialogs_list.cpp:L62-82`
    pub fn adjust_by_name(&mut self, key: &DialogKey) {
        let Some(&index) = self.key_to_idx.get(key) else {
            return;
        };
        let sort_key = self.rows[index].entry.sort_key_name.clone();

        let offset = self.rows[index + 1..].partition_point(|r| r.entry.sort_key_name < sort_key);
        let before = index + 1 + offset;

        if before != index + 1 {
            self.rotate(index, index + 1, before);
        } else if index > 0 {
            let after = self.rows[..index].partition_point(|r| r.entry.sort_key_name <= sort_key);
            if after != index {
                self.rotate(after, index, index + 1);
            }
        }
    }

    /// In-place slice rotation with coordinate & secondary-index recalculation strictly over `[first..last]`.
    /// Permuting `[first..last]` preserves the total height of `[first..last]`, so rows at `>= last`
    /// never change `top`, `index`, or `key_to_idx`.
    /// Upstream: `dialogs_list.cpp:L212-227`
    pub fn rotate(&mut self, first: usize, middle: usize, last: usize) {
        if first >= middle || middle >= last || last > self.rows.len() {
            return;
        }
        let mut top = self.rows[first].top;
        self.rows[first..last].rotate_left(middle - first);

        for i in first..last {
            self.rows[i].index = i;
            self.rows[i].top = top;
            top += self.rows[i].height;
            self.key_to_idx.insert(self.rows[i].key, i);
        }
    }

    pub fn freeze(&mut self) {
        self.frozen = true;
    }

    /// Unfreezes the list, resolving small pending updates in O(log N) or batching larger
    /// pending sets into a single O(N log N) stable sort + O(N) layout/index pass.
    pub fn unfreeze(&mut self) {
        self.frozen = false;
        let bulk = std::mem::take(&mut self.bulk_sort_pending);
        let pending = std::mem::take(&mut self.pending_adjust);
        if bulk {
            self.sort_by_date();
            return;
        }
        if pending.is_empty() {
            return;
        }
        if pending.len() <= 4 && self.rows.len() > 32 {
            for key in pending {
                if let Some(&pos) = self.key_to_idx.get(&key) {
                    self.adjust_by_date(pos);
                }
            }
            if !self.is_sorted_by_date() {
                self.sort_by_date();
            }
        } else {
            self.sort_by_date();
        }
    }

    pub fn is_sorted_by_date(&self) -> bool {
        self.rows.windows(2).all(|w| w[0].sort_key >= w[1].sort_key)
    }

    /// Stable sort by date order in O(N log N) followed by a single O(N) coordinate & index rebuild.
    /// Upstream: `dialogs_list.cpp:L154-167`
    pub fn sort_by_date(&mut self) {
        self.rows.sort_by(|a, b| b.sort_key.cmp(&a.sort_key));
        self.rebuild_layout_and_index();
    }

    /// Remove an item in O(1) lookup + tail coordinate/index update.
    /// Upstream: `dialogs_list.cpp:L229-250`
    pub fn remove(&mut self, key: &DialogKey) -> bool {
        let Some(index) = self.key_to_idx.remove(key) else {
            return false;
        };
        self.pending_adjust.remove(key);
        let removed = self.rows.remove(index);
        let mut top = removed.top;
        for i in index..self.rows.len() {
            self.rows[i].index = i;
            self.rows[i].top = top;
            top += self.rows[i].height;
            self.key_to_idx.insert(self.rows[i].key, i);
        }
        true
    }

    /// Binary search for a row by Y coordinate.
    /// Upstream: `dialogs_list.cpp:L252-267`
    pub fn row_at_y(&self, y: i32) -> Option<&DialogRowItem> {
        let index = self.find_by_y(y)?;
        let row = &self.rows[index];
        if y >= row.top && y < row.top + row.height {
            Some(row)
        } else {
            None
        }
    }

    /// Binary search matching `ranges::lower_bound` on `top + height - 1`.
    pub fn find_by_y(&self, y: i32) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        let partition = self.rows.partition_point(|row| (row.top + row.height - 1) < y);
        if partition < self.rows.len() {
            Some(partition)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn make_entry(id: i64, date: i64, name: &str, forum: bool) -> DialogEntryData {
        let mut e = DialogEntryData::new(id, name);
        e.time_id = date;
        e.sort_key_name = name.to_ascii_lowercase();
        e.is_forum = forum;
        e
    }

    fn assert_list_invariants(list: &DialogsList) {
        let mut expected_top = 0;
        for (i, row) in list.rows().iter().enumerate() {
            assert_eq!(row.index, i, "row.index mismatch at {i}");
            assert_eq!(row.top, expected_top, "row.top mismatch at {i}");
            assert_eq!(list.index_of(&row.key), Some(i), "key_to_idx mismatch at {i}");
            assert_eq!(list.row_at_y(row.top).map(|r| r.key), Some(row.key));
            assert_eq!(
                list.row_at_y(row.top + row.height - 1).map(|r| r.key),
                Some(row.key)
            );
            expected_top += row.height;
        }
        assert_eq!(list.height(), expected_top);
    }

    #[test]
    fn test_dialogs_list_indexed_ops_parity_and_invariants() {
        let mut list = DialogsList::new(SortMode::Date, 0);
        // Out-of-order inserts with varied heights
        list.add_to_end(make_entry(1, 100, "Delta", false));
        list.add_to_end(make_entry(2, 300, "Alpha", true));
        list.add_to_end(make_entry(3, 200, "Charlie", false));
        list.add_to_end(make_entry(4, 200, "Bravo", true));
        // Duplicate add must return existing index without inserting twice
        let dup_idx = list.add_to_end(make_entry(2, 999, "AlphaDup", false));
        assert_eq!(dup_idx, 0);
        assert_eq!(list.size(), 4);
        assert!(list.is_sorted_by_date());
        assert_list_invariants(&list);

        // Bump entry 1's date to the top and adjust_by_date
        let k1 = DialogKey::History(1);
        let idx1 = list.index_of(&k1).unwrap();
        list.get_row_mut(&k1).unwrap().sort_key = 500u64 << 32;
        list.adjust_by_date(idx1);
        assert_eq!(list.rows()[0].key, k1);
        assert!(list.is_sorted_by_date());
        assert_list_invariants(&list);

        // Remove middle item
        assert!(list.remove(&DialogKey::History(3)));
        assert!(!list.contains(&DialogKey::History(3)));
        assert_eq!(list.size(), 3);
        assert_list_invariants(&list);

        // Alphabetical mode adjust_by_name
        let mut name_list = DialogsList::new(SortMode::Name, 0);
        for (id, name) in [(10, "Zeta"), (11, "Beta"), (12, "Alpha"), (13, "Gamma")] {
            name_list.add_to_end(make_entry(id, 10, name, false));
            name_list.adjust_by_name(&DialogKey::History(id));
        }
        let names: Vec<&str> = name_list
            .rows()
            .iter()
            .map(|r| r.entry.sort_key_name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta", "gamma", "zeta"]);
        assert_list_invariants(&name_list);
    }

    #[test]
    fn test_dialogs_list_batch_freeze_unfreeze_and_descending_speedup_proof() {
        const N: usize = 12_000;

        // 1. Frozen out-of-order batch load + unfreeze: O(N log N) vs legacy O(N^2)
        // gcd(2654435761, 12000) == 1, so all N dates are strictly distinct.
        let entries_fast: Vec<DialogEntryData> = (0..N)
            .map(|i| {
                let date = ((i * 2_654_435_761) % N) as i64 + 1_700_000_000;
                make_entry((i + 1) as i64, date, &format!("Chat {i}"), i % 5 == 0)
            })
            .collect();
        let entries_legacy = entries_fast.clone();

        // Measure new indexed DialogsList (freeze -> batch add -> unfreeze)
        let t0 = Instant::now();
        let mut fast = DialogsList::new(SortMode::Date, 0);
        fast.freeze();
        for e in entries_fast {
            fast.add_to_end(e);
        }
        fast.unfreeze();
        let fast_elapsed = t0.elapsed();

        assert_eq!(fast.size(), N);
        assert!(fast.is_sorted_by_date());
        assert_list_invariants(&fast);

        // Reference legacy O(N^2) unfreeze (linear position + linear adjust_by_date + trailing top scan + fallback sort)
        let t1 = Instant::now();
        let mut legacy_rows: Vec<DialogRowItem> = Vec::new();
        let mut legacy_pending: Vec<DialogKey> = Vec::new();
        for e in entries_legacy {
            let key = DialogKey::History(e.id);
            if legacy_rows.iter().any(|r| r.key == key) {
                continue;
            }
            let top = legacy_rows.last().map(|r| r.top + r.height).unwrap_or(0);
            let idx = legacy_rows.len();
            legacy_rows.push(DialogRowItem::new(key, e, idx, top));
            if !legacy_pending.contains(&key) {
                legacy_pending.push(key);
            }
        }
        for key in legacy_pending {
            if let Some(index) = legacy_rows.iter().position(|r| r.key == key) {
                let key_sort = legacy_rows[index].sort_key;
                if index + 1 < legacy_rows.len() && legacy_rows[index + 1].sort_key > key_sort {
                    let mut before = legacy_rows.len();
                    for j in (index + 2)..legacy_rows.len() {
                        if legacy_rows[j].sort_key <= key_sort {
                            before = j;
                            break;
                        }
                    }
                    let mut top = legacy_rows[index].top;
                    legacy_rows[index..before].rotate_left(1);
                    for i in index..legacy_rows.len() {
                        legacy_rows[i].index = i;
                        legacy_rows[i].top = top;
                        top += legacy_rows[i].height;
                    }
                } else if index > 0 && legacy_rows[index - 1].sort_key < key_sort {
                    let mut after = 0;
                    for j in 0..index {
                        if legacy_rows[j].sort_key <= key_sort {
                            after = j;
                            break;
                        }
                    }
                    let mut top = legacy_rows[after].top;
                    legacy_rows[after..index + 1].rotate_left(index - after);
                    for i in after..legacy_rows.len() {
                        legacy_rows[i].index = i;
                        legacy_rows[i].top = top;
                        top += legacy_rows[i].height;
                    }
                }
            }
        }
        if !legacy_rows.windows(2).all(|w| w[0].sort_key >= w[1].sort_key) {
            legacy_rows.sort_by(|a, b| b.sort_key.cmp(&a.sort_key));
            let mut top = 0;
            for (i, r) in legacy_rows.iter_mut().enumerate() {
                r.index = i;
                r.top = top;
                top += r.height;
            }
        }
        let legacy_elapsed = t1.elapsed();

        // Exact parity with legacy output
        assert_eq!(fast.rows().len(), legacy_rows.len());
        for (a, b) in fast.rows().iter().zip(legacy_rows.iter()) {
            assert_eq!(a.key, b.key);
            assert_eq!(a.top, b.top);
            assert_eq!(a.index, b.index);
        }

        let speedup = legacy_elapsed.as_secs_f64() / fast_elapsed.as_secs_f64().max(1e-9);
        eprintln!(
            "[PERF PROOF] DialogsList freeze+batch_add+unfreeze (N={N}): legacy={legacy_elapsed:?} -> indexed={fast_elapsed:?} ({speedup:.1}x faster)"
        );
        assert!(
            speedup >= 100.0,
            "Expected >=100x O(N log N) vs O(N^2) speedup on N={N} dialogs, got {speedup:.1}x (fast={fast_elapsed:?}, legacy={legacy_elapsed:?})"
        );

        // 2. Also verify O(1) lookup & descending paginated insert speed (5,000 newest-first dialogs)
        let mut paged = DialogsList::new(SortMode::Date, 0);
        for i in 0..5_000i64 {
            let date = 1_800_000_000 - i;
            let pos = paged.add_to_end(make_entry(i + 1, date, "PageChat", false));
            assert_eq!(pos, i as usize);
        }
        assert!(paged.is_sorted_by_date());
        assert_eq!(paged.index_of(&DialogKey::History(5_000)), Some(4_999));
    }
}
