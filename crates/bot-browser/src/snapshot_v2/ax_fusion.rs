//! Hybrid AXTree + DOM fusion, hierarchical Snapshot v3 tree rendering, CSSOM identifier
//! escaping, sensitive AX-node redaction, and full-page validated stable locators.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::compact_snapshot_tree;
use crate::types::{BrowserSnapshot, DomNodeSnapshot};

const MAX_TREE_DEPTH: usize = 24;
const MAX_TREE_LINES: usize = 450;

/// Lightweight parsed summary of a CDP `Accessibility.AXNode`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxNodeSummary {
    pub node_id: String,
    pub ignored: bool,
    pub role: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_dom_node_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_ids: Vec<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
}

fn ax_value_string(obj: Option<&Value>) -> Option<String> {
    let v = obj?.get("value")?;
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Parses a CDP `Accessibility.getFullAXTree` (or `Accessibility.getPartialAXTree`) JSON response
/// into [`AxNodeSummary`] records for the root page session.
pub fn parse_cdp_ax_tree(ax_response: &Value) -> Vec<AxNodeSummary> {
    parse_cdp_ax_tree_for_session(ax_response, None, None)
}

/// Parses a CDP `Accessibility.getFullAXTree` JSON response for a specific frame/OOPIF session,
/// namespacing `node_id` and `child_ids` by `session_id` so multi-session AX trees can be fused
/// without ID collisions.
pub fn parse_cdp_ax_tree_for_session(
    ax_response: &Value,
    frame_id_fallback: Option<&str>,
    session_id: Option<&str>,
) -> Vec<AxNodeSummary> {
    let Some(nodes) = ax_response.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    let sid_clean = session_id.map(str::trim).filter(|s| !s.is_empty());
    let fid_fallback = frame_id_fallback
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let ns_prefix = sid_clean.or(fid_fallback.as_deref());
    let prefix_id = |raw: String| -> String {
        match ns_prefix {
            Some(ns) if !raw.is_empty() => format!("{ns}:{raw}"),
            _ => raw,
        }
    };

    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let raw_node_id = node
            .get("nodeId")
            .and_then(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
            .unwrap_or_default();
        let node_id = prefix_id(raw_node_id);
        let ignored = node
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let role = ax_value_string(node.get("role"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let name = ax_value_string(node.get("name"))
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let value = ax_value_string(node.get("value"));
        let backend_dom_node_id = node
            .get("backendDOMNodeId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0);
        let frame_id = node
            .get("frameId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| fid_fallback.clone());
        let child_ids = node
            .get("childIds")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        v.as_str()
                            .map(ToString::to_string)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .map(&prefix_id)
                    .collect()
            })
            .unwrap_or_default();

        let mut disabled = false;
        let mut expanded = None;
        let mut selected = None;
        if let Some(props) = node.get("properties").and_then(Value::as_array) {
            for prop in props {
                let pname = prop
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let pbool = prop
                    .get("value")
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_bool);
                match pname {
                    "disabled" => {
                        if pbool == Some(true) {
                            disabled = true;
                        }
                    }
                    "expanded" => {
                        if let Some(b) = pbool {
                            expanded = Some(b);
                        }
                    }
                    "selected" | "checked" => {
                        if let Some(b) = pbool {
                            selected = Some(b);
                        }
                    }
                    _ => {}
                }
            }
        }

        out.push(AxNodeSummary {
            node_id,
            ignored,
            role,
            name,
            value,
            backend_dom_node_id,
            frame_id,
            session_id: sid_clean.map(ToString::to_string),
            child_ids,
            disabled,
            expanded,
            selected,
        });
    }
    out
}

/// Escapes a DOM `id` value according to the CSSOM `CSS.escape()` algorithm so selectors such as
/// React 18's `:r0:` (`#\:r0\:`) or digit-prefixed IDs (`#\31 23`) are always valid CSS selectors.
pub fn css_escape_identifier(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len() + 4);
    for (idx, &ch) in chars.iter().enumerate() {
        let code = ch as u32;
        if code == 0x0000 {
            out.push('\u{FFFD}');
        } else if (0x0001..=0x001F).contains(&code)
            || code == 0x007F
            || (idx == 0 && ch.is_ascii_digit())
            || (idx == 1 && chars[0] == '-' && ch.is_ascii_digit())
        {
            out.push('\\');
            out.push_str(&format!("{code:x} "));
        } else if idx == 0 && ch == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if code >= 0x0080 || ch == '-' || ch == '_' || ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

fn is_actionable_ax_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "combobox"
            | "checkbox"
            | "radio"
            | "switch"
            | "tab"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "option"
            | "slider"
            | "spinbutton"
            | "treeitem"
    )
}

fn is_preserved_structural_role(role: &str) -> bool {
    matches!(
        role,
        "iframe"
            | "video"
            | "audio"
            | "canvas"
            | "svg_root"
            | "svgroot"
            | "image"
            | "img"
            | "table"
            | "rowgroup"
            | "row"
            | "cell"
            | "columnheader"
            | "rowheader"
            | "heading"
            | "dialog"
            | "alertdialog"
            | "navigation"
            | "main"
            | "form"
            | "list"
            | "listitem"
            | "article"
            | "region"
            | "complementary"
            | "banner"
            | "contentinfo"
            | "toolbar"
            | "tablist"
            | "tabpanel"
            | "menu"
            | "menubar"
            | "listbox"
            | "tree"
            | "grid"
            | "group"
            | "figure"
            | "blockquote"
            | "paragraph"
            | "alert"
            | "status"
    )
}

fn is_text_leaf_role(role: &str) -> bool {
    matches!(
        role,
        "statictext" | "text" | "caption" | "labeltext" | "tooltip" | "term" | "definition"
    )
}

fn is_root_document_role(role: &str) -> bool {
    matches!(role, "rootwebarea" | "webarea" | "document")
}

fn canonical_structural_role(role: &str) -> &str {
    match role {
        "svgroot" => "svg_root",
        "img" => "image",
        "statictext" => "text",
        other => other,
    }
}

fn is_sensitive_ax_node(ax: &AxNodeSummary) -> bool {
    let hay = format!("{} {}", ax.role, ax.name).to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "password",
        "passwd",
        "passcode",
        "one-time-code",
        "totp",
        "secret",
        "api_key",
        "apikey",
        "auth_token",
        "access_token",
        "credit card",
        "card number",
        "cvv",
        "cvc",
    ];
    if MARKERS.iter().any(|m| hay.contains(m)) {
        return true;
    }
    hay.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "otp" | "pin" | "pwd" | "token"))
}

