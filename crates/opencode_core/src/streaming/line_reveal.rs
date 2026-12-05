//! Causal adaptive drip streaming smoother (`LineReveal`) and UTF-8 + Markdown
//! boundary snapper (`snap_stream_slice`) (`OC-F06`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// Minimum supported display refresh rate (Hz).
pub const MIN_REFRESH_HZ: f32 = 60.0;
/// Maximum supported display refresh rate (Hz).
pub const MAX_REFRESH_HZ: f32 = 120.0;
/// Default linear drain duration once a stream finishes (milliseconds).
pub const DEFAULT_END_DRAIN_MS: f32 = 80.0;

/// Configuration governing [`LineReveal`] drip velocity and completion draining.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineRevealConfig {
    /// Display refresh rate in Hz (clamped to `60.0..=120.0`).
    pub refresh_hz: f32,
    /// Linear drain window in milliseconds after `finish()` is called (default `80.0`).
    pub end_drain_ms: f32,
    /// When `true`, disables incremental drip and immediately flushes full text.
    pub reduced_motion: bool,
}

impl Default for LineRevealConfig {
    fn default() -> Self {
        Self {
            refresh_hz: MIN_REFRESH_HZ,
            end_drain_ms: DEFAULT_END_DRAIN_MS,
            reduced_motion: false,
        }
    }
}

impl LineRevealConfig {
    /// Creates a normalized configuration with `refresh_hz` clamped to `60.0..=120.0`.
    pub fn new(refresh_hz: f32, end_drain_ms: f32, reduced_motion: bool) -> Self {
        Self {
            refresh_hz: clamp_refresh_hz(refresh_hz),
            end_drain_ms: if end_drain_ms.is_finite() {
                end_drain_ms.max(0.0)
            } else {
                DEFAULT_END_DRAIN_MS
            },
            reduced_motion,
        }
    }

    /// Returns `refresh_hz` clamped into `60.0..=120.0`.
    #[inline]
    pub fn clamped_refresh_hz(&self) -> f32 {
        clamp_refresh_hz(self.refresh_hz)
    }
}

fn clamp_refresh_hz(hz: f32) -> f32 {
    if !hz.is_finite() {
        return MIN_REFRESH_HZ;
    }
    hz.clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ)
}

/// Snaps `target_bytes` backward to a safe byte offset in `text`:
/// 1. Guaranteed valid UTF-8 char boundary.
/// 2. Markdown-safe outside fenced code blocks: snaps back before trailing
///    unclosed `*` / `**`, trailing unclosed `` ` ``, incomplete ```` ``` ````
///    fence opener lines, or partial `[label](url` / `![alt](url` links so raw
///    half-typed Markdown syntax never flickers on screen.
pub fn snap_stream_slice(text: &str, target_bytes: usize) -> usize {
    snap_stream_slice_with_fences(text, target_bytes, None)
}

fn snap_stream_slice_with_fences(
    text: &str,
    target_bytes: usize,
    fence_line_ends: Option<&[usize]>,
) -> usize {
    let mut end = floor_char_boundary(text, target_bytes.min(text.len()));
    if end == 0 {
        return 0;
    }

    // For standalone calls without pre-indexed fences, maintain parity across fixed-point
    // iterations so multi-step snaps never re-scan `[0..line_start]` from byte 0.
    let mut local_fence_state: Option<(usize, bool)> = None;

    // Iterate to a fixed point (bounded to a few iterations) in case multiple
    // incomplete tokens stack (e.g., partial link followed by trailing `*`).
    for _ in 0..8 {
        let next = snap_once(text, end, fence_line_ends, &mut local_fence_state);
        if next >= end {
            break;
        }
        end = floor_char_boundary(text, next);
        if end == 0 {
            break;
        }
    }
    end
}

