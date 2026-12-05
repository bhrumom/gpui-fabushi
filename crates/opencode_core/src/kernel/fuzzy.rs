//! Linear-per-row `O(m * n)` fuzzy subsequence scorer with zero-allocation rejection
//! and bitmask character-set helpers for [`super::commands::CommandRegistry`].
//!
//! Replaces the `O(m * n^2)` nested predecessor search in `fuzzy_score` by exploiting the
//! linear gap penalty `-6 * (j - p - 1)`: tracking a single running prefix maximum of
//! `dp[i - 1][p] + 6 * p` makes every DP cell `O(1)` while producing 100% bit-for-bit
//! identical scores and match indices.

const NEG_INF: i32 = i32::MIN / 4;
const NEG_INF_64: i64 = i64::MIN / 4;

/// Maps a lowercased character to one of 64 bit positions for O(1) candidate filtering.
#[inline]
pub(crate) fn char_mask_bit(ch: char) -> u32 {
    match ch {
        'a'..='z' => (ch as u32) - ('a' as u32),
        '0'..='9' => 26 + ((ch as u32) - ('0' as u32)),
        ' ' => 36,
        '-' => 37,
        '_' => 38,
        '/' => 39,
        '.' => 40,
        ':' => 41,
        '+' => 42,
        '@' => 43,
        '#' => 44,
        '(' => 45,
        ')' => 46,
        '[' => 47,
        ']' => 48,
        ',' => 49,
        ';' => 50,
        '?' => 51,
        '!' => 52,
        '=' => 53,
        '*' => 54,
        '&' => 55,
        '%' => 56,
        '$' => 57,
        '~' => 58,
        '\'' => 59,
        '"' => 60,
        '\\' => 61,
        '|' => 62,
        _ => 63,
    }
}

/// Computes the 64-bit lowercased character-presence bitmask of `s`.
///
/// Sound for subsequence pre-filtering: if `query` is a subsequence of `candidate`
/// under `char::to_lowercase`, then `(candidate_mask & query_mask) == query_mask`.
#[inline]
pub(crate) fn text_char_mask(s: &str) -> u64 {
    let mut mask = 0u64;
    if s.is_ascii() {
        for &b in s.as_bytes() {
            let ch = b.to_ascii_lowercase() as char;
            mask |= 1u64 << char_mask_bit(ch);
        }
    } else {
        for ch in s.chars().flat_map(char::to_lowercase) {
            mask |= 1u64 << char_mask_bit(ch);
        }
    }
    mask
}

/// Scores a case-insensitive subsequence match of `query` against `candidate`.
///
/// Ranking hierarchy:
/// `exact > prefix > word-boundary > contiguous > subsequence`, with shorter
/// candidates winning ties. Returns `None` if `query` is not a subsequence.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    if query.is_ascii() && candidate.is_ascii() {
        return fuzzy_score_ascii(query.as_bytes(), candidate.as_bytes());
    }
    fuzzy_score_unicode(query, candidate)
}

fn fuzzy_score_ascii(q_raw: &[u8], c_raw: &[u8]) -> Option<(i32, Vec<usize>)> {
    let m = q_raw.len();
    let n = c_raw.len();
    if m > n {
        return None;
    }

    // Zero-allocation O(n) forward subsequence check before allocating any DP state.
    let mut qi = 0usize;
    let mut q_target = q_raw[0].to_ascii_lowercase();
    for &cb in c_raw {
        if cb.to_ascii_lowercase() == q_target {
            qi += 1;
            if qi == m {
                break;
            }
            q_target = q_raw[qi].to_ascii_lowercase();
        }
    }
    if qi < m {
        return None;
    }

    if m == 1 {
        let target = q_raw[0].to_ascii_lowercase();
        let mut best_end = usize::MAX;
        let mut best_total = NEG_INF;
        for j in 0..n {
            if c_raw[j].to_ascii_lowercase() == target {
                let mut s = 100;
                if j == 0 {
                    s += 400;
                } else if is_ascii_boundary(c_raw, j) {
                    s += 250;
                }
                s -= (j as i32) * 2;
                if s > best_total {
                    best_total = s;
                    best_end = j;
                }
            }
        }
        if best_end == usize::MAX {
            return None;
        }
        let is_prefix = best_end == 0;
        let is_exact = is_prefix && n == 1;
        if is_exact {
            best_total += 10_000;
        } else if is_prefix {
            best_total += 3_000;
        } else if is_ascii_boundary(c_raw, best_end) {
            best_total += 1_000;
        }
        best_total -= (n - 1) as i32 * 3;
        return Some((best_total, vec![best_end]));
    }

    let q_lower: Vec<u8> = q_raw.iter().map(u8::to_ascii_lowercase).collect();
    let c_lower: Vec<u8> = c_raw.iter().map(u8::to_ascii_lowercase).collect();
    let mut is_boundary = vec![false; n];
    is_boundary[0] = true;
    for i in 1..n {
        if is_ascii_boundary(c_raw, i) {
            is_boundary[i] = true;
        }
    }
    score_dp_linear(&q_lower, &c_lower, &is_boundary)
}