fn sanitize_tree_text(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.is_empty() {
        return String::new();
    }
    let low = trimmed.to_ascii_lowercase();
    if low.contains("bearer ")
        || low.contains("sk-")
        || low.contains("ghp_")
        || low.contains("gho_")
        || low.contains("access_token=")
    {
        return "[REDACTED]".to_string();
    }
    trimmed.chars().take(max_chars).collect()
}

fn normalized_dom_role(node: &DomNodeSnapshot) -> String {
    if let Some(ref role) = node.role {
        let r = role.trim().to_ascii_lowercase();
        if !r.is_empty() {
            return r;
        }
    }
    match node.tag.to_ascii_lowercase().as_str() {
        "button" | "summary" => "button".to_string(),
        "a" => "link".to_string(),
        "textarea" => "textbox".to_string(),
        "select" => "combobox".to_string(),
        "iframe" => "iframe".to_string(),
        "canvas" => "canvas".to_string(),
        "svg" => "svg_root".to_string(),
        "img" => "image".to_string(),
        "table" => "table".to_string(),
        "input" => match node
            .input_type
            .as_deref()
            .unwrap_or("text")
            .to_ascii_lowercase()
            .as_str()
        {
            "submit" | "button" | "reset" => "button".to_string(),
            "checkbox" => "checkbox".to_string(),
            "radio" => "radio".to_string(),
            "search" => "searchbox".to_string(),
            _ => "textbox".to_string(),
        },
        other => other.to_string(),
    }
}