#[inline]
fn floor_char_boundary(text: &str, mut idx: usize) -> usize {
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[inline]
fn is_fence_line_bytes(line: &[u8]) -> bool {
    let mut sp = 0usize;
    while sp < line.len() && sp < 4 && line[sp] == b' ' {
        sp += 1;
    }
    sp <= 3 && line.len() >= sp + 3 && &line[sp..sp + 3] == b"```"
}

#[inline]
fn might_snap_current_line(current_line: &str) -> bool {
    if current_line.is_empty() {
        return false;
    }
    let bytes = current_line.as_bytes();
    let last = bytes[bytes.len() - 1];
    if matches!(last, b'`' | b'*' | b'\\') {
        return true;
    }
    let mut sp = 0usize;
    while sp < bytes.len() && sp < 4 && bytes[sp] == b' ' {
        sp += 1;
    }
    if sp <= 3 && sp < bytes.len() && bytes[sp] == b'`' {
        return true;
    }
    bytes.windows(2).any(|w| w == b"](")
}

fn snap_once(
    text: &str,
    end: usize,
    fence_line_ends: Option<&[usize]>,
    local_fence_state: &mut Option<(usize, bool)>,
) -> usize {
    let prefix = &text[..end];
    let line_start = prefix.rfind('\n').map_or(0, |pos| pos + 1);
    let current_line = &prefix[line_start..];

    // Fast O(line_len) check: plain lines never snap regardless of fence state.
    if !might_snap_current_line(current_line) {
        return end;
    }

    let in_fenced_code = if let Some(ends) = fence_line_ends {
        // O(log F) binary search over pre-indexed fence-line end offsets.
        ends.partition_point(|&e| e <= line_start) % 2 == 1
    } else {
        match *local_fence_state {
            Some((prev_line_start, prev_in_fence)) if prev_line_start == line_start => {
                prev_in_fence
            }
            Some((prev_line_start, prev_in_fence)) if line_start < prev_line_start => {
                let delta_parity = count_fence_lines_in_slice(&prefix[line_start..prev_line_start])
                    % 2
                    == 1;
                let now = prev_in_fence ^ delta_parity;
                *local_fence_state = Some((line_start, now));
                now
            }
            _ => {
                let now = count_fence_lines_in_slice(&prefix[..line_start]) % 2 == 1;
                *local_fence_state = Some((line_start, now));
                now
            }
        }
    };

    if in_fenced_code {
        // Inside a fenced code block, only guard against a partial 1- or 2-backtick
        // closing fence line (`^ {0,3}`{1,2}$`) so it doesn't flash before the 3rd backtick.
        let trimmed = current_line.trim_start_matches(' ');
        let leading_spaces = current_line.len() - trimmed.len();
        if leading_spaces <= 3
            && !trimmed.is_empty()
            && trimmed.len() < 3
            && trimmed.bytes().all(|b| b == b'`')
        {
            return line_start;
        }
        return end;
    }

    // 1. Incomplete fenced code opener line (`^ {0,3}```...` without trailing newline yet).
    let trimmed_line = current_line.trim_start_matches(' ');
    let leading_spaces = current_line.len() - trimmed_line.len();
    if leading_spaces <= 3
        && (trimmed_line.starts_with("```")
            || (!trimmed_line.is_empty()
                && trimmed_line.len() < 3
                && trimmed_line.bytes().all(|b| b == b'`')))
    {
        return line_start;
    }

    // 2. Partial Markdown link / image `[label](url` or `![alt](url` lacking closing `)`.
    if let Some(link_cut) = find_unclosed_link_start(current_line) {
        return line_start + link_cut;
    }

    // 3. Trailing unclosed backtick run (`` ` `` / `` `` ``).
    if current_line.ends_with('`') {
        let run_start = trim_trailing_byte(current_line, b'`');
        let run_len = current_line.len() - run_start;
        let open_ticks = open_backtick_run_len(&current_line[..run_start]);
        if open_ticks == 0 || run_len < open_ticks {
            return line_start + run_start;
        }
    }

    // 4. Trailing unclosed `*` / `**` / `***` emphasis opener or partial closer.
    if current_line.ends_with('*') {
        let run_start = trim_trailing_byte(current_line, b'*');
        let run_len = current_line.len() - run_start;
        if run_len <= 3 {
            let open_stars = open_star_count(&current_line[..run_start]);
            if open_stars == 0 || run_len < open_stars {
                return line_start + run_start;
            }
        }
    }

    // 5. Lone trailing backslash escape (`\` without escaped character yet).
    if current_line.ends_with('\\') {
        let slash_start = trim_trailing_byte(current_line, b'\\');
        if (current_line.len() - slash_start) % 2 == 1 {
            return line_start + slash_start;
        }
    }

    end
}

fn count_fence_lines_in_slice(slice: &str) -> usize {
    let bytes = slice.as_bytes();
    let mut count = 0usize;
    let mut start = 0usize;
    while start < bytes.len() {
        let nl = bytes[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |off| start + off);
        if is_fence_line_bytes(&bytes[start..nl]) {
            count += 1;
        }
        start = nl.saturating_add(1);
    }
    count
}

fn find_unclosed_link_start(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = bytes.len();
    while i >= 2 {
        i -= 1;
        if bytes[i] == b'(' && i > 0 && bytes[i - 1] == b']' {
            // If there is a closing `)` after `](`, this link is complete.
            if line[i + 1..].contains(')') {
                return None;
            }
            // Walk back from `]` to find matching `[` (not preceded by `\`).
            let bracket_open = line[..i - 1].rfind('[')?;
            if bracket_open > 0 && bytes[bracket_open - 1] == b'!' {
                return Some(bracket_open - 1);
            }
            return Some(bracket_open);
        }
    }
    None
}

fn trim_trailing_byte(s: &str, needle: u8) -> usize {
    let bytes = s.as_bytes();
    let mut idx = bytes.len();
    while idx > 0 && bytes[idx - 1] == needle {
        idx -= 1;
    }
    idx
}

fn open_backtick_run_len(line_before: &str) -> usize {
    let bytes = line_before.as_bytes();
    let mut open: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let len = i - start;
            if open == 0 {
                open = len;
            } else if open == len {
                open = 0;
            }
        } else {
            i += 1;
        }
    }
    open
}

