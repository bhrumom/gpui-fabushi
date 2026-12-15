//! Compact, deterministically ordered Accessibility `ElementTable`, 8-table ring buffer with
//! unchanged-delta detection, value-free pre-action freshness re-verification, spatial snapping,
//! and 3-tier `LiveTargetResolver` for Fabushi Computer Use.

use std::collections::VecDeque;

use gpui_telegram_proto::remote_control_contracts::AccessibilityNodeDto;
use serde::{Deserialize, Serialize};

pub const MAX_PROMPT_ELEMENTS: usize = 150;
pub const MAX_ELEMENT_TABLE_RING: usize = 8;
pub const MAX_ELEMENT_VALUE_CHARS: usize = 120;
pub const ELEMENT_FRAME_TOLERANCE_PT: f64 = 1.0;
pub const LIVE_TIER2_CANDIDATE_CAP: usize = 40;
pub const RAW_TOLERANCE_PX: i32 = 16;

/// Coordinate space used when rendering prompt element tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementCoordSpace {
    #[default]
    Pixels,
    Norm1000,
}

/// OS-agnostic raw accessibility node fed into [`CompactElementTable::build`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RawAccessibilityElement {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub enabled: bool,
    pub is_password: bool,
    pub pid: u32,
    pub rect_px: [i32; 4],
    pub rect_pt: [f64; 4],
    #[serde(default)]
    pub children: Vec<RawAccessibilityElement>,
}

impl RawAccessibilityElement {
    /// Converts a proto [`AccessibilityNodeDto`] subtree into [`RawAccessibilityElement`].
    pub fn from_proto_node(node: &AccessibilityNodeDto, pid: u32) -> Self {
        let rect_px = node.bounds.unwrap_or([0, 0, 0, 0]);
        let rect_pt = [rect_px[0] as f64, rect_px[1] as f64, rect_px[2] as f64, rect_px[3] as f64];
        let secure = is_secure_role(&node.role, None, false);
        Self {
            role: node.role.clone(),
            subrole: None,
            title: node.name.clone(),
            label: None,
            placeholder: None,
            id: (!node.element_id.trim().is_empty()).then(|| node.element_id.clone()),
            value: if secure { None } else { node.value.clone() },
            enabled: node.enabled.unwrap_or(true),
            is_password: secure,
            pid,
            rect_px,
            rect_pt,
            children: if secure {
                Vec::new()
            } else {
                node.children.iter().map(|c| Self::from_proto_node(c, pid)).collect()
            },
        }
    }
}

/// Returns true for password / secure-input fields across macOS AX, Windows UIA, and Linux AT-SPI.
pub fn is_secure_role(role: &str, subrole: Option<&str>, is_password: bool) -> bool {
    if is_password {
        return true;
    }
    let check = |raw: &str| {
        let l = raw.trim().to_ascii_lowercase();
        matches!(
            l.as_str(),
            "axsecuretextfield" | "securetextfield" | "password text" | "password_text"
                | "passwordtext" | "password" | "role_password_text"
        ) || l.contains("securetextfield")
            || l.contains("password text")
    };
    check(role) || subrole.map_or(false, check)
}

/// Normalizes OS-specific AX/UIA/AT-SPI role names into compact canonical role tags.
pub fn normalize_element_role(raw_role: &str) -> String {
    let lower = raw_role.trim().to_ascii_lowercase();
    let s = lower.strip_prefix("ax").unwrap_or(&lower);
    match s {
        "button" | "push button" | "pushbutton" | "splitbutton" | "toggle button"
        | "togglebutton" | "menubutton" | "popupbutton" | "disclosuretriangle" => "button",
        "textfield" | "textarea" | "searchfield" | "edit" | "entry" | "text field" | "field"
        | "document" => "field",
        "combobox" | "combo box" | "dropdown" => "combobox",
        "checkbox" | "check box" => "checkbox",
        "radiobutton" | "radio button" | "radio" => "radio",
        "menuitem" | "menu item" | "menubaritem" => "menuitem",
        "link" | "hyperlink" => "link",
        "tab" | "tabitem" | "page tab" => "tab",
        "slider" | "spinner" | "spin button" => "slider",
        "cell" | "table cell" | "dataitem" => "cell",
        "row" | "listitem" | "list item" | "treeitem" | "tree item" => "row",
        "statictext" | "static text" | "label" | "heading" | "text" => "text",
        "image" | "icon" => "image",
        other => return other.to_string(),
    }
    .to_string()
}

