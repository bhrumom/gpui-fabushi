//! Six-Clock CUA latency waterfall telemetry (`CuaSixClocks`, `CuaClockTracker`,
//! `CuaClockHistory`) and incremental streaming line-command parser (`StreamingLineParser`)
//! with automatic `Norm1000` -> frame-pixel coordinate normalization.

use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use super::instant_commands::{normalize_instant_key, parse_key_combo, quote_command_arg};

pub const DEFAULT_CLOCK_HISTORY_CAP: usize = 256;
pub const NORM1000_GRID_SIZE: i32 = 1_000;
pub const MAX_LINE_WAIT_MS: u32 = 10_000;
pub const MAX_LINE_TYPE_CHARS: usize = 2_000;
pub const MAX_LINE_SHORT_TEXT_CHARS: usize = 200;
pub const MAX_LINE_LABEL_CHARS: usize = 120;
pub const MIN_LINE_COPY_PX: i32 = 8;
pub const MAX_LINE_ELEMENT_ID: u32 = 100_000;

/// Derived Six-Clock waterfall report for a single Computer-Use command (milliseconds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CuaSixClocks {
    pub cmd_id: String,
    pub turn: u32,
    pub index: u32,
    pub command: String,
    pub observation_ms: Option<f64>,
    pub transport_ms: Option<f64>,
    pub inference_ms: Option<f64>,
    pub line_ms: Option<f64>,
    pub dispatch_ms: Option<f64>,
    pub app_response_ms: Option<f64>,
    pub feedback_ms: Option<f64>,
    pub confirm_wait_ms: Option<f64>,
    pub total_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn delta_ms(start: Option<f64>, end: Option<f64>) -> Option<f64> {
    let (a, b) = (start?, end?);
    (a.is_finite() && b.is_finite()).then(|| ((b - a) * 10.0).round() / 10.0)
}

/// Raw monotonic millisecond timestamps recorded across one command's lifecycle.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CuaClockSample {
    pub cmd_id: String,
    pub turn: u32,
    pub index: u32,
    pub command: String,
    pub frame_seq: u64,
    pub frame_captured_ms: Option<f64>,
    pub frame_verified_ms: Option<f64>,
    pub request_sent_ms: Option<f64>,
    pub headers_received_ms: Option<f64>,
    pub line_start_ms: Option<f64>,
    pub line_done_ms: Option<f64>,
    pub dispatched_ms: Option<f64>,
    pub confirm_wait_ms: Option<f64>,
    pub app_response_ms: Option<f64>,
    pub app_frame_seq: Option<u64>,
    pub feedback_sent_ms: Option<f64>,
    pub verdict: Option<String>,
    pub error: Option<String>,
}

impl CuaClockSample {
    /// Effective observation timestamp `max(frame_captured_ms, frame_verified_ms)` so change-gate
    /// hold intervals are not miscounted as stale observation latency.
    pub fn effective_obs_ms(&self) -> Option<f64> {
        match (self.frame_captured_ms, self.frame_verified_ms) {
            (Some(c), Some(v)) => Some(c.max(v)),
            (c, v) => c.or(v),
        }
    }

    pub fn clocks(&self) -> CuaSixClocks {
        let obs_t = self.effective_obs_ms();
        let headers_or_req = self.headers_received_ms.or(self.request_sent_ms);
        CuaSixClocks {
            cmd_id: self.cmd_id.clone(),
            turn: self.turn,
            index: self.index,
            command: self.command.clone(),
            observation_ms: delta_ms(obs_t, self.request_sent_ms),
            transport_ms: delta_ms(self.request_sent_ms, self.headers_received_ms),
            inference_ms: delta_ms(headers_or_req, self.line_start_ms),
            line_ms: delta_ms(self.line_start_ms, self.line_done_ms),
            dispatch_ms: delta_ms(self.line_done_ms, self.dispatched_ms),
            app_response_ms: delta_ms(self.dispatched_ms, self.app_response_ms),
            feedback_ms: delta_ms(self.app_response_ms, self.feedback_sent_ms),
            confirm_wait_ms: self
                .confirm_wait_ms
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| (v * 10.0).round() / 10.0),
            total_ms: delta_ms(obs_t, self.dispatched_ms),
            verdict: self.verdict.clone(),
            error: self.error.clone(),
        }
    }
}

/// Summary medians computed over a [`CuaClockHistory`] ring.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CuaClockSummary {
    pub count: usize,
    pub median_observation_ms: Option<f64>,
    pub median_inference_ms: Option<f64>,
    pub median_dispatch_ms: Option<f64>,
    pub median_app_response_ms: Option<f64>,
    pub median_total_ms: Option<f64>,
}

