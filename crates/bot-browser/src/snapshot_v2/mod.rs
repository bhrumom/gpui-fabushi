//! Snapshot v2: Hybrid AXTree + DOM fusion, compact semantic tree compaction, validated unique
//! stable locators, and viewport scroll overflow hints.
//!
//! Preserves all Fabushi security invariants: sensitive fields (passwords, OTP/TOTP, tokens, API
//! keys, payment inputs) are strictly redacted across both DOM and AXTree sources.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::types::SnapshotScope;

mod ax_fusion;
pub use ax_fusion::{
    AxNodeSummary, css_escape_identifier, fuse_ax_tree_with_snapshot, parse_cdp_ax_tree,
    parse_cdp_ax_tree_for_session, validate_candidate_stable_locators,
};

fn default_true_bool() -> bool {
    true
}

/// Options configuring Snapshot v2 capture in [`crate::cdp::CdpBridge::capture_redacted_snapshot_with_options`]
/// and [`crate::BrowserSessionBackend::snapshot_dom_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCaptureOptions {
    #[serde(default)]
    pub scope: SnapshotScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_selector: Option<String>,
    #[serde(default = "default_true_bool")]
    pub include_stable_locators: bool,
    #[serde(default = "default_true_bool")]
    pub include_compact_tree: bool,
    #[serde(default = "default_true_bool")]
    pub include_ax_tree: bool,
}

impl Default for SnapshotCaptureOptions {
    fn default() -> Self {
        Self {
            scope: SnapshotScope::Viewport,
            root_selector: None,
            include_stable_locators: true,
            include_compact_tree: true,
            include_ax_tree: true,
        }
    }
}

impl SnapshotCaptureOptions {
    pub fn viewport() -> Self {
        Self::default()
    }

    pub fn full_page() -> Self {
        Self {
            scope: SnapshotScope::FullPage,
            ..Self::default()
        }
    }

    pub fn subtree(root_ref: impl Into<String>) -> Self {
        Self {
            scope: SnapshotScope::Subtree {
                root_ref: root_ref.into(),
            },
            ..Self::default()
        }
    }

    pub fn with_root_selector(mut self, selector: impl Into<String>) -> Self {
        self.root_selector = Some(selector.into());
        self
    }
}

/// Document vertical scroll metrics used to generate trailing viewport fold hints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewportScrollMetrics {
    pub viewport_height: f64,
    pub scroll_y: f64,
    pub page_height: f64,
}

/// Formats a trailing fold hint for viewport-scoped snapshots when scrollable content exists
/// outside the visible viewport, or `None` when the viewport already shows the whole document.
pub fn format_viewport_overflow_hint(metrics: &ViewportScrollMetrics) -> Option<String> {
    if !metrics.viewport_height.is_finite()
        || !metrics.scroll_y.is_finite()
        || !metrics.page_height.is_finite()
        || metrics.viewport_height <= 0.0
        || metrics.page_height <= 0.0
    {
        return None;
    }
    let top = metrics.scroll_y.round().max(0.0) as i64;
    let viewport = metrics.viewport_height.round() as i64;
    let page = metrics.page_height.round() as i64;
    let above = top > 1;
    let below = page - (top + viewport) > 1;
    if !above && !below {
        return None;
    }
    let where_str = match (above, below) {
        (true, true) => "above and below",
        (false, true) => "below",
        (true, false) => "above",
        (false, false) => unreachable!(),
    };
    Some(format!(
        "[more content {where_str} the viewport: scrollY={top}, viewport {viewport} / page {page} px; scroll or use scope=\"full_page\"]"
    ))
}

#[derive(Debug, Clone)]
struct CompactTreeNode {
    text: String,
    children: Vec<CompactTreeNode>,
}

/// Compacts a two-space-indented snapshot tree:
/// - Strips blank, NBSP, and zero-width / Unicode-format-only `text` leaves.
/// - Drops empty unnamed `container` nodes and unwraps single-child unnamed `container` wrappers.
/// - Preserves grouping containers with multiple children and semantic nodes (`iframe`, `canvas`,
///   `svg_root`, `image`, `table`, `row`, `cell`, etc.).
/// - Strips unusable `loc=unstable` and `loc=ambiguous` locator sentinels inside `[ref=..., ...]`
///   metadata without altering quoted accessible names.
pub fn compact_snapshot_tree(content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_newline = content.ends_with(newline);
    let lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .collect();
    let Some(root_idx) = lines.iter().position(|l| l.trim() == "root") else {
        return content.to_string();
    };

    let mut roots: Vec<CompactTreeNode> = Vec::new();
    let mut stack: Vec<(usize, CompactTreeNode)> = Vec::new();

    for &line in &lines[root_idx..] {
        let trimmed_start = line.trim_start_matches(' ');
        let indent = line.len() - trimmed_start.len();
        if indent % 2 != 0 {
            return content.to_string();
        }
        let node = CompactTreeNode {
            text: line.trim().to_string(),
            children: Vec::new(),
        };
        while stack.last().is_some_and(|(parent_indent, _)| *parent_indent >= indent) {
            if let Some((_, finished)) = stack.pop() {
                if let Some((_, parent)) = stack.last_mut() {
                    parent.children.push(finished);
                } else {
                    roots.push(finished);
                }
            }
        }
        stack.push((indent, node));
    }
    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    let compacted: Vec<CompactTreeNode> = roots.into_iter().flat_map(compact_node).collect();
    let mut out_lines: Vec<String> = lines[..root_idx].iter().map(|s| (*s).to_string()).collect();
    render_compact_nodes(&compacted, 0, &mut out_lines);
    let mut rendered = out_lines.join(newline);
    if trailing_newline {
        rendered.push_str(newline);
    }
    rendered
}