pub fn is_actionable_role(role: &str) -> bool {
    matches!(
        normalize_element_role(role).as_str(),
        "button" | "field" | "combobox" | "checkbox" | "radio" | "menuitem" | "link" | "tab"
            | "slider" | "cell" | "row"
    )
}

pub fn is_listable_role(role: &str) -> bool {
    is_actionable_role(role) || matches!(normalize_element_role(role).as_str(), "text" | "image")
}

/// Value-free pre-action snapshot verifying `pid`, `role`, `name`, and `frame_pt` within `±1.0 pt`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementSnapshot {
    pub role: String,
    pub name: String,
    pub frame_pt: [f64; 4],
    pub enabled: bool,
    pub pid: u32,
}

impl ElementSnapshot {
    pub fn canonical_name(
        title: Option<&str>,
        label: Option<&str>,
        placeholder: Option<&str>,
        id: Option<&str>,
    ) -> String {
        [title.unwrap_or(""), label.unwrap_or(""), placeholder.unwrap_or(""), id.unwrap_or("")]
            .join("\u{1f}")
    }
}

/// Reason a pre-action element freshness re-check failed (`stale_target`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ElementFreshnessError {
    ElementGone,
    PidMismatch { expected: u32, actual: u32 },
    RoleChanged { expected: String, actual: String },
    NameChanged { expected: String, actual: String },
    FrameShifted { axis: usize, expected: f64, actual: f64 },
}

/// Verifies `current` against `expected` on `pid`, `role`, `name`, and `frame_pt` (`±1.0 pt`),
/// deliberately ignoring `value` so typing into a field does not stale it.
pub fn verify_element_fresh(
    expected: &ElementSnapshot,
    current: Option<&ElementSnapshot>,
) -> Result<(), ElementFreshnessError> {
    let now = current.ok_or(ElementFreshnessError::ElementGone)?;
    if now.pid != expected.pid {
        return Err(ElementFreshnessError::PidMismatch { expected: expected.pid, actual: now.pid });
    }
    if now.role != expected.role {
        return Err(ElementFreshnessError::RoleChanged {
            expected: expected.role.clone(),
            actual: now.role.clone(),
        });
    }
    if now.name != expected.name {
        return Err(ElementFreshnessError::NameChanged {
            expected: expected.name.clone(),
            actual: now.name.clone(),
        });
    }
    for axis in 0..4 {
        let diff = (now.frame_pt[axis] - expected.frame_pt[axis]).abs();
        if diff > ELEMENT_FRAME_TOLERANCE_PT || !diff.is_finite() {
            return Err(ElementFreshnessError::FrameShifted {
                axis,
                expected: expected.frame_pt[axis],
                actual: now.frame_pt[axis],
            });
        }
    }
    Ok(())
}

/// One numbered entry inside a [`CompactElementTable`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactElement {
    pub n: u32,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub enabled: bool,
    pub actionable: bool,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub snapshot: ElementSnapshot,
}

impl CompactElement {
    pub const fn center_px(&self) -> (i32, i32) { (self.x + self.w / 2, self.y + self.h / 2) }
    pub const fn area_px(&self) -> i64 {
        (if self.w > 0 { self.w as i64 } else { 0 }) * (if self.h > 0 { self.h as i64 } else { 0 })
    }
    pub const fn contains_px(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
    pub fn display_name(&self) -> Option<&str> {
        self.title
            .as_deref()
            .or(self.label.as_deref())
            .or(self.placeholder.as_deref())
            .or(self.id.as_deref())
    }
    fn same_wire_fields(&self, o: &Self) -> bool {
        self.n == o.n && self.role == o.role && self.title == o.title && self.label == o.label
            && self.placeholder == o.placeholder && self.id == o.id && self.value == o.value
            && self.enabled == o.enabled && self.x == o.x && self.y == o.y && self.w == o.w
            && self.h == o.h
    }
}

/// Numbered, deterministically sorted accessibility element table bound to one frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactElementTable {
    pub table_id: String,
    pub frame_seq: u64,
    pub frame_w: u32,
    pub frame_h: u32,
    pub elements: Vec<CompactElement>,
    pub truncated: bool,
}

