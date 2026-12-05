//! Gap-spaced centralized [`CommandRegistry`] with deterministic ordering,
//! indexed slash/category/character-posting lookup, and `O(m * n)` fuzzy
//! subsequence scoring (`exact > prefix > word-boundary > contiguous > subsequence`).

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::fuzzy::text_char_mask;
pub use super::fuzzy::fuzzy_score;

/// Registered command palette / slash-command entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandEntry {
    pub id: String,
    pub title: String,
    pub slash_alias: Option<String>,
    pub category: String,
    /// Gap-spaced sort order (e.g., multiples of `100` or `1000`).
    pub order: i32,
    pub shortcut_hint: Option<String>,
    pub keywords: Vec<String>,
}

/// Ranked fuzzy search match from [`CommandRegistry::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMatch {
    pub entry: CommandEntry,
    pub score: i32,
    pub matched_indices: Vec<usize>,
}

#[derive(Debug, Clone)]
struct CommandSlot {
    entry: CommandEntry,
    category_lower: String,
    slash_lower: Option<String>,
    alias_mask: u64,
    title_mask: u64,
    id_mask: u64,
    kw_masks: Vec<u64>,
    all_mask: u64,
}

/// Centralized command registry for Command Palette, slash commands, and shortcut hints.
#[derive(Debug, Clone)]
pub struct CommandRegistry {
    slots: Vec<Option<CommandSlot>>,
    free_ids: Vec<u32>,
    id_to_slot: HashMap<String, u32>,
    ordered_ids: BTreeSet<(i32, String)>,
    by_category: HashMap<String, BTreeSet<(i32, String)>>,
    slash_index: HashMap<String, BTreeSet<String>>,
    slash_slots: Vec<u32>,
    char_postings: [Vec<u32>; 64],
}