fn fuzzy_score_unicode(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    let q_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if q_chars.is_empty() {
        return Some((0, Vec::new()));
    }
    let c_raw: Vec<char> = candidate.chars().collect();
    let m = q_chars.len();
    let n = c_raw.len();
    if m > n {
        return None;
    }

    let c_chars: Vec<char> = c_raw
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    // O(n) subsequence check before allocating DP buffers.
    let mut qi = 0usize;
    for &cc in &c_chars {
        if cc == q_chars[qi] {
            qi += 1;
            if qi == m {
                break;
            }
        }
    }
    if qi < m {
        return None;
    }

    let mut is_boundary = vec![false; n];
    is_boundary[0] = true;
    for i in 1..n {
        let prev = c_raw[i - 1];
        let cur = c_raw[i];
        if matches!(prev, ' ' | '-' | '_' | '/' | '.' | ':')
            || (prev.is_lowercase() && cur.is_uppercase())
        {
            is_boundary[i] = true;
        }
    }

    score_dp_linear(&q_chars, &c_chars, &is_boundary)
}

#[inline]
fn is_ascii_boundary(c_raw: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = c_raw[i - 1];
    let cur = c_raw[i];
    matches!(prev, b' ' | b'-' | b'_' | b'/' | b'.' | b':')
        || (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
}

/// Exact `O(m * n)` prefix-max DP matching the original `O(m * n^2)` recurrence bit-for-bit.
fn score_dp_linear<T: PartialEq + Copy>(
    q: &[T],
    c: &[T],
    is_boundary: &[bool],
) -> Option<(i32, Vec<usize>)> {
    let m = q.len();
    let n = c.len();

    // Tight per-row column window [first_pos[i]..=last_pos[i]] proven exact for any valid path.
    let mut first_pos = vec![0usize; m];
    let mut scan = 0usize;
    for i in 0..m {
        while scan < n && c[scan] != q[i] {
            scan += 1;
        }
        if scan == n {
            return None;
        }
        first_pos[i] = scan;
        scan += 1;
    }

    let mut last_pos = vec![0usize; m];
    let mut rev = n;
    for i in (0..m).rev() {
        loop {
            rev -= 1;
            if c[rev] == q[i] {
                last_pos[i] = rev;
                break;
            }
        }
    }

    let mut dp_prev = vec![NEG_INF; n];
    let mut dp_cur = vec![NEG_INF; n];
    let mut streak_prev = vec![0i32; n];
    let mut streak_cur = vec![0i32; n];
    let mut prev_col = vec![u32::MAX; m * n];

    // Row 0.
    for j in first_pos[0]..=last_pos[0] {
        if q[0] == c[j] {
            let mut s = 100;
            if j == 0 {
                s += 400;
            } else if is_boundary[j] {
                s += 250;
            }
            s -= (j as i32) * 2;
            dp_prev[j] = s;
            streak_prev[j] = 1;
        }
    }

    // Rows 1..m: running prefix max of `dp_prev[p] + 6 * p` gives O(1) gapped transition.
    for i in 1..m {
        let prev_lo = first_pos[i - 1];
        let prev_hi = last_pos[i - 1];
        let row_offset = i * n;

        let mut best_gap_key = NEG_INF_64;
        let mut best_gap_p = usize::MAX;
        let mut p_cursor = prev_lo;

        for j in first_pos[i]..=last_pos[i] {
            while p_cursor + 1 < j && p_cursor <= prev_hi {
                let pv = dp_prev[p_cursor];
                if pv > NEG_INF / 2 {
                    let key = (pv as i64) + 6 * (p_cursor as i64);
                    // Strict `>` preserves earliest-p tie-breaking from the original loop.
                    if key > best_gap_key {
                        best_gap_key = key;
                        best_gap_p = p_cursor;
                    }
                }
                p_cursor += 1;
            }

            if q[i] != c[j] {
                dp_cur[j] = NEG_INF;
                continue;
            }

            let boundary_bonus = if is_boundary[j] { 250 } else { 0 };
            let mut best_score = NEG_INF;
            let mut best_prev = usize::MAX;
            let mut best_streak = 1i32;

            if best_gap_p != usize::MAX {
                let cand_gap = (best_gap_key - 6 * ((j - 1) as i64)) as i32 + 100 + boundary_bonus;
                if cand_gap > best_score {
                    best_score = cand_gap;
                    best_prev = best_gap_p;
                    best_streak = 1;
                }
            }

            let cont_p = j - 1;
            if cont_p >= prev_lo && cont_p <= prev_hi && dp_prev[cont_p] > NEG_INF / 2 {
                let st = streak_prev[cont_p] + 1;
                let cand_contig =
                    dp_prev[cont_p] + 100 + 180 + (st.min(8) * 15) + boundary_bonus;
                if cand_contig > best_score {
                    best_score = cand_contig;
                    best_prev = cont_p;
                    best_streak = st;
                }
            }

            dp_cur[j] = best_score;
            streak_cur[j] = best_streak;
            prev_col[row_offset + j] = best_prev as u32;
        }

        std::mem::swap(&mut dp_prev, &mut dp_cur);
        std::mem::swap(&mut streak_prev, &mut streak_cur);
    }

    let mut best_end = usize::MAX;
    let mut best_total = NEG_INF;
    for j in first_pos[m - 1]..=last_pos[m - 1] {
        let score = dp_prev[j];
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
            cur = prev_col[i * n + cur] as usize;
        }
    }

    // Apply whole-match bonuses: exact > prefix > word-boundary prefix > contiguous > subsequence.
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

    best_total -= (n - m) as i32 * 3;
    Some((best_total, indices))
}
