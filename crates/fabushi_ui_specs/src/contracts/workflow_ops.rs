//! Pure-Rust workflow status enums, library summaries, portable constants, and graph validation/SCC loop ops.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::limits::non_null_option;
use super::workflows::{
    WorkflowBranch, WorkflowEdge, WorkflowGraph, WorkflowGraphProblem, WorkflowNode,
    WorkflowNodeKind, WorkflowPoint,
};

pub const WORKFLOW_FORMAT: u32 = 3;
pub const WORKFLOW_FILE_FORMAT: &str = "fabushi.workflow";
pub const LEGACY_WORKFLOW_FILE_FORMAT: &str = "openbot.workflow";
pub const WORKFLOW_FILE_VERSION: u32 = 1;
pub const WORKFLOW_FILE_EXTENSION: &str = "fabushi-workflow.json";
pub const WORKFLOW_MAX_VERSIONS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowRunStatus {
    Running,
    Approval,
    Stopping,
    Done,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowStepStatus {
    Running,
    Approval,
    Done,
    Failed,
    Stopped,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowVersionKind {
    Auto,
    Restore,
    Run,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowLastRunSummary {
    pub status: WorkflowRunStatus,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSummary {
    pub id: String,
    pub title: String,
    pub steps: u32,
    pub updated_at: String,
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub last_run: Option<WorkflowLastRunSummary>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub paused: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDetail {
    pub summary: WorkflowSummary,
    pub graph: WorkflowGraph,
    #[serde(default)]
    pub revision: u64,
}

pub fn workflow_edge_problem(
    from: &WorkflowNode,
    to: &WorkflowNode,
    edge: &WorkflowEdge,
) -> Option<WorkflowGraphProblem> {
    if !from.kind.is_step() || !to.kind.is_step() {
        return Some(WorkflowGraphProblem::Annotation);
    }
    if !from.kind.ports().outputs.contains(&edge.port_type)
        || !to.kind.ports().inputs.contains(&edge.port_type)
    {
        return Some(WorkflowGraphProblem::Port);
    }
    if from.kind == WorkflowNodeKind::Condition {
        if edge.branch.is_none() {
            return Some(WorkflowGraphProblem::ConditionBranch);
        }
        return None;
    }
    edge.branch.map(|_| WorkflowGraphProblem::Branch)
}

pub fn workflow_graph_problem_at(
    graph: &WorkflowGraph,
) -> Option<(WorkflowGraphProblem, WorkflowEdge)> {
    let nodes: HashMap<&str, &WorkflowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut seen = HashSet::new();
    for edge in &graph.edges {
        let (Some(from), Some(to)) = (nodes.get(edge.from.as_str()), nodes.get(edge.to.as_str()))
        else {
            return Some((WorkflowGraphProblem::Port, edge.clone()));
        };
        if let Some(problem) = workflow_edge_problem(from, to, edge) {
            return Some((problem, edge.clone()));
        }
        let branch_key = edge.branch.map_or("", WorkflowBranch::as_str);
        let key = format!(
            "{}\0{}\0{}\0{branch_key}",
            edge.from,
            edge.to,
            edge.port_type.as_str()
        );
        if !seen.insert(key) {
            return Some((WorkflowGraphProblem::Duplicate, edge.clone()));
        }
    }
    None
}

pub fn workflow_graph_problem(graph: &WorkflowGraph) -> Option<WorkflowGraphProblem> {
    workflow_graph_problem_at(graph).map(|(p, _)| p)
}

fn reached_by<'a>(
    origin: &'a str,
    adj: &HashMap<&'a str, Vec<&'a WorkflowEdge>>,
    forward: bool,
) -> HashSet<&'a str> {
    let mut seen = HashSet::from([origin]);
    let mut stack = vec![origin];
    while let Some(id) = stack.pop() {
        if let Some(list) = adj.get(id) {
            for edge in list {
                let target = if forward {
                    edge.to.as_str()
                } else {
                    edge.from.as_str()
                };
                if seen.insert(target) {
                    stack.push(target);
                }
            }
        }
    }
    seen
}

/// SCC + top-left entry back-edge loop detector for workflow canvases.
pub fn workflow_loop_edges<'a>(
    nodes: &'a [WorkflowNode],
    edges: &'a [WorkflowEdge],
) -> BTreeSet<String> {
    let mut loops: BTreeSet<String> = edges
        .iter()
        .filter(|e| e.from == e.to)
        .map(|e| e.id.clone())
        .collect();

    let mut out_adj: HashMap<&str, Vec<&WorkflowEdge>> = HashMap::new();
    let mut in_adj: HashMap<&str, Vec<&WorkflowEdge>> = HashMap::new();
    let mut entered: HashSet<&str> = HashSet::new();
    for e in edges {
        out_adj.entry(e.from.as_str()).or_default().push(e);
        in_adj.entry(e.to.as_str()).or_default().push(e);
        entered.insert(e.to.as_str());
    }

    let starts: Vec<&str> = nodes
        .iter()
        .filter(|n| !entered.contains(n.id.as_str()))
        .chain(nodes.iter().filter(|n| entered.contains(n.id.as_str())))
        .map(|n| n.id.as_str())
        .collect();

    let mut order: HashMap<&str, usize> = HashMap::new();
    let mut open: HashSet<&str> = HashSet::new();
    let mut cyclic = false;
    for start in starts {
        if order.contains_key(start) {
            continue;
        }
        order.insert(start, order.len());
        open.insert(start);
        let mut stack: Vec<(&str, usize)> = vec![(start, 0)];
        while let Some((top_id, idx)) = stack.last_mut() {
            let cur_id = *top_id;
            let next_edge = out_adj.get(cur_id).and_then(|v| v.get(*idx)).copied();
            let Some(edge) = next_edge else {
                stack.pop();
                open.remove(cur_id);
                continue;
            };
            *idx += 1;
            let to = edge.to.as_str();
            if open.contains(to) {
                cyclic = true;
            } else if !order.contains_key(to) {
                let next_ord = order.len();
                order.insert(to, next_ord);
                open.insert(to);
                stack.push((to, 0));
            }
        }
    }
    if !cyclic {
        return loops;
    }

    let place: HashMap<&'a str, WorkflowPoint> =
        nodes.iter().map(|n| (n.id.as_str(), n.at)).collect();
    let first_reached = |ids: &[&'a str]| -> &'a str {
        ids.iter()
            .copied()
            .min_by_key(|id| order.get(id).copied().unwrap_or(usize::MAX))
            .expect("non-empty loop group")
    };
    let top_left = |ids: &[&'a str]| -> Vec<&'a str> {
        let min_x = ids
            .iter()
            .filter_map(|id| place.get(id).map(|p| p.x))
            .fold(f64::INFINITY, f64::min);
        let left: Vec<&'a str> = ids
            .iter()
            .copied()
            .filter(|id| place.get(id).is_some_and(|p| (p.x - min_x).abs() == 0.0))
            .collect();
        let min_y = left
            .iter()
            .filter_map(|id| place.get(id).map(|p| p.y))
            .fold(f64::INFINITY, f64::min);
        left.into_iter()
            .filter(|id| place.get(id).is_some_and(|p| (p.y - min_y).abs() == 0.0))
            .collect()
    };

    let initial_group: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let mut pending: Vec<Vec<&str>> = vec![initial_group];
    while let Some(group) = pending.pop() {
        let group_set: HashSet<&str> = group.iter().copied().collect();
        let inside: Vec<&WorkflowEdge> = edges
            .iter()
            .filter(|e| {
                group_set.contains(e.from.as_str())
                    && group_set.contains(e.to.as_str())
                    && !loops.contains(e.id.as_str())
            })
            .collect();
        let mut inside_out: HashMap<&str, Vec<&WorkflowEdge>> = HashMap::new();
        let mut inside_in: HashMap<&str, Vec<&WorkflowEdge>> = HashMap::new();
        for &e in &inside {
            inside_out.entry(e.from.as_str()).or_default().push(e);
            inside_in.entry(e.to.as_str()).or_default().push(e);
        }
        let mut placed: HashSet<&str> = HashSet::new();
        for &id in &group {
            if placed.contains(id) {
                continue;
            }
            let behind = reached_by(id, &inside_in, false);
            let forward = reached_by(id, &inside_out, true);
            let scc: Vec<&str> = group
                .iter()
                .copied()
                .filter(|each| forward.contains(each) && behind.contains(each))
                .collect();
            for &each in &scc {
                placed.insert(each);
            }
            if scc.len() > 1 {
                let scc_set: HashSet<&str> = scc.iter().copied().collect();
                let entries: Vec<&str> = scc
                    .iter()
                    .copied()
                    .filter(|nid| {
                        in_adj.get(nid).is_some_and(|list| {
                            list.iter().any(|e| !scc_set.contains(e.from.as_str()))
                        })
                    })
                    .collect();
                let start = if !entries.is_empty() {
                    let tl = top_left(&entries);
                    first_reached(if tl.is_empty() { &entries } else { &tl })
                } else {
                    first_reached(&scc)
                };
                for &e in &inside {
                    if e.to == start && scc_set.contains(e.from.as_str()) {
                        loops.insert(e.id.clone());
                    }
                }
                pending.push(scc);
            }
        }
    }
    loops
}

fn object_has_only(value: &serde_json::Value, allowed: &[&str]) -> bool {
    let Some(obj) = value.as_object() else {
        return true;
    };
    obj.keys().all(|k| allowed.contains(&k.as_str()))
}

fn list_has_only<F>(value: Option<&serde_json::Value>, allowed: &[&str], each: F) -> bool
where
    F: Fn(&serde_json::Value) -> bool,
{
    let Some(arr) = value.and_then(serde_json::Value::as_array) else {
        return true;
    };
    arr.iter()
        .all(|item| object_has_only(item, allowed) && each(item))
}

/// Checks whether a raw workflow graph JSON object contains keys unknown to this format version.
pub fn workflow_graph_has_unknown_key(graph: &serde_json::Value) -> bool {
    let Some(obj) = graph.as_object() else {
        return false;
    };
    const GRAPH_KEYS: [&str; 3] = ["nodes", "edges", "strokes"];
    const NODE_KEYS: [&str; 7] = ["id", "kind", "at", "size", "locked", "fields", "schedule"];
    const SIZE_KEYS: [&str; 3] = ["width", "height", "font"];
    const EDGE_KEYS: [&str; 5] = ["id", "from", "to", "type", "branch"];
    const STROKE_KEYS: [&str; 5] = ["id", "brush", "color", "width", "points"];

    !(obj.keys().all(|k| GRAPH_KEYS.contains(&k.as_str()))
        && list_has_only(obj.get("nodes"), &NODE_KEYS, |node| {
            node.as_object().is_none_or(|n| {
                n.get("size")
                    .is_none_or(|size| object_has_only(size, &SIZE_KEYS))
            })
        })
        && list_has_only(obj.get("edges"), &EDGE_KEYS, |_| true)
        && list_has_only(obj.get("strokes"), &STROKE_KEYS, |_| true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::workflows::WorkflowPortType;
    use std::collections::BTreeMap;

    fn node(id: &str, kind: WorkflowNodeKind, x: f64, y: f64) -> WorkflowNode {
        WorkflowNode {
            id: id.to_string(),
            kind,
            at: WorkflowPoint { x, y },
            size: None,
            locked: None,
            fields: BTreeMap::new(),
            schedule: None,
        }
    }

    #[test]
    fn run_node_json_port_and_scc_loop_detection_work() {
        let a = node("n1", WorkflowNodeKind::Trigger, 0.0, 0.0);
        let b = node("n2", WorkflowNodeKind::Run, 300.0, 0.0);
        let c = node("n3", WorkflowNodeKind::Output, 600.0, 0.0);
        let e1 = WorkflowEdge {
            id: "e1".to_string(),
            from: "n1".to_string(),
            to: "n2".to_string(),
            port_type: WorkflowPortType::Json,
            branch: None,
        };
        let e2 = WorkflowEdge {
            id: "e2".to_string(),
            from: "n2".to_string(),
            to: "n3".to_string(),
            port_type: WorkflowPortType::Json,
            branch: None,
        };
        let e_back = WorkflowEdge {
            id: "e3".to_string(),
            from: "n3".to_string(),
            to: "n2".to_string(),
            port_type: WorkflowPortType::Json,
            branch: None,
        };
        assert_eq!(workflow_edge_problem(&a, &b, &e1), None);
        assert_eq!(workflow_edge_problem(&b, &c, &e2), None);
        let loops = workflow_loop_edges(&[a, b, c], &[e1, e2, e_back]);
        assert!(loops.contains("e3"));
        assert!(!loops.contains("e2"));
    }

    #[test]
    fn unknown_key_detection_flags_extra_fields() {
        let ok = serde_json::json!({"nodes": [], "edges": [], "strokes": []});
        assert!(!workflow_graph_has_unknown_key(&ok));
        let extra = serde_json::json!({"nodes": [], "edges": [], "strokes": [], "future": 1});
        assert!(workflow_graph_has_unknown_key(&extra));
    }
}