impl Default for CommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandRegistry {
    /// Creates an empty [`CommandRegistry`].
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_ids: Vec::new(),
            id_to_slot: HashMap::new(),
            ordered_ids: BTreeSet::new(),
            by_category: HashMap::new(),
            slash_index: HashMap::new(),
            slash_slots: Vec::new(),
            char_postings: std::array::from_fn(|_| Vec::new()),
        }
    }

    /// Registers or replaces a [`CommandEntry`] keyed by `entry.id`.
    pub fn register(&mut self, entry: CommandEntry) {
        if self.id_to_slot.contains_key(&entry.id) {
            self.unregister(&entry.id);
        }

        let slot_id = if let Some(id) = self.free_ids.pop() {
            id
        } else {
            let id = self.slots.len() as u32;
            self.slots.push(None);
            id
        };

        let category_lower = entry.category.to_ascii_lowercase();
        let slash_lower = entry
            .slash_alias
            .as_deref()
            .map(|a| a.trim_start_matches('/').to_ascii_lowercase());
        let alias_mask = slash_lower.as_deref().map_or(0, text_char_mask);
        let title_mask = text_char_mask(&entry.title);
        let id_mask = text_char_mask(&entry.id);
        let kw_masks: Vec<u64> = entry.keywords.iter().map(|k| text_char_mask(k)).collect();
        let mut all_mask = alias_mask | title_mask | id_mask;
        for &km in &kw_masks {
            all_mask |= km;
        }

        let mut bits = all_mask;
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            self.char_postings[b].push(slot_id);
            bits &= bits - 1;
        }

        if let Some(ref slash) = slash_lower {
            self.slash_index
                .entry(slash.clone())
                .or_default()
                .insert(entry.id.clone());
            self.slash_slots.push(slot_id);
        }

        self.ordered_ids.insert((entry.order, entry.id.clone()));
        self.by_category
            .entry(category_lower.clone())
            .or_default()
            .insert((entry.order, entry.id.clone()));
        self.id_to_slot.insert(entry.id.clone(), slot_id);
        self.slots[slot_id as usize] = Some(CommandSlot {
            entry,
            category_lower,
            slash_lower,
            alias_mask,
            title_mask,
            id_mask,
            kw_masks,
            all_mask,
        });
    }

    /// Removes a command by `id`, returning `true` if it existed.
    pub fn unregister(&mut self, id: &str) -> bool {
        let Some(slot_id) = self.id_to_slot.remove(id) else {
            return false;
        };
        let Some(slot) = self.slots[slot_id as usize].take() else {
            return false;
        };
        self.free_ids.push(slot_id);
        self.ordered_ids.remove(&(slot.entry.order, slot.entry.id.clone()));

        if let Some(cat_set) = self.by_category.get_mut(&slot.category_lower) {
            cat_set.remove(&(slot.entry.order, slot.entry.id.clone()));
            if cat_set.is_empty() {
                self.by_category.remove(&slot.category_lower);
            }
        }

        if let Some(ref slash) = slot.slash_lower {
            if let Some(ids) = self.slash_index.get_mut(slash) {
                ids.remove(&slot.entry.id);
                if ids.is_empty() {
                    self.slash_index.remove(slash);
                }
            }
            if let Some(pos) = self.slash_slots.iter().position(|&s| s == slot_id) {
                self.slash_slots.swap_remove(pos);
            }
        }

        let mut bits = slot.all_mask;
        while bits != 0 {
            let b = bits.trailing_zeros() as usize;
            let list = &mut self.char_postings[b];
            if let Some(pos) = list.iter().position(|&s| s == slot_id) {
                list.swap_remove(pos);
            }
            bits &= bits - 1;
        }
        true
    }

    /// Retrieves a command by exact `id` in `O(1)`.
    pub fn get(&self, id: &str) -> Option<&CommandEntry> {
        let &slot_id = self.id_to_slot.get(id)?;
        self.slots[slot_id as usize].as_ref().map(|s| &s.entry)
    }

    /// Looks up a command by its slash alias (with or without leading `'/'`) in `O(1)`.
    pub fn find_by_slash(&self, slash: &str) -> Option<&CommandEntry> {
        let needle = slash.trim().trim_start_matches('/');
        if needle.is_empty() {
            return None;
        }
        let needle_lower = needle.to_ascii_lowercase();
        let id = self.slash_index.get(&needle_lower)?.first()?;
        self.get(id)
    }

    /// Lists all commands deterministically ordered by `(order, id)` in `O(N)` without re-sorting.
    pub fn list(&self) -> Vec<&CommandEntry> {
        let mut out = Vec::with_capacity(self.ordered_ids.len());
        for (_, id) in &self.ordered_ids {
            if let Some(entry) = self.get(id) {
                out.push(entry);
            }
        }
        out
    }

    /// Lists commands belonging to `category` (case-insensitive) ordered by `(order, id)` in `O(K)`.
    pub fn list_by_category(&self, category: &str) -> Vec<&CommandEntry> {
        let cat_lower = category.to_ascii_lowercase();
        let Some(cat_set) = self.by_category.get(&cat_lower) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(cat_set.len());
        for (_, id) in cat_set {
            if let Some(entry) = self.get(id) {
                out.push(entry);
            }
        }
        out
    }

    /// Searches commands by fuzzy subsequence match, optionally restricted to `category`.
    ///
    /// Uses category indexing, slash-slot indexing, rarest-character inverted posting lists,
    /// 64-bit per-field character presence masks, and `O(m * n)` linear-per-row DP.
    pub fn search(&self, query: &str, category: Option<&str>) -> Vec<CommandMatch> {
        let trimmed = query.trim();
        let slash_mode = trimmed.starts_with('/');
        let normalized = trimmed.trim_start_matches('/');
        let cat_lower = category.map(str::to_ascii_lowercase);

        if normalized.is_empty() {
            let mut results = Vec::new();
            if let Some(ref cat) = cat_lower {
                if let Some(cat_set) = self.by_category.get(cat) {
                    results.reserve(cat_set.len());
                    for (_, id) in cat_set {
                        if let Some(entry) = self.get(id) {
                            if slash_mode && entry.slash_alias.is_none() {
                                continue;
                            }
                            results.push(CommandMatch {
                                entry: entry.clone(),
                                score: 0,
                                matched_indices: Vec::new(),
                            });
                        }
                    }
                }
            } else if slash_mode {
                results.reserve(self.slash_slots.len());
                for &slot_id in &self.slash_slots {
                    if let Some(slot) = self.slots[slot_id as usize].as_ref() {
                        results.push(CommandMatch {
                            entry: slot.entry.clone(),
                            score: 0,
                            matched_indices: Vec::new(),
                        });
                    }
                }
                results.sort_by(|a, b| {
                    a.entry
                        .order
                        .cmp(&b.entry.order)
                        .then_with(|| a.entry.id.cmp(&b.entry.id))
                });
            } else {
                results.reserve(self.ordered_ids.len());
                for (_, id) in &self.ordered_ids {
                    if let Some(entry) = self.get(id) {
                        results.push(CommandMatch {
                            entry: entry.clone(),
                            score: 0,
                            matched_indices: Vec::new(),
                        });
                    }
                }
            }
            return results;
        }

        let query_mask = text_char_mask(normalized);
        let mut results: Vec<CommandMatch> = Vec::new();

        // Pick the smallest indexed candidate slice (category vs slash_slots vs rarest char posting).
        let rarest_posting: Option<&[u32]> = {
            let mut best: Option<&[u32]> = None;
            let mut bits = query_mask;
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                let list = self.char_postings[b].as_slice();
                if best.is_none_or(|cur| list.len() < cur.len()) {
                    best = Some(list);
                }
                bits &= bits - 1;
            }
            best
        };

        let mut score_slot = |slot: &CommandSlot| {
            if let Some(ref cat) = cat_lower {
                if &slot.category_lower != cat {
                    return;
                }
            }
            if slash_mode {
                if (slot.alias_mask & query_mask) != query_mask {
                    return;
                }
            } else if (slot.all_mask & query_mask) != query_mask {
                return;
            }

            let mut best: Option<(i32, Vec<usize>)> = None;
            let mut consider = |candidate: Option<(i32, Vec<usize>)>, bonus: i32| {
                if let Some((score, indices)) = candidate {
                    let adjusted = score + bonus;
                    if best.as_ref().is_none_or(|(b, _)| adjusted > *b) {
                        best = Some((adjusted, indices));
                    }
                }
            };

            if (slot.alias_mask & query_mask) == query_mask {
                if let Some(alias) = &slot.entry.slash_alias {
                    let alias_clean = alias.trim_start_matches('/');
                    let bonus = if slash_mode { 500 } else { 50 };
                    consider(fuzzy_score(normalized, alias_clean), bonus);
                }
            }
            if !slash_mode {
                if (slot.title_mask & query_mask) == query_mask {
                    consider(fuzzy_score(normalized, &slot.entry.title), 100);
                }
                if (slot.id_mask & query_mask) == query_mask {
                    consider(fuzzy_score(normalized, &slot.entry.id), 0);
                }
                for (kw, &km) in slot.entry.keywords.iter().zip(slot.kw_masks.iter()) {
                    if (km & query_mask) == query_mask {
                        consider(fuzzy_score(normalized, kw), -50);
                    }
                }
            }

            if let Some((score, matched_indices)) = best {
                results.push(CommandMatch {
                    entry: slot.entry.clone(),
                    score,
                    matched_indices,
                });
            }
        };

        let cat_set = cat_lower.as_deref().and_then(|c| self.by_category.get(c));
        if cat_lower.is_some() && cat_set.is_none() {
            return results;
        }

        let posting_len = rarest_posting.map_or(usize::MAX, <[u32]>::len);
        let cat_len = cat_set.map_or(usize::MAX, BTreeSet::len);
        let slash_len = if slash_mode {
            self.slash_slots.len()
        } else {
            usize::MAX
        };

        if cat_len <= posting_len && cat_len <= slash_len {
            if let Some(set) = cat_set {
                for (_, id) in set {
                    if let Some(&slot_id) = self.id_to_slot.get(id) {
                        if let Some(slot) = self.slots[slot_id as usize].as_ref() {
                            score_slot(slot);
                        }
                    }
                }
            }
        } else if slash_len <= posting_len {
            for &slot_id in &self.slash_slots {
                if let Some(slot) = self.slots[slot_id as usize].as_ref() {
                    score_slot(slot);
                }
            }
        } else if let Some(posting) = rarest_posting {
            for &slot_id in posting {
                if let Some(slot) = self.slots[slot_id as usize].as_ref() {
                    score_slot(slot);
                }
            }
        } else {
            for slot in self.slots.iter().flatten() {
                score_slot(slot);
            }
        }

        results.sort_by(|a, b| {
            Reverse(a.score)
                .cmp(&Reverse(b.score))
                .then_with(|| a.entry.order.cmp(&b.entry.order))
                .then_with(|| a.entry.id.cmp(&b.entry.id))
        });
        results
    }
}
