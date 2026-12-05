//! Pure workflow DAG validation, SCC loop detection, Kahn tidy layout, and portable export (`OB-F18`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use openbot_contracts::workflows::{
    WORKFLOW_FILE_FORMAT, WORKFLOW_FILE_VERSION, WORKFLOW_FORMAT, WorkflowBranch, WorkflowEdge,
    WorkflowFieldValue, WorkflowGraph, WorkflowNode, WorkflowNodeKind, WorkflowPoint,
    WorkflowPortType, workflow_graph_has_unknown_key, workflow_loop_edges,
};
use serde_json::{Value, json};

pub const WORKFLOW_MAX_NODES: usize = 200;
pub const WORKFLOW_MAX_EDGES: usize = 400;
pub const WORKFLOW_MAX_STROKES: usize = 500;
pub const WORKFLOW_ZOOM_PRESETS: [f32; 6] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0];
pub const WORKFLOW_EXPORT_FORMAT: &str = WORKFLOW_FILE_FORMAT;
pub const WORKFLOW_EXPORT_VERSION: u32 = WORKFLOW_FILE_VERSION;
pub const WORKFLOW_DEFAULT_NODE_HEIGHT: f32 = 168.0;
pub const WORKFLOW_TIDY_COL_GAP: f64 = 430.0;
pub const WORKFLOW_TIDY_ROW_GAP: f64 = 270.0;

pub const WORKFLOW_STEP_KINDS: [WorkflowNodeKind; 9] = [
    WorkflowNodeKind::Trigger,
    WorkflowNodeKind::Prompt,
    WorkflowNodeKind::Asset,
    WorkflowNodeKind::Llm,
    WorkflowNodeKind::Agent,
    WorkflowNodeKind::Image,
    WorkflowNodeKind::Condition,
    WorkflowNodeKind::Approval,
    WorkflowNodeKind::Output,
];

pub const WORKFLOW_ALL_NODE_KIND_STRS: [&str; 12] = [
    "trigger",
    "prompt",
    "asset",
    "llm",
    "agent",
    "image",
    "condition",
    "approval",
    "output",
    "text",
    "note",
    "shape",
];

pub const WORKFLOW_ANNOTATION_KIND_STRS: [&str; 3] = ["text", "note", "shape"];

pub struct HeadlessWorkflowCanvas {
    pub title: String,
    pub pan_x: f32,
    pub pan_y: f32,
    pub zoom: f32,
    pub graph: WorkflowGraph,
    pub minimap_visible: bool,
    pub hud_visible: bool,
    pub tidy_applied: bool,
}

impl HeadlessWorkflowCanvas {
    pub fn with_sample_pipeline() -> Self {
        let make_node = |id: &str, kind: WorkflowNodeKind, x: f64, y: f64, fields: &[(&str, &str)]| {
            let mut map = BTreeMap::new();
            for &(k, v) in fields {
                map.insert(k.to_string(), WorkflowFieldValue::Text(v.to_string()));
            }
            WorkflowNode {
                id: id.to_string(),
                kind,
                at: WorkflowPoint { x, y },
                size: None,
                locked: None,
                fields: map,
                schedule: None,
            }
        };
        let mut graph = WorkflowGraph::default();
        graph.nodes = vec![
            make_node("n-trig", WorkflowNodeKind::Trigger, 60.0, 120.0, &[("trigger", "github"), ("event", "pr.opened")]),
            make_node("n-agent", WorkflowNodeKind::Agent, 380.0, 120.0, &[("agentId", "triage-bot"), ("task", "Audit diff & tests")]),
            make_node("n-cond", WorkflowNodeKind::Condition, 700.0, 120.0, &[("rule", "risk == high")]),
            make_node("n-appr", WorkflowNodeKind::Approval, 1020.0, 40.0, &[("question", "Approve production deploy?")]),
            make_node("n-out", WorkflowNodeKind::Output, 1340.0, 120.0, &[("target", "telegram"), ("message", "Deploy status updated")]),
            make_node("n-note", WorkflowNodeKind::Note, 60.0, 320.0, &[("text", "Human approval required for high-risk PRs")]),
        ];
        graph.edges = vec![
            WorkflowEdge { id: "e1".into(), from: "n-trig".into(), to: "n-agent".into(), port_type: WorkflowPortType::Text, branch: None },
            WorkflowEdge { id: "e2".into(), from: "n-agent".into(), to: "n-cond".into(), port_type: WorkflowPortType::Text, branch: None },
            WorkflowEdge { id: "e3".into(), from: "n-cond".into(), to: "n-appr".into(), port_type: WorkflowPortType::Text, branch: Some(WorkflowBranch::Yes) },
            WorkflowEdge { id: "e4".into(), from: "n-cond".into(), to: "n-out".into(), port_type: WorkflowPortType::Text, branch: Some(WorkflowBranch::No) },
            WorkflowEdge { id: "e5".into(), from: "n-appr".into(), to: "n-out".into(), port_type: WorkflowPortType::Text, branch: None },
        ];
        Self {
            title: "Release Triage Pipeline".to_string(),
            pan_x: 32.0,
            pan_y: 32.0,
            zoom: 1.0,
            graph,
            minimap_visible: false,
            hud_visible: true,
            tidy_applied: false,
        }
    }