fn median_of(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let mut vals: Vec<f64> = values.flatten().filter(|v| v.is_finite()).collect();
    if vals.is_empty() { return None; }
    vals.sort_by(f64::total_cmp);
    let m = vals.len() / 2;
    Some(if vals.len() % 2 == 1 { vals[m] } else { (((vals[m - 1] + vals[m]) / 2.0) * 10.0).round() / 10.0 })
}

/// Bounded ring buffer of [`CuaSixClocks`] reports for Desktop waterfall rendering.
#[derive(Debug, Clone)]
pub struct CuaClockHistory {
    capacity: usize,
    entries: VecDeque<CuaSixClocks>,
}

impl Default for CuaClockHistory {
    fn default() -> Self { Self::new(DEFAULT_CLOCK_HISTORY_CAP) }
}

impl CuaClockHistory {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.clamp(1, 4096);
        Self { capacity: cap, entries: VecDeque::with_capacity(cap.min(256)) }
    }

    pub fn upsert(&mut self, report: CuaSixClocks) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.cmd_id == report.cmd_id) {
            *existing = report;
            return;
        }
        if self.entries.len() >= self.capacity { self.entries.pop_front(); }
        self.entries.push_back(report);
    }

    pub fn len(&self) -> usize { self.entries.len() }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    pub fn recent(&self, limit: usize) -> Vec<CuaSixClocks> {
        let skip = self.entries.len().saturating_sub(limit);
        self.entries.iter().skip(skip).cloned().collect()
    }

    pub fn summary(&self) -> CuaClockSummary {
        CuaClockSummary {
            count: self.entries.len(),
            median_observation_ms: median_of(self.entries.iter().map(|e| e.observation_ms)),
            median_inference_ms: median_of(self.entries.iter().map(|e| e.inference_ms)),
            median_dispatch_ms: median_of(self.entries.iter().map(|e| e.dispatch_ms)),
            median_app_response_ms: median_of(self.entries.iter().map(|e| e.app_response_ms)),
            median_total_ms: median_of(self.entries.iter().map(|e| e.total_ms)),
        }
    }
}

/// Session-scoped Six-Clock tracker correlating commands, late app reactions, and feedback turns.
#[derive(Debug, Default)]
pub struct CuaClockTracker {
    samples: Vec<CuaClockSample>,
    history: CuaClockHistory,
}

impl CuaClockTracker {
    pub fn new(history_cap: usize) -> Self {
        Self { samples: Vec::new(), history: CuaClockHistory::new(history_cap) }
    }

    pub fn record_sample(&mut self, sample: CuaClockSample) -> CuaSixClocks {
        let report = sample.clocks();
        self.samples.push(sample);
        self.history.upsert(report.clone());
        report
    }

    pub fn mark_dispatched(
        &mut self, cmd_id: &str, dispatched_ms: f64, confirm_wait_ms: Option<f64>,
        verdict: Option<String>, error: Option<String>,
    ) -> Option<CuaSixClocks> {
        let s = self.samples.iter_mut().find(|s| s.cmd_id == cmd_id)?;
        s.dispatched_ms = Some(dispatched_ms);
        s.confirm_wait_ms = confirm_wait_ms;
        s.verdict = verdict;
        s.error = error;
        let report = s.clocks();
        self.history.upsert(report.clone());
        Some(report)
    }

    pub fn mark_app_response(&mut self, cmd_id: &str, app_frame_seq: u64, app_response_ms: f64) -> Option<CuaSixClocks> {
        let s = self.samples.iter_mut().find(|s| s.cmd_id == cmd_id)?;
        if s.app_response_ms.is_none() {
            s.app_response_ms = Some(app_response_ms);
            s.app_frame_seq = Some(app_frame_seq);
        }
        let report = s.clocks();
        self.history.upsert(report.clone());
        Some(report)
    }

    /// Backfills `feedback_ms` on commands whose `app_frame_seq <= included_frame_seq`.
    pub fn mark_feedback_sent(&mut self, request_sent_ms: f64, included_frame_seq: u64) -> Vec<CuaSixClocks> {
        let mut updated = Vec::new();
        for s in &mut self.samples {
            if s.app_response_ms.is_some()
                && s.feedback_sent_ms.is_none()
                && s.app_frame_seq.is_some_and(|seq| seq <= included_frame_seq)
            {
                s.feedback_sent_ms = Some(request_sent_ms);
                let report = s.clocks();
                self.history.upsert(report.clone());
                updated.push(report);
            }
        }
        updated
    }

    pub fn history(&self) -> &CuaClockHistory { &self.history }

