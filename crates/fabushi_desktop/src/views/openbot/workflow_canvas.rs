//! Interactive Pan/Zoom GPUI `WorkflowCanvas` (`OB-F18`).
//!
//! Supports all 12 `WorkflowNodeKind`s (9 step kinds + 3 annotation kinds), typed ports
//! (`Text`, `Image`, `File`, `Yes`/`No`), cubic Bezier edge painting with SCC loop-edge
//! highlighting, freehand ink strokes (`<= 500`), topological Kahn tidy layout (`Shift+T`),
//! fit-to-view (`Shift+1`), undo/redo stacks, multiplayer `PeerCursors`, `GroupFrame`s,
//! `WorkflowVersionBar`, live run HUD, `WorkflowMinimap`, and `.openbot-workflow` export/import.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_ui_specs::contracts::avatar::AvatarMood;
use fabushi_ui_specs::contracts::workflows::{
    WORKFLOW_FILE_FORMAT, WORKFLOW_FILE_VERSION, WORKFLOW_FORMAT, WorkflowBranch, WorkflowEdge,
    WorkflowFieldValue, WorkflowGraph, WorkflowNode, WorkflowNodeKind, WorkflowPoint,
    WorkflowPortType, WorkflowRunStatus, WorkflowStepStatus, WorkflowStroke, WorkflowSummary,
    WorkflowVersionKind, workflow_edge_problem, workflow_graph_has_unknown_key,
    workflow_loop_edges,
};
use serde::{Deserialize, Serialize};

use crate::components::bloub_avatar::{AgentAvatarProps, render_agent_avatar};
use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette};
use crate::theme::{IconName, tg_icon_rgba};

/// Maximum nodes permitted in a single workflow canvas (`INPUT_LIMITS.workflow_nodes`).
pub const WORKFLOW_MAX_NODES: usize = 200;
/// Maximum directed edges permitted in a single workflow canvas (`INPUT_LIMITS.workflow_edges`).
pub const WORKFLOW_MAX_EDGES: usize = 400;
/// Maximum freehand ink strokes permitted (`INPUT_LIMITS.workflow_strokes`).
pub const WORKFLOW_MAX_STROKES: usize = 500;
/// Minimum zoom factor (`25%`).
pub const WORKFLOW_ZOOM_MIN: f32 = 0.25;
/// Maximum zoom factor (`200%`).
pub const WORKFLOW_ZOOM_MAX: f32 = 2.0;
/// Canonical zoom presets matching `WorkflowZoomMenu.tsx`.
pub const WORKFLOW_ZOOM_PRESETS: [f32; 6] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0];
/// Portable workflow export envelope format string.
pub const WORKFLOW_EXPORT_FORMAT: &str = WORKFLOW_FILE_FORMAT;
/// Portable workflow export envelope version (`1`).
pub const WORKFLOW_EXPORT_VERSION: u32 = WORKFLOW_FILE_VERSION;

/// All 10 executable step `WorkflowNodeKind`s (including zero-token `Run`).
pub const WORKFLOW_STEP_KINDS: [WorkflowNodeKind; 10] = [
    WorkflowNodeKind::Trigger,
    WorkflowNodeKind::Run,
    WorkflowNodeKind::Prompt,
    WorkflowNodeKind::Asset,
    WorkflowNodeKind::Llm,
    WorkflowNodeKind::Agent,
    WorkflowNodeKind::Image,
    WorkflowNodeKind::Condition,
    WorkflowNodeKind::Approval,
    WorkflowNodeKind::Output,
];

/// All 3 non-executable annotation `WorkflowNodeKind`s.
pub const WORKFLOW_ANNOTATION_KINDS: [WorkflowNodeKind; 3] = [
    WorkflowNodeKind::Text,
    WorkflowNodeKind::Note,
    WorkflowNodeKind::Shape,
];

/// Canonical string identifiers for all 13 `WorkflowNodeKind`s.
pub const WORKFLOW_ALL_NODE_KIND_STRS: [&str; 13] = [
    "trigger",
    "run",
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

/// Canonical string identifiers for the 3 annotation `WorkflowNodeKind`s.
pub const WORKFLOW_ANNOTATION_KIND_STRS: [&str; 3] = ["text", "note", "shape"];

pub const WORKFLOW_DEFAULT_NODE_WIDTH: f32 = 300.0;
pub const WORKFLOW_DEFAULT_NODE_HEIGHT: f32 = 168.0;
pub const WORKFLOW_TIDY_COL_GAP: f64 = 430.0;
pub const WORKFLOW_TIDY_ROW_GAP: f64 = 270.0;
pub const WORKFLOW_MAX_UNDO_DEPTH: usize = 100;

/// Active pointer/ink tool selected on the `WorkflowCanvas` toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowInkTool {
    #[default]
    Select,
    Pan,
    Pen,
    Highlighter,
    Eraser,
}

impl WorkflowInkTool {
    pub const ALL: [Self; 5] = [
        Self::Select,
        Self::Pan,
        Self::Pen,
        Self::Highlighter,
        Self::Eraser,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Pan => "Pan",
            Self::Pen => "Pen",
            Self::Highlighter => "Highlight",
            Self::Eraser => "Eraser",
        }
    }
}

/// Collaborative presence cursor for another workspace peer viewing or editing the canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPeerCursor {
    pub peer_id: String,
    pub display_name: String,
    pub color_hex: String,
    pub x: f64,
    pub y: f64,
    pub active: bool,
}

/// Visual grouping container framing a cluster of related workflow nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowGroupFrame {
    pub id: String,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub color_hex: String,
    pub node_ids: Vec<String>,
}

/// Snapshot entry shown in `WorkflowVersionBar` (`auto | restore | run`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowVersionEntry {
    pub id: String,
    pub revision: u64,
    pub kind: WorkflowVersionKind,
    pub label: String,
    pub created_at: String,
}

/// Live execution status for an individual step in the workflow run HUD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowHudStep {
    pub node_id: String,
    pub label: String,
    pub kind: WorkflowNodeKind,
    pub status: WorkflowStepStatus,
    pub branch: Option<WorkflowBranch>,
    pub elapsed_ms: u64,
    pub output_preview: Option<String>,
    pub error: Option<String>,
}

/// Live workflow execution HUD state overlaying the canvas during/after a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowHudRun {
    pub run_id: String,
    pub status: WorkflowRunStatus,
    pub started_at: String,
    pub steps: Vec<WorkflowHudStep>,
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub llm_tokens_used: u64,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_checkpoint_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_message: Option<String>,
}

/// User-created workflow organization folder persisted in `<data_dir>/workflow-folders.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowFolderItem {
    pub id: String,
    pub name: String,
}

/// Summary of a past workflow execution loaded from SQLite `WorkflowRunStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPastRunSummary {
    pub run_id: String,
    pub number: u64,
    pub status: WorkflowRunStatus,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub steps: Vec<WorkflowHudStep>,
}

/// Active inline text input target inside the interactive Workflows studio.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WorkflowTextInputTarget {
    #[default]
    None,
    RenameWorkflow,
    NewFolder,
    RenameFolder {
        folder_id: String,
    },
    SearchNodes,
    SearchAddMenu,
    EditStepName {
        node_id: String,
    },
    EditNodeField {
        node_id: String,
        field_key: String,
    },
    ImportJson,
}

/// Active floating sub-toolbar above the bottom tool dock (`wfn-hud-sub`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowSubToolPanel {
    #[default]
    None,
    Draw,
    Note,
    Shape,
}

/// Active presentation mode inside `OpenBotPage::Workflows` (defaults to unified Shortcuts / Automations).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowStudioViewMode {
    Canvas,
    #[default]
    Automations,
}

/// Live summary of an installed `.zip` / `.tar.gz` plugin app available for binding on
/// Workflow Canvas `Run (plugin_app)` nodes, Bot (`Agent`) nodes, and Automations Studio.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPluginPickerItem {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub has_ui: bool,
    pub has_zero_token_automations: bool,
    #[serde(default)]
    pub automation_ids: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub companion_bot_id: Option<String>,
    #[serde(default)]
    pub companion_bot_username: Option<String>,
}

/// Pending edge-wiring origin when connecting a node's output port to a target input port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPortConnectStart {
    pub from_node_id: String,
    pub port_type: WorkflowPortType,
    pub branch: Option<WorkflowBranch>,
}

/// Snapshot kept briefly after deleting a workflow so `WorkflowDeleteUndoToast` can restore it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletedWorkflowUndo {
    pub title: String,
    pub graph: WorkflowGraph,
    pub paused: bool,
    pub folder_id: Option<String>,
}

/// Pointer drag mode tracked during active mouse drag on the workflow canvas.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkflowPointerDrag {
    PanCanvas {
        last_x: f32,
        last_y: f32,
    },
    MoveNode {
        node_id: String,
        last_x: f32,
        last_y: f32,
        moved: bool,
    },
    DrawStroke {
        stroke_id: String,
    },
    MarqueeSelect {
        start_x: f32,
        start_y: f32,
        cur_x: f32,
        cur_y: f32,
    },
}

/// Paint-updated live canvas viewport rectangle `(origin_x, origin_y, width, height)` in window pixels.
/// Used to accurately map window pointer positions into canvas-local and world coordinates.
#[derive(Debug, Clone)]
pub struct SharedViewportBounds(pub std::sync::Arc<parking_lot::Mutex<(f32, f32, f32, f32)>>);

impl Default for SharedViewportBounds {
    fn default() -> Self {
        Self(std::sync::Arc::new(parking_lot::Mutex::new((
            0.0, 0.0, 960.0, 600.0,
        ))))
    }
}

impl PartialEq for SharedViewportBounds {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl SharedViewportBounds {
    pub fn get(&self) -> (f32, f32, f32, f32) {
        *self.0.lock()
    }