fn candidate_stable_locator_for_node(node: &DomNodeSnapshot) -> Option<String> {
    if let Some(tid) = node.test_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let escaped = tid.replace('\\', "\\\\").replace('"', "\\\"");
        return Some(format!(r#"loc=css:[data-testid="{escaped}"]"#));
    }
    if let Some(id) = node.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !id.chars().any(char::is_whitespace) {
            return Some(format!("loc=css:#{}", css_escape_identifier(id)));
        }
    }
    let role = normalized_dom_role(node);
    let label = node
        .aria_label
        .as_deref()
        .or(Some(node.text.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "[REDACTED]");
    if let Some(lbl) = label {
        if is_actionable_ax_role(&role) && lbl.len() <= 96 {
            let quoted = serde_json::to_string(lbl).ok()?;
            return Some(format!("loc=role:{role}[name={quoted}]"));
        }
    }
    let sel = node.selector.trim();
    if !sel.is_empty()
        && !sel.contains(":nth-of-type(")
        && !sel.contains(":nth-child(")
        && !sel.starts_with("ax:backend:")
        && sel.len() <= 140
    {
        return Some(format!("loc=css:{sel}"));
    }
    None
}

fn parse_role_name_locator(loc: &str) -> Option<(String, String)> {
    let body = loc.trim().strip_prefix("loc=").unwrap_or(loc.trim());
    let spec = body.strip_prefix("role:")?;
    let (role, rest) = spec.split_once("[name=")?;
    let name_raw = rest.trim().trim_end_matches(']').trim();
    let name = serde_json::from_str::<String>(name_raw)
        .unwrap_or_else(|_| name_raw.trim_matches('"').to_string());
    Some((role.trim().to_ascii_lowercase(), name.to_ascii_lowercase()))
}

/// Validates candidate `stable_locator` strings across `nodes`, clearing any duplicate/ambiguous
/// or sentinel (`unstable`/`ambiguous`) locators so every advertised `stable_locator` uniquely
/// identifies a single node in the snapshot.
pub fn validate_candidate_stable_locators(nodes: &mut [DomNodeSnapshot]) {
    validate_candidate_stable_locators_against_full_ax(nodes, &[]);
}

fn validate_candidate_stable_locators_against_full_ax(
    nodes: &mut [DomNodeSnapshot],
    ax_nodes: &[AxNodeSummary],
) {
    let mut full_ax_role_name_counts: HashMap<(String, String), usize> = HashMap::new();
    for ax in ax_nodes {
        if !ax.ignored && !ax.role.is_empty() && !ax.name.is_empty() {
            *full_ax_role_name_counts
                .entry((ax.role.clone(), ax.name.to_ascii_lowercase()))
                .or_insert(0) += 1;
        }
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    for node in nodes.iter_mut() {
        if node.stable_locator.is_none() {
            node.stable_locator = candidate_stable_locator_for_node(node);
        }
        if let Some(ref loc) = node.stable_locator {
            let trimmed = loc.trim();
            if trimmed.is_empty()
                || trimmed == "unstable"
                || trimmed == "ambiguous"
                || trimmed == "loc=unstable"
                || trimmed == "loc=ambiguous"
            {
                node.stable_locator = None;
                continue;
            }
            *counts.entry(trimmed.to_string()).or_insert(0) += 1;
        }
    }
    for node in nodes.iter_mut() {
        if let Some(ref loc) = node.stable_locator {
            let trimmed = loc.trim();
            if counts.get(trimmed).copied().unwrap_or(0) != 1 {
                node.stable_locator = None;
                continue;
            }
            if let Some(rn_key) = parse_role_name_locator(trimmed) {
                if full_ax_role_name_counts.get(&rn_key).copied().unwrap_or(0) > 1 {
                    node.stable_locator = None;
                }
            }
        }
    }
}

/// Fuses CDP `Accessibility.getFullAXTree` nodes (including cross-origin OOPIF sessions) into a
/// redacted [`BrowserSnapshot`]:
/// - Enriches DOM nodes with AX `backend_node_id`, `role`, `aria_label`, `frame_id`, `session_id`,
///   `disabled`, `expanded`, and `selected`.
/// - Surfaces actionable AX-only nodes (e.g. closed Shadow DOM or cross-origin OOPIF iframe
///   controls) with strict sensitive-field redaction and owning `session_id`.
/// - Validates candidate `stable_locator` uniqueness against the full AX + DOM candidate set.
/// - Generates a true hierarchical Snapshot v3 tree in `snapshot.compact_tree`.
pub fn fuse_ax_tree_with_snapshot(
    snapshot: &mut BrowserSnapshot,
    ax_nodes: &[AxNodeSummary],
    default_frame_id: Option<&str>,
    include_stable_locators: bool,
    include_compact_tree: bool,
) {
    let default_fid = default_frame_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut ax_by_backend: HashMap<(Option<String>, i64), &AxNodeSummary> = HashMap::new();
    let mut ax_by_role_name: HashMap<(String, String), VecDeque<&AxNodeSummary>> = HashMap::new();
    for ax in ax_nodes {
        if ax.ignored {
            continue;
        }
        if let Some(bid) = ax.backend_dom_node_id {
            ax_by_backend.insert((ax.session_id.clone(), bid), ax);
        }
        if !ax.role.is_empty() && !ax.name.is_empty() {
            ax_by_role_name
                .entry((ax.role.clone(), ax.name.to_ascii_lowercase()))
                .or_default()
                .push_back(ax);
        }
    }

    let mut matched_backends: HashSet<(Option<String>, i64)> = HashSet::new();
    let mut main_frame_dom_role_names: HashSet<(String, String)> = HashSet::new();
    for node in &mut snapshot.interactive_elements {
        if node.frame_id.is_none() {
            node.frame_id = default_fid.clone();
        }
        let role = normalized_dom_role(node);
        let candidate_name = node
            .aria_label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!node.text.trim().is_empty()).then_some(node.text.as_str()))
            .or_else(|| node.placeholder.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !role.is_empty() && !candidate_name.is_empty() && node.frame_id == default_fid {
            main_frame_dom_role_names.insert((role.clone(), candidate_name.clone()));
        }

        let matched_ax = node
            .backend_node_id
            .and_then(|bid| ax_by_backend.get(&(node.session_id.clone(), bid)).copied())
            .or_else(|| {
                if candidate_name.is_empty() {
                    return None;
                }
                let queue = ax_by_role_name.get_mut(&(role.clone(), candidate_name.clone()))?;
                while let Some(ax) = queue.pop_front() {
                    if ax.session_id != node.session_id {
                        continue;
                    }
                    if let Some(bid) = ax.backend_dom_node_id {
                        if matched_backends.contains(&(ax.session_id.clone(), bid)) {
                            continue;
                        }
                    }
                    return Some(ax);
                }
                None
            });

        if let Some(ax) = matched_ax {
            if let Some(bid) = ax.backend_dom_node_id {
                node.backend_node_id = Some(bid);
                matched_backends.insert((ax.session_id.clone(), bid));
            }
            if node.session_id.is_none() && ax.session_id.is_some() {
                node.session_id = ax.session_id.clone();
            }
            if node.frame_id.is_none() || ax.frame_id.is_some() {
                if let Some(ref fid) = ax.frame_id {
                    node.frame_id = Some(fid.clone());
                }
            }
            if node.role.is_none() && !ax.role.is_empty() {
                node.role = Some(ax.role.clone());
            }
            if node.aria_label.is_none() && !ax.name.is_empty() && !node.is_password {
                node.aria_label = Some(ax.name.clone());
            }
            if ax.disabled {
                node.disabled = true;
            }
            if node.expanded.is_none() {
                node.expanded = ax.expanded;
            }
            if node.selected.is_none() {
                node.selected = ax.selected;
            }
        }
    }

    // Surface actionable AX-only nodes (closed Shadow DOM & cross-origin OOPIF iframes)
    // invisible to the main-document DOM walk.
    let mut next_idx = snapshot.interactive_elements.len() + 1;
    let max_total = 260usize;
    for ax in ax_nodes {
        if snapshot.interactive_elements.len() >= max_total {
            break;
        }
        if ax.ignored || !is_actionable_ax_role(&ax.role) {
            continue;
        }
        let Some(bid) = ax.backend_dom_node_id else {
            continue;
        };
        if matched_backends.contains(&(ax.session_id.clone(), bid)) {
            continue;
        }
        let is_cross_frame =
            ax.session_id.is_some() || (ax.frame_id.is_some() && ax.frame_id != default_fid);
        if ax.name.is_empty() && !is_cross_frame {
            continue;
        }
        if !is_cross_frame
            && main_frame_dom_role_names.contains(&(ax.role.clone(), ax.name.to_ascii_lowercase()))
        {
            continue;
        }
        matched_backends.insert((ax.session_id.clone(), bid));

        let sensitive = is_sensitive_ax_node(ax);
        if sensitive {
            snapshot.redacted_field_count = snapshot.redacted_field_count.saturating_add(1);
        }
        let safe_text = if sensitive {
            "[REDACTED]".to_string()
        } else {
            ax.name.chars().take(200).collect()
        };
        let safe_value = if sensitive {
            Some("[REDACTED]".to_string())
        } else {
            ax.value.clone().map(|v| v.chars().take(300).collect())
        };

        snapshot.interactive_elements.push(DomNodeSnapshot {
            ref_id: format!("el_{next_idx}"),
            tag: ax.role.clone(),
            input_type: if sensitive {
                Some("password".to_string())
            } else {
                None
            },
            aria_label: (!sensitive && !ax.name.is_empty()).then(|| ax.name.clone()),
            role: Some(ax.role.clone()),
            text: safe_text,
            value: safe_value,
            is_password: sensitive,
            selector: format!("ax:backend:{bid}"),
            frame_origin: None,
            rect: None,
            in_overlay: false,
            in_viewport: true,
            disabled: ax.disabled,
            readonly: false,
            expanded: ax.expanded,
            selected: ax.selected,
            options: Vec::new(),
            backend_node_id: Some(bid),
            frame_id: ax.frame_id.clone().or_else(|| default_fid.clone()),
            session_id: ax.session_id.clone(),
            stable_locator: None,
            ..DomNodeSnapshot::default()
        });
        next_idx += 1;
    }

    if include_stable_locators {
        validate_candidate_stable_locators_against_full_ax(
            &mut snapshot.interactive_elements,
            ax_nodes,
        );
    } else {
        for node in &mut snapshot.interactive_elements {
            node.stable_locator = None;
        }
    }

    if include_compact_tree {
        let raw_tree = build_semantic_snapshot_tree(snapshot, ax_nodes, default_fid.as_deref());
        let compacted = compact_snapshot_tree(&raw_tree);
        if !compacted.trim().is_empty() {
            snapshot.compact_tree = Some(compacted);
        }
    }
}

fn format_interactive_node_line(node: &DomNodeSnapshot) -> String {
    let role = normalized_dom_role(node);
    let display_name = if node.is_password {
        "[REDACTED]".to_string()
    } else {
        let candidate = node
            .aria_label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(node.placeholder.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or(&node.text)
            .trim();
        sanitize_tree_text(candidate, 120)
    };

    let mut meta = vec![format!("ref={}", node.ref_id)];
    if let Some(ref loc) = node.stable_locator {
        let clean_loc = loc.strip_prefix("loc=").unwrap_or(loc);
        meta.push(format!("loc={clean_loc}"));
    }
    if node.disabled {
        meta.push("disabled".to_string());
    }
    if node.readonly {
        meta.push("readonly".to_string());
    }
    if let Some(exp) = node.expanded {
        meta.push(format!("expanded={exp}"));
    }
    if let Some(sel) = node.selected {
        meta.push(format!("selected={sel}"));
    }
    if node.in_overlay {
        meta.push("overlay".to_string());
    }
    let meta_str = format!("[{}]", meta.join(", "));
    if display_name.is_empty() {
        format!("{role} {meta_str}")
    } else {
        let q = serde_json::to_string(&display_name).unwrap_or_else(|_| "\"\"".to_string());
        format!("{role} {q} {meta_str}")
    }
}

struct TreeRenderCtx<'a> {
    ax_by_id: HashMap<&'a str, &'a AxNodeSummary>,
    dom_by_backend: HashMap<(Option<&'a str>, i64), usize>,
    dom_nodes: &'a [DomNodeSnapshot],
    emitted_dom: HashSet<usize>,
    visited_ax: HashSet<&'a str>,
    oopif_roots_by_frame: HashMap<String, Vec<&'a str>>,
    emitted_oopif_frames: HashSet<String>,
    default_frame_id: Option<&'a str>,
    lines: Vec<String>,
}

impl<'a> TreeRenderCtx<'a> {
    fn push_line(&mut self, depth: usize, text: String) {
        if self.lines.len() >= MAX_TREE_LINES {
            return;
        }
        let pad = "  ".repeat(depth.min(MAX_TREE_DEPTH));
        self.lines.push(format!("{pad}{text}"));
    }

    fn emit_ax_node(
        &mut self,
        node_id: &'a str,
        depth: usize,
        parent_printed_label: Option<&str>,
    ) {
        if self.lines.len() >= MAX_TREE_LINES || depth > MAX_TREE_DEPTH {
            return;
        }
        if !self.visited_ax.insert(node_id) {
            return;
        }
        let Some(&ax) = self.ax_by_id.get(node_id) else {
            return;
        };

        if ax.ignored || is_root_document_role(&ax.role) {
            for cid in &ax.child_ids {
                self.emit_ax_node(cid.as_str(), depth, parent_printed_label);
            }
            return;
        }

        // 1. Interactive node matched to a DomNodeSnapshot (with ref + validated locator).
        if let Some(bid) = ax.backend_dom_node_id {
            if let Some(&dom_idx) = self.dom_by_backend.get(&(ax.session_id.as_deref(), bid)) {
                if self.emitted_dom.insert(dom_idx) {
                    let dom = &self.dom_nodes[dom_idx];
                    self.push_line(depth, format_interactive_node_line(dom));
                    let printed = if dom.is_password {
                        "[REDACTED]"
                    } else if let Some(a) = dom.aria_label.as_deref().filter(|s| !s.is_empty()) {
                        a
                    } else {
                        dom.text.as_str()
                    };
                    if !dom.is_password {
                        for cid in &ax.child_ids {
                            self.emit_ax_node(cid.as_str(), depth + 1, Some(printed));
                        }
                    }
                    return;
                }
            }
        }

        // 2. Iframe container: attach matching child-frame/OOPIF subtree inside this single iframe.
        if ax.role == "iframe" {
            let label = if !ax.name.is_empty() && !is_sensitive_ax_node(ax) {
                sanitize_tree_text(&ax.name, 120)
            } else {
                String::new()
            };
            if !label.is_empty() {
                let q = serde_json::to_string(&label).unwrap_or_else(|_| "\"\"".to_string());
                self.push_line(depth, format!("iframe {q}"));
            } else {
                self.push_line(depth, "iframe".to_string());
            }
            for cid in &ax.child_ids {
                self.emit_ax_node(cid.as_str(), depth + 1, None);
            }
            if let Some(fid) = ax.frame_id.as_deref().filter(|f| Some(*f) != self.default_frame_id)
            {
                if let Some(roots) = self.oopif_roots_by_frame.get(fid).cloned() {
                    if self.emitted_oopif_frames.insert(fid.to_string()) {
                        for root_id in roots {
                            self.emit_ax_node(root_id, depth + 1, None);
                        }
                    }
                }
            }
            return;
        }

        // 3. Semantic structural/landmark/heading/container nodes.
        if is_preserved_structural_role(&ax.role) {
            let role_label = canonical_structural_role(&ax.role);
            let sensitive = is_sensitive_ax_node(ax);
            let clean_name = if sensitive {
                "[REDACTED]".to_string()
            } else {
                sanitize_tree_text(&ax.name, 160)
            };
            let line = if !clean_name.is_empty() {
                let q = serde_json::to_string(&clean_name).unwrap_or_else(|_| "\"\"".to_string());
                format!("{role_label} {q}")
            } else {
                role_label.to_string()
            };
            self.push_line(depth, line);
            let next_parent = (!clean_name.is_empty()).then_some(clean_name.as_str());
            if !sensitive {
                for cid in &ax.child_ids {
                    self.emit_ax_node(cid.as_str(), depth + 1, next_parent);
                }
            }
            return;
        }

        // 4. Meaningful non-interactive text leaves (redacting secrets & avoiding duplicate echoes).
        if is_text_leaf_role(&ax.role) {
            if is_sensitive_ax_node(ax) {
                return;
            }
            let text = sanitize_tree_text(&ax.name, 180);
            if text.is_empty() {
                return;
            }
            if parent_printed_label.is_some_and(|p| p.eq_ignore_ascii_case(&text)) {
                return;
            }
            let q = serde_json::to_string(&text).unwrap_or_else(|_| "\"\"".to_string());
            self.push_line(depth, format!("text {q}"));
            return;
        }

        // 5. Unnamed generic wrapper: emit `container` when it has multiple children so
        // `compact_snapshot_tree` preserves meaningful groups and unwraps trivial 1-child chains.
        if ax.child_ids.len() > 1 {
            self.push_line(depth, "container".to_string());
            for cid in &ax.child_ids {
                self.emit_ax_node(cid.as_str(), depth + 1, parent_printed_label);
            }
        } else {
            for cid in &ax.child_ids {
                self.emit_ax_node(cid.as_str(), depth, parent_printed_label);
            }
        }
    }
}

fn build_semantic_snapshot_tree(
    snapshot: &BrowserSnapshot,
    ax_nodes: &[AxNodeSummary],
    default_frame_id: Option<&str>,
) -> String {
    let has_hierarchy = ax_nodes.iter().any(|n| !n.child_ids.is_empty());

    let mut dom_by_backend: HashMap<(Option<&str>, i64), usize> = HashMap::new();
    for (idx, node) in snapshot.interactive_elements.iter().enumerate() {
        if let Some(bid) = node.backend_node_id {
            dom_by_backend.insert((node.session_id.as_deref(), bid), idx);
        }
    }

    if has_hierarchy {
        let mut ax_by_id: HashMap<&str, &AxNodeSummary> = HashMap::with_capacity(ax_nodes.len());
        let mut all_child_ids: HashSet<&str> = HashSet::new();
        for ax in ax_nodes {
            if !ax.node_id.is_empty() {
                ax_by_id.insert(ax.node_id.as_str(), ax);
            }
            for cid in &ax.child_ids {
                all_child_ids.insert(cid.as_str());
            }
        }

        let mut main_roots: Vec<&str> = Vec::new();
        let mut oopif_roots_by_frame: HashMap<String, Vec<&str>> = HashMap::new();
        let mut oopif_frame_order: Vec<String> = Vec::new();
        for ax in ax_nodes {
            if ax.node_id.is_empty() || all_child_ids.contains(ax.node_id.as_str()) {
                continue;
            }
            let is_child_frame = ax.session_id.is_some()
                || ax
                    .frame_id
                    .as_deref()
                    .is_some_and(|f| Some(f) != default_frame_id);
            if is_child_frame {
                let fid = ax
                    .frame_id
                    .clone()
                    .or_else(|| ax.session_id.clone())
                    .unwrap_or_else(|| "iframe".to_string());
                if !oopif_roots_by_frame.contains_key(&fid) {
                    oopif_frame_order.push(fid.clone());
                }
                oopif_roots_by_frame
                    .entry(fid)
                    .or_default()
                    .push(ax.node_id.as_str());
            } else {
                main_roots.push(ax.node_id.as_str());
            }
        }

        let mut ctx = TreeRenderCtx {
            ax_by_id,
            dom_by_backend,
            dom_nodes: &snapshot.interactive_elements,
            emitted_dom: HashSet::new(),
            visited_ax: HashSet::new(),
            oopif_roots_by_frame,
            emitted_oopif_frames: HashSet::new(),
            default_frame_id,
            lines: vec!["root".to_string()],
        };

        for root_id in main_roots {
            ctx.emit_ax_node(root_id, 1, None);
        }

        // Emit any OOPIF frame trees not already nested under a main-frame `iframe` node,
        // grouping all nodes for each child frame ONCE under a single `iframe` block.
        for fid in oopif_frame_order {
            if ctx.emitted_oopif_frames.insert(fid.clone()) {
                if let Some(roots) = ctx.oopif_roots_by_frame.get(&fid).cloned() {
                    let q = serde_json::to_string(&fid).unwrap_or_else(|_| "\"\"".to_string());
                    ctx.push_line(1, format!("iframe {q}"));
                    for root_id in roots {
                        ctx.emit_ax_node(root_id, 2, None);
                    }
                }
            }
        }

        // Emit any remaining DOM-only interactive nodes not covered by AX hierarchy,
        // grouping child-frame nodes once per `frame_id`.
        let mut remaining_child_frames: BTreeMap<String, Vec<&DomNodeSnapshot>> = BTreeMap::new();
        for (idx, node) in snapshot.interactive_elements.iter().enumerate() {
            if ctx.emitted_dom.contains(&idx) {
                continue;
            }
            let child_fid = node
                .frame_id
                .as_deref()
                .filter(|fid| Some(*fid) != default_frame_id);
            if let Some(fid) = child_fid {
                remaining_child_frames
                    .entry(fid.to_string())
                    .or_default()
                    .push(node);
            } else {
                ctx.push_line(1, format_interactive_node_line(node));
            }
        }
        for (fid, nodes) in remaining_child_frames {
            let q = serde_json::to_string(&fid).unwrap_or_else(|_| "\"\"".to_string());
            ctx.push_line(1, format!("iframe {q}"));
            for node in nodes {
                ctx.push_line(2, format_interactive_node_line(node));
            }
        }

        append_media_tree_lines(snapshot, &mut ctx.lines);
        return ctx.lines.join("\n");
    }

    // Flat fallback (when AX nodes omit `childIds` or AX tree is unavailable):
    // still preserve structural landmarks and group all child-frame nodes ONCE per `frame_id`.
    let mut lines = vec!["root".to_string()];
    let mut seen_structural = 0usize;
    for ax in ax_nodes {
        if ax.ignored || seen_structural >= 32 {
            continue;
        }
        if is_preserved_structural_role(&ax.role) {
            let role_label = canonical_structural_role(&ax.role);
            if !ax.name.is_empty() && !is_sensitive_ax_node(ax) {
                let clean = sanitize_tree_text(&ax.name, 140);
                let q = serde_json::to_string(&clean).unwrap_or_else(|_| "\"\"".to_string());
                lines.push(format!("  {role_label} {q}"));
            } else {
                lines.push(format!("  {role_label}"));
            }
            seen_structural += 1;
        } else if is_text_leaf_role(&ax.role) && !ax.name.is_empty() && !is_sensitive_ax_node(ax) {
            let clean = sanitize_tree_text(&ax.name, 160);
            if !clean.is_empty() {
                let q = serde_json::to_string(&clean).unwrap_or_else(|_| "\"\"".to_string());
                lines.push(format!("  text {q}"));
                seen_structural += 1;
            }
        }
    }

    let mut child_frame_groups: BTreeMap<String, Vec<&DomNodeSnapshot>> = BTreeMap::new();
    for node in &snapshot.interactive_elements {
        let child_fid = node
            .frame_id
            .as_deref()
            .filter(|fid| Some(*fid) != default_frame_id);
        if let Some(fid) = child_fid {
            child_frame_groups
                .entry(fid.to_string())
                .or_default()
                .push(node);
        } else {
            lines.push(format!("  {}", format_interactive_node_line(node)));
        }
    }

    for (fid, nodes) in child_frame_groups {
        let q = serde_json::to_string(&fid).unwrap_or_else(|_| "\"\"".to_string());
        lines.push(format!("  iframe {q}"));
        for node in nodes {
            lines.push(format!("    {}", format_interactive_node_line(node)));
        }
    }

    append_media_tree_lines(snapshot, &mut lines);
    lines.join("\n")
}

fn append_media_tree_lines(snapshot: &BrowserSnapshot, lines: &mut Vec<String>) {
    for media in &snapshot.media_elements {
        if lines.len() >= MAX_TREE_LINES {
            break;
        }
        let tag = if media.tag.trim().is_empty() {
            "media"
        } else {
            media.tag.trim()
        };
        let mut meta = Vec::new();
        if let Some(ref rid) = media.ref_id {
            if !rid.trim().is_empty() {
                meta.push(format!("ref={}", rid.trim()));
            }
        }
        meta.push(format!("ready={}", media.ready_state));
        meta.push(format!("net={}", media.network_state));
        if let Some(code) = media.error_code {
            if let Some(ref msg) = media.error_message {
                meta.push(format!("err={code}:{}", sanitize_tree_text(msg, 60)));
            } else {
                meta.push(format!("err={code}"));
            }
        }
        if media.video_width > 0 || media.video_height > 0 {
            meta.push(format!("{}x{}", media.video_width, media.video_height));
        }
        if media.paused {
            meta.push("paused".to_string());
        }
        if media.in_shadow_dom {
            meta.push("shadow".to_string());
        }
        let raw_src = if !media.current_src.trim().is_empty() {
            media.current_src.trim()
        } else {
            media.src.trim()
        };
        if raw_src.is_empty() {
            lines.push(format!("  {tag} [{}]", meta.join(", ")));
        } else {
            let redacted = crate::host_facts::redact_sensitive_url(raw_src);
            let clean = sanitize_tree_text(&redacted, 120);
            let q = serde_json::to_string(&clean).unwrap_or_else(|_| "\"\"".to_string());
            lines.push(format!("  {tag} {q} [{}]", meta.join(", ")));
        }
    }

    if let Some(ref uv) = snapshot.unsupported_video {
        if lines.len() < MAX_TREE_LINES {
            let mut parts = Vec::new();
            if !uv.codec_hint.trim().is_empty() {
                parts.push(format!("codec={}", sanitize_tree_text(&uv.codec_hint, 64)));
            }
            if !uv.src.trim().is_empty() {
                let redacted = crate::host_facts::redact_sensitive_url(uv.src.trim());
                parts.push(format!("src={}", sanitize_tree_text(&redacted, 120)));
            }
            let reason = sanitize_tree_text(&uv.reason, 140);
            let q = serde_json::to_string(&reason).unwrap_or_else(|_| "\"\"".to_string());
            if parts.is_empty() {
                lines.push(format!("  unsupported_video {q}"));
            } else {
                lines.push(format!("  unsupported_video {q} [{}]", parts.join(", ")));
            }
        }
    }
}