    pub fn format_waterfall_table(&self) -> String {
        let head = format!(
            "{:>5}  {:<30} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6}",
            "#", "command", "obs", "net", "inf", "line", "disp", "app", "fb", "total"
        );
        let mut rows = vec![head.clone(), "-".repeat(head.len())];
        let cell = |v: Option<f64>| v.map_or_else(|| "-".to_string(), |n| format!("{n:.0}"));
        for c in self.samples.iter().map(CuaClockSample::clocks) {
            let cmd = if c.command.chars().count() <= 30 {
                c.command
            } else {
                format!("{}...", c.command.chars().take(27).collect::<String>())
            };
            rows.push(format!(
                "{:>2}.{:<2}  {:<30} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6} {:>6}",
                c.turn, c.index, cmd, cell(c.observation_ms), cell(c.transport_ms),
                cell(c.inference_ms), cell(c.line_ms), cell(c.dispatch_ms),
                cell(c.app_response_ms), cell(c.feedback_ms), cell(c.total_ms),
            ));
        }
        rows.join("\n")
    }
}

/// Coordinate space in which a model emits pointer coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CoordSpace {
    #[default]
    Pixels,
    Norm1000,
}

/// Converts a `0..=999` grid coordinate to `[0, size - 1]` frame pixels.
pub fn grid_to_px(value: i32, size: u32) -> i32 {
    if size == 0 { return 0; }
    let px = ((value.clamp(0, NORM1000_GRID_SIZE - 1) as f64) / (NORM1000_GRID_SIZE as f64) * (size as f64)).floor() as i32;
    px.clamp(0, (size as i32) - 1)
}

/// Converts a `0..=1000` grid length (width/height) to frame pixels (at least 1).
pub fn grid_len_to_px(value: i32, size: u32) -> i32 {
    if size == 0 { return 1; }
    (((value.clamp(0, NORM1000_GRID_SIZE) as f64) / (NORM1000_GRID_SIZE as f64)) * (size as f64)).round().max(1.0) as i32
}

/// Structured command variant produced by [`StreamingLineParser`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LineCommandKind {
    Move { x: i32, y: i32 },
    Click { x: i32, y: i32, button: String, count: u8 },
    DoubleClick { x: i32, y: i32 },
    Drag { x1: i32, y1: i32, x2: i32, y2: i32 },
    Scroll { x: i32, y: i32, dx: i32, dy: i32 },
    Type { text: String },
    Press { keys: Vec<String> },
    HoldKey { key: String },
    ReleaseKey { key: String },
    HoldMouse { button: String },
    ReleaseMouse,
    ElementPress { element_id: u32 },
    ElementType { element_id: u32, text: String },
    ElementFocus { element_id: u32 },
    ElementPoint { element_id: u32, label: String },
    PointAt { x: i32, y: i32, label: String },
    PointInstruction { instruction: String },
    Open { target: String },
    CopyRegion { x: i32, y: i32, w: i32, h: i32 },
    Inspect { x: i32, y: i32, w: i32, h: i32 },
    Wait { ms: u32 },
    Say { text: String },
    Note { text: String },
    TaskAdd { text: String },
    TaskActivate { task_id: u64 },
    TaskDone { task_id: u64 },
    Done { summary: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedLineCommand {
    pub index: usize,
    pub verb: String,
    pub kind: LineCommandKind,
    /// Canonical line in frame-pixel space (safety gate, logs, OS executors).
    pub canonical_line: String,
    /// Original cleaned line in the model's native space (`Norm1000` preserved for feedback).
    pub source_line: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedLine {
    pub index: usize,
    pub raw: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LineParseEvent {
    Command(ParsedLineCommand),
    Rejected(RejectedLine),
}

fn clean_raw_line(line: &str) -> String {
    let mut s = line.replace(['“', '”', '„'], "\"").replace(['‘', '’'], "'").trim().to_string();
    loop {
        let before = s.len();
        if let Some(r) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* "))
            .or_else(|| s.strip_prefix("• ")).or_else(|| s.strip_prefix("> "))
        {
            s = r.trim_start().to_string();
        } else if let Some(r) = s.strip_prefix('`') {
            s = r.to_string();
        } else {
            let d = s.bytes().take_while(u8::is_ascii_digit).count();
            if d > 0 && d + 1 < s.len() && matches!(s.as_bytes()[d], b'.' | b')') && s.as_bytes()[d + 1].is_ascii_whitespace() {
                s = s[d + 2..].trim_start().to_string();
            }
        }
        if s.len() == before { break; }
    }
    s = s.trim_end_matches('`').trim().to_string();
    let no_semi = s.trim_end_matches(';').trim();
    if let Some(open) = no_semi.find('(') {
        if open > 0 && no_semi.ends_with(')') && no_semi[..open].chars().all(|c| c.is_ascii_alphabetic() || c == '_') {
            return format!("{} {}", &no_semi[..open], &no_semi[open + 1..no_semi.len() - 1]);
        }
    }
    s
}

fn is_quoted_pair(s: &str) -> bool {
    s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
}

/// Unquotes a double/single quoted string or returns raw text; returns `Err` on unterminated quote.
fn parse_quoted_or_raw(text: &str) -> Result<String, &'static str> {
    let s = text.trim();
    let Some(q) = s.chars().next().filter(|&c| c == '"' || c == '\'') else {
        return Ok(s.to_string());
    };
    let mut out = String::with_capacity(s.len());
    let mut it = s[1..].chars();
    let mut closed = false;
    while let Some(ch) = it.next() {
        if ch == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some('\\') => out.push('\\'),
                Some(o) => { out.push('\\'); out.push(o); }
                None => out.push('\\'),
            }
        } else if ch == q {
            closed = it.as_str().trim().is_empty();
            break;
        } else {
            out.push(ch);
        }
    }
    if closed { Ok(out) } else { Err("unterminated quoted string") }
}