fn compact_node(node: CompactTreeNode) -> Vec<CompactTreeNode> {
    let text = omit_unusable_locator_status(&node.text);
    let children: Vec<CompactTreeNode> = node.children.into_iter().flat_map(compact_node).collect();
    if is_empty_snapshot_text(&text) {
        return Vec::new();
    }
    if text == "container" && children.is_empty() {
        return Vec::new();
    }
    if text == "container" && children.len() == 1 {
        return children;
    }
    vec![CompactTreeNode { text, children }]
}

fn render_compact_nodes(nodes: &[CompactTreeNode], depth: usize, out: &mut Vec<String>) {
    let pad = "  ".repeat(depth);
    for node in nodes {
        out.push(format!("{pad}{}", node.text));
        render_compact_nodes(&node.children, depth + 1, out);
    }
}

fn is_zero_width_or_format_char(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '\u{00A0}'
                | '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

fn is_empty_snapshot_text(text: &str) -> bool {
    if text == "text" {
        return true;
    }
    let Some(rest) = text.strip_prefix("text ") else {
        return false;
    };
    let rest = rest.trim();
    if !(rest.starts_with('"') && rest.ends_with('"')) {
        return false;
    }
    match serde_json::from_str::<String>(rest) {
        Ok(parsed) => parsed.chars().all(is_zero_width_or_format_char),
        Err(_) => false,
    }
}

/// Finds the byte offset of `[ref=` metadata on a snapshot line outside any double-quoted label.
fn find_snapshot_metadata_start(line: &str) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            continue;
        }
        if !quoted
            && line[idx..].starts_with("[ref=")
            && (idx == 0 || bytes[idx - 1].is_ascii_whitespace())
        {
            return Some(idx);
        }
    }
    None
}

fn omit_unusable_locator_status(line: &str) -> String {
    let Some(meta_start) = find_snapshot_metadata_start(line) else {
        return line.to_string();
    };
    let meta = &line[meta_start..];
    if !meta.ends_with(']') {
        return line.to_string();
    }
    let inner = &meta[1..meta.len() - 1];
    let mut parts: Vec<&str> = Vec::new();
    let mut changed = false;
    for part in split_metadata_parts(inner) {
        let trimmed = part.trim();
        if trimmed == "loc=unstable" || trimmed == "loc=ambiguous" {
            changed = true;
            continue;
        }
        parts.push(trimmed);
    }
    if !changed {
        return line.to_string();
    }
    format!("{}[{}]", &line[..meta_start], parts.join(", "))
}

fn split_metadata_parts(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            continue;
        }
        if !quoted && ch == ',' {
            parts.push(&inner[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&inner[start..]);
    parts
}

/// Rewrites only `[ref=<old>` metadata tokens across lines of a snapshot tree, leaving quoted
/// accessible names and `loc=` values strictly untouched.
pub fn rewrite_snapshot_ref_ids(content: &str, mapping: &HashMap<String, String>) -> String {
    if content.is_empty() || mapping.is_empty() {
        return content.to_string();
    }
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing = content.ends_with(newline);
    let mut out = Vec::new();
    for line in content.split('\n').map(|l| l.trim_end_matches('\r')) {
        if let Some(meta_start) = find_snapshot_metadata_start(line) {
            let meta = &line[meta_start..];
            if let Some(rest) = meta.strip_prefix("[ref=") {
                let end = rest
                    .find(|c| c == ',' || c == ']')
                    .unwrap_or(rest.len());
                let old_id = &rest[..end];
                if let Some(new_id) = mapping.get(old_id) {
                    out.push(format!(
                        "{}[ref={}{}",
                        &line[..meta_start],
                        new_id,
                        &rest[end..]
                    ));
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    let mut joined = out.join(newline);
    if trailing && !joined.ends_with(newline) {
        joined.push_str(newline);
    }
    joined
}

/// Removes invalid `loc=...` tokens from a snapshot tree while preserving `[ref=...]`.
pub fn omit_invalid_snapshot_locators(
    content: &str,
    invalid_by_ref: &HashMap<String, HashSet<String>>,
) -> String {
    if content.is_empty() || invalid_by_ref.is_empty() {
        return content.to_string();
    }
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing = content.ends_with(newline);
    let mut out = Vec::new();
    for line in content.split('\n').map(|l| l.trim_end_matches('\r')) {
        if let Some(meta_start) = find_snapshot_metadata_start(line) {
            let meta = &line[meta_start..];
            if meta.ends_with(']') {
                let inner = &meta[1..meta.len() - 1];
                let parts = split_metadata_parts(inner);
                if let Some(first) = parts.first().map(|s| s.trim()) {
                    if let Some(ref_id) = first.strip_prefix("ref=") {
                        if let Some(invalid_set) = invalid_by_ref.get(ref_id) {
                            let mut kept: Vec<&str> = Vec::with_capacity(parts.len());
                            let mut changed = false;
                            for p in parts {
                                let trimmed = p.trim();
                                if let Some(loc_val) = trimmed.strip_prefix("loc=") {
                                    if invalid_set.contains(loc_val)
                                        || invalid_set.contains(trimmed)
                                    {
                                        changed = true;
                                        continue;
                                    }
                                }
                                kept.push(trimmed);
                            }
                            if changed {
                                out.push(format!("{}[{}]", &line[..meta_start], kept.join(", ")));
                                continue;
                            }
                        }
                    }
                }
            }
        }
        out.push(line.to_string());
    }
    let mut joined = out.join(newline);
    if trailing && !joined.ends_with(newline) {
        joined.push_str(newline);
    }
    joined
}