    pub fn set(&self, ox: f32, oy: f32, w: f32, h: f32) {
        if ox.is_finite() && oy.is_finite() && w.is_finite() && h.is_finite() && w > 2.0 && h > 2.0 {
            *self.0.lock() = (ox, oy, w, h);
        }
    }
}

/// Complete interactive pan/zoom workflow DAG state controller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowCanvasState {
    pub workflow_id: String,
    pub title: String,
    pub revision: u64,
    pub pan_x: f32,
    pub pan_y: f32,
    pub zoom: f32,
    pub graph: WorkflowGraph,
    pub selected_node_ids: Vec<String>,
    pub selected_edge_ids: Vec<String>,
    pub undo_stack: Vec<WorkflowGraph>,
    pub redo_stack: Vec<WorkflowGraph>,
    pub peer_cursors: Vec<WorkflowPeerCursor>,
    pub group_frames: Vec<WorkflowGroupFrame>,
    pub versions: Vec<WorkflowVersionEntry>,
    pub hud_run: Option<WorkflowHudRun>,
    pub minimap_visible: bool,
    pub hud_visible: bool,
    pub zoom_menu_open: bool,
    pub version_bar_open: bool,
    pub active_tool: WorkflowInkTool,
    pub tidy_applied: bool,
    pub reduced_motion: bool,
    // --- OpenBot 1:1 Interactive Workflows Studio State ---
    #[serde(default)]
    pub has_active_workflow: bool,
    #[serde(default)]
    pub hydrated_from_store: bool,
    #[serde(default)]
    pub library: Vec<WorkflowSummary>,
    #[serde(default)]
    pub open_tab_ids: Vec<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub folders: Vec<WorkflowFolderItem>,
    #[serde(default)]
    pub folder_placement: BTreeMap<String, String>,
    #[serde(default)]
    pub past_runs: Vec<WorkflowPastRunSummary>,
    #[serde(default)]
    pub viewing_run_number: Option<u64>,
    #[serde(default)]
    pub preview_version_id: Option<String>,
    #[serde(default)]
    pub preview_graph: Option<WorkflowGraph>,
    #[serde(default)]
    pub switcher_open: bool,
    #[serde(default)]
    pub switcher_expanded_folder: Option<String>,
    #[serde(default)]
    pub switcher_move_open: bool,
    #[serde(default)]
    pub switcher_versions_open: bool,
    #[serde(default)]
    pub runs_menu_open: bool,
    #[serde(default)]
    pub add_menu_open: bool,
    #[serde(default)]
    pub add_menu_query: String,
    #[serde(default)]
    pub search_open: bool,
    #[serde(default)]
    pub search_query: String,
    #[serde(default)]
    pub sub_tool_panel: WorkflowSubToolPanel,
    #[serde(default)]
    pub ink_color_hex: String,
    #[serde(default)]
    pub note_tone_hex: String,
    #[serde(default)]
    pub shape_kind: String,
    #[serde(default)]
    pub shape_fill_hex: String,
    #[serde(default)]
    pub active_text_input: WorkflowTextInputTarget,
    #[serde(default)]
    pub input_buffer: String,
    #[serde(default)]
    pub connecting_from: Option<WorkflowPortConnectStart>,
    #[serde(default)]
    pub open_node_picker: Option<(String, String)>,
    #[serde(default)]
    pub tab_context_menu_id: Option<String>,
    #[serde(default)]
    pub dismissed_starter_for: Option<String>,
    #[serde(default)]
    pub deleted_undo: Option<DeletedWorkflowUndo>,
    #[serde(default)]
    pub status_toast: Option<String>,
    #[serde(default)]
    pub import_dialog_open: bool,
    #[serde(default)]
    pub import_error: Option<String>,
    #[serde(default)]
    pub available_agents: Vec<(String, String)>,
    #[serde(default)]
    pub available_plugins: Vec<InstalledPluginPickerItem>,
    #[serde(default)]
    pub view_mode: WorkflowStudioViewMode,
    #[serde(default)]
    pub pending_approval: Option<(String, String)>,
    #[serde(default)]
    pub window_topbar_hosted: bool,
    #[serde(skip)]
    pub pointer_drag: Option<WorkflowPointerDrag>,
    #[serde(skip)]
    pub pointer_canvas_pos: Option<(f32, f32)>,
    #[serde(skip)]
    pub viewport_bounds: SharedViewportBounds,
    #[serde(skip)]
    pub clipboard_nodes: Vec<WorkflowNode>,
    #[serde(skip)]
    pub clipboard_edges: Vec<WorkflowEdge>,
}

impl Default for WorkflowCanvasState {
    fn default() -> Self {
        Self::new("Untitled Workflow")
    }
}

