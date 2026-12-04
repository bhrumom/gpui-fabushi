//! Gap-spaced centralized [`CommandRegistry`] with deterministic ordering and
//! fuzzy subsequence scoring (`exact > prefix > word-boundary > contiguous > subsequence`).

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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

/// Scores a case-insensitive subsequence match of `query` against `candidate`.
///
/// Ranking hierarchy:
/// `exact > prefix > word-boundary > contiguous > subsequence`, with shorter
/// candidates winning ties. Returns `None` if `query` is not a subsequence.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    let q_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if q_chars.is_empty() {
        return Some((0, Vec::new()));
    }
    let c_raw: Vec<char> = candidate.chars().collect();
    let c_chars: Vec<char> = c_raw
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let m = q_chars.len();
    let n = c_chars.len();
    if m > n {
        return None;
    }

    // Precompute word-boundary positions in candidate.
    let mut is_boundary = vec![false; n];
    for i in 0..n {
        if i == 0 {
            is_boundary[i] = true;
        } else {
            let prev = c_raw[i - 1];
            let cur = c_raw[i];
            if matches!(prev, ' ' | '-' | '_' | '/' | '.' | ':')
                || (prev.is_lowercase() && cur.is_uppercase())
            {
                is_boundary[i] = true;
            }
        }
    }

    // DP table: best score ending with q[i] matched at c[j], plus streak & prev col.
    const NEG_INF: i32 = i32::MIN / 4;
    let mut dp = vec![vec![NEG_INF; n]; m];
    let mut streak = vec![vec![0i32; n]; m];
    let mut prev_col = vec![vec![usize::MAX; n]; m];

    for j in 0..n {
        if q_chars[0] == c_chars[j] {
            let mut s = 100;
            if j == 0 {
                s += 400; // start-of-string bonus
            } else if is_boundary[j] {
                s += 250; // word-boundary bonus
            }
            s -= (j as i32) * 2; // prefer earlier matches
            dp[0][j] = s;
            streak[0][j] = 1;
        }
    }

    for i in 1..m {
        for j in i..n {
            if q_chars[i] != c_chars[j] {
                continue;
            }
            let mut best_score = NEG_INF;
            let mut best_prev = usize::MAX;
            let mut best_streak = 1;
            for p in (i - 1)..j {
                if dp[i - 1][p] <= NEG_INF / 2 {
                    continue;
                }
                let gap = (j - p - 1) as i32;
                let mut delta = 100;
                let next_streak = if gap == 0 {
                    let st = streak[i - 1][p] + 1;
                    delta += 180 + (st.min(8) * 15);
                    st
                } else {
                    delta -= gap * 6;
                    1
                };
                if is_boundary[j] {
                    delta += 250;
                }
                let cand = dp[i - 1][p] + delta;
                if cand > best_score {
                    best_score = cand;
                    best_prev = p;
                    best_streak = next_streak;
                }
            }
            if best_prev != usize::MAX {
                dp[i][j] = best_score;
                streak[i][j] = best_streak;
                prev_col[i][j] = best_prev;
            }
        }
    }

    let mut best_end = usize::MAX;
    let mut best_total = NEG_INF;
    for (j, &score) in dp[m - 1].iter().enumerate().skip(m - 1) {
        if score > best_total {
            best_total = score;
            best_end = j;
        }
    }
    if best_end == usize::MAX {
        return None;
    }

    let mut indices = vec![0usize; m];
    let mut cur = best_end;
    for i in (0..m).rev() {
        indices[i] = cur;
        if i > 0 {
            cur = prev_col[i][cur];
        }
    }

    // Apply whole-match bonuses: exact > prefix > word-boundary prefix > word-boundary > contiguous > subsequence.
    let is_contiguous = indices[m - 1] - indices[0] + 1 == m;
    let is_prefix = is_contiguous && indices[0] == 0;
    let is_exact = is_prefix && m == n;
    if is_exact {
        best_total += 10_000;
    } else if is_prefix {
        best_total += 3_000;
    } else if is_contiguous && is_boundary[indices[0]] {
        best_total += 1_000;
    }

    // Shorter length tie-breaker.
    best_total -= (n - m) as i32 * 3;
    Some((best_total, indices))
}

/// Centralized command registry for Command Palette, slash commands, and shortcut hints.
#[derive(Debug, Clone, Default)]
pub struct CommandRegistry {
    entries: BTreeMap<String, CommandEntry>,
}

impl CommandRegistry {
    /// Creates an empty [`CommandRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or replaces a [`CommandEntry`] keyed by `entry.id`.
    pub fn register(&mut self, entry: CommandEntry) {
        self.entries.insert(entry.id.clone(), entry);
    }

    /// Removes a command by `id`, returning `true` if it existed.
    pub fn unregister(&mut self, id: &str) -> bool {
        self.entries.remove(id).is_some()
    }

    /// Retrieves a command by exact `id`.
    pub fn get(&self, id: &str) -> Option<&CommandEntry> {
        self.entries.get(id)
    }

    /// Looks up a command by its slash alias (with or without leading `'/'`).
    pub fn find_by_slash(&self, slash: &str) -> Option<&CommandEntry> {
        let needle = slash.trim().trim_start_matches('/');
        if needle.is_empty() {
            return None;
        }
        self.entries.values().find(|entry| {
            entry
                .slash_alias
                .as_deref()
                .map(|a| a.trim_start_matches('/').eq_ignore_ascii_case(needle))
                .unwrap_or(false)
        })
    }

    /// Lists all commands deterministically ordered by `(order, id)`.
    pub fn list(&self) -> Vec<&CommandEntry> {
        let mut out: Vec<&CommandEntry> = self.entries.values().collect();
        out.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Lists commands belonging to `category` (case-insensitive) ordered by `(order, id)`.
    pub fn list_by_category(&self, category: &str) -> Vec<&CommandEntry> {
        let mut out: Vec<&CommandEntry> = self
            .entries
            .values()
            .filter(|e| e.category.eq_ignore_ascii_case(category))
            .collect();
        out.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Searches commands by fuzzy subsequence match, optionally restricted to `category`.
    pub fn search(&self, query: &str, category: Option<&str>) -> Vec<CommandMatch> {
        let trimmed = query.trim();
        let slash_mode = trimmed.starts_with('/');
        let normalized = trimmed.trim_start_matches('/');

        let mut results: Vec<CommandMatch> = Vec::new();
        for entry in self.entries.values() {
            if let Some(cat) = category {
                if !entry.category.eq_ignore_ascii_case(cat) {
                    continue;
                }
            }
            if normalized.is_empty() {
                if slash_mode && entry.slash_alias.is_none() {
                    continue;
                }
                results.push(CommandMatch {
                    entry: entry.clone(),
                    score: 0,
                    matched_indices: Vec::new(),
                });
                continue;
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

            if let Some(alias) = &entry.slash_alias {
                let alias_clean = alias.trim_start_matches('/');
                let bonus = if slash_mode { 500 } else { 50 };
                consider(fuzzy_score(normalized, alias_clean), bonus);
            }
            if !slash_mode {
                consider(fuzzy_score(normalized, &entry.title), 100);
                consider(fuzzy_score(normalized, &entry.id), 0);
                for kw in &entry.keywords {
                    consider(fuzzy_score(normalized, kw), -50);
                }
            }

            if let Some((score, matched_indices)) = best {
                results.push(CommandMatch {
                    entry: entry.clone(),
                    score,
                    matched_indices,
                });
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