fn open_star_count(line_before: &str) -> usize {
    let bytes = line_before.as_bytes();
    let mut open: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'*' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'*' {
                i += 1;
            }
            let run = i - start;
            if run <= 3 {
                if open == 0 {
                    open = run;
                } else if run >= open {
                    open = run - open;
                } else {
                    open -= run;
                }
            }
        } else {
            i += 1;
        }
    }
    open
}

/// EMA leaky-bucket text reveal smoother calibrated to display refresh and
/// inter-batch arrival latency, with 80 ms linear end-drain and replay prevention.
#[derive(Debug, Clone)]
pub struct LineReveal {
    config: LineRevealConfig,
    active_message_id: Option<String>,
    full_text: String,
    /// Sorted byte offsets immediately after `\n` for each completed Markdown fence line.
    /// Maintained incrementally in amortized `O(1)` per byte to give `O(log F)` fence checks.
    fence_line_ends: Vec<usize>,
    /// Byte offset up to the start of the trailing incomplete line already scanned.
    scanned_up_to: usize,
    revealed_bytes: f32,
    ema_batch_dt_ms: f32,
    time_since_last_batch_ms: f32,
    finished: bool,
    drain_remaining_ms: f32,
    seen_message_ids: HashSet<String>,
}

impl Default for LineReveal {
    fn default() -> Self {
        Self::new(LineRevealConfig::default())
    }
}

impl LineReveal {
    /// Creates a new [`LineReveal`] smoother with normalized `config`.
    pub fn new(config: LineRevealConfig) -> Self {
        let normalized = LineRevealConfig::new(
            config.refresh_hz,
            config.end_drain_ms,
            config.reduced_motion,
        );
        Self {
            config: normalized,
            active_message_id: None,
            full_text: String::new(),
            fence_line_ends: Vec::new(),
            scanned_up_to: 0,
            revealed_bytes: 0.0,
            ema_batch_dt_ms: 60.0,
            time_since_last_batch_ms: 0.0,
            finished: false,
            drain_remaining_ms: 0.0,
            seen_message_ids: HashSet::new(),
        }
    }

    /// Returns the active normalized configuration.
    #[inline]
    pub const fn config(&self) -> &LineRevealConfig {
        &self.config
    }

    /// Updates configuration; enabling `reduced_motion` flushes buffered text immediately.
    pub fn set_config(&mut self, config: LineRevealConfig) {
        self.config = LineRevealConfig::new(
            config.refresh_hz,
            config.end_drain_ms,
            config.reduced_motion,
        );
        if self.config.reduced_motion {
            self.revealed_bytes = self.full_text.len() as f32;
            self.drain_remaining_ms = 0.0;
        }
    }

    /// Returns the current EMA inter-batch latency estimate in milliseconds.
    #[inline]
    pub const fn ema_batch_dt_ms(&self) -> f32 {
        self.ema_batch_dt_ms
    }

    /// Returns `true` if `message_id` was previously recorded as completed/seen.
    pub fn has_seen(&self, message_id: &str) -> bool {
        self.seen_message_ids.contains(message_id)
    }

    /// Explicitly marks `message_id` as already seen so switching back does not replay it.
    pub fn mark_seen(&mut self, message_id: impl Into<String>) {
        self.seen_message_ids.insert(message_id.into());
    }

    /// Binds the smoother to a message. Completed or previously seen messages
    /// reveal immediately without replaying from byte `0`.
    pub fn start_message(
        &mut self,
        message_id: impl Into<String>,
        initial_text: &str,
        already_complete: bool,
    ) {
        let id = message_id.into();
        let skip_animation =
            already_complete || self.seen_message_ids.contains(&id) || self.config.reduced_motion;
        if already_complete {
            self.seen_message_ids.insert(id.clone());
        }
        self.active_message_id = Some(id);
        self.full_text.clear();
        self.full_text.push_str(initial_text);
        self.fence_line_ends.clear();
        self.scanned_up_to = 0;
        self.index_new_fence_lines();
        self.time_since_last_batch_ms = 0.0;
        self.finished = already_complete;
        self.drain_remaining_ms = 0.0;
        self.revealed_bytes = if skip_animation {
            self.full_text.len() as f32
        } else {
            0.0
        };
    }