impl WorkflowCanvasState {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            workflow_id: "wf-default".to_string(),
            title: title.into(),
            revision: 1,
            pan_x: 32.0,
            pan_y: 32.0,
            zoom: 1.0,
            graph: WorkflowGraph::default(),
            selected_node_ids: Vec::new(),
            selected_edge_ids: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            peer_cursors: Vec::new(),
            group_frames: Vec::new(),
            versions: vec![WorkflowVersionEntry {
                id: "ver-1".to_string(),
                revision: 1,
                kind: WorkflowVersionKind::Auto,
                label: "Initial snapshot".to_string(),
                created_at: "2026-03-29T09:00:00Z".to_string(),
            }],
            hud_run: None,
            minimap_visible: false,
            hud_visible: true,
            zoom_menu_open: false,
            version_bar_open: false,
            active_tool: WorkflowInkTool::Select,
            tidy_applied: false,
            reduced_motion: false,
            has_active_workflow: true,
            hydrated_from_store: false,
            library: Vec::new(),
            open_tab_ids: Vec::new(),
            paused: false,
            folders: Vec::new(),
            folder_placement: BTreeMap::new(),
            past_runs: Vec::new(),
            viewing_run_number: None,
            preview_version_id: None,
            preview_graph: None,
            switcher_open: false,
            switcher_expanded_folder: None,
            switcher_move_open: false,
            switcher_versions_open: false,
            runs_menu_open: false,
            add_menu_open: false,
            add_menu_query: String::new(),
            search_open: false,
            search_query: String::new(),
            sub_tool_panel: WorkflowSubToolPanel::None,
            ink_color_hex: "#42a0ff".to_string(),
            note_tone_hex: "#ff9412".to_string(),
            shape_kind: "rectangle".to_string(),
            shape_fill_hex: "#3987e5".to_string(),
            active_text_input: WorkflowTextInputTarget::None,
            input_buffer: String::new(),
            connecting_from: None,
            open_node_picker: None,
            tab_context_menu_id: None,
            dismissed_starter_for: None,
            deleted_undo: None,
            status_toast: None,
            import_dialog_open: false,
            import_error: None,
            available_agents: Vec::new(),
            available_plugins: Vec::new(),
            view_mode: WorkflowStudioViewMode::Automations,
            pending_approval: None,
            window_topbar_hosted: false,
            pointer_drag: None,
            pointer_canvas_pos: None,
            viewport_bounds: SharedViewportBounds::default(),
            clipboard_nodes: Vec::new(),
            clipboard_edges: Vec::new(),
        }
    }

    /// Resolves a human-friendly display name for an installed plugin `app_id` or `slug`.
    pub fn plugin_display_name<'a>(&'a self, app_id: &'a str) -> &'a str {
        let trimmed = app_id.trim();
        if trimmed.is_empty() {
            return "";
        }
        self.available_plugins
            .iter()
            .find(|p| p.app_id == trimmed || p.slug == trimmed)
            .map(|p| p.name.as_str())
            .unwrap_or(trimmed)
    }

    /// Creates an empty zero-workflow studio state matching OpenBot's `WorkflowsEmpty` screen.
    pub fn empty_workspace() -> Self {
        let mut s = Self::new("");
        s.workflow_id.clear();
        s.has_active_workflow = false;
        s.versions.clear();
        s
    }

    /// Returns `true` when any workflow inline text input (rename, folder, search, node edit, import) holds focus.
    pub fn has_active_text_input(&self) -> bool {
        !matches!(self.active_text_input, WorkflowTextInputTarget::None)
    }

    /// Closes all floating popovers (switcher, add menu, zoom menu, runs menu, node pickers, tab context menus).
    pub fn close_transient_menus(&mut self) {
        self.switcher_open = false;
        self.switcher_move_open = false;
        self.switcher_versions_open = false;
        self.runs_menu_open = false;
        self.add_menu_open = false;
        self.add_menu_query.clear();
        self.zoom_menu_open = false;
        self.open_node_picker = None;
        self.tab_context_menu_id = None;
    }

    /// Converts window-space coordinates `(win_x, win_y)` into canvas-local coordinates.
    pub fn window_to_local(&self, win_x: f32, win_y: f32) -> (f32, f32) {
        let (ox, oy, _, _) = self.viewport_bounds.get();
        (win_x - ox, win_y - oy)
    }

    /// Fits the current workflow graph cleanly inside the last painted canvas viewport bounds.
    pub fn fit_to_live_viewport(&mut self) {
        let (_, _, vw, vh) = self.viewport_bounds.get();
        self.fit_to_view(vw.max(320.0), vh.max(240.0));
    }

    /// Zooms the camera toward canvas-local anchor `(anchor_x, anchor_y)`.
    pub fn zoom_at(&mut self, next_zoom: f32, anchor_x: f32, anchor_y: f32) {
        let old_zoom = self.zoom.max(0.05);
        let clamped = next_zoom.clamp(WORKFLOW_ZOOM_MIN, WORKFLOW_ZOOM_MAX);
        if (clamped - old_zoom).abs() < 1e-4 {
            return;
        }
        let world_x = (anchor_x - self.pan_x) / old_zoom;
        let world_y = (anchor_y - self.pan_y) / old_zoom;
        self.zoom = clamped;
        self.pan_x = anchor_x - world_x * clamped;
        self.pan_y = anchor_y - world_y * clamped;
    }

    /// Pans the camera so that world point `(wx, wy)` is centered inside the live viewport.
    pub fn pan_to_world_center(&mut self, wx: f32, wy: f32) {
        let (_, _, vw, vh) = self.viewport_bounds.get();
        self.pan_x = vw.max(320.0) * 0.5 - wx * self.zoom;
        self.pan_y = vh.max(240.0) * 0.5 - wy * self.zoom;
    }

    /// Returns the graph currently visible on canvas (historical version preview or live graph).
    pub fn display_graph(&self) -> &WorkflowGraph {
        self.preview_graph.as_ref().unwrap_or(&self.graph)
    }

    /// Returns `true` when the active workflow has 0 nodes and the OpenBot `WorkflowStart` template picker should display.
    pub fn showing_start_templates(&self) -> bool {
        self.has_active_workflow
            && self.preview_version_id.is_none()
            && self.graph.nodes.is_empty()
            && self.graph.strokes.is_empty()
            && self.dismissed_starter_for.as_deref() != Some(self.workflow_id.as_str())
    }

    /// Creates a representative 5-node workflow graph with trigger, agent, condition, approval, and output.
    pub fn with_sample_pipeline() -> Self {
        let mut state = Self::new("Release Triage Pipeline");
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
        state.graph.nodes = vec![
            make_node("n-trig", WorkflowNodeKind::Trigger, 60.0, 120.0, &[("trigger", "github"), ("event", "pr.opened")]),
            make_node("n-agent", WorkflowNodeKind::Agent, 380.0, 120.0, &[("agentId", "triage-bot"), ("task", "Audit diff & tests")]),
            make_node("n-cond", WorkflowNodeKind::Condition, 700.0, 120.0, &[("rule", "risk == high")]),
            make_node("n-appr", WorkflowNodeKind::Approval, 1020.0, 40.0, &[("question", "Approve production deploy?")]),
            make_node("n-out", WorkflowNodeKind::Output, 1340.0, 120.0, &[("target", "telegram"), ("message", "Deploy status updated")]),
            make_node("n-note", WorkflowNodeKind::Note, 60.0, 320.0, &[("text", "Human approval required for high-risk PRs")]),
        ];
        state.graph.edges = vec![
            WorkflowEdge { id: "e1".into(), from: "n-trig".into(), to: "n-agent".into(), port_type: WorkflowPortType::Text, branch: None },
            WorkflowEdge { id: "e2".into(), from: "n-agent".into(), to: "n-cond".into(), port_type: WorkflowPortType::Text, branch: None },
            WorkflowEdge { id: "e3".into(), from: "n-cond".into(), to: "n-appr".into(), port_type: WorkflowPortType::Text, branch: Some(WorkflowBranch::Yes) },
            WorkflowEdge { id: "e4".into(), from: "n-cond".into(), to: "n-out".into(), port_type: WorkflowPortType::Text, branch: Some(WorkflowBranch::No) },
            WorkflowEdge { id: "e5".into(), from: "n-appr".into(), to: "n-out".into(), port_type: WorkflowPortType::Text, branch: None },
        ];
        state
    }

    pub fn set_zoom(&mut self, zoom: f32) {
        if zoom.is_finite() {
            self.zoom = zoom.clamp(WORKFLOW_ZOOM_MIN, WORKFLOW_ZOOM_MAX);
        }
    }

    pub fn zoom_in(&mut self) {
        let next = WORKFLOW_ZOOM_PRESETS
            .iter()
            .copied()
            .find(|&p| p > self.zoom + 0.01)
            .unwrap_or(WORKFLOW_ZOOM_MAX);
        self.set_zoom(next);
    }

    pub fn zoom_out(&mut self) {
        let prev = WORKFLOW_ZOOM_PRESETS
            .iter()
            .rev()
            .copied()
            .find(|&p| p < self.zoom - 0.01)
            .unwrap_or(WORKFLOW_ZOOM_MIN);
        self.set_zoom(prev);
    }

    pub fn reset_zoom(&mut self) {
        self.zoom = 1.0;
    }

    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        if dx.is_finite() {
            self.pan_x += dx;
        }
        if dy.is_finite() {
            self.pan_y += dy;
        }
    }

    pub fn push_undo_snapshot(&mut self) {
        if self.undo_stack.len() >= WORKFLOW_MAX_UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.graph.clone());
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.graph.clone());
        self.graph = prev;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.graph.clone());
        self.graph = next;
        true
    }

    pub fn add_node(&mut self, node: WorkflowNode) -> Result<(), String> {
        if self.graph.nodes.len() >= WORKFLOW_MAX_NODES {
            return Err(format!(
                "workflow node limit exceeded: maximum {WORKFLOW_MAX_NODES} nodes allowed"
            ));
        }
        if !node.is_valid() {
            return Err(format!("invalid workflow node '{}'", node.id));
        }
        if self.graph.nodes.iter().any(|n| n.id == node.id) {
            return Err(format!("duplicate workflow node id '{}'", node.id));
        }
        self.push_undo_snapshot();
        self.graph.nodes.push(node);
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    pub fn add_edge(&mut self, edge: WorkflowEdge) -> Result<(), String> {
        if self.graph.edges.len() >= WORKFLOW_MAX_EDGES {
            return Err(format!(
                "workflow edge limit exceeded: maximum {WORKFLOW_MAX_EDGES} edges allowed"
            ));
        }
        if edge.from == edge.to {
            return Err(format!("self-edge '{}' on node '{}' is not allowed", edge.id, edge.from));
        }
        if !edge.is_valid() {
            return Err(format!("invalid workflow edge '{}'", edge.id));
        }
        if self.graph.edges.iter().any(|e| e.id == edge.id) {
            return Err(format!("duplicate workflow edge id '{}'", edge.id));
        }
        let from = self
            .graph
            .nodes
            .iter()
            .find(|n| n.id == edge.from)
            .ok_or_else(|| format!("edge '{}' references unknown source node '{}'", edge.id, edge.from))?;
        let to = self
            .graph
            .nodes
            .iter()
            .find(|n| n.id == edge.to)
            .ok_or_else(|| format!("edge '{}' references unknown target node '{}'", edge.id, edge.to))?;
        if let Some(problem) = workflow_edge_problem(from, to, &edge) {
            return Err(format!("workflow edge '{}' problem: {problem:?}", edge.id));
        }
        self.push_undo_snapshot();
        self.graph.edges.push(edge);
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    pub fn add_stroke(&mut self, stroke: WorkflowStroke) -> Result<(), String> {
        if self.graph.strokes.len() >= WORKFLOW_MAX_STROKES {
            return Err(format!(
                "workflow stroke limit exceeded: maximum {WORKFLOW_MAX_STROKES} strokes allowed"
            ));
        }
        if !stroke.is_valid() {
            return Err(format!("invalid workflow ink stroke '{}'", stroke.id));
        }
        self.push_undo_snapshot();
        self.graph.strokes.push(stroke);
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    pub fn select_node(&mut self, node_id: &str, additive: bool) {
        if !additive {
            self.selected_node_ids.clear();
        }
        if !self.selected_node_ids.iter().any(|id| id == node_id) {
            self.selected_node_ids.push(node_id.to_string());
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected_node_ids.clear();
        self.selected_edge_ids.clear();
    }

    pub fn remove_selected(&mut self) {
        if self.selected_node_ids.is_empty() && self.selected_edge_ids.is_empty() {
            return;
        }
        self.push_undo_snapshot();
        let removed_nodes: HashSet<&str> = self
            .selected_node_ids
            .iter()
            .map(String::as_str)
            .collect();
        let removed_edges: HashSet<&str> = self
            .selected_edge_ids
            .iter()
            .map(String::as_str)
            .collect();
        self.graph
            .edges
            .retain(|e| {
                !removed_edges.contains(e.id.as_str())
                    && !removed_nodes.contains(e.from.as_str())
                    && !removed_nodes.contains(e.to.as_str())
            });
        self.graph
            .nodes
            .retain(|n| !removed_nodes.contains(n.id.as_str()));
        self.clear_selection();
        self.revision = self.revision.saturating_add(1);
    }

    /// Detects SCC back-edges and self-edges using `fabushi_ui_specs::contracts::workflows::workflow_loop_edges`.
    pub fn detect_loop_edges(&self) -> Vec<String> {
        workflow_loop_edges(&self.graph.nodes, &self.graph.edges)
            .into_iter()
            .collect()
    }

    /// Parses a JSON workflow graph payload (tolerating omitted `strokes`/`fields`) and returns SCC loop edge IDs.
    pub fn detect_loop_edges_from_json(graph_json: &serde_json::Value) -> Result<Vec<String>, String> {
        let parsed = parse_workflow_graph_json(graph_json)?;
        Ok(workflow_loop_edges(&parsed.nodes, &parsed.edges)
            .into_iter()
            .collect())
    }

    /// Replaces the current canvas graph from a JSON workflow graph object.
    pub fn load_graph_json(&mut self, graph_json: &serde_json::Value) -> Result<(), String> {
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
        self.push_undo_snapshot();
        self.graph = parsed;
        self.tidy_applied = false;
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    /// Genuine topological Kahn layering + barycenter row ordering (`Shift+T` Tidy auto-layout).
    /// Breaks SCC back-edges via `workflow_loop_edges` so cyclic graphs lay out deterministically too.
    pub fn apply_tidy_layout(&mut self) {
        if self.graph.nodes.is_empty() {
            self.tidy_applied = true;
            return;
        }
        self.push_undo_snapshot();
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
            if let (Some(&u), Some(&v)) = (id_to_idx.get(&edge.from), id_to_idx.get(&edge.to)) {
                if step_set.contains(&u) && step_set.contains(&v) {
                    outgoing.entry(u).or_default().push(v);
                    incoming.entry(v).or_default().push(u);
                    *indegree.entry(v).or_insert(0) += 1;
                }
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
                            if cnt > 0 { sum / (cnt as f64) } else { self.graph.nodes[idx].at.y }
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
        self.revision = self.revision.saturating_add(1);
    }

    /// Fits all canvas nodes, strokes, and group frames inside `(viewport_w, viewport_h)` (`Shift+1`).
    pub fn fit_to_view(&mut self, viewport_w: f32, viewport_h: f32) {
        let vw = viewport_w.max(120.0);
        let vh = viewport_h.max(120.0);
        let Some((min_x, min_y, max_x, max_y)) = self.content_bounds() else {
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            self.zoom = 1.0;
            return;
        };
        let pad = 64.0_f32;
        let content_w = (max_x - min_x).max(WORKFLOW_DEFAULT_NODE_WIDTH);
        let content_h = (max_y - min_y).max(WORKFLOW_DEFAULT_NODE_HEIGHT);
        let scale_x = (vw - pad * 2.0).max(64.0) / content_w;
        let scale_y = (vh - pad * 2.0).max(64.0) / content_h;
        self.set_zoom(scale_x.min(scale_y));
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        self.pan_x = vw * 0.5 - cx * self.zoom;
        self.pan_y = vh * 0.5 - cy * self.zoom;
    }

    pub fn content_bounds(&self) -> Option<(f32, f32, f32, f32)> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for node in &self.graph.nodes {
            let (nw, nh) = node_dimensions(node);
            let x = node.at.x as f32;
            let y = node.at.y as f32;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + nw);
            max_y = max_y.max(y + nh);
        }
        for stroke in &self.graph.strokes {
            for pt in &stroke.points {
                min_x = min_x.min(pt.x as f32);
                min_y = min_y.min(pt.y as f32);
                max_x = max_x.max(pt.x as f32);
                max_y = max_y.max(pt.y as f32);
            }
        }
        for frame in &self.group_frames {
            min_x = min_x.min(frame.x as f32);
            min_y = min_y.min(frame.y as f32);
            max_x = max_x.max((frame.x + frame.width) as f32);
            max_y = max_y.max((frame.y + frame.height) as f32);
        }
        if min_x.is_finite() && min_y.is_finite() {
            Some((min_x, min_y, max_x, max_y))
        } else {
            None
        }
    }

    /// Exports a portable `.openbot-workflow.json` envelope (`format: "openbot.workflow"`, `version: 1`).
    pub fn export_portable_json(&self) -> serde_json::Value {
        let mut references = serde_json::Map::new();
        for node in &self.graph.nodes {
            if let Some(agent_id) = node.agent_id() {
                references.insert(
                    agent_id.to_string(),
                    serde_json::json!({
                        "kind": "agent",
                        "name": agent_id,
                    }),
                );
            }
            if let Some(WorkflowFieldValue::Text(channel_id)) = node.fields.get("channelId") {
                if !channel_id.is_empty() {
                    references.insert(
                        channel_id.clone(),
                        serde_json::json!({
                            "kind": "channel",
                            "name": channel_id,
                        }),
                    );
                }
            }
        }
        serde_json::json!({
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

    /// Validates and imports a portable `.fabushi-workflow.json` (or legacy `.openbot-workflow.json`)
    /// envelope into this canvas.
    pub fn import_portable_json(&mut self, raw: &serde_json::Value) -> Result<(), String> {
        let obj = raw
            .as_object()
            .ok_or_else(|| "portable workflow must be a JSON object".to_string())?;
        let fmt = obj.get("format").and_then(serde_json::Value::as_str).unwrap_or("");
        if !crate::views::app_shell::is_supported_workflow_export_format(fmt) {
            return Err(format!(
                "unsupported workflow export format '{fmt}': expected '{}' or '{WORKFLOW_EXPORT_FORMAT}'",
                crate::views::app_shell::FABUSHI_WORKFLOW_EXPORT_FORMAT
            ));
        }
        let ver = obj.get("version").and_then(serde_json::Value::as_u64).unwrap_or(0);
        if ver != u64::from(WORKFLOW_EXPORT_VERSION) {
            return Err(format!(
                "unsupported workflow export version {ver}: expected {WORKFLOW_EXPORT_VERSION}"
            ));
        }
        let graph_val = obj
            .get("graph")
            .ok_or_else(|| "portable workflow is missing 'graph' payload".to_string())?;
        if workflow_graph_has_unknown_key(graph_val) {
            return Err("portable workflow graph contains unknown keys from a newer app version".to_string());
        }
        let parsed = parse_workflow_graph_json(graph_val)?;
        parsed.validate().map_err(|e| e.to_string())?;
        self.push_undo_snapshot();
        if let Some(title) = obj.get("title").and_then(serde_json::Value::as_str) {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                self.title = trimmed.to_string();
            }
        }
        self.graph = parsed;
        self.tidy_applied = false;
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    /// Produces the deterministic `workflow_canvas` JSON snapshot for headless `ui-probe`.
    pub fn probe_summary(&self, export_workflow: bool) -> serde_json::Value {
        let exported = if export_workflow {
            Some(self.export_portable_json())
        } else {
            None
        };
        serde_json::json!({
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

/// Parses a `WorkflowGraph` from JSON, filling in omitted `strokes`/`fields` defaults cleanly.
pub fn parse_workflow_graph_json(graph_json: &serde_json::Value) -> Result<WorkflowGraph, String> {
    let mut normalized = graph_json.clone();
    if let Some(obj) = normalized.as_object_mut() {
        obj.entry("nodes").or_insert_with(|| serde_json::json!([]));
        obj.entry("edges").or_insert_with(|| serde_json::json!([]));
        obj.entry("strokes").or_insert_with(|| serde_json::json!([]));
        if let Some(nodes) = obj.get_mut("nodes").and_then(serde_json::Value::as_array_mut) {
            for node in nodes {
                if let Some(nobj) = node.as_object_mut() {
                    nobj.entry("fields").or_insert_with(|| serde_json::json!({}));
                }
            }
        }
    }
    serde_json::from_value(normalized).map_err(|e| format!("invalid workflow graph JSON: {e}"))
}

pub(crate) fn mix_rgba(fg: Rgba, bg: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Rgba {
        r: fg.r * t + bg.r * inv,
        g: fg.g * t + bg.g * inv,
        b: fg.b * t + bg.b * inv,
        a: fg.a * t + bg.a * inv,
    }
}

pub(crate) fn node_dimensions(node: &WorkflowNode) -> (f32, f32) {
    let (default_w, default_h) = match node.kind {
        WorkflowNodeKind::Trigger => (320.0, 206.0),
        WorkflowNodeKind::Run => (328.0, 212.0),
        WorkflowNodeKind::Output => (320.0, 214.0),
        WorkflowNodeKind::Agent => (350.0, 242.0),
        WorkflowNodeKind::Llm => (350.0, 256.0),
        WorkflowNodeKind::Prompt => (296.0, 158.0),
        WorkflowNodeKind::Image => (300.0, 248.0),
        WorkflowNodeKind::Condition => (300.0, 252.0),
        WorkflowNodeKind::Approval => (300.0, 182.0),
        WorkflowNodeKind::Asset => (240.0, 146.0),
        WorkflowNodeKind::Note => (224.0, 196.0),
        WorkflowNodeKind::Shape => (208.0, 128.0),
        WorkflowNodeKind::Text => (240.0, 74.0),
    };
    let w = node
        .size
        .and_then(|s| s.width)
        .map(|v| (v as f32).clamp(140.0, 640.0))
        .unwrap_or(default_w);
    let h = node
        .size
        .and_then(|s| s.height)
        .map(|v| (v as f32).clamp(72.0, 560.0))
        .unwrap_or(default_h);
    (w, h)
}

pub(crate) fn pal_rgba(palette: &OpenBotPalette, key: &str, fallback_hex: u32) -> Rgba {
    palette.rgba(key).unwrap_or_else(|| rgb(fallback_hex))
}

pub(crate) fn parse_hex_rgb(hex: &str, fallback: u32) -> Rgba {
    let trimmed = hex.trim().trim_start_matches('#');
    if trimmed.len() == 6 {
        if let Ok(val) = u32::from_str_radix(trimmed, 16) {
            return rgb(val);
        }
    }
    rgb(fallback)
}

/// Port accent colors for workflow connections.
pub(crate) fn port_color(port: WorkflowPortType, palette: &OpenBotPalette) -> Rgba {
    let is_light = palette.scheme == OpenBotColorScheme::Light;
    match port {
        WorkflowPortType::Text => {
            if is_light {
                rgb(0x127589)
            } else {
                rgb(0x6bc7d9)
            }
        }
        WorkflowPortType::Json => {
            if is_light {
                rgb(0x0d7a5f)
            } else {
                rgb(0x2dd4bf)
            }
        }
        WorkflowPortType::Image => {
            if is_light {
                rgb(0xa3478f)
            } else {
                rgb(0xd98ac9)
            }
        }
        WorkflowPortType::File => {
            if is_light {
                rgb(0xa8521a)
            } else {
                rgb(0xf0a06a)
            }
        }
    }
}

pub(crate) fn node_kind_label(kind: WorkflowNodeKind) -> &'static str {
    match kind {
        WorkflowNodeKind::Trigger => "Trigger",
        WorkflowNodeKind::Run => "Run (0-Token)",
        WorkflowNodeKind::Prompt => "Prompt",
        WorkflowNodeKind::Asset => "Asset",
        WorkflowNodeKind::Llm => "LLM",
        WorkflowNodeKind::Agent => "Agent",
        WorkflowNodeKind::Image => "Image / Video",
        WorkflowNodeKind::Condition => "Condition",
        WorkflowNodeKind::Approval => "Approval",
        WorkflowNodeKind::Output => "Output",
        WorkflowNodeKind::Text => "Text",
        WorkflowNodeKind::Note => "Sticky Note",
        WorkflowNodeKind::Shape => "Shape",
    }
}

/// Node accent colors for both Dark and Light color schemes.
pub(crate) fn node_kind_accent(kind: WorkflowNodeKind, palette: &OpenBotPalette) -> Rgba {
    let is_light = palette.scheme == OpenBotColorScheme::Light;
    match kind {
        WorkflowNodeKind::Trigger => rgb(if is_light { 0x9c5200 } else { 0xff9412 }),
        WorkflowNodeKind::Run => rgb(if is_light { 0x0d7a5f } else { 0x2dd4bf }),
        WorkflowNodeKind::Prompt => rgb(if is_light { 0x1a66c4 } else { 0x74b9ff }),
        WorkflowNodeKind::Asset => rgb(if is_light { 0xa8521a } else { 0xf0a06a }),
        WorkflowNodeKind::Llm => rgb(if is_light { 0x6f62d6 } else { 0x9085e9 }),
        WorkflowNodeKind::Agent => rgb(if is_light { 0x187a41 } else { 0x31cf76 }),
        WorkflowNodeKind::Image => rgb(if is_light { 0xa3478f } else { 0xd98ac9 }),
        WorkflowNodeKind::Condition => rgb(if is_light { 0x8e4fc0 } else { 0xd6adf2 }),
        WorkflowNodeKind::Approval => rgb(if is_light { 0xc64d1d } else { 0xd95926 }),
        WorkflowNodeKind::Output => rgb(if is_light { 0x2f74c9 } else { 0x3987e5 }),
        WorkflowNodeKind::Text => rgb(if is_light { 0x127589 } else { 0x6bc7d9 }),
        WorkflowNodeKind::Note => rgb(if is_light { 0x9c5200 } else { 0xff9412 }),
        WorkflowNodeKind::Shape => pal_rgba(
            palette,
            "--openbot-text-secondary",
            if is_light { 0x3a3a3c } else { 0xdcdcdc },
        ),
    }
}

/// Icons per `WorkflowNodeKind`.
pub(crate) fn node_kind_icon(kind: WorkflowNodeKind) -> IconName {
    match kind {
        WorkflowNodeKind::Trigger => IconName::WorkflowZap,
        WorkflowNodeKind::Run => IconName::TerminalMcp,
        WorkflowNodeKind::Prompt => IconName::WorkflowMessageSquare,
        WorkflowNodeKind::Asset => IconName::FileDoc,
        WorkflowNodeKind::Llm => IconName::HubSparkles,
        WorkflowNodeKind::Agent => IconName::BotRobot,
        WorkflowNodeKind::Image => IconName::WorkflowImage,
        WorkflowNodeKind::Condition => IconName::WorkflowSplit,
        WorkflowNodeKind::Approval => IconName::WorkflowUserCheck,
        WorkflowNodeKind::Output => IconName::SendPlane,
        WorkflowNodeKind::Text => IconName::WorkflowType,
        WorkflowNodeKind::Note => IconName::WorkflowStickyNote,
        WorkflowNodeKind::Shape => IconName::WorkflowShapes,
    }
}

pub(crate) fn step_status_color(status: WorkflowStepStatus, palette: &OpenBotPalette) -> Rgba {
    match status {
        WorkflowStepStatus::Running => pal_rgba(palette, "--openbot-accent", 0x007cf7),
        WorkflowStepStatus::Approval => pal_rgba(palette, "--openbot-warning", 0xff9412),
        WorkflowStepStatus::Done => pal_rgba(palette, "--openbot-success", 0x31cf76),
        WorkflowStepStatus::Failed => pal_rgba(palette, "--openbot-danger", 0xfd2f3b),
        WorkflowStepStatus::Stopped => pal_rgba(palette, "--openbot-text-muted", 0x979797),
        WorkflowStepStatus::Skipped => pal_rgba(palette, "--openbot-text-dim", 0x6a6a6a),
    }
}

fn eval_cubic(p0: (f32, f32), c1: (f32, f32), c2: (f32, f32), p3: (f32, f32), t: f32) -> (f32, f32) {
    let mt = 1.0 - t;
    let mt2 = mt * mt;
    let t2 = t * t;
    let a = mt2 * mt;
    let b = 3.0 * mt2 * t;
    let c = 3.0 * mt * t2;
    let d = t2 * t;
    (
        a * p0.0 + b * c1.0 + c * c2.0 + d * p3.0,
        a * p0.1 + b * c1.1 + c * c2.1 + d * p3.1,
    )
}

fn paint_dashed_cubic_bezier(
    window: &mut Window,
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p3: (f32, f32),
    stroke_w: f32,
    dash_len: f32,
    gap_len: f32,
    color: Hsla,
) {
    let steps = 40usize;
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        pts.push(eval_cubic(p0, c1, c2, p3, t));
    }
    let cycle = (dash_len + gap_len).max(2.0);
    let mut dist = 0.0_f32;
    let mut builder = PathBuilder::stroke(px(stroke_w));
    let mut drawing = false;
    for w in pts.windows(2) {
        let (x0, y0) = w[0];
        let (x1, y1) = w[1];
        let seg = (x1 - x0).hypot(y1 - y0);
        if seg < 1e-4 {
            continue;
        }
        let phase = dist % cycle;
        let in_dash = phase < dash_len;
        if in_dash {
            if !drawing {
                builder.move_to(point(px(x0), px(y0)));
                drawing = true;
            }
            builder.line_to(point(px(x1), px(y1)));
        } else {
            drawing = false;
        }
        dist += seg;
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn add_rounded_rect_contour(b: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32, r: f32) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    if r <= 0.5 {
        b.move_to(point(px(x), px(y)));
        b.line_to(point(px(x + w), px(y)));
        b.line_to(point(px(x + w), px(y + h)));
        b.line_to(point(px(x), px(y + h)));
        b.close();
        return;
    }
    let k = r * 0.5522848;
    b.move_to(point(px(x + r), px(y)));
    b.line_to(point(px(x + w - r), px(y)));
    b.cubic_bezier_to(
        point(px(x + w), px(y + r)),
        point(px(x + w - r + k), px(y)),
        point(px(x + w), px(y + r - k)),
    );
    b.line_to(point(px(x + w), px(y + h - r)));
    b.cubic_bezier_to(
        point(px(x + w - r), px(y + h)),
        point(px(x + w), px(y + h - r + k)),
        point(px(x + w - r + k), px(y + h)),
    );
    b.line_to(point(px(x + r), px(y + h)));
    b.cubic_bezier_to(
        point(px(x), px(y + h - r)),
        point(px(x + r - k), px(y + h)),
        point(px(x), px(y + h - r + k)),
    );
    b.line_to(point(px(x), px(y + r)));
    b.cubic_bezier_to(
        point(px(x + r), px(y)),
        point(px(x), px(y + r - k)),
        point(px(x + r - k), px(y)),
    );
    b.close();
}

/// Paints OpenBot's radial-vignetted circular dot grid (`.wfn-dots` / `.wfn-start-thumb`).
fn paint_radial_dot_grid(
    window: &mut Window,
    ox: f32,
    oy: f32,
    bw: f32,
    bh: f32,
    pan_x: f32,
    pan_y: f32,
    step: f32,
    dot_size: f32,
    dot_color: Hsla,
    base_alpha: f32,
    radial_fade: bool,
) {
    let step = step.clamp(8.0, 64.0);
    let start_x = ((pan_x % step) + step) % step;
    let start_y = ((pan_y % step) + step) % step;
    let cx = bw * 0.5;
    let cy = bh * 0.5;
    let rx = (bw * 0.48).max(1.0);
    let ry = (bh * 0.46).max(1.0);

    if !radial_fade {
        let mut b = PathBuilder::fill();
        let mut gx = start_x;
        while gx < bw {
            let mut gy = start_y;
            while gy < bh {
                let x = ox + gx;
                let y = oy + gy;
                b.move_to(point(px(x), px(y)));
                b.line_to(point(px(x + dot_size), px(y)));
                b.line_to(point(px(x + dot_size), px(y + dot_size)));
                b.line_to(point(px(x), px(y + dot_size)));
                b.close();
                gy += step;
            }
            gx += step;
        }
        if let Ok(path) = b.build() {
            window.paint_path(path, dot_color.opacity(base_alpha));
        }
        return;
    }

    // Three radial bands approximate OpenBot's `mask-image: radial-gradient(ellipse 85% 75%, #fff 45%, transparent 100%)`
    let mut inner = PathBuilder::fill();
    let mut mid = PathBuilder::fill();
    let mut outer = PathBuilder::fill();
    let mut gx = start_x;
    while gx < bw {
        let dx = (gx - cx) / rx;
        let dx2 = dx * dx;
        let mut gy = start_y;
        while gy < bh {
            let dy = (gy - cy) / ry;
            let r2 = dx2 + dy * dy;
            if r2 <= 1.25 {
                let target = if r2 <= 0.42 {
                    &mut inner
                } else if r2 <= 0.82 {
                    &mut mid
                } else {
                    &mut outer
                };
                let x = ox + gx;
                let y = oy + gy;
                target.move_to(point(px(x), px(y)));
                target.line_to(point(px(x + dot_size), px(y)));
                target.line_to(point(px(x + dot_size), px(y + dot_size)));
                target.line_to(point(px(x), px(y + dot_size)));
                target.close();
            }
            gy += step;
        }
        gx += step;
    }
    if let Ok(p) = inner.build() {
        window.paint_path(p, dot_color.opacity(base_alpha));
    }
    if let Ok(p) = mid.build() {
        window.paint_path(p, dot_color.opacity(base_alpha * 0.62));
    }
    if let Ok(p) = outer.build() {
        window.paint_path(p, dot_color.opacity(base_alpha * 0.25));
    }
}

pub(crate) fn edge_anchor_y_fraction(node: &WorkflowNode, branch: Option<WorkflowBranch>) -> f32 {
    if node.kind == WorkflowNodeKind::Condition {
        match branch {
            Some(WorkflowBranch::Yes) => 0.56,
            Some(WorkflowBranch::No) => 0.72,
            None => 0.56,
        }
    } else {
        0.54
    }
}

pub(crate) fn paint_workflow_edges_and_strokes(
    bounds: Bounds<Pixels>,
    state: &WorkflowCanvasState,
    loop_set: &BTreeSet<String>,
    palette: &OpenBotPalette,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if !bw.is_finite() || !bh.is_finite() || bw <= 2.0 || bh <= 2.0 {
        return;
    }
    // Cache live viewport bounds so pointer math, zoom-at-cursor, FitToView & Minimap lens stay pixel-accurate
    state.viewport_bounds.set(ox, oy, bw, bh);

    let is_light = palette.scheme == OpenBotColorScheme::Light;

    // 1. OpenBot pan/zoom circular radial dot-grid (`DotGrid`, 20px base with zoom LOD)
    let mut step = 20.0 * state.zoom;
    while step < 12.0 {
        step *= 2.0;
    }
    let dot_color: Hsla = pal_rgba(
        palette,
        "--openbot-text-primary",
        if is_light { 0x141414 } else { 0xffffff },
    )
    .into();
    let dot_alpha = if is_light { 0.14 } else { 0.145 };
    paint_radial_dot_grid(
        window,
        ox,
        oy,
        bw,
        bh,
        state.pan_x,
        state.pan_y,
        step,
        1.6,
        dot_color,
        dot_alpha,
        true,
    );

    // 2. Group frames (`.wfn-frame`)
    for frame in &state.group_frames {
        let fx = ox + (frame.x as f32) * state.zoom + state.pan_x;
        let fy = oy + (frame.y as f32) * state.zoom + state.pan_y;
        let fw = (frame.width as f32) * state.zoom;
        let fh = (frame.height as f32) * state.zoom;
        let tint: Hsla = parse_hex_rgb(&frame.color_hex, 0x3987e5).into();
        let mut fb = PathBuilder::fill();
        add_rounded_rect_contour(&mut fb, fx, fy, fw, fh, 18.0 * state.zoom.clamp(0.5, 1.5));
        if let Ok(path) = fb.build() {
            window.paint_path(path, tint.opacity(0.06));
        }
        let mut sb = PathBuilder::stroke(px(1.0));
        add_rounded_rect_contour(&mut sb, fx, fy, fw, fh, 18.0 * state.zoom.clamp(0.5, 1.5));
        if let Ok(path) = sb.build() {
            window.paint_path(path, dot_color.opacity(0.14));
        }
    }

    // 3. OpenBot Cubic Bezier edges (translucent dashed idle -> solid done -> bright accent running -> under-routed amber loops)
    let graph = state.display_graph();
    let node_map: HashMap<&str, &WorkflowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let step_status_map: HashMap<&str, WorkflowStepStatus> = state
        .hud_run
        .as_ref()
        .map(|run| {
            run.steps
                .iter()
                .map(|s| (s.node_id.as_str(), s.status))
                .collect()
        })
        .unwrap_or_default();
    let warn_color: Hsla = pal_rgba(palette, "--openbot-warning", 0xff9412).into();
    let success_color: Hsla = pal_rgba(palette, "--openbot-success", 0x31cf76).into();
    let accent_color: Hsla = pal_rgba(palette, "--openbot-accent", 0x007cf7).into();
    let neutral_edge: Hsla = pal_rgba(
        palette,
        "--openbot-text-primary",
        if is_light { 0x141414 } else { 0xffffff },
    )
    .into();

    let port_outset = 10.0 * state.zoom;
    for edge in &graph.edges {
        let (Some(src), Some(dst)) = (
            node_map.get(edge.from.as_str()),
            node_map.get(edge.to.as_str()),
        ) else {
            continue;
        };
        let (sw, sh) = node_dimensions(src);
        let (_, dh) = node_dimensions(dst);
        let src_y_frac = edge_anchor_y_fraction(src, edge.branch);
        let sx = ox + (src.at.x as f32 + sw) * state.zoom + state.pan_x + port_outset;
        let sy = oy + (src.at.y as f32 + sh * src_y_frac) * state.zoom + state.pan_y;
        let tx = ox + (dst.at.x as f32) * state.zoom + state.pan_x - port_outset;
        let ty = oy + (dst.at.y as f32 + dh * 0.54) * state.zoom + state.pan_y;
        let is_loop = loop_set.contains(&edge.id);
        let is_selected_lineage = state
            .selected_node_ids
            .iter()
            .any(|id| id == &edge.from || id == &edge.to);
        let src_done = step_status_map.get(edge.from.as_str()) == Some(&WorkflowStepStatus::Done);
        let dst_running =
            step_status_map.get(edge.to.as_str()) == Some(&WorkflowStepStatus::Running);

        let dx = ((tx - sx).abs() * 0.48).max(56.0 * state.zoom);
        let (c1, c2) = if is_loop {
            let under = (sh.max(dh) * 0.72 + 48.0) * state.zoom;
            ((sx + dx * 0.8, sy + under), (tx - dx * 0.8, ty + under))
        } else {
            ((sx + dx, sy), (tx - dx, ty))
        };
        let stroke_w = (if is_loop || dst_running { 2.2 } else { 1.75 }) * state.zoom.clamp(0.7, 1.4);

        if is_loop {
            let mut eb = PathBuilder::stroke(px(stroke_w));
            eb.move_to(point(px(sx), px(sy)));
            eb.cubic_bezier_to(
                point(px(tx), px(ty)),
                point(px(c1.0), px(c1.1)),
                point(px(c2.0), px(c2.1)),
            );
            if let Ok(path) = eb.build() {
                window.paint_path(path, warn_color.opacity(0.88));
            }
        } else if dst_running {
            let mut eb = PathBuilder::stroke(px(stroke_w + 0.5));
            eb.move_to(point(px(sx), px(sy)));
            eb.cubic_bezier_to(
                point(px(tx), px(ty)),
                point(px(c1.0), px(c1.1)),
                point(px(c2.0), px(c2.1)),
            );
            if let Ok(path) = eb.build() {
                window.paint_path(path, accent_color.opacity(0.92));
            }
        } else if src_done {
            let color = match edge.branch {
                Some(WorkflowBranch::Yes) => success_color.opacity(0.78),
                _ => neutral_edge.opacity(if is_selected_lineage { 0.72 } else { 0.54 }),
            };
            let mut eb = PathBuilder::stroke(px(stroke_w));
            eb.move_to(point(px(sx), px(sy)));
            eb.cubic_bezier_to(
                point(px(tx), px(ty)),
                point(px(c1.0), px(c1.1)),
                point(px(c2.0), px(c2.1)),
            );
            if let Ok(path) = eb.build() {
                window.paint_path(path, color);
            }
        } else {
            let dash_color = if is_selected_lineage {
                let p_col: Hsla = port_color(edge.port_type, palette).into();
                p_col.opacity(0.78)
            } else {
                neutral_edge.opacity(if is_light { 0.30 } else { 0.32 })
            };
            paint_dashed_cubic_bezier(
                window,
                (sx, sy),
                c1,
                c2,
                (tx, ty),
                stroke_w,
                (6.0 * state.zoom).clamp(4.0, 10.0),
                (5.0 * state.zoom).clamp(3.0, 8.0),
                dash_color,
            );
        }
    }

    // 3b. Live dashed rubber-band Bezier wire while connecting from a port
    if let (Some(conn), Some((cur_lx, cur_ly))) = (&state.connecting_from, state.pointer_canvas_pos) {
        if let Some(src) = node_map.get(conn.from_node_id.as_str()) {
            let (sw, sh) = node_dimensions(src);
            let src_y_frac = edge_anchor_y_fraction(src, conn.branch);
            let sx = ox + (src.at.x as f32 + sw) * state.zoom + state.pan_x + port_outset;
            let sy = oy + (src.at.y as f32 + sh * src_y_frac) * state.zoom + state.pan_y;
            let tx = ox + cur_lx;
            let ty = oy + cur_ly;
            let dx = ((tx - sx).abs() * 0.48).max(48.0 * state.zoom);
            let p_col: Hsla = port_color(conn.port_type, palette).into();
            paint_dashed_cubic_bezier(
                window,
                (sx, sy),
                (sx + dx, sy),
                (tx - dx, ty),
                (tx, ty),
                2.0,
                6.0,
                4.0,
                p_col.opacity(0.9),
            );
        }
    }

    // 4. Freehand ink strokes
    for stroke in &graph.strokes {
        if stroke.points.len() < 2 {
            continue;
        }
        let width_px = ((stroke.width as f32) * state.zoom).clamp(1.0, 28.0);
        let ink_base: Hsla = parse_hex_rgb(&stroke.color, 0x42a0ff).into();
        let alpha = if stroke.brush.eq_ignore_ascii_case("highlighter") {
            0.40
        } else {
            0.92
        };
        let mut sb = PathBuilder::stroke(px(width_px));
        for (idx, pt) in stroke.points.iter().enumerate() {
            let p = point(
                px(ox + (pt.x as f32) * state.zoom + state.pan_x),
                px(oy + (pt.y as f32) * state.zoom + state.pan_y),
            );
            if idx == 0 {
                sb.move_to(p);
            } else {
                sb.line_to(p);
            }
        }
        if let Ok(path) = sb.build() {
            window.paint_path(path, ink_base.opacity(alpha));
        }
    }

    // 5. Marquee drag selection rectangle (`.wfn-marquee`)
    if let Some(WorkflowPointerDrag::MarqueeSelect {
        start_x,
        start_y,
        cur_x,
        cur_y,
    }) = state.pointer_drag
    {
        let rx0 = ox + start_x.min(cur_x);
        let ry0 = oy + start_y.min(cur_y);
        let rw = (cur_x - start_x).abs();
        let rh = (cur_y - start_y).abs();
        if rw > 2.0 && rh > 2.0 {
            let mut mf = PathBuilder::fill();
            add_rounded_rect_contour(&mut mf, rx0, ry0, rw, rh, 4.0);
            if let Ok(path) = mf.build() {
                window.paint_path(path, neutral_edge.opacity(0.06));
            }
            let mut ms = PathBuilder::stroke(px(1.0));
            add_rounded_rect_contour(&mut ms, rx0, ry0, rw, rh, 4.0);
            if let Ok(path) = ms.build() {
                window.paint_path(path, neutral_edge.opacity(0.36));
            }
        }
    }
}

/// Exact 1:1 OpenBot `templateThumb()` mini-graph painter (`workflow-start.tsx` & `workflows.css` L1070-1101).
/// Renders the 10×10px dark dot-grid inset, scaled 2D branching cubic Bezier links, and
/// kind-colored rounded rectangles (`fill: mix(kind 28%, bg_frame)`, `stroke: kind 70%`).
pub(crate) fn paint_template_mini_graph(
    bounds: Bounds<Pixels>,
    template_id: &str,
    palette: &OpenBotPalette,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if !bw.is_finite() || !bh.is_finite() || bw <= 4.0 || bh <= 4.0 {
        return;
    }

    let is_light = palette.scheme == OpenBotColorScheme::Light;
    let bg_frame = pal_rgba(
        palette,
        "--openbot-bg-frame",
        if is_light { 0xe8e8eb } else { 0x0d0d0d },
    );
    let text_pri = pal_rgba(
        palette,
        "--openbot-text-primary",
        if is_light { 0x141414 } else { 0xffffff },
    );
    let dot_hsla: Hsla = text_pri.into();

    // 1. 10px × 10px subtle dot grid inside `.wfn-start-thumb`
    paint_radial_dot_grid(
        window,
        ox,
        oy,
        bw,
        bh,
        5.0,
        5.0,
        10.0,
        1.1,
        dot_hsla,
        if is_light { 0.13 } else { 0.12 },
        false,
    );

    if template_id == "blank" {
        return;
    }

    // Exact node coordinates & sizes from OpenBot `workflow-start.tsx`
    let (steps, edges): (&[(&str, WorkflowNodeKind, f32, f32)], &[(&str, &str)]) = match template_id
    {
        "morningBrief" => (
            &[
                ("start", WorkflowNodeKind::Trigger, 0.0, 40.0),
                ("collect", WorkflowNodeKind::Agent, 440.0, 0.0),
                ("send", WorkflowNodeKind::Output, 920.0, 40.0),
            ],
            &[("start", "collect"), ("collect", "send")],
        ),
        "answerIssues" => (
            &[
                ("issue", WorkflowNodeKind::Trigger, 0.0, 60.0),
                ("triage", WorkflowNodeKind::Agent, 440.0, 0.0),
                ("reply", WorkflowNodeKind::Output, 920.0, -160.0),
                ("label", WorkflowNodeKind::Output, 920.0, 240.0),
            ],
            &[("issue", "triage"), ("triage", "reply"), ("triage", "label")],
        ),
        "weeklyReport" => (
            &[
                ("friday", WorkflowNodeKind::Trigger, 0.0, 40.0),
                ("sum", WorkflowNodeKind::Agent, 440.0, 0.0),
                ("check", WorkflowNodeKind::Approval, 920.0, 40.0),
                ("post", WorkflowNodeKind::Output, 1360.0, 40.0),
            ],
            &[("friday", "sum"), ("sum", "check"), ("check", "post")],
        ),
        "priceWatch" => (
            &[
                ("morning", WorkflowNodeKind::Trigger, 0.0, 40.0),
                ("read", WorkflowNodeKind::Agent, 440.0, 0.0),
                ("lower", WorkflowNodeKind::Condition, 920.0, 40.0),
                ("alert", WorkflowNodeKind::Output, 1360.0, 40.0),
            ],
            &[("morning", "read"), ("read", "lower"), ("lower", "alert")],
        ),
        "socialPost" => (
            &[
                ("idea", WorkflowNodeKind::Prompt, 0.0, 160.0),
                ("write", WorkflowNodeKind::Llm, 440.0, 0.0),
                ("picture", WorkflowNodeKind::Image, 440.0, 380.0),
            ],
            &[("idea", "write"), ("idea", "picture")],
        ),
        _ => return,
    };

    let thumb_node_w = |kind: WorkflowNodeKind| -> f32 {
        match kind {
            WorkflowNodeKind::Agent | WorkflowNodeKind::Llm => 350.0,
            WorkflowNodeKind::Trigger | WorkflowNodeKind::Output => 320.0,
            _ => 300.0,
        }
    };
    let thumb_node_h = 200.0_f32;

    let mut left = f32::INFINITY;
    let mut top = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    let mut bottom = f32::NEG_INFINITY;
    for &(_, kind, x, y) in steps {
        let w = thumb_node_w(kind);
        left = left.min(x);
        top = top.min(y);
        right = right.max(x + w);
        bottom = bottom.max(y + thumb_node_h);
    }
    let span_w = (right - left).max(1.0);
    let span_h = (bottom - top).max(1.0);
    let margin_x = (bw * 0.08).clamp(12.0, 22.0);
    let margin_y = (bh * 0.14).clamp(12.0, 18.0);
    let scale = ((bw - margin_x * 2.0) / span_w).min((bh - margin_y * 2.0) / span_h);
    let off_x = ox + (bw - span_w * scale) * 0.5;
    let off_y = oy + (bh - span_h * scale) * 0.5;

    let mut placed: HashMap<&str, (WorkflowNodeKind, f32, f32, f32, f32)> = HashMap::new();
    for &(id, kind, x, y) in steps {
        let px_x = off_x + (x - left) * scale;
        let px_y = off_y + (y - top) * scale;
        let px_w = thumb_node_w(kind) * scale;
        let px_h = thumb_node_h * scale;
        placed.insert(id, (kind, px_x, px_y, px_w, px_h));
    }

    // 2. Smooth cubic Bezier edges (`.wfn-start-link`)
    let link_color = dot_hsla.opacity(if is_light { 0.30 } else { 0.34 });
    for &(from_id, to_id) in edges {
        let (Some(&(_, fx, fy, fw, fh)), Some(&(_, tx, ty, _, th))) =
            (placed.get(from_id), placed.get(to_id))
        else {
            continue;
        };
        let x1 = fx + fw;
        let y1 = fy + fh * 0.5;
        let x2 = tx;
        let y2 = ty + th * 0.5;
        let bend = ((x2 - x1) * 0.5).max(8.0);
        let mut eb = PathBuilder::stroke(px(1.35));
        eb.move_to(point(px(x1), px(y1)));
        eb.cubic_bezier_to(
            point(px(x2), px(y2)),
            point(px(x1 + bend), px(y1)),
            point(px(x2 - bend), px(y2)),
        );
        if let Ok(path) = eb.build() {
            window.paint_path(path, link_color);
        }
    }

    // 3. Kind-tinted rounded rectangles (`.wfn-start-node`)
    for &(id, _, _, _) in steps {
        let Some(&(kind, nx, ny, nw, nh)) = placed.get(id) else {
            continue;
        };
        let kind_col = node_kind_accent(kind, palette);
        let fill_col = mix_rgba(kind_col, bg_frame, 0.28);
        let stroke_col: Hsla = kind_col.into();
        let radius = (4.0_f32).min(nh * 0.22);

        let mut fb = PathBuilder::fill();
        add_rounded_rect_contour(&mut fb, nx, ny, nw, nh, radius);
        if let Ok(path) = fb.build() {
            window.paint_path(path, fill_col);
        }

        let mut sb = PathBuilder::stroke(px(1.1));
        add_rounded_rect_contour(&mut sb, nx, ny, nw, nh, radius);
        if let Ok(path) = sb.build() {
            window.paint_path(path, stroke_col.opacity(0.72));
        }
    }
}

/// Exact 1:1 OpenBot `WorkflowsEmptyBackdrop` 5-node diamond DAG silhouette painter (`WorkflowsEmpty.tsx`).
pub(crate) fn paint_empty_ambient_dag(
    bounds: Bounds<Pixels>,
    palette: &OpenBotPalette,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if !bw.is_finite() || !bh.is_finite() || bw <= 20.0 || bh <= 20.0 {
        return;
    }

    let is_light = palette.scheme == OpenBotColorScheme::Light;
    let text_pri = pal_rgba(
        palette,
        "--openbot-text-primary",
        if is_light { 0x141414 } else { 0xffffff },
    );
    let card_bg = pal_rgba(
        palette,
        "--openbot-bg-canvas",
        if is_light { 0xffffff } else { 0x1a1a1a },
    );
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let text_hsla: Hsla = text_pri.into();

    // 24px radial dot grid matching `.wfn-none-backdrop`
    paint_radial_dot_grid(
        window,
        ox,
        oy,
        bw,
        bh,
        12.0,
        12.0,
        24.0,
        1.5,
        text_hsla,
        if is_light { 0.13 } else { 0.13 },
        true,
    );

    // 5-node diamond DAG from `WorkflowsEmpty.tsx`: WORLD 1280×620, NODE_WIDTH 240, height 88
    let world_w = 1280.0_f32;
    let world_h = 620.0_f32;
    let margin = 48.0_f32;
    let scale = ((bw - margin * 2.0) / world_w)
        .min((bh - margin * 2.0) / world_h)
        .clamp(0.35, 1.0);
    let off_x = ox + (bw - world_w * scale) * 0.5;
    let off_y = oy + (bh - world_h * scale) * 0.5;
    let nw = 240.0 * scale;
    let nh = 84.0 * scale;

    let nodes: [(&str, f32, f32, bool); 5] = [
        ("trigger", 0.0, 260.0, false),
        ("agent", 340.0, 20.0, true),
        ("llm", 700.0, 20.0, false),
        ("image", 700.0, 500.0, false),
        ("output", 1040.0, 260.0, false),
    ];
    let pos_map: HashMap<&str, (f32, f32)> = nodes
        .iter()
        .map(|&(id, x, y, _)| (id, (off_x + x * scale, off_y + y * scale)))
        .collect();
    let edges = [
        ("trigger", "agent"),
        ("agent", "llm"),
        ("agent", "image"),
        ("llm", "output"),
        ("image", "output"),
    ];

    for (from_id, to_id) in edges {
        let (Some(&(x1, y1)), Some(&(x2, y2))) = (pos_map.get(from_id), pos_map.get(to_id)) else {
            continue;
        };
        let sx = x1 + nw;
        let sy = y1 + nh * 0.5;
        let tx = x2;
        let ty = y2 + nh * 0.5;
        let bend = ((tx - sx) * 0.5).max(40.0 * scale);
        let mut eb = PathBuilder::stroke(px(1.5));
        eb.move_to(point(px(sx), px(sy)));
        eb.cubic_bezier_to(
            point(px(tx), px(ty)),
            point(px(sx + bend), px(sy)),
            point(px(tx - bend), px(ty)),
        );
        if let Ok(path) = eb.build() {
            window.paint_path(path, text_hsla.opacity(0.14));
        }
    }

    for &(_, wx, wy, highlight) in &nodes {
        let nx = off_x + wx * scale;
        let ny = off_y + wy * scale;
        let mut fb = PathBuilder::fill();
        add_rounded_rect_contour(&mut fb, nx, ny, nw, nh, 14.0 * scale);
        if let Ok(path) = fb.build() {
            let c: Hsla = card_bg.into();
            window.paint_path(path, c.opacity(0.55));
        }
        let mut sb = PathBuilder::stroke(px(if highlight { 1.4 } else { 1.0 }));
        add_rounded_rect_contour(&mut sb, nx, ny, nw, nh, 14.0 * scale);
        if let Ok(path) = sb.build() {
            let border: Hsla = if highlight {
                let a: Hsla = accent.into();
                a.opacity(0.45)
            } else {
                text_hsla.opacity(0.11)
            };
            window.paint_path(path, border);
        }
        // 3 subtle skeleton lines inside each ambient card
        let line_h = (6.0 * scale).max(3.0);
        let pad_x = 14.0 * scale;
        let pad_y = 18.0 * scale;
        for (i, frac) in [0.76_f32, 0.62, 0.44].into_iter().enumerate() {
            let ly = ny + pad_y + (i as f32) * (line_h + 9.0 * scale);
            let lw = (nw - pad_x * 2.0) * frac;
            let mut lb = PathBuilder::fill();
            add_rounded_rect_contour(&mut lb, nx + pad_x, ly, lw, line_h, line_h * 0.5);
            if let Ok(path) = lb.build() {
                window.paint_path(path, text_hsla.opacity(0.08));
            }
        }
    }
}

/// Maps a click point `(local_x, local_y)` inside a `minimap_w × minimap_h` minimap back to world coords.
pub(crate) fn minimap_local_to_world(
    state: &WorkflowCanvasState,
    local_x: f32,
    local_y: f32,
    minimap_w: f32,
    minimap_h: f32,
) -> (f32, f32) {
    let bw = minimap_w.max(1.0);
    let bh = minimap_h.max(1.0);
    let (min_x, min_y, max_x, max_y) = state
        .content_bounds()
        .unwrap_or((0.0, 0.0, 1200.0, 720.0));
    let span_x = (max_x - min_x + 160.0).max(480.0);
    let span_y = (max_y - min_y + 160.0).max(320.0);
    let scale = ((bw - 16.0) / span_x).min((bh - 16.0) / span_y).max(0.01);
    let pad_x = (bw - span_x * scale) * 0.5;
    let pad_y = (bh - span_y * scale) * 0.5;
    let wx = (local_x - pad_x) / scale + min_x - 80.0;
    let wy = (local_y - pad_y) / scale + min_y - 80.0;
    (wx, wy)
}

pub(crate) fn paint_workflow_minimap(
    bounds: Bounds<Pixels>,
    state: &WorkflowCanvasState,
    loop_set: &BTreeSet<String>,
    palette: &OpenBotPalette,
    window: &mut Window,
) {
    let graph = state.display_graph();
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let (min_x, min_y, max_x, max_y) = state
        .content_bounds()
        .unwrap_or((0.0, 0.0, 1200.0, 720.0));
    let span_x = (max_x - min_x + 160.0).max(480.0);
    let span_y = (max_y - min_y + 160.0).max(320.0);
    let scale = ((bw - 16.0) / span_x).min((bh - 16.0) / span_y).max(0.01);
    let pad_x = ox + (bw - span_x * scale) * 0.5;
    let pad_y = oy + (bh - span_y * scale) * 0.5;

    let map_pt = |wx: f32, wy: f32| -> (f32, f32) {
        (
            pad_x + (wx - min_x + 80.0) * scale,
            pad_y + (wy - min_y + 80.0) * scale,
        )
    };

    let is_light = palette.scheme == OpenBotColorScheme::Light;
    let node_map: HashMap<&str, &WorkflowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let warn_c: Hsla = pal_rgba(palette, "--openbot-warning", 0xff9412).into();
    let text_pri: Hsla = pal_rgba(
        palette,
        "--openbot-text-primary",
        if is_light { 0x141414 } else { 0xffffff },
    )
    .into();

    for edge in &graph.edges {
        let (Some(src), Some(dst)) = (
            node_map.get(edge.from.as_str()),
            node_map.get(edge.to.as_str()),
        ) else {
            continue;
        };
        let (sw, sh) = node_dimensions(src);
        let (_, dh) = node_dimensions(dst);
        let (x1, y1) = map_pt(src.at.x as f32 + sw, src.at.y as f32 + sh * 0.5);
        let (x2, y2) = map_pt(dst.at.x as f32, dst.at.y as f32 + dh * 0.5);
        let bend = ((x2 - x1) * 0.5).max(5.0);
        let mut eb = PathBuilder::stroke(px(if loop_set.contains(&edge.id) { 1.4 } else { 1.0 }));
        eb.move_to(point(px(x1), px(y1)));
        eb.cubic_bezier_to(
            point(px(x2), px(y2)),
            point(px(x1 + bend), px(y1)),
            point(px(x2 - bend), px(y2)),
        );
        if let Ok(path) = eb.build() {
            window.paint_path(
                path,
                if loop_set.contains(&edge.id) {
                    warn_c.opacity(0.92)
                } else {
                    text_pri.opacity(0.28)
                },
            );
        }
    }

    for node in &graph.nodes {
        let (nw, nh) = node_dimensions(node);
        let (x0, y0) = map_pt(node.at.x as f32, node.at.y as f32);
        let rw = (nw * scale).max(7.0);
        let rh = (nh * scale).max(5.0);
        let selected = state.selected_node_ids.iter().any(|id| id == &node.id);
        let fill: Hsla = if selected {
            text_pri.opacity(0.92)
        } else {
            let c: Hsla = node_kind_accent(node.kind, palette).into();
            c.opacity(0.45)
        };
        let mut nb = PathBuilder::fill();
        add_rounded_rect_contour(&mut nb, x0, y0, rw, rh, 2.0);
        if let Ok(path) = nb.build() {
            window.paint_path(path, fill);
        }
    }

    // OpenBot viewport lens box (`.wfn-minimap-view`: 4% fill, 64% white stroke) using live viewport bounds
    let (_, _, live_vw, live_vh) = state.viewport_bounds.get();
    let vp_wx = -state.pan_x / state.zoom.max(0.05);
    let vp_wy = -state.pan_y / state.zoom.max(0.05);
    let vp_ww = live_vw.max(320.0) / state.zoom.max(0.05);
    let vp_wh = live_vh.max(240.0) / state.zoom.max(0.05);
    let (vx0, vy0) = map_pt(vp_wx, vp_wy);
    let vw = (vp_ww * scale).clamp(18.0, bw);
    let vh = (vp_wh * scale).clamp(12.0, bh);
    let mut vf = PathBuilder::fill();
    add_rounded_rect_contour(&mut vf, vx0, vy0, vw, vh, 3.0);
    if let Ok(path) = vf.build() {
        window.paint_path(path, text_pri.opacity(0.05));
    }
    let mut vb = PathBuilder::stroke(px(1.3));
    add_rounded_rect_contour(&mut vb, vx0, vy0, vw, vh, 3.0);
    if let Ok(path) = vb.build() {
        window.paint_path(path, text_pri.opacity(0.62));
    }
}

pub(crate) fn node_text_field<'a>(node: &'a WorkflowNode, key: &str) -> Option<&'a str> {
    match node.fields.get(key) {
        Some(WorkflowFieldValue::Text(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        _ => None,
    }
}

pub(crate) fn node_plugin_app_id(node: &WorkflowNode) -> Option<&str> {
    node_text_field(node, "pluginAppId").or_else(|| node_text_field(node, "plugin_app_id"))
}

pub(crate) fn node_plugin_automation_id(node: &WorkflowNode) -> Option<&str> {
    node_text_field(node, "pluginAutomationId")
        .or_else(|| node_text_field(node, "plugin_automation_id"))
}

pub(crate) fn is_plugin_app_run_node(node: &WorkflowNode) -> bool {
    if node.kind != WorkflowNodeKind::Run {
        return false;
    }
    let explicit = node_text_field(node, "runMode")
        .or_else(|| node_text_field(node, "run_mode"))
        .map(|s| s.eq_ignore_ascii_case("plugin_app"));
    explicit.unwrap_or_else(|| node_plugin_app_id(node).is_some())
}

pub(crate) fn node_summary_text(node: &WorkflowNode) -> String {
    let field_str = |key: &str| -> Option<&str> { node_text_field(node, key) };
    let owned: String;
    let raw: &str = match node.kind {
        WorkflowNodeKind::Trigger => field_str("event")
            .or_else(|| field_str("trigger"))
            .unwrap_or("Manual trigger"),
        WorkflowNodeKind::Run => {
            if is_plugin_app_run_node(node) {
                if let Some(app_id) = node_plugin_app_id(node) {
                    if let Some(auto_id) = node_plugin_automation_id(node) {
                        owned = format!("🔌 {app_id}::{auto_id}");
                    } else {
                        owned = format!("🔌 {app_id}");
                    }
                    owned.as_str()
                } else {
                    "🔌 Select installed plugin app (0 Token)"
                }
            } else {
                field_str("op")
                    .or_else(|| field_str("inline_script"))
                    .or_else(|| field_str("browser_url"))
                    .or_else(|| field_str("computer_target_app"))
                    .or_else(|| field_str("http_url"))
                    .or_else(|| field_str("tool_name"))
                    .or_else(|| field_str("stepName"))
                    .or_else(|| field_str("target"))
                    .unwrap_or("Deterministic 0-token step")
            }
        }
        WorkflowNodeKind::Agent => {
            if let Some(task) = field_str("task") {
                task
            } else if let Some(app_id) = node_plugin_app_id(node) {
                owned = format!("🔌 {app_id}");
                owned.as_str()
            } else {
                field_str("agentId").unwrap_or("Assign agent task")
            }
        }
        WorkflowNodeKind::Llm => field_str("prompt")
            .or_else(|| field_str("model"))
            .unwrap_or("Model completion step"),
        WorkflowNodeKind::Condition => field_str("rule")
            .or_else(|| field_str("check"))
            .unwrap_or("Evaluate branch rule"),
        WorkflowNodeKind::Approval => field_str("question").unwrap_or("Require human sign-off"),
        WorkflowNodeKind::Output => field_str("message")
            .or_else(|| field_str("target"))
            .unwrap_or("Emit workflow output"),
        WorkflowNodeKind::Image => field_str("prompt")
            .or_else(|| field_str("model"))
            .unwrap_or("Generate image or video"),
        WorkflowNodeKind::Asset => field_str("fileId").unwrap_or("Attached media asset"),
        WorkflowNodeKind::Prompt
        | WorkflowNodeKind::Text
        | WorkflowNodeKind::Note
        | WorkflowNodeKind::Shape => field_str("text").unwrap_or("Canvas annotation"),
    };
    if raw.chars().count() > 64 {
        let mut clipped: String = raw.chars().take(61).collect();
        clipped.push_str("...");
        clipped
    } else {
        raw.to_string()
    }
}

fn render_workflow_node_card(
    node: &WorkflowNode,
    state: &WorkflowCanvasState,
    hud_step: Option<&WorkflowHudStep>,
    palette: &OpenBotPalette,
    now_sec: f64,
) -> Div {
    let (nw, nh) = node_dimensions(node);
    let sx = (node.at.x as f32) * state.zoom + state.pan_x;
    let sy = (node.at.y as f32) * state.zoom + state.pan_y;
    let sw = (nw * state.zoom).max(120.0);
    let sh = (nh * state.zoom).max(68.0);
    let selected = state.selected_node_ids.iter().any(|id| id == &node.id);
    let accent = node_kind_accent(node.kind, palette);
    let text_primary = pal_rgba(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = pal_rgba(palette, "--openbot-text-muted", 0x979797);
    let border_default = pal_rgba(palette, "--openbot-border-grouped", 0x333335);
    let card_bg = match node.kind {
        WorkflowNodeKind::Note => rgb(0x2a220e),
        WorkflowNodeKind::Shape => pal_rgba(palette, "--openbot-bg-surface-raised", 0x242424),
        WorkflowNodeKind::Text => pal_rgba(palette, "--openbot-bg-glass", 0x212121),
        _ => pal_rgba(palette, "--openbot-bg-surface", 0x212121),
    };
    let ports = node.kind.ports();
    let is_dark = palette.scheme == OpenBotColorScheme::Dark;
    let plugin_indigo = rgb(if is_dark { 0xa78bfa } else { 0x6d28d9 });
    let plugin_teal = rgb(if is_dark { 0x2dd4bf } else { 0x0d9488 });
    let is_plugin_run = is_plugin_app_run_node(node);
    let bound_plugin_name = node_plugin_app_id(node).map(|aid| state.plugin_display_name(aid));

    let mut header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(border_default);

    let mut header_left = div().flex().items_center().gap(px(6.0));
    if node.kind == WorkflowNodeKind::Agent {
        let mut props = AgentAvatarProps::new(node.agent_id().unwrap_or(node.id.as_str())).with_size(20.0);
        props.dark_scheme = is_dark;
        props.reduced_motion = state.reduced_motion;
        if let Some(step) = hud_step {
            props.mood = match step.status {
                WorkflowStepStatus::Running => AvatarMood::Working,
                WorkflowStepStatus::Approval => AvatarMood::Waiting,
                WorkflowStepStatus::Failed => AvatarMood::Failed,
                WorkflowStepStatus::Done => AvatarMood::Responded,
                _ => AvatarMood::Idle,
            };
        }
        header_left = header_left.child(render_agent_avatar(&props, None, now_sec));
    } else {
        header_left = header_left.child(tg_icon_rgba(
            node_kind_icon(node.kind),
            14.0,
            if is_plugin_run { plugin_indigo } else { accent },
        ));
    }
    header_left = header_left.child(
        div()
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(text_primary)
            .child(if is_plugin_run {
                "🔌 插件应用 (0 Token)"
            } else {
                node_kind_label(node.kind)
            }),
    );
    header = header.child(header_left).child(
        div()
            .text_size(px(10.0))
            .text_color(text_muted)
            .child(node.id.clone()),
    );

    let plugin_chip_row = if is_plugin_run {
        let label = match bound_plugin_name {
            Some(pname) if !pname.is_empty() => format!("🔌 插件: {pname}"),
            _ => "🔌 未选择插件".to_string(),
        };
        Some(
            div()
                .mx(px(10.0))
                .mt(px(5.0))
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(4.0))
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(999.0))
                        .bg(Rgba { a: 0.16, ..plugin_indigo })
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(plugin_indigo)
                        .child(label),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(999.0))
                        .bg(Rgba { a: 0.16, ..plugin_teal })
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(plugin_teal)
                        .child("0 Token"),
                ),
        )
    } else if node.kind == WorkflowNodeKind::Agent {
        bound_plugin_name.filter(|p| !p.is_empty()).map(|pname| {
            div()
                .mx(px(10.0))
                .mt(px(5.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(999.0))
                        .bg(Rgba { a: 0.16, ..plugin_indigo })
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(plugin_indigo)
                        .child(format!("🔌 {pname}")),
                )
        })
    } else {
        None
    };

    let mut footer = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(8.0))
        .py(px(5.0));

    let mut in_ports = div().flex().items_center().gap(px(4.0));
    for &p in ports.inputs {
        in_ports = in_ports.child(
            div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(port_color(p, palette))
                .text_size(px(9.0))
                .text_color(port_color(p, palette))
                .child(p.as_str()),
        );
    }

    let mut out_ports = div().flex().items_center().gap(px(4.0));
    if node.kind == WorkflowNodeKind::Condition {
        out_ports = out_ports
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(pal_rgba(palette, "--openbot-success-soft", 0x1b3a27))
                    .text_size(px(9.0))
                    .text_color(pal_rgba(palette, "--openbot-success", 0x31cf76))
                    .child("Yes"),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(pal_rgba(palette, "--openbot-danger-soft", 0x3a1b1f))
                    .text_size(px(9.0))
                    .text_color(pal_rgba(palette, "--openbot-danger", 0xfd2f3b))
                    .child("No"),
            );
    } else {
        for &p in ports.outputs {
            out_ports = out_ports.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(port_color(p, palette))
                    .text_size(px(9.0))
                    .text_color(port_color(p, palette))
                    .child(p.as_str()),
            );
        }
    }
    footer = footer.child(in_ports).child(out_ports);

    div()
        .absolute()
        .left(px(sx))
        .top(px(sy))
        .w(px(sw))
        .min_h(px(sh))
        .rounded(px(14.0))
        .bg(card_bg)
        .border_1()
        .border_color(if selected { accent } else { border_default })
        .flex()
        .flex_col()
        .justify_between()
        .child(header)
        .when_some(plugin_chip_row, |el, row| el.child(row))
        .child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .text_size(px(12.0))
                .text_color(pal_rgba(palette, "--openbot-text-secondary", 0xdcdcdc))
                .child(node_summary_text(node)),
        )
        .when_some(hud_step, |el, step| {
            let sc = step_status_color(step.status, palette);
            el.child(
                div()
                    .mx(px(8.0))
                    .mb(px(4.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(sc)
                    .text_size(px(10.0))
                    .text_color(sc)
                    .child(format!("{:?} · {}ms", step.status, step.elapsed_ms)),
            )
        })
        .child(footer)
}

/// Renders the interactive pan/zoom GPUI `WorkflowCanvas` including Bezier edges,
/// loop-edge highlights, freehand ink strokes, all 12 node kinds, peer cursors,
/// `WorkflowZoomMenu`, `WorkflowVersionBar`, live run HUD, and `WorkflowMinimap`.
pub fn render_workflow_canvas(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    now_sec: f64,
) -> Div {
    let bg_canvas = pal_rgba(palette, "--openbot-bg-canvas", 0x1a1a1a);
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", 0x212121);
    let bg_control = pal_rgba(palette, "--openbot-bg-control", 0x212121);
    let bg_glass = pal_rgba(palette, "--openbot-bg-glass", 0x212121);
    let border = pal_rgba(palette, "--openbot-border-grouped", 0x333335);
    let text_primary = pal_rgba(palette, "--openbot-text-primary", 0xffffff);
    let text_muted = pal_rgba(palette, "--openbot-text-muted", 0x979797);
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let warning = pal_rgba(palette, "--openbot-warning", 0xff9412);

    let loop_set: BTreeSet<String> = workflow_loop_edges(&state.graph.nodes, &state.graph.edges);
    let hud_step_map: HashMap<&str, &WorkflowHudStep> = state
        .hud_run
        .as_ref()
        .map(|run| run.steps.iter().map(|s| (s.node_id.as_str(), s)).collect())
        .unwrap_or_default();

    // Top toolbar
    let mut tool_strip = div().flex().items_center().gap(px(4.0));
    for tool in WorkflowInkTool::ALL {
        let active = state.active_tool == tool;
        tool_strip = tool_strip.child(
            div()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .bg(if active { accent } else { bg_control })
                .text_size(px(11.0))
                .text_color(if active {
                    pal_rgba(palette, "--openbot-text-on-accent", 0xffffff)
                } else {
                    text_muted
                })
                .child(tool.label()),
        );
    }

    let mut presence_bar = div().flex().items_center().gap(px(4.0));
    for peer in state.peer_cursors.iter().filter(|p| p.active) {
        let peer_c = parse_hex_rgb(&peer.color_hex, 0x42a0ff);
        presence_bar = presence_bar.child(
            div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(peer_c)
                .text_size(px(10.0))
                .text_color(peer_c)
                .child(peer.display_name.clone()),
        );
    }

    let toolbar = div()
        .h(px(44.0))
        .px(px(14.0))
        .bg(bg_surface)
        .border_b_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(tg_icon_rgba(IconName::FolderWork, 16.0, accent))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_primary)
                        .child(state.title.clone()),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(bg_control)
                        .text_size(px(11.0))
                        .text_color(text_muted)
                        .child(format!(
                            "r{} · {}/{} nodes · {}/{} edges",
                            state.revision,
                            state.graph.nodes.len(),
                            WORKFLOW_MAX_NODES,
                            state.graph.edges.len(),
                            WORKFLOW_MAX_EDGES
                        )),
                )
                .when(!loop_set.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(pal_rgba(palette, "--openbot-warning-soft", 0x3a280a))
                            .text_size(px(11.0))
                            .text_color(warning)
                            .child(format!("{} loop edge(s)", loop_set.len())),
                    )
                }),
        )
        .child(tool_strip)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(presence_bar)
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(8.0))
                        .bg(bg_control)
                        .border_1()
                        .border_color(border)
                        .text_size(px(11.0))
                        .text_color(text_primary)
                        .child(if state.tidy_applied { "Tidy ✓ (Shift+T)" } else { "Tidy (Shift+T)" }),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(8.0))
                        .bg(bg_control)
                        .border_1()
                        .border_color(border)
                        .text_size(px(11.0))
                        .text_color(text_primary)
                        .child("Fit (Shift+1)"),
                ),
        );

    // Main canvas stage
    let paint_state = state.clone();
    let paint_loops = loop_set.clone();
    let paint_palette = palette.clone();
    let mut stage = div()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .bg(bg_canvas)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _cx| {
                    paint_workflow_edges_and_strokes(
                        bounds,
                        &paint_state,
                        &paint_loops,
                        &paint_palette,
                        window,
                    );
                },
            )
            .size_full(),
        );

    for node in &state.graph.nodes {
        let step = hud_step_map.get(node.id.as_str()).copied();
        stage = stage.child(render_workflow_node_card(node, state, step, palette, now_sec));
    }

    for peer in state.peer_cursors.iter().filter(|p| p.active) {
        let px_x = (peer.x as f32) * state.zoom + state.pan_x;
        let px_y = (peer.y as f32) * state.zoom + state.pan_y;
        let peer_c = parse_hex_rgb(&peer.color_hex, 0x42a0ff);
        stage = stage.child(
            div()
                .absolute()
                .left(px(px_x))
                .top(px(px_y))
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(999.0))
                .bg(peer_c)
                .text_size(px(10.0))
                .text_color(rgb(0x141414))
                .child(peer.display_name.clone()),
        );
    }

    // Bottom-left WorkflowZoomMenu
    let mut zoom_menu = div()
        .absolute()
        .left(px(14.0))
        .bottom(px(14.0))
        .p(px(8.0))
        .rounded(px(12.0))
        .bg(bg_glass)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_primary)
                .child(format!("{}%", (state.zoom * 100.0).round() as u32)),
        );
    if state.zoom_menu_open {
        for preset in WORKFLOW_ZOOM_PRESETS {
            zoom_menu = zoom_menu.child(
                div()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .bg(if (preset - state.zoom).abs() < 0.01 { accent } else { bg_control })
                    .text_size(px(10.0))
                    .text_color(text_primary)
                    .child(format!("{}%", (preset * 100.0).round() as u32)),
            );
        }
    }
    stage = stage.child(zoom_menu);

    // Top-right Live Run HUD
    if state.hud_visible {
        let mut hud_box = div()
            .absolute()
            .right(px(14.0))
            .top(px(14.0))
            .w(px(240.0))
            .p(px(10.0))
            .rounded(px(14.0))
            .bg(bg_glass)
            .border_1()
            .border_color(border)
            .flex()
            .flex_col()
            .gap(px(6.0));
        match &state.hud_run {
            Some(run) => {
                hud_box = hud_box.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_primary)
                                .child(format!("Run {} · {:?}", run.run_id, run.status)),
                        ),
                );
                for step in &run.steps {
                    let sc = step_status_color(step.status, palette);
                    hud_box = hud_box.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.0))
                            .child(div().text_color(text_primary).child(step.label.clone()))
                            .child(div().text_color(sc).child(format!("{:?}", step.status))),
                    );
                }
            }
            None => {
                hud_box = hud_box.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(text_muted)
                        .child("Live Run HUD · Ready"),
                );
            }
        }
        stage = stage.child(hud_box);
    }

    // Bottom-right WorkflowMinimap canvas
    if state.minimap_visible {
        let mm_state = state.clone();
        let mm_loops = loop_set;
        let mm_palette = palette.clone();
        stage = stage.child(
            div()
                .absolute()
                .right(px(14.0))
                .bottom(px(14.0))
                .w(px(180.0))
                .h(px(112.0))
                .rounded(px(12.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border)
                .overflow_hidden()
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _cx| {
                            paint_workflow_minimap(bounds, &mm_state, &mm_loops, &mm_palette, window);
                        },
                    )
                    .size_full(),
                ),
        );
    }

    // Optional WorkflowVersionBar strip
    let version_bar = if state.version_bar_open {
        let mut bar = div()
            .h(px(34.0))
            .px(px(14.0))
            .bg(bg_surface)
            .border_t_1()
            .border_color(border)
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(div().text_size(px(11.0)).text_color(text_muted).child("Versions:"));
        for ver in &state.versions {
            bar = bar.child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .bg(bg_control)
                    .text_size(px(10.0))
                    .text_color(text_primary)
                    .child(format!("r{} ({:?})", ver.revision, ver.kind)),
            );
        }
        Some(bar)
    } else {
        None
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(bg_canvas)
        .child(toolbar)
        .child(stage)
        .when_some(version_bar, |el, bar| el.child(bar))
}