fn parse_optional_label(tail: &str) -> Option<String> {
    let s = tail.trim().strip_prefix(':').map_or(tail.trim(), str::trim);
    if s.is_empty() { return Some(String::new()); }
    if !is_quoted_pair(s) { return None; }
    let collapsed = parse_quoted_or_raw(s).ok()?.split_whitespace().collect::<Vec<_>>().join(" ");
    (collapsed.chars().count() <= MAX_LINE_LABEL_CHARS && !collapsed.chars().any(char::is_control)).then_some(collapsed)
}

fn parse_one_num(tok: &str) -> Option<i32> {
    let v: f64 = tok.parse().ok()?;
    (v.is_finite() && v >= (i32::MIN as f64) && v <= (i32::MAX as f64)).then(|| v.round() as i32)
}

fn parse_nums(tokens: &[&str], count: usize) -> Option<Vec<i32>> {
    (tokens.len() >= count).then(|| tokens[..count].iter().map(|&t| parse_one_num(t)).collect())?
}

fn take_two_nums_and_tail(rest: &str) -> Option<(i32, i32, &str)> {
    fn skip(s: &str) -> &str {
        s.trim_start_matches(|c: char| c.is_whitespace() || c == ',')
    }
    fn take(s: &str) -> (&str, &str) {
        let s = skip(s);
        let end = s.find(|c: char| c.is_whitespace() || c == ',').unwrap_or(s.len());
        (&s[..end], &s[end..])
    }
    let (t1, r1) = take(rest);
    let (t2, r2) = take(r1);
    Some((parse_one_num(t1)?, parse_one_num(t2)?, skip(r2)))
}

fn format_canonical(kind: &LineCommandKind) -> String {
    match kind {
        LineCommandKind::Move { x, y } => format!("move {x} {y}"),
        LineCommandKind::Click { x, y, button, count } if *count > 1 => format!("click {x} {y} {button} x{count}"),
        LineCommandKind::Click { x, y, button, .. } if button != "left" => format!("click {x} {y} {button}"),
        LineCommandKind::Click { x, y, .. } => format!("click {x} {y}"),
        LineCommandKind::DoubleClick { x, y } => format!("double {x} {y}"),
        LineCommandKind::Drag { x1, y1, x2, y2 } => format!("drag {x1} {y1} {x2} {y2}"),
        LineCommandKind::Scroll { x, y, dx, dy } => format!("scroll {x} {y} {dx} {dy}"),
        LineCommandKind::Type { text } => format!("type {}", quote_command_arg(text)),
        LineCommandKind::Press { keys } => format!("press {}", keys.join("+")),
        LineCommandKind::HoldKey { key } => format!("hold {key}"),
        LineCommandKind::ReleaseKey { key } => format!("release {key}"),
        LineCommandKind::HoldMouse { button } => format!("hold mouse {button}"),
        LineCommandKind::ReleaseMouse => "release mouse".into(),
        LineCommandKind::ElementPress { element_id } => format!("press #{element_id}"),
        LineCommandKind::ElementType { element_id, text } => format!("type #{element_id} {}", quote_command_arg(text)),
        LineCommandKind::ElementFocus { element_id } => format!("focus #{element_id}"),
        LineCommandKind::ElementPoint { element_id, label } if label.is_empty() => format!("point #{element_id}"),
        LineCommandKind::ElementPoint { element_id, label } => format!("point #{element_id} {}", quote_command_arg(label)),
        LineCommandKind::PointAt { x, y, label } if label.is_empty() => format!("point {x} {y}"),
        LineCommandKind::PointAt { x, y, label } => format!("point {x} {y} {}", quote_command_arg(label)),
        LineCommandKind::PointInstruction { instruction } => format!("point {}", quote_command_arg(instruction)),
        LineCommandKind::Open { target } => format!("open {}", quote_command_arg(target)),
        LineCommandKind::CopyRegion { x, y, w, h } => format!("copy {x} {y} {w} {h}"),
        LineCommandKind::Inspect { x, y, w, h } => format!("inspect {x} {y} {w} {h}"),
        LineCommandKind::Wait { ms } => format!("wait {ms}"),
        LineCommandKind::Say { text } => format!("say {}", quote_command_arg(text)),
        LineCommandKind::Note { text } => format!("note {}", quote_command_arg(text)),
        LineCommandKind::TaskAdd { text } => format!("task add {}", quote_command_arg(text)),
        LineCommandKind::TaskActivate { task_id } => format!("task activate {task_id}"),
        LineCommandKind::TaskDone { task_id } => format!("task done {task_id}"),
        LineCommandKind::Done { summary } => format!("done {}", quote_command_arg(summary)),
    }
}

