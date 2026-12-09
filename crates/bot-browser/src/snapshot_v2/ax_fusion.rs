//! Hybrid AXTree + DOM fusion, sensitive AX-node redaction, and validated stable locators.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::compact_snapshot_tree;
use crate::types::{BrowserSnapshot, DomNodeSnapshot};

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
/// into [`AxNodeSummary`] records.
pub fn parse_cdp_ax_tree(ax_response: &Value) -> Vec<AxNodeSummary> {
    let Some(nodes) = ax_response.get("nodes").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let node_id = node
            .get("nodeId")
            .and_then(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
            .unwrap_or_default();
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
            .map(ToString::to_string);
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
            child_ids,
            disabled,
            expanded,
            selected,
        });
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
            | "canvas"
            | "svg_root"
            | "svgroot"
            | "image"
            | "img"
            | "table"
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
    )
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
            return Some(format!("loc=css:#{id}"));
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
        && sel.len() <= 140
    {
        return Some(format!("loc=css:{sel}"));
    }
    None
}

/// Validates candidate `stable_locator` strings across `nodes`, clearing any duplicate/ambiguous
/// or sentinel (`unstable`/`ambiguous`) locators so every advertised `stable_locator` uniquely
/// identifies a single node in the snapshot.
pub fn validate_candidate_stable_locators(nodes: &mut [DomNodeSnapshot]) {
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
            if counts.get(loc.trim()).copied().unwrap_or(0) != 1 {
                node.stable_locator = None;
            }
        }
    }
}

/// Fuses CDP `Accessibility.getFullAXTree` nodes into a redacted [`BrowserSnapshot`]:
/// - Enriches DOM nodes with AX `backend_node_id`, `role`, `aria_label`, `frame_id`, `disabled`,
///   `expanded`, and `selected`.
/// - Surfaces actionable AX-only nodes (e.g. closed Shadow DOM or cross-origin OOPIF iframe
///   controls) with strict sensitive-field redaction.
/// - Validates candidate `stable_locator` uniqueness when `include_stable_locators` is enabled.
/// - Generates a compacted semantic tree in `snapshot.compact_tree` when `include_compact_tree` is
///   enabled.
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

    let mut ax_by_backend: HashMap<i64, &AxNodeSummary> = HashMap::new();
    let mut ax_by_role_name: HashMap<(String, String), std::collections::VecDeque<&AxNodeSummary>> =
        HashMap::new();
    for ax in ax_nodes {
        if ax.ignored {
            continue;
        }
        if let Some(bid) = ax.backend_dom_node_id {
            ax_by_backend.insert(bid, ax);
        }
        if !ax.role.is_empty() && !ax.name.is_empty() {
            ax_by_role_name
                .entry((ax.role.clone(), ax.name.to_ascii_lowercase()))
                .or_default()
                .push_back(ax);
        }
    }

    let mut matched_backends: HashSet<i64> = HashSet::new();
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
            .or_else(|| {
                (!node.text.trim().is_empty()).then_some(node.text.as_str())
            })
            .or_else(|| node.placeholder.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !role.is_empty() && !candidate_name.is_empty() && node.frame_id == default_fid {
            main_frame_dom_role_names.insert((role.clone(), candidate_name.clone()));
        }

        let matched_ax = node
            .backend_node_id
            .and_then(|bid| ax_by_backend.get(&bid).copied())
            .or_else(|| {
                if candidate_name.is_empty() {
                    return None;
                }
                let queue = ax_by_role_name.get_mut(&(role.clone(), candidate_name.clone()))?;
                while let Some(ax) = queue.pop_front() {
                    if let Some(bid) = ax.backend_dom_node_id {
                        if matched_backends.contains(&bid) {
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
                matched_backends.insert(bid);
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

    // Surface actionable AX-only nodes (e.g. closed shadow roots or cross-origin OOPIF iframes)
    // that were invisible to the main-document DOM querySelector walk.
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
        if matched_backends.contains(&bid) {
            continue;
        }
        let is_cross_frame = ax.frame_id.is_some() && ax.frame_id != default_fid;
        if ax.name.is_empty() && !is_cross_frame {
            continue;
        }
        if !is_cross_frame
            && main_frame_dom_role_names.contains(&(ax.role.clone(), ax.name.to_ascii_lowercase()))
        {
            continue;
        }
        matched_backends.insert(bid);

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
            stable_locator: None,
            ..DomNodeSnapshot::default()
        });
        next_idx += 1;
    }

    if include_stable_locators {
        validate_candidate_stable_locators(&mut snapshot.interactive_elements);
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

fn build_semantic_snapshot_tree(
    snapshot: &BrowserSnapshot,
    ax_nodes: &[AxNodeSummary],
    default_frame_id: Option<&str>,
) -> String {
    let mut lines = Vec::new();
    lines.push("root".to_string());

    // Emit structural/media landmarks captured by AXTree (iframe, canvas, svg_root, image, table).
    let mut seen_structural = 0usize;
    for ax in ax_nodes {
        if ax.ignored || seen_structural >= 32 {
            continue;
        }
        if is_preserved_structural_role(&ax.role) {
            let role_label = if ax.role == "svgroot" {
                "svg_root"
            } else if ax.role == "img" {
                "image"
            } else {
                ax.role.as_str()
            };
            if !ax.name.is_empty() && !is_sensitive_ax_node(ax) {
                let q = serde_json::to_string(&ax.name).unwrap_or_else(|_| "\"\"".to_string());
                lines.push(format!("  {role_label} {q}"));
            } else {
                lines.push(format!("  {role_label}"));
            }
            seen_structural += 1;
        }
    }

    for node in &snapshot.interactive_elements {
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
            candidate.chars().take(120).collect()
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
        let in_child_frame = node
            .frame_id
            .as_deref()
            .is_some_and(|fid| Some(fid) != default_frame_id);
        let indent = if in_child_frame { "    " } else { "  " };
        if in_child_frame {
            lines.push(format!(
                "  iframe {}",
                serde_json::to_string(node.frame_id.as_deref().unwrap_or("")).unwrap_or_default()
            ));
        }
        let meta_str = format!("[{}]", meta.join(", "));
        if display_name.is_empty() {
            lines.push(format!("{indent}{role} {meta_str}"));
        } else {
            let q = serde_json::to_string(&display_name).unwrap_or_else(|_| "\"\"".to_string());
            lines.push(format!("{indent}{role} {q} {meta_str}"));
        }
    }

    lines.join("\n")
}