fn non_empty(opt: Option<&str>) -> Option<String> {
    let s = opt?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn collect_recursive(
    node: &RawAccessibilityElement,
    fw: i32,
    fh: i32,
    target_pid: Option<u32>,
    out: &mut Vec<CompactElement>,
) {
    if is_secure_role(&node.role, node.subrole.as_deref(), node.is_password) {
        return; // Exclude secure field AND its entire subtree.
    }
    if let Some(pid) = target_pid {
        if node.pid != pid { return; }
    }
    let role = normalize_element_role(&node.role);
    let [x, y, w, h] = node.rect_px;
    let (cx, cy) = (x + w / 2, y + h / 2);
    if w > 1 && h > 1 && cx >= 0 && cx < fw && cy >= 0 && cy < fh && is_listable_role(&role) {
        let title = non_empty(node.title.as_deref());
        let label = non_empty(node.label.as_deref());
        let placeholder = non_empty(node.placeholder.as_deref());
        let id = non_empty(node.id.as_deref());
        let value = non_empty(node.value.as_deref())
            .map(|v| v.chars().take(MAX_ELEMENT_VALUE_CHARS).collect::<String>());
        if title.is_some() || label.is_some() || placeholder.is_some() || id.is_some() || value.is_some() {
            let actionable = is_actionable_role(&role);
            let snapshot = ElementSnapshot {
                role: role.clone(),
                name: ElementSnapshot::canonical_name(
                    title.as_deref(), label.as_deref(), placeholder.as_deref(), id.as_deref(),
                ),
                frame_pt: node.rect_pt,
                enabled: node.enabled,
                pid: node.pid,
            };
            out.push(CompactElement {
                n: 0, role, title, label, placeholder, id, value,
                enabled: node.enabled, actionable, x, y, w, h, snapshot,
            });
        }
    }
    for child in &node.children {
        collect_recursive(child, fw, fh, target_pid, out);
    }
}

impl CompactElementTable {
    /// Builds a table sorted as enabled controls (0) -> disabled controls (1) -> text/images (2),
    /// bucketed by `y / 8` reading order and capped at `limit` (<= 150).
    pub fn build(
        table_id: impl Into<String>,
        frame_seq: u64,
        frame_w: u32,
        frame_h: u32,
        roots: &[RawAccessibilityElement],
        target_pid: Option<u32>,
        limit: usize,
    ) -> Self {
        let mut collected = Vec::new();
        for r in roots {
            collect_recursive(r, frame_w as i32, frame_h as i32, target_pid, &mut collected);
        }
        let mut indexed: Vec<(usize, CompactElement)> = collected.into_iter().enumerate().collect();
        indexed.sort_by_key(|(idx, el)| {
            let group: u8 = if el.actionable { if el.enabled { 0 } else { 1 } } else { 2 };
            (group, el.y.div_euclid(8), el.x, *idx)
        });
        let cap = limit.min(MAX_PROMPT_ELEMENTS);
        let truncated = indexed.len() > cap;
        let mut elements: Vec<CompactElement> = indexed.into_iter().take(cap).map(|(_, e)| e).collect();
        for (i, el) in elements.iter_mut().enumerate() {
            el.n = (i + 1) as u32;
        }
        Self { table_id: table_id.into(), frame_seq, frame_w, frame_h, elements, truncated }
    }

    pub fn same_table(&self, other: &Self) -> bool {
        self.frame_w == other.frame_w
            && self.frame_h == other.frame_h
            && self.elements.len() == other.elements.len()
            && self.elements.iter().zip(other.elements.iter()).all(|(a, b)| a.same_wire_fields(b))
    }

    pub fn get(&self, n: u32) -> Option<&CompactElement> {
        (n > 0).then(|| self.elements.get((n - 1) as usize).filter(|e| e.n == n)).flatten()
    }

    /// Renders `#N role "name" = "value" (disabled) @cx,cy` in `Pixels` or `Norm1000`.
    pub fn render_prompt_table(&self, coord_space: ElementCoordSpace) -> String {
        self.elements
            .iter()
            .map(|el| {
                let (rcx, rcy) = el.center_px();
                let (cx, cy) = match coord_space {
                    ElementCoordSpace::Pixels => (rcx, rcy),
                    ElementCoordSpace::Norm1000 => (
                        scale_norm1000(rcx, self.frame_w),
                        scale_norm1000(rcy, self.frame_h),
                    ),
                };
                let mut line = format!("#{} {}", el.n, el.role);
                if let Some(name) = el.display_name() {
                    line.push_str(&format!(" \"{}\"", escape_inline(name)));
                }
                if let Some(val) = el.value.as_deref() {
                    line.push_str(&format!(" = \"{}\"", escape_inline(val)));
                }
                if !el.enabled {
                    line.push_str(" (disabled)");
                }
                line.push_str(&format!(" @{cx},{cy}"));
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn snap_point_to_element(&self, x: i32, y: i32) -> Option<&CompactElement> {
        self.elements
            .iter()
            .filter(|e| e.actionable && e.contains_px(x, y))
            .min_by_key(|e| (e.area_px(), e.n))
            .or_else(|| self.smallest_element_under(x, y))
    }

    pub fn smallest_element_under(&self, x: i32, y: i32) -> Option<&CompactElement> {
        self.elements.iter().filter(|e| e.contains_px(x, y)).min_by_key(|e| (e.area_px(), e.n))
    }
}

fn scale_norm1000(v: i32, dim: u32) -> i32 {
    if dim == 0 { 0 } else { ((v as i64 * 1000) / (dim as i64)).clamp(0, 1000) as i32 }
}

fn escape_inline(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\n', '\r'], " ")
}

/// Result of publishing a table into [`ElementTableRing`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ElementTablePublish {
    Full(CompactElementTable),
    Unchanged { table_id: String, frame_seq: u64, frame_w: u32, frame_h: u32 },
}

/// Bounded ring of the last 8 numbered element tables with automatic unchanged-table diffing.
#[derive(Debug, Clone)]
pub struct ElementTableRing {
    capacity: usize,
    next_id: u64,
    tables: VecDeque<CompactElementTable>,
}

impl Default for ElementTableRing {
    fn default() -> Self { Self::new(MAX_ELEMENT_TABLE_RING) }
}

impl ElementTableRing {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self { capacity: cap, next_id: 1, tables: VecDeque::with_capacity(cap) }
    }

    pub fn latest(&self) -> Option<&CompactElementTable> { self.tables.back() }
    pub fn len(&self) -> usize { self.tables.len() }
    pub fn is_empty(&self) -> bool { self.tables.is_empty() }
    pub fn clear(&mut self) { self.tables.clear(); }

    pub fn push_from_raw(
        &mut self,
        frame_seq: u64,
        frame_w: u32,
        frame_h: u32,
        roots: &[RawAccessibilityElement],
        target_pid: Option<u32>,
        limit: usize,
    ) -> ElementTablePublish {
        let id = format!("e{}", self.next_id);
        let candidate = CompactElementTable::build(id, frame_seq, frame_w, frame_h, roots, target_pid, limit);
        if let Some(last) = self.tables.back_mut() {
            if last.same_table(&candidate) {
                last.frame_seq = frame_seq;
                return ElementTablePublish::Unchanged {
                    table_id: last.table_id.clone(),
                    frame_seq,
                    frame_w,
                    frame_h,
                };
            }
        }
        self.next_id += 1;
        if self.tables.len() >= self.capacity {
            self.tables.pop_front();
        }
        self.tables.push_back(candidate.clone());
        ElementTablePublish::Full(candidate)
    }

    pub fn lookup(&self, table_id: &str, n: u32) -> Option<&CompactElement> {
        self.tables.iter().rev().find(|t| t.table_id == table_id).and_then(|t| t.get(n))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier1Match {
    pub element_n: u32,
    pub center_px: (i32, i32),
    pub score: f64,
    pub matched_role: String,
    pub matched_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier2CandidateList {
    pub candidates: Vec<String>,
    pub element_ids: Vec<u32>,
    pub includes_none_option: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VisionCoordCheck {
    Accepted {
        x: i32,
        y: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapped_element_n: Option<u32>,
    },
    RejectedUngrounded {
        x: i32,
        y: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nearest_distance_px: Option<i32>,
    },
}

/// 3-tier Live target resolver:
/// Tier 1 (AX fuzzy + ordinals) -> Tier 2 (top-40 + `"none of these"`) -> Tier 3 (`±16px` guard).
pub struct LiveTargetResolver;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ordinal { Index(usize), Last }

impl LiveTargetResolver {
    pub fn tier1_fuzzy_match(query: &str, table: &CompactElementTable) -> Option<Tier1Match> {
        let tokens = tokenize_words(query);
        if tokens.is_empty() || table.elements.is_empty() {
            return None;
        }
        let (mut want_role, mut ordinal, mut stems) = (None, None, Vec::new());
        for tok in &tokens {
            if is_stopword(tok) { continue; }
            if ordinal.is_none() {
                if let Some(o) = parse_ordinal(tok) { ordinal = Some(o); continue; }
            }
            if want_role.is_none() {
                if let Some(r) = parse_role_keyword(tok) { want_role = Some(r); continue; }
            }
            let st = stem_word(tok);
            if !st.is_empty() { stems.push(st); }
        }

        if let Some(ord) = ordinal {
            let mut pool: Vec<&CompactElement> = table
                .elements
                .iter()
                .filter(|el| {
                    want_role.map_or(true, |r| el.role == r)
                        && (stems.is_empty() || {
                            let hay = element_stems(el);
                            stems.iter().any(|q| hay.iter().any(|h| h == q || h.contains(q.as_str())))
                        })
                })
                .collect();
            if pool.is_empty()
                && !stems.is_empty()
                && stems.iter().all(|s| matches!(s.as_str(), "result" | "item" | "option" | "entr"))
            {
                pool = table
                    .elements
                    .iter()
                    .filter(|el| want_role.map_or(matches!(el.role.as_str(), "row" | "link" | "button" | "cell"), |r| el.role == r))
                    .collect();
            }
            pool.sort_by_key(|el| (el.y.div_euclid(8), el.x, el.n));
            let picked = match ord { Ordinal::Index(i) => pool.get(i).copied(), Ordinal::Last => pool.last().copied() }?;
            return Some(Tier1Match {
                element_n: picked.n,
                center_px: picked.center_px(),
                score: 0.95,
                matched_role: picked.role.clone(),
                matched_label: picked.display_name().unwrap_or("").to_string(),
            });
        }

        if stems.is_empty() && want_role.is_none() {
            return None;
        }
        let query_norm = stems.join(" ");
        let mut best: Option<(f64, &CompactElement)> = None;
        for el in &table.elements {
            let hay = element_stems(el);
            let role_hit = want_role.map_or(false, |r| el.role == r);
            if want_role.is_some() && !role_hit && stems.is_empty() {
                continue;
            }
            let mut score = 0.0;
            if !stems.is_empty() {
                let hits = stems
                    .iter()
                    .filter(|q| hay.iter().any(|h| h == *q || h.starts_with(q.as_str()) || q.starts_with(h.as_str())))
                    .count();
                if hits == 0 { continue; }
                score += (hits as f64) / (stems.len() as f64);
                let label_low = el.display_name().unwrap_or("").to_ascii_lowercase();
                if label_low == query_norm { score += 0.35; } else if label_low.contains(&query_norm) { score += 0.15; }
            } else if role_hit {
                score += 0.65;
            }
            if role_hit { score += 0.25; }
            if el.enabled { score += 0.05; }
            if score >= 0.55 {
                let replace = best.map_or(true, |(bs, be)| {
                    score > bs + f64::EPSILON || ((score - bs).abs() <= f64::EPSILON && el.n < be.n)
                });
                if replace { best = Some((score, el)); }
            }
        }
        best.map(|(score, el)| Tier1Match {
            element_n: el.n,
            center_px: el.center_px(),
            score,
            matched_role: el.role.clone(),
            matched_label: el.display_name().unwrap_or("").to_string(),
        })
    }

    pub fn tier2_disambiguation_candidates(table: &CompactElementTable, cap: usize) -> Tier2CandidateList {
        let mut sorted: Vec<&CompactElement> = table.elements.iter().collect();
        sorted.sort_by_key(|el| (el.y.div_euclid(8), el.x, el.n));
        let limit = cap.min(LIVE_TIER2_CANDIDATE_CAP);
        let mut candidates = Vec::with_capacity(limit + 1);
        let mut element_ids = Vec::with_capacity(limit);
        for el in sorted.into_iter().take(limit) {
            let (cx, cy) = el.center_px();
            candidates.push(format!("#{} {} \"{}\" @{},{}", el.n, el.role, el.display_name().unwrap_or(""), cx, cy));
            element_ids.push(el.n);
        }
        candidates.push("none of these".to_string());
        Tier2CandidateList { candidates, element_ids, includes_none_option: true }
    }

    pub fn tier3_verify_coordinate(
        raw_x: i32,
        raw_y: i32,
        reference_points: &[(i32, i32, Option<u32>)],
        tolerance_px: i32,
    ) -> VisionCoordCheck {
        let tol = tolerance_px.max(0);
        let nearest = reference_points
            .iter()
            .map(|&(rx, ry, n)| (((raw_x - rx) as f64).hypot((raw_y - ry) as f64).round() as i32, n))
            .min_by_key(|&(d, _)| d);
        match nearest {
            Some((d, snapped_element_n)) if d <= tol => {
                VisionCoordCheck::Accepted { x: raw_x, y: raw_y, snapped_element_n }
            }
            Some((d, _)) => VisionCoordCheck::RejectedUngrounded {
                x: raw_x, y: raw_y, nearest_distance_px: Some(d),
            },
            None => VisionCoordCheck::RejectedUngrounded {
                x: raw_x, y: raw_y, nearest_distance_px: None,
            },
        }
    }
}

fn tokenize_words(s: &str) -> Vec<String> {
    let (mut out, mut cur) = (Vec::new(), String::new());
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() { cur.push(lc); }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() { out.push(cur); }
    out
}

fn is_stopword(w: &str) -> bool {
    matches!(w, "the" | "a" | "an" | "of" | "to" | "on" | "in" | "at" | "for" | "this" | "that" | "click" | "press" | "open" | "select")
}

fn parse_ordinal(w: &str) -> Option<Ordinal> {
    match w {
        "first" | "1st" => Some(Ordinal::Index(0)),
        "second" | "2nd" => Some(Ordinal::Index(1)),
        "third" | "3rd" => Some(Ordinal::Index(2)),
        "fourth" | "4th" => Some(Ordinal::Index(3)),
        "fifth" | "5th" => Some(Ordinal::Index(4)),
        "sixth" | "6th" => Some(Ordinal::Index(5)),
        "seventh" | "7th" => Some(Ordinal::Index(6)),
        "eighth" | "8th" => Some(Ordinal::Index(7)),
        "ninth" | "9th" => Some(Ordinal::Index(8)),
        "tenth" | "10th" => Some(Ordinal::Index(9)),
        "last" => Some(Ordinal::Last),
        _ => None,
    }
}

fn parse_role_keyword(w: &str) -> Option<&'static str> {
    match w {
        "button" | "buttons" | "btn" => Some("button"),
        "field" | "fields" | "input" | "textbox" | "box" => Some("field"),
        "tab" | "tabs" => Some("tab"),
        "menu" | "menuitem" => Some("menuitem"),
        "link" | "links" => Some("link"),
        "checkbox" | "check" => Some("checkbox"),
        "radio" => Some("radio"),
        "combobox" | "dropdown" => Some("combobox"),
        "slider" => Some("slider"),
        "row" | "rows" => Some("row"),
        "cell" | "cells" => Some("cell"),
        _ => None,
    }
}

fn stem_word(w: &str) -> String {
    if w.len() > 4 && w.ends_with("ing") { w[..w.len() - 3].to_string() }
    else if w.len() > 3 && (w.ends_with("es") || w.ends_with("ed")) { w[..w.len() - 2].to_string() }
    else if w.len() > 3 && w.ends_with('s') { w[..w.len() - 1].to_string() }
    else { w.to_string() }
}

fn element_stems(el: &CompactElement) -> Vec<String> {
    [el.title.as_deref(), el.label.as_deref(), el.placeholder.as_deref(), el.id.as_deref(), el.value.as_deref()]
        .into_iter()
        .flatten()
        .flat_map(tokenize_words)
        .map(|t| stem_word(&t))
        .collect()
}