/// Converts a command written in [`CoordSpace::Norm1000`] to frame pixels, preserving `source_line`.
pub fn grid_to_frame(mut cmd: ParsedLineCommand, w: u32, h: u32) -> ParsedLineCommand {
    cmd.kind = match cmd.kind {
        LineCommandKind::Move { x, y } => LineCommandKind::Move { x: grid_to_px(x, w), y: grid_to_px(y, h) },
        LineCommandKind::Click { x, y, button, count } => LineCommandKind::Click { x: grid_to_px(x, w), y: grid_to_px(y, h), button, count },
        LineCommandKind::DoubleClick { x, y } => LineCommandKind::DoubleClick { x: grid_to_px(x, w), y: grid_to_px(y, h) },
        LineCommandKind::Drag { x1, y1, x2, y2 } => LineCommandKind::Drag { x1: grid_to_px(x1, w), y1: grid_to_px(y1, h), x2: grid_to_px(x2, w), y2: grid_to_px(y2, h) },
        LineCommandKind::Scroll { x, y, dx, dy } => LineCommandKind::Scroll { x: grid_to_px(x, w), y: grid_to_px(y, h), dx, dy },
        LineCommandKind::PointAt { x, y, label } => LineCommandKind::PointAt { x: grid_to_px(x, w), y: grid_to_px(y, h), label },
        LineCommandKind::CopyRegion { x, y, w: rw, h: rh } => LineCommandKind::CopyRegion { x: grid_to_px(x, w), y: grid_to_px(y, h), w: grid_len_to_px(rw, w), h: grid_len_to_px(rh, h) },
        LineCommandKind::Inspect { x, y, w: rw, h: rh } => LineCommandKind::Inspect { x: grid_to_px(x, w), y: grid_to_px(y, h), w: grid_len_to_px(rw, w), h: grid_len_to_px(rh, h) },
        other => other,
    };
    cmd.canonical_line = format_canonical(&cmd.kind);
    cmd
}

/// Incremental streaming parser converting newline-delimited LLM output into validated commands.
#[derive(Debug, Clone)]
pub struct StreamingLineParser {
    frame_width: Option<u32>,
    frame_height: Option<u32>,
    coord_space: CoordSpace,
    valid_element_ids: Option<BTreeSet<u32>>,
    buffer: String,
    count: usize,
    prose: Vec<String>,
}

impl StreamingLineParser {
    pub fn new(
        frame_width: Option<u32>, frame_height: Option<u32>, coord_space: CoordSpace,
        valid_element_ids: Option<BTreeSet<u32>>,
    ) -> Result<Self, String> {
        if coord_space == CoordSpace::Norm1000 && (frame_width.unwrap_or(0) == 0 || frame_height.unwrap_or(0) == 0) {
            return Err("Norm1000 coordinate space requires positive frame width and height".into());
        }
        Ok(Self {
            frame_width, frame_height, coord_space, valid_element_ids,
            buffer: String::new(), count: 0, prose: Vec::new(),
        })
    }

    pub fn prose(&self) -> &[String] { &self.prose }

    pub fn feed(&mut self, chunk: &str) -> Vec<LineParseEvent> {
        self.buffer.push_str(chunk);
        let mut events = Vec::new();
        while let Some(nl) = self.buffer.find('\n') {
            let line = self.buffer[..nl].to_string();
            self.buffer.drain(..=nl);
            if let Some(ev) = self.process_line(&line) { events.push(ev); }
        }
        events
    }

    pub fn flush(&mut self) -> Vec<LineParseEvent> {
        let trailing = std::mem::take(&mut self.buffer);
        if trailing.trim().is_empty() { return Vec::new(); }
        self.process_line(&trailing).into_iter().collect()
    }