    pub fn detect_loop_edges(&self) -> Vec<String> {
        workflow_loop_edges(&self.graph.nodes, &self.graph.edges)
            .into_iter()
            .collect()
    }

    pub fn load_graph_json(&mut self, graph_json: &Value) -> Result<(), String> {
        let parsed = parse_workflow_graph_json(graph_json)?;
        if parsed.nodes.len() > WORKFLOW_MAX_NODES {
            return Err(format!("too many workflow nodes (limit {WORKFLOW_MAX_NODES})"));
        }
        if parsed.edges.len() > WORKFLOW_MAX_EDGES {
            return Err(format!("too many workflow edges (limit {WORKFLOW_MAX_EDGES})"));
        }
        if parsed.strokes.len() > WORKFLOW_MAX_STROKES {
            return Err(format!("too many workflow strokes (limit {WORKFLOW_MAX_STROKES})"));
        }
        parsed.validate().map_err(|e| e.to_string())?;
        self.graph = parsed;
        self.tidy_applied = false;
        Ok(())
    }

    pub fn apply_tidy_layout(&mut self) {
        if self.graph.nodes.is_empty() {
            self.tidy_applied = true;
            return;
        }
        let loop_set: BTreeSet<String> = workflow_loop_edges(&self.graph.nodes, &self.graph.edges);
        let mut step_indices: Vec<usize> = Vec::new();
        let mut ann_indices: Vec<usize> = Vec::new();
        let mut id_to_idx: HashMap<String, usize> = HashMap::new();
        for (idx, node) in self.graph.nodes.iter().enumerate() {
            id_to_idx.insert(node.id.clone(), idx);
            if node.kind.is_step() {
                step_indices.push(idx);
            } else {
                ann_indices.push(idx);
            }
        }

        let step_set: HashSet<usize> = step_indices.iter().copied().collect();
        let mut indegree: HashMap<usize, usize> = step_indices.iter().map(|&i| (i, 0)).collect();
        let mut outgoing: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut incoming: HashMap<usize, Vec<usize>> = HashMap::new();
        for edge in &self.graph.edges {
            if loop_set.contains(&edge.id) || edge.from == edge.to {
                continue;
            }
            if let (Some(&u), Some(&v)) = (id_to_idx.get(&edge.from), id_to_idx.get(&edge.to))
                && step_set.contains(&u)
                && step_set.contains(&v)
            {
                outgoing.entry(u).or_default().push(v);
                incoming.entry(v).or_default().push(u);
                *indegree.entry(v).or_insert(0) += 1;
            }
        }

        let mut initial_roots: Vec<usize> = step_indices
            .iter()
            .copied()
            .filter(|i| indegree.get(i).copied().unwrap_or(0) == 0)
            .collect();
        initial_roots.sort_by(|&a, &b| {
            let na = &self.graph.nodes[a];
            let nb = &self.graph.nodes[b];
            na.at
                .x
                .total_cmp(&nb.at.x)
                .then_with(|| na.at.y.total_cmp(&nb.at.y))
                .then_with(|| na.id.cmp(&nb.id))
        });

        let mut layer: HashMap<usize, usize> = HashMap::new();
        let mut queue: VecDeque<usize> = initial_roots.into_iter().collect();
        let mut visited: HashSet<usize> = HashSet::new();
        while let Some(u) = queue.pop_front() {
            if !visited.insert(u) {
                continue;
            }
            let cur_layer = layer.get(&u).copied().unwrap_or(0);
            layer.insert(u, cur_layer);
            if let Some(children) = outgoing.get(&u) {
                for &v in children {
                    let next_layer = cur_layer + 1;
                    let entry = layer.entry(v).or_insert(0);
                    if next_layer > *entry {
                        *entry = next_layer;
                    }
                    if let Some(deg) = indegree.get_mut(&v) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            queue.push_back(v);
                        }
                    }
                }
            }
        }

        let max_assigned = layer.values().copied().max().unwrap_or(0);
        for &idx in &step_indices {
            if !visited.contains(&idx) {
                layer.insert(idx, max_assigned + 1);
            }
        }

        let mut columns: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &idx in &step_indices {
            let col = layer.get(&idx).copied().unwrap_or(0);
            columns.entry(col).or_default().push(idx);
        }

        let max_col_len = columns.values().map(Vec::len).max().unwrap_or(1);
        let total_height = ((max_col_len.saturating_sub(1)) as f64) * WORKFLOW_TIDY_ROW_GAP;
        let mut placed_y: HashMap<usize, f64> = HashMap::new();
        let mut max_bottom_y = 80.0_f64;

        for (col, mut rows) in columns {
            rows.sort_by(|&a, &b| {
                let bary = |idx: usize| -> f64 {
                    match incoming.get(&idx) {
                        Some(ps) if !ps.is_empty() => {
                            let sum: f64 = ps
                                .iter()
                                .filter_map(|p| placed_y.get(p).copied())
                                .sum();
                            let cnt = ps.iter().filter(|p| placed_y.contains_key(p)).count();
                            if cnt > 0 {
                                sum / (cnt as f64)
                            } else {
                                self.graph.nodes[idx].at.y
                            }
                        }
                        _ => self.graph.nodes[idx].at.y,
                    }
                };
                bary(a)
                    .total_cmp(&bary(b))
                    .then_with(|| self.graph.nodes[a].at.y.total_cmp(&self.graph.nodes[b].at.y))
                    .then_with(|| self.graph.nodes[a].id.cmp(&self.graph.nodes[b].id))
            });
            let col_height = ((rows.len().saturating_sub(1)) as f64) * WORKFLOW_TIDY_ROW_GAP;
            let y_offset = 80.0 + ((total_height - col_height) * 0.5).max(0.0);
            let x_pos = 80.0 + (col as f64) * WORKFLOW_TIDY_COL_GAP;
            for (row_idx, node_idx) in rows.into_iter().enumerate() {
                let y_pos = y_offset + (row_idx as f64) * WORKFLOW_TIDY_ROW_GAP;
                self.graph.nodes[node_idx].at = WorkflowPoint { x: x_pos, y: y_pos };
                placed_y.insert(node_idx, y_pos);
                max_bottom_y = max_bottom_y.max(y_pos + f64::from(WORKFLOW_DEFAULT_NODE_HEIGHT));
            }
        }

        ann_indices.sort_by(|&a, &b| self.graph.nodes[a].id.cmp(&self.graph.nodes[b].id));
        let ann_y = max_bottom_y + 96.0;
        for (i, node_idx) in ann_indices.into_iter().enumerate() {
            self.graph.nodes[node_idx].at = WorkflowPoint {
                x: 80.0 + (i as f64) * 280.0,
                y: ann_y,
            };
        }
        self.tidy_applied = true;
    }

    pub fn export_portable_json(&self) -> Value {
        let mut references = serde_json::Map::new();
        for node in &self.graph.nodes {
            if let Some(agent_id) = node.agent_id() {
                references.insert(
                    agent_id.to_string(),
                    json!({ "kind": "agent", "name": agent_id }),
                );
            }
            if let Some(WorkflowFieldValue::Text(channel_id)) = node.fields.get("channelId")
                && !channel_id.is_empty()
            {
                references.insert(
                    channel_id.clone(),
                    json!({ "kind": "channel", "name": channel_id }),
                );
            }
        }
        json!({
            "format": WORKFLOW_EXPORT_FORMAT,
            "version": WORKFLOW_EXPORT_VERSION,
            "graphFormat": WORKFLOW_FORMAT,
            "minAppVersion": "0.78.0",
            "title": self.title,
            "graph": self.graph,
            "references": references,
            "links": [],
            "assets": {},
        })
    }

    pub fn import_portable_json(&mut self, raw: &Value) -> Result<(), String> {
        let obj = raw
            .as_object()
            .ok_or_else(|| "portable workflow must be a JSON object".to_string())?;
        let fmt = obj.get("format").and_then(Value::as_str).unwrap_or("");
        if fmt != WORKFLOW_EXPORT_FORMAT {
            return Err(format!(
                "unsupported workflow export format '{fmt}': expected '{WORKFLOW_EXPORT_FORMAT}'"
            ));
        }
        let ver = obj.get("version").and_then(Value::as_u64).unwrap_or(0);
        if ver != u64::from(WORKFLOW_EXPORT_VERSION) {
            return Err(format!(
                "unsupported workflow export version {ver}: expected {WORKFLOW_EXPORT_VERSION}"
            ));
        }
        let graph_val = obj
            .get("graph")
            .ok_or_else(|| "portable workflow is missing 'graph' payload".to_string())?;
        if workflow_graph_has_unknown_key(graph_val) {
            return Err(
                "portable workflow graph contains unknown keys from a newer app version".to_string(),
            );
        }
        let parsed = parse_workflow_graph_json(graph_val)?;
        parsed.validate().map_err(|e| e.to_string())?;
        if let Some(title) = obj.get("title").and_then(Value::as_str) {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                self.title = trimmed.to_string();
            }
        }
        self.graph = parsed;
        self.tidy_applied = false;
        Ok(())
    }

    pub fn probe_summary(&self, export_workflow: bool) -> Value {
        let exported = export_workflow.then(|| self.export_portable_json());
        json!({
            "node_kinds": WORKFLOW_ALL_NODE_KIND_STRS,
            "step_kinds_count": WORKFLOW_STEP_KINDS.len(),
            "annotation_kinds": WORKFLOW_ANNOTATION_KIND_STRS,
            "loop_edges": self.detect_loop_edges(),
            "minimap": self.minimap_visible,
            "hud": self.hud_visible,
            "tidy_applied": self.tidy_applied,
            "exported_format": WORKFLOW_EXPORT_FORMAT,
            "exported_version": WORKFLOW_EXPORT_VERSION,
            "exported_workflow": exported,
            "zoom": self.zoom,
            "zoom_presets": WORKFLOW_ZOOM_PRESETS,
            "pan": [self.pan_x, self.pan_y],
            "node_count": self.graph.nodes.len(),
            "edge_count": self.graph.edges.len(),
            "stroke_count": self.graph.strokes.len(),
            "max_nodes": WORKFLOW_MAX_NODES,
            "max_edges": WORKFLOW_MAX_EDGES,
            "max_strokes": WORKFLOW_MAX_STROKES,
        })
    }
}

pub fn parse_workflow_graph_json(graph_json: &Value) -> Result<WorkflowGraph, String> {
    let mut normalized = graph_json.clone();
    if let Some(obj) = normalized.as_object_mut() {
        obj.entry("nodes").or_insert_with(|| json!([]));
        obj.entry("edges").or_insert_with(|| json!([]));
        obj.entry("strokes").or_insert_with(|| json!([]));
        if let Some(nodes) = obj.get_mut("nodes").and_then(Value::as_array_mut) {
            for node in nodes {
                if let Some(nobj) = node.as_object_mut() {
                    nobj.entry("fields").or_insert_with(|| json!({}));
                }
            }
        }
    }
    serde_json::from_value(normalized).map_err(|e| format!("invalid workflow graph JSON: {e}"))
}