    /// Appends a streamed text delta and updates the EMA batch arrival cadence.
    pub fn push_delta(&mut self, delta: &str, observed_batch_dt_ms: Option<f32>) {
        if delta.is_empty() {
            return;
        }
        self.full_text.push_str(delta);
        self.index_new_fence_lines();
        let raw_dt = observed_batch_dt_ms.unwrap_or(self.time_since_last_batch_ms);
        if raw_dt.is_finite() && raw_dt > 0.0 {
            let clamped = raw_dt.clamp(8.0, 500.0);
            self.ema_batch_dt_ms = 0.75 * self.ema_batch_dt_ms + 0.25 * clamped;
        }
        self.time_since_last_batch_ms = 0.0;

        if self.config.reduced_motion {
            self.revealed_bytes = self.full_text.len() as f32;
        }
    }

    fn index_new_fence_lines(&mut self) {
        let bytes = self.full_text.as_bytes();
        let mut line_start = self.scanned_up_to;
        while line_start < bytes.len() {
            let Some(rel_nl) = bytes[line_start..].iter().position(|&b| b == b'\n') else {
                break;
            };
            let nl_pos = line_start + rel_nl;
            if is_fence_line_bytes(&bytes[line_start..nl_pos]) {
                self.fence_line_ends.push(nl_pos + 1);
            }
            line_start = nl_pos + 1;
        }
        self.scanned_up_to = line_start;
    }

    /// Signals that the stream has finished, arming linear drain over `end_drain_ms`
    /// (default `80 ms`) and recording the message ID in `seen_message_ids`.
    pub fn finish(&mut self) {
        self.finished = true;
        if let Some(id) = &self.active_message_id {
            self.seen_message_ids.insert(id.clone());
        }
        if self.config.reduced_motion || self.config.end_drain_ms <= 0.0 {
            self.revealed_bytes = self.full_text.len() as f32;
            self.drain_remaining_ms = 0.0;
        } else if (self.revealed_bytes as usize) < self.full_text.len() {
            self.drain_remaining_ms = self.config.end_drain_ms;
        }
    }

    /// Advances the reveal cursor by `dt_ms` milliseconds and returns the safe visible slice.
    pub fn tick(&mut self, dt_ms: f32) -> &str {
        let dt = if dt_ms.is_finite() {
            dt_ms.max(0.0)
        } else {
            0.0
        };
        self.time_since_last_batch_ms += dt;

        let total = self.full_text.len() as f32;
        if self.config.reduced_motion {
            self.revealed_bytes = total;
            self.drain_remaining_ms = 0.0;
            return &self.full_text;
        }

        if self.finished {
            if self.drain_remaining_ms > 0.0 && self.revealed_bytes < total {
                let step = dt.min(self.drain_remaining_ms);
                let remaining = (total - self.revealed_bytes).max(0.0);
                let rate = remaining / self.drain_remaining_ms;
                self.revealed_bytes = (self.revealed_bytes + rate * step).min(total);
                self.drain_remaining_ms = (self.drain_remaining_ms - step).max(0.0);
                if self.drain_remaining_ms <= 1e-4 {
                    self.revealed_bytes = total;
                    self.drain_remaining_ms = 0.0;
                }
            } else {
                self.revealed_bytes = total;
                self.drain_remaining_ms = 0.0;
            }
        } else {
            let backlog = (total - self.revealed_bytes).max(0.0);
            if backlog > 0.0 && dt > 0.0 {
                let frame_ms = 1000.0 / self.config.clamped_refresh_hz();
                let horizon_ms = self.ema_batch_dt_ms.max(frame_ms);
                let bytes_per_ms = (backlog / horizon_ms).max(0.04);
                self.revealed_bytes = (self.revealed_bytes + bytes_per_ms * dt).min(total);
            }
        }

        self.visible_text()
    }

    /// Returns the currently visible slice (Markdown/UTF-8 snapped while streaming;
    /// full buffer verbatim once finished & drained or when `reduced_motion == true`).
    pub fn visible_text(&self) -> &str {
        if self.config.reduced_motion
            || (self.finished && self.drain_remaining_ms <= 1e-4)
        {
            return &self.full_text;
        }
        let target = (self.revealed_bytes.floor() as usize).min(self.full_text.len());
        let snapped = snap_stream_slice_with_fences(
            &self.full_text,
            target,
            Some(&self.fence_line_ends),
        );
        &self.full_text[..snapped]
    }

    /// Returns the full buffered text received so far.
    #[inline]
    pub fn full_text(&self) -> &str {
        &self.full_text
    }

    /// Returns `true` when additional animation frames are needed to finish revealing.
    #[inline]
    pub fn needs_animation_frame(&self) -> bool {
        if self.config.reduced_motion {
            return false;
        }
        (self.revealed_bytes as usize) < self.full_text.len()
            || (self.finished && self.drain_remaining_ms > 1e-4)
    }
}