    fn process_line(&mut self, raw_line: &str) -> Option<LineParseEvent> {
        let stripped = raw_line.trim();
        let mut effective = raw_line;
        if let Some(after) = stripped.strip_prefix("```") {
            let rest = after.trim_start_matches('`').trim();
            let lang_tag = !rest.is_empty()
                && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && Self::canonical_verb(&rest.to_ascii_lowercase()).is_none();
            if rest.is_empty() || lang_tag { return None; }
            effective = rest;
        }
        let (bw, bh) = if self.coord_space == CoordSpace::Norm1000 {
            (Some((NORM1000_GRID_SIZE + 1) as u32), Some((NORM1000_GRID_SIZE + 1) as u32))
        } else {
            (self.frame_width, self.frame_height)
        };
        match self.parse_single_line(effective, bw, bh) {
            None => {
                if !stripped.is_empty() { self.prose.push(stripped.to_string()); }
                None
            }
            Some(LineParseEvent::Command(cmd)) => {
                self.count += 1;
                let out = if self.coord_space == CoordSpace::Norm1000 {
                    grid_to_frame(cmd, self.frame_width.unwrap_or(1), self.frame_height.unwrap_or(1))
                } else { cmd };
                Some(LineParseEvent::Command(out))
            }
            Some(LineParseEvent::Rejected(rej)) => { self.count += 1; Some(LineParseEvent::Rejected(rej)) }
        }
    }

    fn canonical_verb(v: &str) -> Option<&'static str> {
        const DIRECT: &[&str] = &[
            "drag", "scroll", "hold", "release", "inspect", "say", "task", "note", "point",
            "focus", "open", "copy",
        ];
        Some(match v {
            "move" | "mouse_move" | "hover" => "move",
            "click" | "rightclick" | "right_click" => "click",
            "double" | "doubleclick" | "double_click" | "dblclick" => "double",
            "type" | "write" => "type",
            "press" | "key" | "hotkey" | "keypress" => "press",
            "wait" | "sleep" => "wait",
            "done" | "finish" => "done",
            other => *DIRECT.iter().find(|&&d| d == other)?,
        })
    }

    fn reject(&self, raw: &str, reason: impl Into<String>) -> Option<LineParseEvent> {
        Some(LineParseEvent::Rejected(RejectedLine { index: self.count, raw: raw.into(), reason: reason.into() }))
    }

    fn ok(&self, verb: &str, kind: LineCommandKind, source: &str) -> Option<LineParseEvent> {
        Some(LineParseEvent::Command(ParsedLineCommand {
            index: self.count, verb: verb.into(), canonical_line: format_canonical(&kind),
            kind, source_line: source.into(),
        }))
    }

    fn in_bounds(x: i32, y: i32, w: Option<u32>, h: Option<u32>) -> bool {
        match (w, h) {
            (Some(bw), Some(bh)) => x >= 0 && y >= 0 && (x as u32) < bw && (y as u32) < bh,
            _ => x >= 0 && y >= 0,
        }
    }

    fn parse_element_line(&self, verb: &str, verb_raw: &str, cap: bool, rest: &str, raw: &str) -> Option<LineParseEvent> {
        let Some(after) = rest.strip_prefix('#') else {
            return if cap { None } else { self.reject(raw, format!("{verb} needs #N")) };
        };
        let d = after.bytes().take_while(u8::is_ascii_digit).count();
        if d == 0 || d > 6 { return self.reject(raw, format!("{verb} needs #N")); }
        let n: u32 = after[..d].parse().ok()?;
        let tail = after[d..].trim();
        let Some(ids) = &self.valid_element_ids else { return self.reject(raw, "no element table this turn; use coordinates"); };
        if n == 0 || n > MAX_LINE_ELEMENT_ID || !ids.contains(&n) { return self.reject(raw, format!("no element #{n} in the table")); }
        match verb {
            "point" => parse_optional_label(tail).map_or_else(
                || self.reject(raw, "point #N takes an optional quoted label"),
                |label| self.ok("el_point", LineCommandKind::ElementPoint { element_id: n, label }, raw),
            ),
            "press" | "click" if matches!(verb_raw, "rightclick" | "right_click") || !tail.is_empty() => self.reject(raw, "press #N takes no options"),
            "press" | "click" => self.ok("el_press", LineCommandKind::ElementPress { element_id: n }, raw),
            "focus" if !tail.is_empty() => self.reject(raw, "focus #N takes no options"),
            "focus" => self.ok("el_focus", LineCommandKind::ElementFocus { element_id: n }, raw),
            "type" => {
                let body = tail.strip_prefix(':').map_or(tail, str::trim);
                if !is_quoted_pair(body) { return self.reject(raw, "type #N needs quoted text"); }
                let text = match parse_quoted_or_raw(body) { Ok(t) => t, Err(e) => return self.reject(raw, e) };
                if text.is_empty() || text.chars().count() > MAX_LINE_TYPE_CHARS { return self.reject(raw, "invalid type #N text"); }
                self.ok("el_type", LineCommandKind::ElementType { element_id: n, text }, raw)
            }
            _ => None,
        }
    }

    fn parse_string_verb(&self, verb: &str, cap: bool, rest: &str, s: &str) -> Option<LineParseEvent> {
        if !is_quoted_pair(rest) && cap { return None; }
        let body = rest.strip_prefix(':').map_or(rest, str::trim);
        let text = match parse_quoted_or_raw(body) { Ok(t) => t, Err(e) => return self.reject(s, e) };
        match verb {
            "type" if text.is_empty() || text.chars().count() > MAX_LINE_TYPE_CHARS => self.reject(s, "invalid type text"),
            "type" => self.ok("type", LineCommandKind::Type { text }, s),
            "point" | "open" if text.trim().is_empty() || text.chars().count() > MAX_LINE_SHORT_TEXT_CHARS || text.chars().any(char::is_control) => {
                self.reject(s, format!("{verb} needs short printable text"))
            }
            "point" => self.ok("point", LineCommandKind::PointInstruction { instruction: text }, s),
            "open" => self.ok("open", LineCommandKind::Open { target: text }, s),
            "say" => self.ok("say", LineCommandKind::Say { text }, s),
            "note" => self.ok("note", LineCommandKind::Note { text }, s),
            "done" => self.ok("done", LineCommandKind::Done { summary: text }, s),
            _ => None,
        }
    }

    fn parse_single_line(&self, line: &str, bw: Option<u32>, bh: Option<u32>) -> Option<LineParseEvent> {
        let s = clean_raw_line(line);
        if s.is_empty() || s.starts_with('#') || s.starts_with("//") { return None; }
        let w_end = s.bytes().take_while(|b| b.is_ascii_alphabetic() || *b == b'_').count();
        if w_end == 0 { return None; }
        let cap = s.as_bytes()[0].is_ascii_uppercase();
        let rest = s[w_end..].trim();
        let verb_raw = s[..w_end].to_ascii_lowercase();
        let verb = Self::canonical_verb(&verb_raw)?;
        if verb == "focus" || (matches!(verb, "press" | "click" | "type" | "point") && rest.starts_with('#')) {
            return self.parse_element_line(verb, &verb_raw, cap, rest, &s);
        }
        if verb == "point" && rest.chars().next().is_some_and(|c| c == '-' || c.is_ascii_digit()) {
            let Some((x, y, tail)) = take_two_nums_and_tail(rest) else { return self.reject(&s, "point needs X Y"); };
            if !Self::in_bounds(x, y, bw, bh) { return self.reject(&s, "point outside screenshot"); }
            let Some(label) = parse_optional_label(tail) else { return self.reject(&s, "bad point label"); };
            return self.ok("point_at", LineCommandKind::PointAt { x, y, label }, &s);
        }
        if matches!(verb, "type" | "say" | "done" | "note" | "point" | "open") {
            return self.parse_string_verb(verb, cap, rest, &s);
        }
        let tokens: Vec<&str> = rest.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()).collect();
        let starts_num = tokens.first().is_some_and(|t| t.starts_with('-') || t.as_bytes()[0].is_ascii_digit());
        match verb {
            "move" | "double" => {
                let Some(xy) = parse_nums(&tokens, 2) else { return starts_num.then(|| self.reject(&s, format!("{verb} needs X Y"))).flatten(); };
                if !Self::in_bounds(xy[0], xy[1], bw, bh) { return self.reject(&s, "point outside screenshot"); }
                let kind = if verb == "move" { LineCommandKind::Move { x: xy[0], y: xy[1] } } else { LineCommandKind::DoubleClick { x: xy[0], y: xy[1] } };
                self.ok(verb, kind, &s)
            }
            "click" => {
                let Some(xy) = parse_nums(&tokens, 2) else { return starts_num.then(|| self.reject(&s, "click needs X Y")).flatten(); };
                if !Self::in_bounds(xy[0], xy[1], bw, bh) { return self.reject(&s, "point outside screenshot"); }
                let mut button = if matches!(verb_raw.as_str(), "rightclick" | "right_click") { "right" } else { "left" }.to_string();
                let mut count: u8 = 1;
                for &opt in &tokens[2..] {
                    let lo = opt.to_ascii_lowercase();
                    if matches!(lo.as_str(), "left" | "right" | "middle") { button = lo; }
                    else if let Some(Ok(n)) = lo.strip_prefix('x').map(str::parse::<u8>) {
                        if (1..=3).contains(&n) { count = n; } else { return self.reject(&s, "click count must be x1-x3"); }
                    } else { return self.reject(&s, format!("unknown click option {opt}")); }
                }
                self.ok("click", LineCommandKind::Click { x: xy[0], y: xy[1], button, count }, &s)
            }
            "drag" => {
                let Some(v) = parse_nums(&tokens, 4) else { return self.reject(&s, "drag needs X1 Y1 X2 Y2"); };
                if !Self::in_bounds(v[0], v[1], bw, bh) || !Self::in_bounds(v[2], v[3], bw, bh) { return self.reject(&s, "drag point outside screenshot"); }
                self.ok("drag", LineCommandKind::Drag { x1: v[0], y1: v[1], x2: v[2], y2: v[3] }, &s)
            }
            "scroll" => {
                let Some(v) = parse_nums(&tokens, 4) else { return self.reject(&s, "scroll needs X Y DX DY"); };
                if !Self::in_bounds(v[0], v[1], bw, bh) { return self.reject(&s, "scroll point outside screenshot"); }
                self.ok("scroll", LineCommandKind::Scroll { x: v[0], y: v[1], dx: v[2], dy: v[3] }, &s)
            }
            "inspect" | "copy" => {
                let Some(v) = parse_nums(&tokens, 4) else { return self.reject(&s, format!("{verb} needs X Y W H")); };
                let min_dim = if verb == "copy" { MIN_LINE_COPY_PX } else { 1 };
                if v[2] < min_dim || v[3] < min_dim { return self.reject(&s, format!("{verb} W/H too small")); }
                if verb == "copy" && !Self::in_bounds(v[0], v[1], bw, bh) { return self.reject(&s, "copy starts outside screenshot"); }
                let kind = if verb == "copy" { LineCommandKind::CopyRegion { x: v[0], y: v[1], w: v[2], h: v[3] } } else { LineCommandKind::Inspect { x: v[0], y: v[1], w: v[2], h: v[3] } };
                self.ok(verb, kind, &s)
            }
            "press" => {
                if tokens.is_empty() { return self.reject(&s, "press needs KEY[+KEY]"); }
                let Some(keys) = parse_key_combo(if rest.contains('+') { rest } else { tokens[0] }) else { return self.reject(&s, "unknown key"); };
                self.ok("press", LineCommandKind::Press { keys }, &s)
            }
            "hold" | "release" => {
                let Some(&first) = tokens.first() else { return self.reject(&s, format!("{verb} needs KEY")); };
                if first.eq_ignore_ascii_case("mouse") {
                    let button = tokens.get(1).map(|b| b.to_ascii_lowercase()).unwrap_or_else(|| "left".into());
                    if !matches!(button.as_str(), "left" | "right" | "middle") { return self.reject(&s, "unknown mouse button"); }
                    return self.ok(verb, if verb == "hold" { LineCommandKind::HoldMouse { button } } else { LineCommandKind::ReleaseMouse }, &s);
                }
                if verb == "release" && first.eq_ignore_ascii_case("all") {
                    return self.ok("release", LineCommandKind::ReleaseKey { key: "all".into() }, &s);
                }
                let Some(key) = normalize_instant_key(first) else { return self.reject(&s, "unknown key"); };
                self.ok(verb, if verb == "hold" { LineCommandKind::HoldKey { key: key.into() } } else { LineCommandKind::ReleaseKey { key: key.into() } }, &s)
            }
            "wait" => {
                let Some(v) = parse_nums(&tokens, 1) else { return self.reject(&s, "wait needs MS"); };
                if v[0] < 0 || (v[0] as u32) > MAX_LINE_WAIT_MS { return self.reject(&s, "wait out of range"); }
                self.ok("wait", LineCommandKind::Wait { ms: v[0] as u32 }, &s)
            }
            "task" => {
                let (sub, tail) = rest.split_once(char::is_whitespace).map_or((rest.to_ascii_lowercase(), ""), |(a, b)| (a.to_ascii_lowercase(), b.trim()));
                match sub.as_str() {
                    "add" => match parse_quoted_or_raw(tail) {
                        Ok(t) if !t.is_empty() => self.ok("task", LineCommandKind::TaskAdd { text: t }, &s),
                        Ok(_) => self.reject(&s, "task add needs text"),
                        Err(e) => self.reject(&s, e),
                    },
                    "activate" | "done" => match tail.trim_matches('"').parse::<u64>() {
                        Ok(task_id) => self.ok("task", if sub == "activate" { LineCommandKind::TaskActivate { task_id } } else { LineCommandKind::TaskDone { task_id } }, &s),
                        Err(_) => self.reject(&s, format!("task {sub} needs a numeric ID")),
                    },
                    _ => self.reject(&s, "task needs add|activate|done"),
                }
            }
            _ => None,
        }
    }
}
