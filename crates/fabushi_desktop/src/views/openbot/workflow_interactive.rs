//! Full Interactive Fabushi `WorkflowsPage` & `WorkflowCanvas` Studio Controller + GPUI Renderer.
//!
//! Includes:
//! - Empty workflows surface (ambient DAG backdrop + pitch + `+ 新建工作流` CTA when 0 workflows exist)
//! - Starter template grid (5 starter templates with mini DAG previews + `+ 空白画布`)
//! - `WorkflowCorner` & `WorkflowSwitcher` (folders, workflows list, new, import, versions, rename, move to folder, pause/resume, duplicate, export, delete)
//! - `WorkflowTabs` (multi-workflow tab bar with Waypoints icon, close `×`, middle-click close, `+`)
//! - `WorkflowCanvasHud` (`第 N 次运行`, `已暂停 · ▶`, live status pill, `历史 [N]`, `▶ 运行工作流`)
//! - `WorkflowCanvas` (dot-grid pan/zoom canvas, drag-to-move nodes, port-to-port Bezier edge wiring, freehand Draw/Marker/Eraser, floating bottom tool dock + sub-toolbars, `WorkflowAddMenu`, `WorkflowSearch`, `WorkflowZoomMenu`, clickable `WorkflowMinimap`, `WorkflowVersionBar`, `WorkflowDeleteUndoToast`, selected-node inspector, and per-account `FabushiBotFusionRuntime` persistence).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::rc::Rc;

use fabushi_ui_specs::contracts::avatar::AvatarMood;
use fabushi_ui_specs::contracts::routines::RoutineSchedule;
use fabushi_ui_specs::contracts::workflows::{
    WorkflowBranch, WorkflowDetail, WorkflowEdge, WorkflowFieldValue, WorkflowGraph, WorkflowNode,
    WorkflowNodeKind, WorkflowPoint, WorkflowPortType, WorkflowRunStatus, WorkflowStepStatus,
    WorkflowStroke, WorkflowSummary, workflow_loop_edges,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use serde::{Deserialize, Serialize};

use crate::components::bloub_avatar::{AgentAvatarProps, render_agent_avatar};
use crate::i18n::tr_str;
use crate::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette};
use crate::theme::{IconName, tg_icon_rgba};
use crate::views::app_shell::bot_fusion_runtime::{
    FabushiBotFusionRuntime, WorkflowRunRequest, WorkflowSaveRequest,
};

use super::shell_state::write_json_atomic;
use super::workflow_canvas::{
    DeletedWorkflowUndo, InstalledPluginPickerItem, WORKFLOW_ZOOM_MAX, WORKFLOW_ZOOM_MIN,
    WORKFLOW_ZOOM_PRESETS, WorkflowCanvasState, WorkflowFolderItem, WorkflowHudRun,
    WorkflowHudStep, WorkflowInkTool, WorkflowPastRunSummary, WorkflowPointerDrag,
    WorkflowPortConnectStart, WorkflowStudioViewMode, WorkflowSubToolPanel,
    WorkflowTextInputTarget, WorkflowVersionEntry, is_plugin_app_run_node, minimap_local_to_world,
    node_dimensions, node_kind_accent, node_kind_icon, node_plugin_app_id,
    node_plugin_automation_id, node_summary_text, paint_empty_ambient_dag,
    paint_template_mini_graph, paint_workflow_edges_and_strokes, paint_workflow_minimap, pal_rgba,
    parse_hex_rgb, port_color, step_status_color,
};
use crate::views::stage::openbot_stage_chrome::render_tab_concave_fillet;

pub const WORKFLOW_FOLDERS_FILE: &str = "fabushi-workflow-folders-v1.json";
const LEGACY_WORKFLOW_FOLDERS_FILE: &str = "openbot-workflow-folders-v1.json";

const INK_SWATCHES: [&str; 6] = [
    "#42a0ff", "#31cf76", "#ff9412", "#fd2f3b", "#b474f4", "#e5e5e5",
];
const NOTE_TONES: [&str; 5] = ["#e5a50a", "#31cf76", "#42a0ff", "#d98ac9", "#fd2f3b"];
const SHAPE_KINDS: [(&str, &str, &str); 7] = [
    ("rectangle", "矩形", "Rectangle"),
    ("rounded", "圆角", "Rounded"),
    ("diamond", "菱形", "Diamond"),
    ("circle", "圆形", "Circle"),
    ("pill", "胶囊", "Pill"),
    ("parallelogram", "平行四边形", "Parallelogram"),
    ("cylinder", "圆柱体", "Cylinder"),
];
const SHAPE_FILLS: [&str; 6] = [
    "#3987e5", "#31cf76", "#ff9412", "#b474f4", "#d98ac9", "#787880",
];
const TRIGGER_TYPES: [(&str, &str, &str); 8] = [
    ("schedule", "定时触发", "Schedule"),
    ("manual", "手动触发", "Manual"),
    ("webhook", "Webhook", "Webhook"),
    ("message", "消息触发", "Message"),
    ("github", "GitHub", "GitHub"),
    ("discord", "Discord", "Discord"),
    ("telegram", "Telegram", "Telegram"),
    ("slack", "Slack", "Slack"),
];
const OUTPUT_TARGETS: [(&str, &str, &str); 8] = [
    ("notify", "桌面通知", "Notification"),
    ("chat-channel", "聊天频道", "Channel"),
    ("telegram", "Telegram", "Telegram"),
    ("github", "GitHub", "GitHub"),
    ("webhook", "Webhook", "Webhook"),
    ("slack", "Slack", "Slack"),
    ("discord", "Discord", "Discord"),
    ("file", "保存文件", "Save file"),
];

/// Persisted folder structure matching OpenBot `WorkflowFoldersSnapshot`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowFoldersDisk {
    version: u32,
    folders: Vec<WorkflowFolderItem>,
    placement: BTreeMap<String, String>,
}

/// Interactive UI action emitted by the OpenBot `WorkflowCanvas` surface.
#[derive(Debug, Clone)]
pub enum WorkflowUiAction {
    // Dual-view switcher (`画布编排` ↔ `列表与历史`)
    SetViewMode(WorkflowStudioViewMode),
    // Library & Tabs
    ToggleSwitcher,
    SelectWorkflow(String),
    CreateNewWorkflow,
    ApplyTemplate(&'static str),
    StartBlankCanvas,
    CloseTab(String),
    CloseOtherTabs(String),
    CloseTabsToRight(String),
    ToggleTabMenu(Option<String>),
    StartRenameWorkflow,
    TogglePaused,
    DuplicateCurrent,
    ExportCurrent,
    OpenImportDialog,
    CloseImportDialog,
    ConfirmImportJson,
    DeleteCurrentWorkflow,
    UndoDeleteWorkflow,
    DismissDeleteUndo,
    DismissToast,
    // Folders
    ToggleFolderExpand(String),
    ToggleMoveSubmenu,
    ToggleVersionsSubmenu,
    StartNewFolder,
    StartRenameFolder(String),
    DeleteFolder(String),
    MoveWorkflowToFolder(Option<String>),
    // Versions
    PreviewVersion(String),
    CloseVersionPreview,
    RestorePreviewVersion,
    ToggleVersionBar,
    // Execution & History
    RunWorkflow {
        from_node_id: Option<String>,
    },
    DryRunWorkflow {
        from_node_id: Option<String>,
    },
    StopRun,
    DecideApproval {
        run_id: String,
        node_id: String,
        approve: bool,
    },
    ResumeCheckpoint {
        run_id: String,
        approve: bool,
    },
    ToggleRunsMenu,
    ViewRun(Option<u64>),
    FocusNode(String),
    // Canvas Tools & Nodes
    SetTool(WorkflowInkTool),
    ToggleSubToolPanel(WorkflowSubToolPanel),
    SetInkColor(String),
    SetNoteTone(String),
    SetShapeKind(String),
    SetShapeFill(String),
    ToggleAddMenu,
    AddNode {
        kind: WorkflowNodeKind,
        preset: Option<&'static str>,
    },
    SelectNode {
        node_id: String,
        additive: bool,
    },
    SelectAllNodes,
    ClearSelection,
    CopySelected,
    PasteClipboard,
    DuplicateSelected,
    ToggleLockSelected,
    DeleteSelected,
    DeleteEdge(String),
    DisconnectNodeEdges(String),
    StartConnectFrom {
        node_id: String,
        port_type: WorkflowPortType,
        branch: Option<WorkflowBranch>,
    },
    CompleteConnectTo {
        target_node_id: String,
    },
    CancelConnect,
    StartEditStepName(String),
    StartEditNodeField {
        node_id: String,
        field_key: String,
    },
    SetNodeFieldValue {
        node_id: String,
        field_key: String,
        value: String,
    },
    SetTriggerSchedule {
        node_id: String,
        schedule: Option<RoutineSchedule>,
    },
    SetTriggerScheduleConfig {
        node_id: String,
        config: fabushi_ui_specs::contracts::workflows::WorkflowScheduleConfig,
    },
    ToggleTriggerMisfireCatchUp {
        node_id: String,
    },
    SetRunNodeMode {
        node_id: String,
        run_mode: String,
    },
    /// Binds or clears an installed `.zip` plugin app (and optional automation entry) on a
    /// `WorkflowNodeKind::Run` or `WorkflowNodeKind::Agent` node.
    SetNodePlugin {
        node_id: String,
        app_id: Option<String>,
        automation_id: Option<String>,
    },
    ToggleNodePicker {
        node_id: String,
        key: String,
    },
    CommitTextInput,
    CancelTextInput,
    // View & Layout
    ZoomIn,
    ZoomOut,
    ZoomTo(f32),
    ToggleZoomMenu,
    FitToView,
    TidyLayout,
    ToggleMinimap,
    ClickMinimapAt {
        local_x: f32,
        local_y: f32,
        width: f32,
        height: f32,
    },
    ToggleHud,
    Undo,
    Redo,
    ToggleSearch,
    PanBy(f32, f32),
}

/// Static descriptor for the 5 authentic OpenBot starter workflow templates (`workflow-start.tsx`).
#[derive(Debug, Clone, Copy)]
pub struct WorkflowTemplateSpec {
    pub id: &'static str,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub brief_zh: &'static str,
    pub brief_en: &'static str,
}

pub const OPENBOT_WORKFLOW_TEMPLATES: [WorkflowTemplateSpec; 5] = [
    WorkflowTemplateSpec {
        id: "morningBrief",
        title_zh: "晨间简报",
        title_en: "Morning brief",
        brief_zh: "每天早上 08:00，获取 5 行你关注主题的新闻。",
        brief_en: "Every morning at 08:00, get 5 lines of news on your topics.",
    },
    WorkflowTemplateSpec {
        id: "answerIssues",
        title_zh: "回复新 Issue",
        title_en: "Answer new issues",
        brief_zh: "有人在 GitHub 上新建 Issue 时，回复它并添加一个标签。",
        brief_en: "When someone opens a GitHub issue, reply to it and add a label.",
    },
    WorkflowTemplateSpec {
        id: "weeklyReport",
        title_zh: "周报",
        title_en: "Weekly report",
        brief_zh: "每周五 16:00 总结本周。发送前由你批准。",
        brief_en: "Every Friday at 16:00, sum up the week. You approve it before it is sent.",
    },
    WorkflowTemplateSpec {
        id: "priceWatch",
        title_zh: "价格监控",
        title_en: "Price watch",
        brief_zh: "每天早上 09:00 检查一个商品的价格。低于你的上限时收到通知。",
        brief_en: "Every morning at 09:00, check a product price and notify when lower.",
    },
    WorkflowTemplateSpec {
        id: "socialPost",
        title_zh: "带图片的帖子",
        title_en: "Social post",
        brief_zh: "写下一个想法，得到一条简短的帖子和一张方形图片。",
        brief_en: "Write down an idea and get a short post plus a square image.",
    },
];

fn localized_kind_label(kind: WorkflowNodeKind, lang: &str) -> &'static str {
    match kind {
        WorkflowNodeKind::Trigger => tr_str(lang, "触发器", "Trigger"),
        WorkflowNodeKind::Run => tr_str(lang, "运行块 (0-Token)", "Run (0-Token)"),
        WorkflowNodeKind::Prompt => tr_str(lang, "提示词", "Prompt"),
        WorkflowNodeKind::Asset => tr_str(lang, "素材", "Asset"),
        WorkflowNodeKind::Llm => tr_str(lang, "大模型", "LLM"),
        WorkflowNodeKind::Agent => tr_str(lang, "智能体", "Agent"),
        WorkflowNodeKind::Image => tr_str(lang, "图片 / 视频", "Image / Video"),
        WorkflowNodeKind::Condition => tr_str(lang, "条件判断", "Condition"),
        WorkflowNodeKind::Approval => tr_str(lang, "人工审批", "Approval"),
        WorkflowNodeKind::Output => tr_str(lang, "输出交付", "Output"),
        WorkflowNodeKind::Text => tr_str(lang, "文本", "Text"),
        WorkflowNodeKind::Note => tr_str(lang, "便签", "Sticky Note"),
        WorkflowNodeKind::Shape => tr_str(lang, "形状", "Shape"),
    }
}

fn localized_step_status(status: WorkflowStepStatus, lang: &str) -> &'static str {
    match status {
        WorkflowStepStatus::Running => tr_str(lang, "运行中", "Running"),
        WorkflowStepStatus::Approval => tr_str(lang, "待审批", "Approval"),
        WorkflowStepStatus::Done => tr_str(lang, "已完成", "Done"),
        WorkflowStepStatus::Failed => tr_str(lang, "失败", "Failed"),
        WorkflowStepStatus::Stopped => tr_str(lang, "已停止", "Stopped"),
        WorkflowStepStatus::Skipped => tr_str(lang, "已跳过", "Skipped"),
    }
}

fn display_step_name(node: &WorkflowNode, lang: &str) -> String {
    if let Some(WorkflowFieldValue::Text(s)) = node.fields.get("stepName") {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if is_plugin_app_run_node(node) {
        return tr_str(lang, "🔌 插件应用", "🔌 Plugin App").to_string();
    }
    localized_kind_label(node.kind, lang).to_string()
}

fn node_field_str<'a>(node: &'a WorkflowNode, key: &str) -> &'a str {
    match node.fields.get(key) {
        Some(WorkflowFieldValue::Text(s)) => s.as_str(),
        _ => "",
    }
}

fn format_schedule_summary(schedule: Option<&RoutineSchedule>, lang: &str) -> String {
    let is_zh = lang.starts_with("zh");
    match schedule {
        Some(RoutineSchedule::Daily { time }) => {
            if is_zh {
                format!("每天 {time}")
            } else {
                format!("Every day at {time}")
            }
        }
        Some(RoutineSchedule::Weekly { weekday, time }) => {
            let day = match weekday {
                1 => tr_str(lang, "周一", "Mon"),
                2 => tr_str(lang, "周二", "Tue"),
                3 => tr_str(lang, "周三", "Wed"),
                4 => tr_str(lang, "周四", "Thu"),
                5 => tr_str(lang, "周五", "Fri"),
                6 => tr_str(lang, "周六", "Sat"),
                _ => tr_str(lang, "周日", "Sun"),
            };
            if is_zh {
                format!("每{day} {time}")
            } else {
                format!("Every {day} at {time}")
            }
        }
        Some(RoutineSchedule::Hourly { minute }) => {
            if is_zh {
                format!("每小时 :{minute:02}")
            } else {
                format!("Hourly :{minute:02}")
            }
        }
        Some(RoutineSchedule::Weekdays { time }) => {
            if is_zh {
                format!("工作日 {time}")
            } else {
                format!("Weekdays {time}")
            }
        }
        Some(RoutineSchedule::Monthly { day, time }) => {
            if is_zh {
                format!("每月 {day} 日 {time}")
            } else {
                format!("Monthly #{day} at {time}")
            }
        }
        Some(RoutineSchedule::Interval { amount, unit, .. }) => {
            if is_zh {
                format!("每 {amount} {unit:?}")
            } else {
                format!("Every {amount} {unit:?}")
            }
        }
        Some(RoutineSchedule::Once { date, time }) => format!("{date} {time}"),
        Some(RoutineSchedule::Custom { expression }) => expression.clone(),
        Some(RoutineSchedule::Advanced { .. }) => tr_str(lang, "高级计划", "Advanced schedule").to_string(),
        None => tr_str(lang, "每天 08:00", "Every day at 08:00").to_string(),
    }
}

fn make_fields(pairs: &[(&str, &str)]) -> BTreeMap<String, WorkflowFieldValue> {
    let mut map = BTreeMap::new();
    for &(k, v) in pairs {
        map.insert(k.to_string(), WorkflowFieldValue::Text(v.to_string()));
    }
    map
}

fn edge(from: &str, to: &str, branch: Option<WorkflowBranch>) -> WorkflowEdge {
    let id = match branch {
        Some(b) => format!("{from}.{}>{to}:text", b.as_str()),
        None => format!("{from}>{to}:text"),
    };
    WorkflowEdge {
        id,
        from: from.to_string(),
        to: to.to_string(),
        port_type: WorkflowPortType::Text,
        branch,
    }
}

/// Builds the exact OpenBot starter template graph for `template_id` (`workflow-start.tsx`).
pub fn build_openbot_template_graph(
    template_id: &str,
    lang: &str,
    default_agent_id: Option<&str>,
) -> Option<(String, WorkflowGraph)> {
    let is_zh = lang.starts_with("zh");
    let agent_id = default_agent_id.unwrap_or("default-agent");
    match template_id {
        "morningBrief" => {
            let title = if is_zh { "晨间简报" } else { "Morning brief" }.to_string();
            let task = if is_zh {
                "查找过去一天关于 AI、初创公司的新闻。写出最重要的 5 条，每条一行并附链接。"
            } else {
                "Find news from the past day on AI and startups. Write the 5 most important lines with links."
            };
            let graph = WorkflowGraph {
                nodes: vec![
                    WorkflowNode {
                        id: "start".into(),
                        kind: WorkflowNodeKind::Trigger,
                        at: WorkflowPoint { x: 80.0, y: 150.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("trigger", "schedule")]),
                        schedule: Some(RoutineSchedule::Daily {
                            time: "08:00".to_string(),
                        }),
                    },
                    WorkflowNode {
                        id: "collect".into(),
                        kind: WorkflowNodeKind::Agent,
                        at: WorkflowPoint { x: 500.0, y: 120.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("agentId", agent_id), ("task", task)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "send".into(),
                        kind: WorkflowNodeKind::Output,
                        at: WorkflowPoint { x: 960.0, y: 150.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("target", "notify"), ("title", &title)]),
                        schedule: None,
                    },
                ],
                edges: vec![edge("start", "collect", None), edge("collect", "send", None)],
                strokes: Vec::new(),
            };
            Some((title, graph))
        }
        "answerIssues" => {
            let title = if is_zh {
                "回复新 Issue"
            } else {
                "Answer new issues"
            }
            .to_string();
            let task = if is_zh {
                "阅读这个 Issue。在代码中找出可能的原因。写一条简短、友好的回复，并选择一个标签。"
            } else {
                "Read this issue, identify likely causes in code, draft a concise friendly reply, and pick a label."
            };
            let graph = WorkflowGraph {
                nodes: vec![
                    WorkflowNode {
                        id: "issue".into(),
                        kind: WorkflowNodeKind::Trigger,
                        at: WorkflowPoint { x: 80.0, y: 190.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[
                            ("trigger", "github"),
                            ("event", "issue.opened"),
                            ("filters", "notBot"),
                        ]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "triage".into(),
                        kind: WorkflowNodeKind::Agent,
                        at: WorkflowPoint { x: 500.0, y: 165.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("agentId", agent_id), ("task", task)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "reply".into(),
                        kind: WorkflowNodeKind::Output,
                        at: WorkflowPoint { x: 960.0, y: 50.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[
                            ("target", "github"),
                            ("action", "comment"),
                            ("item", "event"),
                            ("repository", "trigger"),
                        ]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "label".into(),
                        kind: WorkflowNodeKind::Output,
                        at: WorkflowPoint { x: 960.0, y: 310.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[
                            ("target", "github"),
                            ("action", "label.add"),
                            ("item", "event"),
                            ("repository", "trigger"),
                            ("labelsFrom", "agent"),
                            ("labels", "bug\nquestion\nenhancement"),
                        ]),
                        schedule: None,
                    },
                ],
                edges: vec![
                    edge("issue", "triage", None),
                    edge("triage", "reply", None),
                    edge("triage", "label", None),
                ],
                strokes: Vec::new(),
            };
            Some((title, graph))
        }
        "weeklyReport" => {
            let title = if is_zh { "周报" } else { "Weekly report" }.to_string();
            let task = if is_zh {
                "总结团队本周的工作：已完成的工作、未解决的问题和下一步。使用简短的列表。"
            } else {
                "Summarize the team's week: completed work, open issues, and next steps as a short list."
            };
            let question = if is_zh {
                "发送这份周报吗？"
            } else {
                "Send this weekly report?"
            };
            let graph = WorkflowGraph {
                nodes: vec![
                    WorkflowNode {
                        id: "friday".into(),
                        kind: WorkflowNodeKind::Trigger,
                        at: WorkflowPoint { x: 60.0, y: 150.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("trigger", "schedule")]),
                        schedule: Some(RoutineSchedule::Weekly {
                            weekday: 5,
                            time: "16:00".to_string(),
                        }),
                    },
                    WorkflowNode {
                        id: "sum".into(),
                        kind: WorkflowNodeKind::Agent,
                        at: WorkflowPoint { x: 470.0, y: 120.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("agentId", agent_id), ("task", task)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "check".into(),
                        kind: WorkflowNodeKind::Approval,
                        at: WorkflowPoint { x: 920.0, y: 150.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("question", question)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "post".into(),
                        kind: WorkflowNodeKind::Output,
                        at: WorkflowPoint { x: 1320.0, y: 150.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("target", "notify"), ("title", &title)]),
                        schedule: None,
                    },
                ],
                edges: vec![
                    edge("friday", "sum", None),
                    edge("sum", "check", None),
                    edge("check", "post", None),
                ],
                strokes: Vec::new(),
            };
            Some((title, graph))
        }
        "priceWatch" => {
            let title = if is_zh { "价格监控" } else { "Price watch" }.to_string();
            let task = if is_zh {
                "打开商品页面并读取最新价格：https://example.com/product。只输出价格和链接。"
            } else {
                "Open the product page and read its current price: https://example.com/product."
            };
            let rule = if is_zh {
                "价格低于 100。"
            } else {
                "Price is below 100."
            };
            let alert = if is_zh { "降价了" } else { "Price dropped" };
            let graph = WorkflowGraph {
                nodes: vec![
                    WorkflowNode {
                        id: "morning".into(),
                        kind: WorkflowNodeKind::Trigger,
                        at: WorkflowPoint { x: 60.0, y: 150.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("trigger", "schedule")]),
                        schedule: Some(RoutineSchedule::Daily {
                            time: "09:00".to_string(),
                        }),
                    },
                    WorkflowNode {
                        id: "read".into(),
                        kind: WorkflowNodeKind::Agent,
                        at: WorkflowPoint { x: 470.0, y: 120.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("agentId", agent_id), ("task", task)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "lower".into(),
                        kind: WorkflowNodeKind::Condition,
                        at: WorkflowPoint { x: 920.0, y: 140.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("rule", rule)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "alert".into(),
                        kind: WorkflowNodeKind::Output,
                        at: WorkflowPoint { x: 1320.0, y: 150.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("target", "notify"), ("title", alert)]),
                        schedule: None,
                    },
                ],
                edges: vec![
                    edge("morning", "read", None),
                    edge("read", "lower", None),
                    edge("lower", "alert", Some(WorkflowBranch::Yes)),
                ],
                strokes: Vec::new(),
            };
            Some((title, graph))
        }
        "socialPost" => {
            let title = if is_zh {
                "带图片的帖子"
            } else {
                "Social post"
            }
            .to_string();
            let idea = if is_zh {
                "我们现在周日也营业，时间为 10:00 到 16:00。"
            } else {
                "We are now open on Sundays from 10:00 to 16:00."
            };
            let prompt = if is_zh {
                "就这条消息写一条不超过 280 个字符的社交媒体帖子。第一行要清楚，不要使用话题标签。"
            } else {
                "Write a social media post under 280 characters for this update. Clear first line, no hashtags."
            };
            let picture = if is_zh {
                "为这条帖子配一张简洁明亮的图片。"
            } else {
                "Create a clean, bright square image to pair with this post."
            };
            let graph = WorkflowGraph {
                nodes: vec![
                    WorkflowNode {
                        id: "idea".into(),
                        kind: WorkflowNodeKind::Prompt,
                        at: WorkflowPoint { x: 80.0, y: 200.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("text", idea)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "write".into(),
                        kind: WorkflowNodeKind::Llm,
                        at: WorkflowPoint { x: 500.0, y: 60.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[("prompt", prompt)]),
                        schedule: None,
                    },
                    WorkflowNode {
                        id: "picture".into(),
                        kind: WorkflowNodeKind::Image,
                        at: WorkflowPoint { x: 500.0, y: 340.0 },
                        size: None,
                        locked: None,
                        fields: make_fields(&[
                            ("media", "image"),
                            ("prompt", picture),
                            ("aspect", "1:1"),
                        ]),
                        schedule: None,
                    },
                ],
                edges: vec![
                    edge("idea", "write", None),
                    edge("idea", "picture", None),
                ],
                strokes: Vec::new(),
            };
            Some((title, graph))
        }
        _ => None,
    }
}

pub fn load_workflow_folders(data_dir: &Path) -> (Vec<WorkflowFolderItem>, BTreeMap<String, String>) {
    let primary = data_dir.join(WORKFLOW_FOLDERS_FILE);
    let legacy = data_dir.join(LEGACY_WORKFLOW_FOLDERS_FILE);
    let bytes = fs::read(&primary).or_else(|_| fs::read(&legacy));
    let Ok(bytes) = bytes else {
        return (Vec::new(), BTreeMap::new());
    };
    let Ok(disk) = serde_json::from_slice::<WorkflowFoldersDisk>(&bytes) else {
        return (Vec::new(), BTreeMap::new());
    };
    (disk.folders, disk.placement)
}

pub fn save_workflow_folders(
    data_dir: &Path,
    folders: &[WorkflowFolderItem],
    placement: &BTreeMap<String, String>,
) {
    let path = data_dir.join(WORKFLOW_FOLDERS_FILE);
    let payload = WorkflowFoldersDisk {
        version: 1,
        folders: folders.to_vec(),
        placement: placement.clone(),
    };
    let _ = write_json_atomic(&path, &payload);
}

fn hydrate_detail_into_canvas(
    state: &mut WorkflowCanvasState,
    detail: WorkflowDetail,
    rt: &FabushiBotFusionRuntime,
) {
    state.workflow_id = detail.summary.id.clone();
    state.title = detail.summary.title.clone();
    state.revision = detail.revision;
    state.paused = detail.summary.paused.unwrap_or(false);
    state.graph = detail.graph;
    state.has_active_workflow = true;
    state.selected_node_ids.clear();
    state.selected_edge_ids.clear();
    state.undo_stack.clear();
    state.redo_stack.clear();
    state.preview_version_id = None;
    state.preview_graph = None;
    state.connecting_from = None;
    state.viewing_run_number = None;
    state.pending_approval = None;
    if !state.open_tab_ids.iter().any(|id| id == &state.workflow_id) {
        state.open_tab_ids.push(state.workflow_id.clone());
    }
    refresh_versions_and_runs(state, rt);
}

fn parse_node_kind_str(raw: &str) -> Option<WorkflowNodeKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "trigger" => Some(WorkflowNodeKind::Trigger),
        "run" => Some(WorkflowNodeKind::Run),
        "prompt" => Some(WorkflowNodeKind::Prompt),
        "asset" => Some(WorkflowNodeKind::Asset),
        "llm" => Some(WorkflowNodeKind::Llm),
        "agent" => Some(WorkflowNodeKind::Agent),
        "image" => Some(WorkflowNodeKind::Image),
        "condition" => Some(WorkflowNodeKind::Condition),
        "approval" => Some(WorkflowNodeKind::Approval),
        "output" => Some(WorkflowNodeKind::Output),
        "text" => Some(WorkflowNodeKind::Text),
        "note" => Some(WorkflowNodeKind::Note),
        "shape" => Some(WorkflowNodeKind::Shape),
        _ => None,
    }
}

fn refresh_versions_and_runs(state: &mut WorkflowCanvasState, rt: &FabushiBotFusionRuntime) {
    if !state.has_active_workflow || state.workflow_id.is_empty() {
        state.versions.clear();
        state.past_runs.clear();
        state.hud_run = None;
        return;
    }
    if let Ok(vers) = rt.workflows().list_workflow_versions(&state.workflow_id) {
        state.versions = vers
            .into_iter()
            .map(|v| WorkflowVersionEntry {
                id: v.id,
                revision: v.revision,
                kind: v.kind,
                label: format!("r{}", v.revision),
                created_at: v.at,
            })
            .collect();
    }
    if let Ok(runs) = rt.workflows().list_workflow_runs(&state.workflow_id, 20) {
        let node_kinds: HashMap<&str, WorkflowNodeKind> = state
            .graph
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.kind))
            .collect();
        let mut past = Vec::with_capacity(runs.len());
        for r in runs {
            let steps: Vec<WorkflowHudStep> = r
                .steps
                .into_iter()
                .map(|st| WorkflowHudStep {
                    label: st.node_id.clone(),
                    kind: node_kinds
                        .get(st.node_id.as_str())
                        .copied()
                        .or_else(|| parse_node_kind_str(&st.kind))
                        .unwrap_or(WorkflowNodeKind::Agent),
                    node_id: st.node_id,
                    status: parse_step_status(&st.status),
                    branch: st.branch,
                    elapsed_ms: 0,
                    output_preview: st.output,
                    error: st.error,
                })
                .collect();
            past.push(WorkflowPastRunSummary {
                run_id: r.run_id,
                number: u64::from(r.number),
                status: parse_run_status(&r.status),
                started_at: r.started_at,
                ended_at: r.ended_at,
                steps,
            });
        }
        if let Some(latest) = past.first() {
            state.pending_approval = latest
                .steps
                .iter()
                .find(|s| s.status == WorkflowStepStatus::Approval)
                .map(|s| (latest.run_id.clone(), s.node_id.clone()));
            let (cp_run_id, cp_msg) = extract_checkpoint_from_steps(&latest.steps);
            state.hud_run = Some(WorkflowHudRun {
                run_id: latest.run_id.clone(),
                status: latest.status,
                started_at: latest.started_at.clone(),
                steps: latest.steps.clone(),
                runtime: fabushi_harness::FABUSHI_INTERNAL_RUNTIME.to_string(),
                llm_tokens_used: 0,
                dry_run: false,
                pending_checkpoint_run_id: cp_run_id,
                checkpoint_message: cp_msg,
            });
        } else {
            state.hud_run = None;
            state.pending_approval = None;
        }
        state.past_runs = past;
    }
}

fn extract_checkpoint_from_steps(steps: &[WorkflowHudStep]) -> (Option<String>, Option<String>) {
    let prefix = crate::views::app_shell::workflow_executors::CHECKPOINT_MARKER_PREFIX;
    for s in steps {
        if let Some(err) = s.error.as_deref() {
            if let Some(rest) = err.strip_prefix(prefix) {
                let (rid, msg) = rest.split_once('|').unwrap_or((rest, "Checkpoint paused"));
                return (Some(rid.trim().to_string()), Some(msg.trim().to_string()));
            }
        }
    }
    (None, None)
}

fn execute_studio_workflow_run(
    state: &mut WorkflowCanvasState,
    runtime: Option<&FabushiBotFusionRuntime>,
    lang: &str,
    from_node_id: Option<String>,
    is_dry_run: bool,
) {
    state.close_transient_menus();
    if !state.has_active_workflow || state.workflow_id.is_empty() {
        return;
    }
    let Some(rt) = runtime else {
        return;
    };
    persist_graph_to_runtime(state, rt, lang);
    let base_payload = from_node_id
        .as_ref()
        .map(|n| format!("Run from step {n}"))
        .unwrap_or_else(|| "Manual run from Workflows canvas".to_string());
    let payload = Some(if is_dry_run {
        format!("[dry_run] {base_payload}")
    } else {
        base_payload
    });
    match rt.workflows().run_workflow(WorkflowRunRequest {
        workflow_id: state.workflow_id.clone(),
        run_id: None,
        payload,
        approve_node: None,
        reject_node: None,
        idempotency_key: None,
    }) {
        Ok(outcome) => {
            let node_kinds: HashMap<&str, WorkflowNodeKind> = state
                .graph
                .nodes
                .iter()
                .map(|n| (n.id.as_str(), n.kind))
                .collect();
            let steps: Vec<WorkflowHudStep> = outcome
                .steps
                .iter()
                .map(|s| WorkflowHudStep {
                    node_id: s.node_id.clone(),
                    label: s.node_id.clone(),
                    kind: node_kinds
                        .get(s.node_id.as_str())
                        .copied()
                        .or_else(|| parse_node_kind_str(&s.kind))
                        .unwrap_or(WorkflowNodeKind::Agent),
                    status: parse_step_status(&s.status),
                    branch: s.branch,
                    elapsed_ms: 12,
                    output_preview: s.output.clone(),
                    error: s.error.clone(),
                })
                .collect();
            let pending_approval = steps
                .iter()
                .find(|s| s.status == WorkflowStepStatus::Approval)
                .map(|s| (outcome.run_id.clone(), s.node_id.clone()));
            let (cp_run_id, cp_msg) = extract_checkpoint_from_steps(&steps);
            let status_msg = if cp_run_id.is_some() {
                tr_str(
                    lang,
                    "工作流暂停在人工接管检查点（登录/验证码/审批），完成后点击「继续执行」",
                    "Paused at human checkpoint (login/CAPTCHA/approval) — click Resume after completing",
                )
            } else if pending_approval.is_some() {
                tr_str(
                    lang,
                    "工作流暂停在人工审批节点，请点击节点上的批准或拒绝",
                    "Paused at approval step — click Approve or Reject on the node",
                )
            } else if outcome.status.eq_ignore_ascii_case("unavailable") {
                tr_str(
                    lang,
                    "工作流包含需要执行后端的步骤，当前未连接 Fabushi 执行后端",
                    "Workflow has steps requiring a configured Fabushi execution backend",
                )
            } else if outcome.status.eq_ignore_ascii_case("failed")
                || outcome.status.eq_ignore_ascii_case("rejected")
            {
                tr_str(
                    lang,
                    "工作流执行未完成（存在失败或已拒绝步骤）",
                    "Workflow run did not complete (step failed or rejected)",
                )
            } else if is_dry_run {
                tr_str(
                    lang,
                    "试跑 (Dry-Run) 完成 · Fabushi 内部引擎 · 0 Token",
                    "Dry-Run completed · Fabushi Internal · 0 Token",
                )
            } else {
                tr_str(lang, "工作流执行完成", "Workflow run completed")
            };
            let hud_status = if cp_run_id.is_some() {
                WorkflowRunStatus::Approval
            } else {
                parse_run_status(&outcome.status)
            };
            if let Ok(list) = rt.workflows().list_workflow_summaries() {
                state.library = list;
            }
            refresh_versions_and_runs(state, rt);
            state.pending_approval = pending_approval;
            state.hud_run = Some(WorkflowHudRun {
                run_id: outcome.run_id,
                status: hud_status,
                started_at: chrono::Utc::now().to_rfc3339(),
                steps,
                runtime: fabushi_harness::FABUSHI_INTERNAL_RUNTIME.to_string(),
                llm_tokens_used: 0,
                dry_run: is_dry_run,
                pending_checkpoint_run_id: cp_run_id,
                checkpoint_message: cp_msg,
            });
            state.hud_visible = true;
            state.viewing_run_number = None;
            state.status_toast = Some(status_msg.to_string());
        }
        Err(e) => {
            state.status_toast = Some(format!(
                "{}: {e}",
                tr_str(lang, "运行失败", "Run failed")
            ));
        }
    }
}

/// Hydrates `WorkflowCanvasState` from per-account `FabushiBotFusionRuntime` + `fabushi-workflow-folders-v1.json`.
/// When 0 workflows exist in the store, puts the studio cleanly into the empty workflows screen.
pub fn hydrate_workflows_from_runtime(
    state: &mut WorkflowCanvasState,
    rt: &FabushiBotFusionRuntime,
    data_dir: &Path,
) {
    let (folders, placement) = load_workflow_folders(data_dir);
    state.folders = folders;
    state.folder_placement = placement;
    let summaries = rt.workflows().list_workflow_summaries().unwrap_or_default();
    state.library = summaries.clone();
    state.hydrated_from_store = true;
    // Prune closed/deleted workflow IDs from open tabs
    let valid_ids: BTreeSet<&str> = summaries.iter().map(|w| w.id.as_str()).collect();
    state
        .open_tab_ids
        .retain(|id| valid_ids.contains(id.as_str()));

    if summaries.is_empty() {
        state.has_active_workflow = false;
        state.workflow_id.clear();
        state.title.clear();
        state.graph = WorkflowGraph::default();
        state.versions.clear();
        state.past_runs.clear();
        state.hud_run = None;
        state.pending_approval = None;
        return;
    }

    let preferred_id = if state.has_active_workflow && valid_ids.contains(state.workflow_id.as_str()) {
        state.workflow_id.clone()
    } else if let Some(first_tab) = state.open_tab_ids.first() {
        first_tab.clone()
    } else {
        summaries[0].id.clone()
    };

    if let Ok(Some(detail)) = rt.workflows().get_workflow(&preferred_id) {
        hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
    }
}

fn persist_graph_to_runtime(
    state: &mut WorkflowCanvasState,
    rt: &FabushiBotFusionRuntime,
    lang: &str,
) {
    if !state.has_active_workflow || state.workflow_id.is_empty() {
        return;
    }
    let title = if state.title.trim().is_empty() {
        tr_str(lang, "未命名工作流", "Untitled workflow").to_string()
    } else {
        state.title.clone()
    };
    match rt.workflows().save_workflow(WorkflowSaveRequest {
        workflow_id: Some(state.workflow_id.clone()),
        title: title.clone(),
        graph: state.graph.clone(),
        raw_json_bytes: None,
        allow_loops: true,
        base_revision: Some(state.revision),
    }) {
        Ok(outcome) => {
            state.revision = outcome.revision;
            if let Ok(list) = rt.workflows().list_workflow_summaries() {
                state.library = list;
            }
            refresh_versions_and_runs(state, rt);
        }
        Err(_) => {
            if let Ok(outcome) = rt.workflows().save_workflow(WorkflowSaveRequest {
                workflow_id: Some(state.workflow_id.clone()),
                title: title.clone(),
                graph: state.graph.clone(),
                raw_json_bytes: None,
                allow_loops: true,
                base_revision: None,
            }) {
                state.revision = outcome.revision;
                if let Ok(list) = rt.workflows().list_workflow_summaries() {
                    state.library = list;
                }
            }
        }
    }
    if let Some(svc) = rt.workflow_service() {
        let _ = crate::views::app_shell::workflow_executors::sync_studio_workflow_to_harness(
            svc,
            &state.workflow_id,
            &title,
            &state.graph,
            state.paused,
        );
    }
}

fn next_node_id(graph: &WorkflowGraph, prefix: &str) -> String {
    let mut n = 1usize;
    loop {
        let cand = format!("{prefix}-{n}");
        if !graph.nodes.iter().any(|node| node.id == cand) {
            return cand;
        }
        n += 1;
    }
}

fn next_edge_id(graph: &WorkflowGraph, from: &str, to: &str, branch: Option<WorkflowBranch>) -> String {
    let base = match branch {
        Some(b) => format!("{from}.{}>{to}", b.as_str()),
        None => format!("{from}>{to}"),
    };
    if !graph.edges.iter().any(|e| e.id == base) {
        return base;
    }
    let mut i = 2usize;
    loop {
        let cand = format!("{base}-{i}");
        if !graph.edges.iter().any(|e| e.id == cand) {
            return cand;
        }
        i += 1;
    }
}

fn default_node_for_kind(
    graph: &WorkflowGraph,
    kind: WorkflowNodeKind,
    preset: Option<&str>,
    at: WorkflowPoint,
    lang: &str,
    default_agent_id: Option<&str>,
    default_plugin: Option<&InstalledPluginPickerItem>,
    note_tone: &str,
    shape_kind: &str,
    shape_fill: &str,
) -> WorkflowNode {
    let is_zh = lang.starts_with("zh");
    let prefix = match (kind, preset) {
        (WorkflowNodeKind::Image, Some("video")) => "video",
        (WorkflowNodeKind::Run, Some("plugin_app")) => "plugin",
        (WorkflowNodeKind::Trigger, _) => "trigger",
        (WorkflowNodeKind::Run, _) => "run",
        (WorkflowNodeKind::Prompt, _) => "prompt",
        (WorkflowNodeKind::Asset, _) => "asset",
        (WorkflowNodeKind::Llm, _) => "llm",
        (WorkflowNodeKind::Agent, _) => "agent",
        (WorkflowNodeKind::Image, _) => "image",
        (WorkflowNodeKind::Condition, _) => "cond",
        (WorkflowNodeKind::Approval, _) => "approve",
        (WorkflowNodeKind::Output, _) => "output",
        (WorkflowNodeKind::Text, _) => "text",
        (WorkflowNodeKind::Note, _) => "note",
        (WorkflowNodeKind::Shape, _) => "shape",
    };
    let fields = match (kind, preset) {
        (WorkflowNodeKind::Trigger, _) => make_fields(&[("trigger", "manual")]),
        (WorkflowNodeKind::Run, Some("plugin_app")) => {
            let mut map = make_fields(&[
                ("run_mode", "plugin_app"),
                ("runMode", "plugin_app"),
                ("target", "auto"),
            ]);
            if let Some(plugin) = default_plugin {
                map.insert(
                    "pluginAppId".to_string(),
                    WorkflowFieldValue::Text(plugin.app_id.clone()),
                );
                if let Some(first_auto) = plugin.automation_ids.first() {
                    map.insert(
                        "pluginAutomationId".to_string(),
                        WorkflowFieldValue::Text(first_auto.clone()),
                    );
                }
                map.insert(
                    "stepName".to_string(),
                    WorkflowFieldValue::Text(format!("🔌 {}", plugin.name)),
                );
            } else {
                map.insert(
                    "stepName".to_string(),
                    WorkflowFieldValue::Text(
                        tr_str(lang, "🔌 插件应用", "🔌 Plugin App").to_string(),
                    ),
                );
            }
            map
        }
        (WorkflowNodeKind::Run, _) => make_fields(&[
            (
                "op",
                if is_zh {
                    "tool:mcp_call 或 http.get — 零 Token 确定性步骤"
                } else {
                    "tool:mcp_call or http.get — 0-token deterministic step"
                },
            ),
            ("target", "auto"),
        ]),
        (WorkflowNodeKind::Prompt, _) => make_fields(&[(
            "text",
            if is_zh { "在这里输入提示词…" } else { "Write prompt…" },
        )]),
        (WorkflowNodeKind::Asset, _) => make_fields(&[("fileId", "asset-1")]),
        (WorkflowNodeKind::Llm, _) => make_fields(&[(
            "prompt",
            if is_zh {
                "总结上一步输入并输出要点。"
            } else {
                "Summarize the input into key bullets."
            },
        )]),
        (WorkflowNodeKind::Agent, _) => make_fields(&[
            ("agentId", default_agent_id.unwrap_or("default-agent")),
            (
                "task",
                if is_zh {
                    "分析输入并完成执行任务。"
                } else {
                    "Analyze input and execute task."
                },
            ),
        ]),
        (WorkflowNodeKind::Image, Some("video")) => make_fields(&[
            ("media", "video"),
            (
                "prompt",
                if is_zh {
                    "生成一段简短演示视频"
                } else {
                    "Generate a short video clip"
                },
            ),
            ("aspect", "16:9"),
        ]),
        (WorkflowNodeKind::Image, _) => make_fields(&[
            ("media", "image"),
            (
                "prompt",
                if is_zh {
                    "生成一张简洁明亮的配图"
                } else {
                    "Generate a clean bright illustration"
                },
            ),
            ("aspect", "1:1"),
        ]),
        (WorkflowNodeKind::Condition, _) => make_fields(&[(
            "rule",
            if is_zh {
                "结果满足预期条件"
            } else {
                "Output meets condition"
            },
        )]),
        (WorkflowNodeKind::Approval, _) => make_fields(&[(
            "question",
            if is_zh {
                "确认继续执行后续步骤？"
            } else {
                "Approve continuing to next steps?"
            },
        )]),
        (WorkflowNodeKind::Output, _) => make_fields(&[
            ("target", "notify"),
            (
                "message",
                if is_zh { "工作流执行完成" } else { "Workflow completed" },
            ),
        ]),
        (WorkflowNodeKind::Text, _) => make_fields(&[(
            "text",
            if is_zh { "画布标题说明" } else { "Canvas heading" },
        )]),
        (WorkflowNodeKind::Note, _) => make_fields(&[
            (
                "text",
                if is_zh { "便签备注" } else { "Sticky note" },
            ),
            ("tone", note_tone),
        ]),
        (WorkflowNodeKind::Shape, _) => make_fields(&[
            (
                "text",
                if is_zh { "分组区块" } else { "Section" },
            ),
            ("shape", shape_kind),
            ("fill", shape_fill),
        ]),
    };
    WorkflowNode {
        id: next_node_id(graph, prefix),
        kind,
        at,
        size: None,
        locked: None,
        fields,
        schedule: None,
    }
}

fn parse_step_status(raw: &str) -> WorkflowStepStatus {
    match raw.to_ascii_lowercase().as_str() {
        "running" => WorkflowStepStatus::Running,
        "approval" | "awaiting_approval" => WorkflowStepStatus::Approval,
        "done" | "completed" => WorkflowStepStatus::Done,
        "failed" | "error" | "unavailable" | "rejected" => WorkflowStepStatus::Failed,
        "stopped" | "cancelled" => WorkflowStepStatus::Stopped,
        "skipped" => WorkflowStepStatus::Skipped,
        _ => WorkflowStepStatus::Failed,
    }
}

fn parse_run_status(raw: &str) -> WorkflowRunStatus {
    match raw.to_ascii_lowercase().as_str() {
        "running" => WorkflowRunStatus::Running,
        "awaiting_approval" | "approval" | "waiting" => WorkflowRunStatus::Approval,
        "stopping" => WorkflowRunStatus::Stopping,
        "done" | "completed" => WorkflowRunStatus::Done,
        "failed" | "error" | "unavailable" | "rejected" => WorkflowRunStatus::Failed,
        "stopped" | "cancelled" => WorkflowRunStatus::Stopped,
        _ => WorkflowRunStatus::Failed,
    }
}

/// Executes any `WorkflowUiAction` against `WorkflowCanvasState` and per-account `FabushiBotFusionRuntime`.
pub fn apply_workflow_ui_action(
    state: &mut WorkflowCanvasState,
    action: WorkflowUiAction,
    runtime: Option<&FabushiBotFusionRuntime>,
    data_dir: Option<&Path>,
    lang: &str,
) {
    let is_zh = lang.starts_with("zh");
    let default_agent_id = state.available_agents.first().map(|(id, _)| id.clone());
    let default_plugin = state.available_plugins.first().cloned();

    match action {
        WorkflowUiAction::SetViewMode(mode) => {
            state.close_transient_menus();
            state.active_text_input = WorkflowTextInputTarget::None;
            state.view_mode = mode;
        }
        WorkflowUiAction::ToggleSwitcher => {
            let next = !state.switcher_open;
            state.close_transient_menus();
            state.switcher_open = next;
        }
        WorkflowUiAction::SelectWorkflow(wf_id) => {
            state.close_transient_menus();
            state.active_text_input = WorkflowTextInputTarget::None;
            if let Some(rt) = runtime {
                if let Ok(Some(detail)) = rt.workflows().get_workflow(&wf_id) {
                    hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
                    state.fit_to_live_viewport();
                }
            } else if state.workflow_id != wf_id {
                state.workflow_id = wf_id;
                state.has_active_workflow = true;
            }
        }
        WorkflowUiAction::CreateNewWorkflow => {
            state.close_transient_menus();
            state.active_text_input = WorkflowTextInputTarget::None;
            state.deleted_undo = None;
            let idx = state.library.len() + 1;
            let title = if is_zh {
                "未命名工作流".to_string()
            } else {
                "Untitled workflow".to_string()
            };
            if let Some(rt) = runtime {
                if let Ok(detail) = rt.workflows().create_workflow(
                    title,
                    Some(WorkflowGraph::default()),
                    None,
                ) {
                    if let Ok(list) = rt.workflows().list_workflow_summaries() {
                        state.library = list;
                    }
                    state.dismissed_starter_for = None;
                    hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
                }
            } else {
                let new_id = format!("wf-{idx}");
                state.workflow_id = new_id.clone();
                state.title = title.clone();
                state.graph = WorkflowGraph::default();
                state.has_active_workflow = true;
                state.dismissed_starter_for = None;
                state.open_tab_ids.push(new_id.clone());
                state.library.push(WorkflowSummary {
                    id: new_id,
                    title,
                    steps: 0,
                    updated_at: chrono::Utc::now().to_rfc3339(),
                    last_run: None,
                    paused: None,
                });
            }
        }
        WorkflowUiAction::ApplyTemplate(template_id) => {
            if let Some((tmpl_title, tmpl_graph)) =
                build_openbot_template_graph(template_id, lang, default_agent_id.as_deref())
            {
                if !state.has_active_workflow {
                    apply_workflow_ui_action(
                        state,
                        WorkflowUiAction::CreateNewWorkflow,
                        runtime,
                        data_dir,
                        lang,
                    );
                }
                state.push_undo_snapshot();
                state.graph = tmpl_graph;
                state.dismissed_starter_for = Some(state.workflow_id.clone());
                let is_generic_name = state.title == "未命名工作流"
                    || state.title.eq_ignore_ascii_case("untitled workflow")
                    || state.title.starts_with("工作流 #")
                    || state.title.starts_with("Workflow #")
                    || state.title.trim().is_empty();
                if is_generic_name {
                    state.title = tmpl_title.clone();
                    if let Some(rt) = runtime {
                        let _ = rt
                            .workflows()
                            .rename_workflow(&state.workflow_id, tmpl_title);
                    }
                }
                state.view_mode = WorkflowStudioViewMode::Canvas;
                state.fit_to_live_viewport();
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::StartBlankCanvas => {
            state.view_mode = WorkflowStudioViewMode::Canvas;
            state.dismissed_starter_for = Some(state.workflow_id.clone());
        }
        WorkflowUiAction::CloseTab(wf_id) => {
            state.tab_context_menu_id = None;
            if let Some(pos) = state.open_tab_ids.iter().position(|id| id == &wf_id) {
                state.open_tab_ids.remove(pos);
                if state.workflow_id == wf_id {
                    if let Some(next_id) = state
                        .open_tab_ids
                        .get(pos.saturating_sub(1))
                        .or_else(|| state.open_tab_ids.first())
                        .cloned()
                    {
                        apply_workflow_ui_action(
                            state,
                            WorkflowUiAction::SelectWorkflow(next_id),
                            runtime,
                            data_dir,
                            lang,
                        );
                    } else if let Some(other) = state
                        .library
                        .iter()
                        .find(|w| w.id != wf_id)
                        .map(|w| w.id.clone())
                    {
                        apply_workflow_ui_action(
                            state,
                            WorkflowUiAction::SelectWorkflow(other),
                            runtime,
                            data_dir,
                            lang,
                        );
                    } else if let Some(only) = state.library.first().map(|w| w.id.clone()) {
                        state.open_tab_ids.push(only);
                    }
                }
            }
        }
        WorkflowUiAction::CloseOtherTabs(keep_id) => {
            state.tab_context_menu_id = None;
            state.open_tab_ids.retain(|id| id == &keep_id);
            if state.open_tab_ids.is_empty() {
                state.open_tab_ids.push(keep_id.clone());
            }
            if state.workflow_id != keep_id {
                apply_workflow_ui_action(
                    state,
                    WorkflowUiAction::SelectWorkflow(keep_id),
                    runtime,
                    data_dir,
                    lang,
                );
            }
        }
        WorkflowUiAction::CloseTabsToRight(anchor_id) => {
            state.tab_context_menu_id = None;
            if let Some(pos) = state.open_tab_ids.iter().position(|id| id == &anchor_id) {
                state.open_tab_ids.truncate(pos + 1);
                if !state.open_tab_ids.iter().any(|id| id == &state.workflow_id) {
                    apply_workflow_ui_action(
                        state,
                        WorkflowUiAction::SelectWorkflow(anchor_id),
                        runtime,
                        data_dir,
                        lang,
                    );
                }
            }
        }
        WorkflowUiAction::ToggleTabMenu(tab_opt) => {
            let next = if state.tab_context_menu_id == tab_opt {
                None
            } else {
                tab_opt
            };
            state.close_transient_menus();
            state.tab_context_menu_id = next;
        }
        WorkflowUiAction::StartRenameWorkflow => {
            state.close_transient_menus();
            if state.has_active_workflow {
                state.input_buffer = state.title.clone();
                state.active_text_input = WorkflowTextInputTarget::RenameWorkflow;
            }
        }
        WorkflowUiAction::TogglePaused => {
            state.close_transient_menus();
            if state.has_active_workflow {
                let next_paused = !state.paused;
                state.paused = next_paused;
                if let Some(rt) = runtime {
                    let _ = rt
                        .workflows()
                        .set_workflow_paused(&state.workflow_id, next_paused);
                    if let Ok(list) = rt.workflows().list_workflow_summaries() {
                        state.library = list;
                    }
                }
                state.status_toast = Some(
                    if next_paused {
                        tr_str(lang, "工作流已暂停", "Workflow paused")
                    } else {
                        tr_str(lang, "工作流已恢复", "Workflow resumed")
                    }
                    .to_string(),
                );
            }
        }
        WorkflowUiAction::DuplicateCurrent => {
            state.close_transient_menus();
            if state.has_active_workflow {
                let copy_title = if is_zh {
                    format!("{} 副本", state.title)
                } else {
                    format!("{} Copy", state.title)
                };
                let copy_graph = state.graph.clone();
                if let Some(rt) = runtime {
                    if let Ok(detail) = rt.workflows().create_workflow(
                        copy_title.clone(),
                        Some(copy_graph),
                        Some(true),
                    ) {
                        if let Ok(list) = rt.workflows().list_workflow_summaries() {
                            state.library = list;
                        }
                        hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
                        state.status_toast = Some(
                            tr_str(lang, "已创建工作流副本（暂停状态）", "Duplicated workflow (paused)")
                                .to_string(),
                        );
                    }
                }
            }
        }
        WorkflowUiAction::ExportCurrent => {
            state.close_transient_menus();
            if state.has_active_workflow {
                let payload = state.export_portable_json();
                let safe_name: String = state
                    .title
                    .chars()
                    .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                    .collect();
                let filename = format!(
                    "{}.{}",
                    if safe_name.trim_matches('-').is_empty() {
                        "workflow"
                    } else {
                        safe_name.trim_matches('-')
                    },
                    crate::views::app_shell::FABUSHI_WORKFLOW_FILE_EXTENSION
                );
                let out_dir = data_dir
                    .map(|d| d.join("exports"))
                    .unwrap_or_else(std::env::temp_dir);
                let _ = fs::create_dir_all(&out_dir);
                let out_path = out_dir.join(&filename);
                if let Ok(pretty) = serde_json::to_string_pretty(&payload) {
                    if fs::write(&out_path, pretty).is_ok() {
                        state.status_toast = Some(format!(
                            "{}: {}",
                            tr_str(lang, "已导出工作流", "Exported workflow"),
                            out_path.display()
                        ));
                    }
                }
            }
        }
        WorkflowUiAction::OpenImportDialog => {
            state.close_transient_menus();
            state.import_dialog_open = true;
            state.import_error = None;
            state.input_buffer.clear();
            state.active_text_input = WorkflowTextInputTarget::ImportJson;
        }
        WorkflowUiAction::CloseImportDialog => {
            state.import_dialog_open = false;
            state.import_error = None;
            if state.active_text_input == WorkflowTextInputTarget::ImportJson {
                state.active_text_input = WorkflowTextInputTarget::None;
                state.input_buffer.clear();
            }
        }
        WorkflowUiAction::ConfirmImportJson => {
            let raw_text = state.input_buffer.trim().to_string();
            match serde_json::from_str::<serde_json::Value>(&raw_text) {
                Ok(val) => {
                    let mut probe = WorkflowCanvasState::new(tr_str(lang, "导入的工作流", "Imported workflow"));
                    match probe.import_portable_json(&val) {
                        Ok(()) => {
                            if let Some(rt) = runtime {
                                if let Ok(detail) = rt.workflows().create_workflow(
                                    probe.title.clone(),
                                    Some(probe.graph.clone()),
                                    Some(true),
                                ) {
                                    if let Ok(list) = rt.workflows().list_workflow_summaries() {
                                        state.library = list;
                                    }
                                    hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
                                    state.fit_to_live_viewport();
                                }
                            } else {
                                state.title = probe.title;
                                state.graph = probe.graph;
                                state.has_active_workflow = true;
                            }
                            state.view_mode = WorkflowStudioViewMode::Canvas;
                            state.import_dialog_open = false;
                            state.import_error = None;
                            state.active_text_input = WorkflowTextInputTarget::None;
                            state.input_buffer.clear();
                            state.status_toast = Some(
                                tr_str(lang, "工作流导入成功", "Workflow imported").to_string(),
                            );
                        }
                        Err(e) => {
                            state.import_error = Some(e);
                        }
                    }
                }
                Err(e) => {
                    state.import_error = Some(format!(
                        "{}: {e}",
                        tr_str(lang, "JSON 解析失败", "Invalid JSON")
                    ));
                }
            }
        }
        WorkflowUiAction::DeleteCurrentWorkflow => {
            state.close_transient_menus();
            if state.has_active_workflow && !state.workflow_id.is_empty() {
                let del_id = state.workflow_id.clone();
                let folder_id = state.folder_placement.remove(&del_id);
                state.deleted_undo = Some(DeletedWorkflowUndo {
                    title: state.title.clone(),
                    graph: state.graph.clone(),
                    paused: state.paused,
                    folder_id,
                });
                state.open_tab_ids.retain(|id| id != &del_id);
                if let Some(rt) = runtime {
                    let _ = rt.workflows().delete_workflow(&del_id);
                    if let Some(dir) = data_dir {
                        save_workflow_folders(dir, &state.folders, &state.folder_placement);
                    }
                    let summaries = rt.workflows().list_workflow_summaries().unwrap_or_default();
                    state.library = summaries.clone();
                    if let Some(next_id) = state
                        .open_tab_ids
                        .first()
                        .cloned()
                        .or_else(|| summaries.first().map(|w| w.id.clone()))
                    {
                        if let Ok(Some(detail)) = rt.workflows().get_workflow(&next_id) {
                            hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
                        }
                    } else {
                        state.has_active_workflow = false;
                        state.workflow_id.clear();
                        state.title.clear();
                        state.graph = WorkflowGraph::default();
                        state.versions.clear();
                        state.past_runs.clear();
                        state.hud_run = None;
                    }
                } else {
                    state.library.retain(|w| w.id != del_id);
                    state.has_active_workflow = false;
                    state.workflow_id.clear();
                    state.graph = WorkflowGraph::default();
                }
            }
        }
        WorkflowUiAction::UndoDeleteWorkflow => {
            if let Some(undo) = state.deleted_undo.take() {
                if let Some(rt) = runtime {
                    if let Ok(detail) = rt.workflows().create_workflow(
                        undo.title.clone(),
                        Some(undo.graph),
                        undo.paused.then_some(true),
                    ) {
                        if let Some(fid) = undo.folder_id {
                            if state.folders.iter().any(|f| f.id == fid) {
                                state
                                    .folder_placement
                                    .insert(detail.summary.id.clone(), fid);
                                if let Some(dir) = data_dir {
                                    save_workflow_folders(
                                        dir,
                                        &state.folders,
                                        &state.folder_placement,
                                    );
                                }
                            }
                        }
                        if let Ok(list) = rt.workflows().list_workflow_summaries() {
                            state.library = list;
                        }
                        hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
                    }
                } else {
                    state.title = undo.title;
                    state.graph = undo.graph;
                    state.has_active_workflow = true;
                }
            }
        }
        WorkflowUiAction::DismissDeleteUndo => {
            state.deleted_undo = None;
        }
        WorkflowUiAction::DismissToast => {
            state.status_toast = None;
        }
        WorkflowUiAction::ToggleFolderExpand(fid) => {
            if state.switcher_expanded_folder.as_deref() == Some(fid.as_str()) {
                state.switcher_expanded_folder = None;
            } else {
                state.switcher_expanded_folder = Some(fid);
            }
        }
        WorkflowUiAction::ToggleMoveSubmenu => {
            state.switcher_move_open = !state.switcher_move_open;
            if state.switcher_move_open {
                state.switcher_versions_open = false;
            }
        }
        WorkflowUiAction::ToggleVersionsSubmenu => {
            state.switcher_versions_open = !state.switcher_versions_open;
            if state.switcher_versions_open {
                state.switcher_move_open = false;
            }
        }
        WorkflowUiAction::StartNewFolder => {
            state.close_transient_menus();
            state.input_buffer.clear();
            state.active_text_input = WorkflowTextInputTarget::NewFolder;
        }
        WorkflowUiAction::StartRenameFolder(fid) => {
            state.close_transient_menus();
            if let Some(f) = state.folders.iter().find(|f| f.id == fid) {
                state.input_buffer = f.name.clone();
                state.active_text_input = WorkflowTextInputTarget::RenameFolder { folder_id: fid };
            }
        }
        WorkflowUiAction::DeleteFolder(fid) => {
            state.folders.retain(|f| f.id != fid);
            state.folder_placement.retain(|_, v| v != &fid);
            if state.switcher_expanded_folder.as_deref() == Some(fid.as_str()) {
                state.switcher_expanded_folder = None;
            }
            if let Some(dir) = data_dir {
                save_workflow_folders(dir, &state.folders, &state.folder_placement);
            }
        }
        WorkflowUiAction::MoveWorkflowToFolder(folder_opt) => {
            if state.has_active_workflow && !state.workflow_id.is_empty() {
                match folder_opt {
                    Some(fid) => {
                        state
                            .folder_placement
                            .insert(state.workflow_id.clone(), fid);
                    }
                    None => {
                        state.folder_placement.remove(&state.workflow_id);
                    }
                }
                if let Some(dir) = data_dir {
                    save_workflow_folders(dir, &state.folders, &state.folder_placement);
                }
            }
            state.switcher_move_open = false;
            state.switcher_open = false;
        }
        WorkflowUiAction::PreviewVersion(ver_id) => {
            state.close_transient_menus();
            if let Some(rt) = runtime {
                if let Ok(Some(g)) = rt
                    .workflows()
                    .workflow_version_graph(&state.workflow_id, &ver_id)
                {
                    state.preview_version_id = Some(ver_id);
                    state.preview_graph = Some(g);
                    state.version_bar_open = true;
                }
            }
        }
        WorkflowUiAction::CloseVersionPreview => {
            state.preview_version_id = None;
            state.preview_graph = None;
            state.version_bar_open = false;
        }
        WorkflowUiAction::RestorePreviewVersion => {
            if let Some(ver_id) = state.preview_version_id.clone() {
                if let Some(rt) = runtime {
                    if let Ok(detail) = rt
                        .workflows()
                        .restore_workflow_version(&state.workflow_id, &ver_id)
                    {
                        hydrate_detail_into_canvas(state, detail.to_contract_detail(), rt);
                        if let Ok(list) = rt.workflows().list_workflow_summaries() {
                            state.library = list;
                        }
                        state.status_toast = Some(
                            tr_str(lang, "已恢复历史版本", "Restored workflow version").to_string(),
                        );
                    }
                }
            }
            state.preview_version_id = None;
            state.preview_graph = None;
            state.version_bar_open = false;
        }
        WorkflowUiAction::ToggleVersionBar => {
            state.version_bar_open = !state.version_bar_open;
        }
        WorkflowUiAction::RunWorkflow { from_node_id } => {
            execute_studio_workflow_run(state, runtime, lang, from_node_id, false);
        }
        WorkflowUiAction::DryRunWorkflow { from_node_id } => {
            execute_studio_workflow_run(state, runtime, lang, from_node_id, true);
        }
        WorkflowUiAction::StopRun => {
            if let Some(ref mut run) = state.hud_run {
                if matches!(
                    run.status,
                    WorkflowRunStatus::Running | WorkflowRunStatus::Approval | WorkflowRunStatus::Stopping
                ) {
                    run.status = WorkflowRunStatus::Stopped;
                    for step in &mut run.steps {
                        if matches!(
                            step.status,
                            WorkflowStepStatus::Running | WorkflowStepStatus::Approval
                        ) {
                            step.status = WorkflowStepStatus::Stopped;
                        }
                    }
                }
            }
            state.pending_approval = None;
            state.status_toast = Some(tr_str(lang, "工作流运行已停止", "Workflow run stopped").to_string());
        }
        WorkflowUiAction::DecideApproval {
            run_id,
            node_id,
            approve,
        } => {
            if let Some(rt) = runtime {
                match rt.workflows().decide_approval(&run_id, &node_id, approve) {
                    Ok(outcome) => {
                        state.pending_approval = outcome
                            .pending_approval_node
                            .as_ref()
                            .map(|next_node| (outcome.run_id.clone(), next_node.clone()));
                        let toast = if !approve {
                            tr_str(lang, "已拒绝审批节点", "Rejected approval step")
                        } else if state.pending_approval.is_some() {
                            tr_str(
                                lang,
                                "已批准审批节点，等待下一个人工审批节点",
                                "Approved · paused at next approval step",
                            )
                        } else if outcome.status.eq_ignore_ascii_case("unavailable") {
                            tr_str(
                                lang,
                                "已批准审批节点，但后续步骤需要配置 Fabushi 执行后端",
                                "Approved · downstream step requires a configured Fabushi execution backend",
                            )
                        } else if outcome.status.eq_ignore_ascii_case("failed") {
                            tr_str(
                                lang,
                                "已批准审批节点，但后续步骤执行失败",
                                "Approved · downstream step failed",
                            )
                        } else {
                            tr_str(
                                lang,
                                "已批准审批节点，工作流继续执行完成",
                                "Approved · workflow completed",
                            )
                        };
                        state.status_toast = Some(toast.to_string());
                        refresh_versions_and_runs(state, rt);
                    }
                    Err(e) => {
                        state.status_toast = Some(format!(
                            "{}: {e}",
                            tr_str(lang, "审批操作失败", "Approval failed")
                        ));
                    }
                }
            }
        }
        WorkflowUiAction::ResumeCheckpoint { run_id, approve } => {
            if let Some(rt) = runtime {
                if let Some(svc) = rt.workflow_service().cloned() {
                    let decision = if !approve {
                        fabushi_harness::ResumeDecision::Reject {
                            reason: Some("Rejected from Workflows Studio".to_string()),
                        }
                    } else if matches!(
                        svc.get_run(&run_id).ok().flatten().map(|r| r.status),
                        Some(fabushi_harness::WorkflowRunStatus::PausedForApproval)
                    ) {
                        fabushi_harness::ResumeDecision::Approve {
                            payload: serde_json::Value::Null,
                        }
                    } else {
                        fabushi_harness::ResumeDecision::TakeoverCompleted {
                            payload: serde_json::Value::Null,
                            resume_step_index: None,
                        }
                    };
                    let rid = run_id.clone();
                    let resume_res = std::thread::scope(|s| {
                        s.spawn(move || {
                            tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())
                                .and_then(|tokio_rt| {
                                    tokio_rt
                                        .block_on(svc.resume_checkpoint(&rid, decision))
                                        .map_err(|e| e.to_string())
                                })
                        })
                        .join()
                        .unwrap_or_else(|_| Err("checkpoint resume thread panicked".to_string()))
                    });
                    match resume_res {
                        Ok(report) => {
                            if let Some(ref mut hud) = state.hud_run {
                                hud.status = parse_run_status(report.status.as_str());
                                hud.pending_checkpoint_run_id = None;
                                hud.checkpoint_message = None;
                            }
                            state.status_toast = Some(format!(
                                "{}: {}",
                                tr_str(lang, "检查点已继续执行", "Checkpoint resumed"),
                                report.status.as_str()
                            ));
                        }
                        Err(e) => {
                            state.status_toast = Some(format!(
                                "{}: {e}",
                                tr_str(lang, "继续执行失败", "Resume checkpoint failed")
                            ));
                        }
                    }
                }
            }
        }
        WorkflowUiAction::ToggleRunsMenu => {
            let next = !state.runs_menu_open;
            state.close_transient_menus();
            state.runs_menu_open = next;
        }
        WorkflowUiAction::ViewRun(num_opt) => {
            state.runs_menu_open = false;
            state.viewing_run_number = num_opt;
            match num_opt {
                Some(num) => {
                    if let Some(found) = state.past_runs.iter().find(|r| r.number == num).cloned() {
                        let (cp_run_id, cp_msg) = extract_checkpoint_from_steps(&found.steps);
                        state.hud_run = Some(WorkflowHudRun {
                            run_id: found.run_id,
                            status: found.status,
                            started_at: found.started_at,
                            steps: found.steps,
                            runtime: fabushi_harness::FABUSHI_INTERNAL_RUNTIME.to_string(),
                            llm_tokens_used: 0,
                            dry_run: false,
                            pending_checkpoint_run_id: cp_run_id,
                            checkpoint_message: cp_msg,
                        });
                    }
                }
                None => {
                    if let Some(latest) = state.past_runs.first().cloned() {
                        let (cp_run_id, cp_msg) = extract_checkpoint_from_steps(&latest.steps);
                        state.hud_run = Some(WorkflowHudRun {
                            run_id: latest.run_id,
                            status: latest.status,
                            started_at: latest.started_at,
                            steps: latest.steps,
                            runtime: fabushi_harness::FABUSHI_INTERNAL_RUNTIME.to_string(),
                            llm_tokens_used: 0,
                            dry_run: false,
                            pending_checkpoint_run_id: cp_run_id,
                            checkpoint_message: cp_msg,
                        });
                    }
                }
            }
        }
        WorkflowUiAction::FocusNode(node_id) => {
            if let Some(node) = state.display_graph().nodes.iter().find(|n| n.id == node_id) {
                let (nw, nh) = node_dimensions(node);
                let cx = node.at.x as f32 + nw * 0.5;
                let cy = node.at.y as f32 + nh * 0.5;
                state.pan_to_world_center(cx, cy);
                state.select_node(&node_id, false);
            }
        }
        WorkflowUiAction::SetTool(tool) => {
            state.active_tool = tool;
            state.add_menu_open = false;
            state.sub_tool_panel = match tool {
                WorkflowInkTool::Pen | WorkflowInkTool::Highlighter | WorkflowInkTool::Eraser => {
                    WorkflowSubToolPanel::Draw
                }
                _ => WorkflowSubToolPanel::None,
            };
        }
        WorkflowUiAction::ToggleSubToolPanel(panel) => {
            if state.sub_tool_panel == panel {
                state.sub_tool_panel = WorkflowSubToolPanel::None;
                if panel == WorkflowSubToolPanel::Draw {
                    state.active_tool = WorkflowInkTool::Select;
                }
            } else {
                state.sub_tool_panel = panel;
                if panel == WorkflowSubToolPanel::Draw
                    && !matches!(
                        state.active_tool,
                        WorkflowInkTool::Pen
                            | WorkflowInkTool::Highlighter
                            | WorkflowInkTool::Eraser
                    )
                {
                    state.active_tool = WorkflowInkTool::Pen;
                }
            }
            state.add_menu_open = false;
        }
        WorkflowUiAction::SetInkColor(hex) => {
            state.ink_color_hex = hex;
        }
        WorkflowUiAction::SetNoteTone(hex) => {
            state.note_tone_hex = hex;
        }
        WorkflowUiAction::SetShapeKind(kind) => {
            state.shape_kind = kind;
        }
        WorkflowUiAction::SetShapeFill(hex) => {
            state.shape_fill_hex = hex;
        }
        WorkflowUiAction::ToggleAddMenu => {
            let next = !state.add_menu_open;
            state.close_transient_menus();
            state.add_menu_open = next;
            if next {
                state.add_menu_query.clear();
                state.active_text_input = WorkflowTextInputTarget::SearchAddMenu;
            } else if state.active_text_input == WorkflowTextInputTarget::SearchAddMenu {
                state.active_text_input = WorkflowTextInputTarget::None;
            }
        }
        WorkflowUiAction::AddNode { kind, preset } => {
            state.add_menu_open = false;
            state.add_menu_query.clear();
            if state.active_text_input == WorkflowTextInputTarget::SearchAddMenu {
                state.active_text_input = WorkflowTextInputTarget::None;
            }
            if state.preview_version_id.is_some() {
                return;
            }
            if !state.has_active_workflow {
                apply_workflow_ui_action(
                    state,
                    WorkflowUiAction::CreateNewWorkflow,
                    runtime,
                    data_dir,
                    lang,
                );
            }
            state.dismissed_starter_for = Some(state.workflow_id.clone());
            let (_, _, vw, vh) = state.viewport_bounds.get();
            let (nx, ny) = if let Some(last) = state.graph.nodes.last() {
                (
                    last.at.x + 420.0,
                    last.at.y + if state.graph.nodes.len() % 2 == 0 { 0.0 } else { 36.0 },
                )
            } else {
                let wx = ((vw.max(640.0) * 0.5 - 150.0 - state.pan_x) / state.zoom.max(0.25)) as f64;
                let wy = ((vh.max(400.0) * 0.5 - 90.0 - state.pan_y) / state.zoom.max(0.25)) as f64;
                (wx, wy)
            };
            let node = default_node_for_kind(
                &state.graph,
                kind,
                preset,
                WorkflowPoint { x: nx, y: ny },
                lang,
                default_agent_id.as_deref(),
                default_plugin.as_ref(),
                &state.note_tone_hex,
                &state.shape_kind,
                &state.shape_fill_hex,
            );
            let nid = node.id.clone();
            if let Err(err) = state.add_node(node) {
                state.status_toast = Some(err);
            } else {
                state.select_node(&nid, false);
                state.active_tool = WorkflowInkTool::Select;
                state.sub_tool_panel = WorkflowSubToolPanel::None;
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::SelectNode { node_id, additive } => {
            state.close_transient_menus();
            state.select_node(&node_id, additive);
        }
        WorkflowUiAction::SelectAllNodes => {
            state.close_transient_menus();
            state.selected_node_ids = state
                .display_graph()
                .nodes
                .iter()
                .map(|n| n.id.clone())
                .collect();
        }
        WorkflowUiAction::ClearSelection => {
            state.close_transient_menus();
            state.connecting_from = None;
            state.clear_selection();
        }
        WorkflowUiAction::CopySelected => {
            if state.selected_node_ids.is_empty() {
                return;
            }
            let sel: BTreeSet<&str> = state.selected_node_ids.iter().map(|s| s.as_str()).collect();
            state.clipboard_nodes = state
                .display_graph()
                .nodes
                .iter()
                .filter(|n| sel.contains(n.id.as_str()))
                .cloned()
                .collect();
            state.clipboard_edges = state
                .display_graph()
                .edges
                .iter()
                .filter(|e| sel.contains(e.from.as_str()) && sel.contains(e.to.as_str()))
                .cloned()
                .collect();
            state.status_toast = Some(format!(
                "{} ({})",
                tr_str(lang, "已复制节点", "Copied nodes"),
                state.clipboard_nodes.len()
            ));
        }
        WorkflowUiAction::PasteClipboard => {
            if state.preview_version_id.is_some() || state.clipboard_nodes.is_empty() {
                return;
            }
            let clip_nodes = state.clipboard_nodes.clone();
            let clip_edges = state.clipboard_edges.clone();
            let mut id_map: HashMap<String, String> = HashMap::new();
            let mut pasted_ids = Vec::new();
            state.push_undo_snapshot();
            for mut node in clip_nodes {
                let old_id = node.id.clone();
                let new_id = next_node_id(&state.graph, "node");
                node.id = new_id.clone();
                node.at.x += 56.0;
                node.at.y += 56.0;
                if state.graph.nodes.len() < super::workflow_canvas::WORKFLOW_MAX_NODES {
                    state.graph.nodes.push(node);
                    id_map.insert(old_id, new_id.clone());
                    pasted_ids.push(new_id);
                }
            }
            for mut edge in clip_edges {
                if let (Some(nf), Some(nt)) = (id_map.get(&edge.from), id_map.get(&edge.to)) {
                    edge.id = next_edge_id(&state.graph, nf, nt, edge.branch);
                    edge.from = nf.clone();
                    edge.to = nt.clone();
                    if state.graph.edges.len() < super::workflow_canvas::WORKFLOW_MAX_EDGES {
                        state.graph.edges.push(edge);
                    }
                }
            }
            if !pasted_ids.is_empty() {
                state.selected_node_ids = pasted_ids;
                state.revision = state.revision.saturating_add(1);
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::DuplicateSelected => {
            if state.preview_version_id.is_some() || state.selected_node_ids.is_empty() {
                return;
            }
            let copies: Vec<WorkflowNode> = state
                .graph
                .nodes
                .iter()
                .filter(|n| state.selected_node_ids.contains(&n.id))
                .cloned()
                .collect();
            let mut new_ids = Vec::new();
            for mut node in copies {
                node.id = next_node_id(&state.graph, "node");
                node.at.x += 48.0;
                node.at.y += 48.0;
                let nid = node.id.clone();
                if state.add_node(node).is_ok() {
                    new_ids.push(nid);
                }
            }
            if !new_ids.is_empty() {
                state.selected_node_ids = new_ids;
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::ToggleLockSelected => {
            if state.preview_version_id.is_some() || state.selected_node_ids.is_empty() {
                return;
            }
            let any_unlocked = state
                .graph
                .nodes
                .iter()
                .filter(|n| state.selected_node_ids.contains(&n.id))
                .any(|n| n.locked != Some(true));
            state.push_undo_snapshot();
            for node in &mut state.graph.nodes {
                if state.selected_node_ids.contains(&node.id) {
                    node.locked = if any_unlocked { Some(true) } else { None };
                }
            }
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::DeleteSelected => {
            if state.preview_version_id.is_some() {
                return;
            }
            state.selected_node_ids.retain(|id| {
                state
                    .graph
                    .nodes
                    .iter()
                    .find(|n| &n.id == id)
                    .is_some_and(|n| n.locked != Some(true))
            });
            state.remove_selected();
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::DeleteEdge(edge_id) => {
            if state.preview_version_id.is_some() {
                return;
            }
            let before = state.graph.edges.len();
            state.push_undo_snapshot();
            state.graph.edges.retain(|e| e.id != edge_id);
            if state.graph.edges.len() != before {
                state.revision = state.revision.saturating_add(1);
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::DisconnectNodeEdges(node_id) => {
            if state.preview_version_id.is_some() {
                return;
            }
            let before = state.graph.edges.len();
            state.push_undo_snapshot();
            state
                .graph
                .edges
                .retain(|e| e.from != node_id && e.to != node_id);
            if state.graph.edges.len() != before {
                state.revision = state.revision.saturating_add(1);
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::StartConnectFrom {
            node_id,
            port_type,
            branch,
        } => {
            if state.preview_version_id.is_some() {
                return;
            }
            state.connecting_from = Some(WorkflowPortConnectStart {
                from_node_id: node_id,
                port_type,
                branch,
            });
        }
        WorkflowUiAction::CompleteConnectTo { target_node_id } => {
            if state.preview_version_id.is_some() {
                state.connecting_from = None;
                return;
            }
            let Some(start) = state.connecting_from.take() else {
                return;
            };
            if start.from_node_id == target_node_id {
                state.status_toast = Some(
                    tr_str(lang, "节点不能连接到自身", "Cannot connect a node to itself")
                        .to_string(),
                );
                return;
            }
            let eid = next_edge_id(&state.graph, &start.from_node_id, &target_node_id, start.branch);
            let new_edge = WorkflowEdge {
                id: eid,
                from: start.from_node_id,
                to: target_node_id,
                port_type: start.port_type,
                branch: start.branch,
            };
            match state.add_edge(new_edge) {
                Ok(()) => {
                    if let Some(rt) = runtime {
                        persist_graph_to_runtime(state, rt, lang);
                    }
                }
                Err(err) => {
                    state.status_toast = Some(err);
                }
            }
        }
        WorkflowUiAction::CancelConnect => {
            state.connecting_from = None;
        }
        WorkflowUiAction::StartEditStepName(node_id) => {
            if state.preview_version_id.is_some() {
                return;
            }
            let current_name = state
                .graph
                .nodes
                .iter()
                .find(|n| n.id == node_id)
                .map(|n| display_step_name(n, lang))
                .unwrap_or_default();
            state.input_buffer = current_name;
            state.active_text_input = WorkflowTextInputTarget::EditStepName { node_id };
        }
        WorkflowUiAction::StartEditNodeField { node_id, field_key } => {
            if state.preview_version_id.is_some() {
                return;
            }
            let current_val = state
                .graph
                .nodes
                .iter()
                .find(|n| n.id == node_id)
                .and_then(|n| match n.fields.get(&field_key) {
                    Some(WorkflowFieldValue::Text(s)) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            state.input_buffer = current_val;
            state.active_text_input = WorkflowTextInputTarget::EditNodeField { node_id, field_key };
        }
        WorkflowUiAction::SetNodeFieldValue {
            node_id,
            field_key,
            value,
        } => {
            if state.preview_version_id.is_some() {
                return;
            }
            state.open_node_picker = None;
            state.push_undo_snapshot();
            if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                node.fields
                    .insert(field_key, WorkflowFieldValue::Text(value));
                state.revision = state.revision.saturating_add(1);
            }
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::SetTriggerSchedule { node_id, schedule } => {
            if state.preview_version_id.is_some() {
                return;
            }
            state.open_node_picker = None;
            state.push_undo_snapshot();
            if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                node.schedule = schedule;
                state.revision = state.revision.saturating_add(1);
            }
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::SetTriggerScheduleConfig { node_id, config } => {
            if state.preview_version_id.is_some() {
                return;
            }
            if let Err(err) = config.validate() {
                state.status_toast = Some(err);
                return;
            }
            state.open_node_picker = None;
            state.push_undo_snapshot();
            let cron_expr = config.to_cron_expression();
            let tz = config.timezone().unwrap_or("Asia/Shanghai").to_string();
            let misfire = config.misfire_policy().as_str().to_string();
            let compat_schedule = match &config {
                fabushi_ui_specs::contracts::workflows::WorkflowScheduleConfig::Monthly {
                    day_of_month,
                    hour,
                    minute,
                    ..
                } => Some(RoutineSchedule::Monthly {
                    day: *day_of_month,
                    time: format!("{hour:02}:{minute:02}"),
                }),
                fabushi_ui_specs::contracts::workflows::WorkflowScheduleConfig::Preset {
                    preset,
                    ..
                } => match preset {
                    fabushi_ui_specs::contracts::workflows::WorkflowSchedulePreset::MonthlyFirstNineAmShanghai => {
                        Some(RoutineSchedule::Monthly {
                            day: 1,
                            time: "09:00".to_string(),
                        })
                    }
                    fabushi_ui_specs::contracts::workflows::WorkflowSchedulePreset::DailyEightAm => {
                        Some(RoutineSchedule::Daily {
                            time: "08:00".to_string(),
                        })
                    }
                    fabushi_ui_specs::contracts::workflows::WorkflowSchedulePreset::DailyNineAm => {
                        Some(RoutineSchedule::Daily {
                            time: "09:00".to_string(),
                        })
                    }
                    fabushi_ui_specs::contracts::workflows::WorkflowSchedulePreset::WeekdaysNineAm => {
                        Some(RoutineSchedule::Weekdays {
                            time: "09:00".to_string(),
                        })
                    }
                    fabushi_ui_specs::contracts::workflows::WorkflowSchedulePreset::WeeklyFridayFourPm => {
                        Some(RoutineSchedule::Weekly {
                            weekday: 5,
                            time: "16:00".to_string(),
                        })
                    }
                    fabushi_ui_specs::contracts::workflows::WorkflowSchedulePreset::HourlyOnTheHour => {
                        Some(RoutineSchedule::Hourly { minute: 0 })
                    }
                },
                _ => Some(RoutineSchedule::Custom {
                    expression: cron_expr.clone(),
                }),
            };
            if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                node.fields.insert(
                    "trigger".to_string(),
                    WorkflowFieldValue::Text("schedule".to_string()),
                );
                node.fields.insert(
                    "schedule_cron".to_string(),
                    WorkflowFieldValue::Text(cron_expr),
                );
                node.fields
                    .insert("timezone".to_string(), WorkflowFieldValue::Text(tz));
                node.fields.insert(
                    "misfire_policy".to_string(),
                    WorkflowFieldValue::Text(misfire),
                );
                node.schedule = compat_schedule;
                state.revision = state.revision.saturating_add(1);
            }
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::ToggleTriggerMisfireCatchUp { node_id } => {
            if state.preview_version_id.is_some() {
                return;
            }
            state.push_undo_snapshot();
            if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                let current = match node.fields.get("misfire_policy") {
                    Some(WorkflowFieldValue::Text(s)) => s.as_str(),
                    _ => "run_once_on_wake",
                };
                let next = if current == "skip" {
                    "run_once_on_wake"
                } else {
                    "skip"
                };
                node.fields.insert(
                    "misfire_policy".to_string(),
                    WorkflowFieldValue::Text(next.to_string()),
                );
                state.revision = state.revision.saturating_add(1);
            }
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::SetRunNodeMode { node_id, run_mode } => {
            if state.preview_version_id.is_some() {
                return;
            }
            state.open_node_picker = None;
            state.push_undo_snapshot();
            if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                node.fields.insert(
                    "run_mode".to_string(),
                    WorkflowFieldValue::Text(run_mode.clone()),
                );
                node.fields.insert(
                    "runMode".to_string(),
                    WorkflowFieldValue::Text(run_mode.clone()),
                );
                if run_mode == "plugin_app" {
                    if node_plugin_app_id(node).is_none() {
                        if let Some(ref plugin) = default_plugin {
                            node.fields.insert(
                                "pluginAppId".to_string(),
                                WorkflowFieldValue::Text(plugin.app_id.clone()),
                            );
                            if let Some(first_auto) = plugin.automation_ids.first() {
                                node.fields.insert(
                                    "pluginAutomationId".to_string(),
                                    WorkflowFieldValue::Text(first_auto.clone()),
                                );
                            }
                        }
                    }
                } else if run_mode == "shell_script" && !node.fields.contains_key("interpreter") {
                    node.fields.insert(
                        "interpreter".to_string(),
                        WorkflowFieldValue::Text("python3".to_string()),
                    );
                } else if run_mode == "browser_script"
                    && !node.fields.contains_key("auto_checkpoint_on_protected_page")
                {
                    node.fields.insert(
                        "auto_checkpoint_on_protected_page".to_string(),
                        WorkflowFieldValue::Bool(true),
                    );
                } else if run_mode == "computer_script"
                    && !node.fields.contains_key("auto_checkpoint_on_blocked")
                {
                    node.fields.insert(
                        "auto_checkpoint_on_blocked".to_string(),
                        WorkflowFieldValue::Bool(true),
                    );
                } else if run_mode == "http_fetch" && !node.fields.contains_key("http_method") {
                    node.fields.insert(
                        "http_method".to_string(),
                        WorkflowFieldValue::Text("GET".to_string()),
                    );
                }
                state.revision = state.revision.saturating_add(1);
            }
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::SetNodePlugin {
            node_id,
            app_id,
            automation_id,
        } => {
            if state.preview_version_id.is_some() {
                return;
            }
            state.open_node_picker = None;
            state.push_undo_snapshot();
            if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                node.fields.remove("plugin_app_id");
                node.fields.remove("plugin_automation_id");
                match app_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(pid) => {
                        node.fields.insert(
                            "pluginAppId".to_string(),
                            WorkflowFieldValue::Text(pid.to_string()),
                        );
                        if node.kind == WorkflowNodeKind::Run {
                            node.fields.insert(
                                "run_mode".to_string(),
                                WorkflowFieldValue::Text("plugin_app".to_string()),
                            );
                            node.fields.insert(
                                "runMode".to_string(),
                                WorkflowFieldValue::Text("plugin_app".to_string()),
                            );
                        }
                        match automation_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(aid) => {
                                node.fields.insert(
                                    "pluginAutomationId".to_string(),
                                    WorkflowFieldValue::Text(aid.to_string()),
                                );
                            }
                            None => {
                                node.fields.remove("pluginAutomationId");
                            }
                        }
                    }
                    None => {
                        node.fields.remove("pluginAppId");
                        node.fields.remove("pluginAutomationId");
                    }
                }
                state.revision = state.revision.saturating_add(1);
            }
            if let Some(rt) = runtime {
                persist_graph_to_runtime(state, rt, lang);
            }
        }
        WorkflowUiAction::ToggleNodePicker { node_id, key } => {
            let pair = (node_id, key);
            if state.open_node_picker.as_ref() == Some(&pair) {
                state.open_node_picker = None;
            } else {
                state.close_transient_menus();
                state.open_node_picker = Some(pair);
            }
        }
        WorkflowUiAction::CommitTextInput => {
            let target = std::mem::take(&mut state.active_text_input);
            let value = state.input_buffer.trim().to_string();
            state.input_buffer.clear();
            match target {
                WorkflowTextInputTarget::RenameWorkflow => {
                    if !value.is_empty() && state.has_active_workflow {
                        state.title = value.clone();
                        if let Some(rt) = runtime {
                            let _ = rt.workflows().rename_workflow(&state.workflow_id, value);
                            if let Ok(list) = rt.workflows().list_workflow_summaries() {
                                state.library = list;
                            }
                        } else if let Some(item) =
                            state.library.iter_mut().find(|w| w.id == state.workflow_id)
                        {
                            item.title = value;
                        }
                    }
                }
                WorkflowTextInputTarget::NewFolder => {
                    if !value.is_empty() {
                        let fid = format!("folder-{}", uuid::Uuid::new_v4().simple());
                        state.folders.push(WorkflowFolderItem {
                            id: fid.clone(),
                            name: value,
                        });
                        if state.has_active_workflow && !state.workflow_id.is_empty() {
                            state
                                .folder_placement
                                .insert(state.workflow_id.clone(), fid);
                        }
                        if let Some(dir) = data_dir {
                            save_workflow_folders(dir, &state.folders, &state.folder_placement);
                        }
                    }
                }
                WorkflowTextInputTarget::RenameFolder { folder_id } => {
                    if !value.is_empty() {
                        if let Some(f) = state.folders.iter_mut().find(|f| f.id == folder_id) {
                            f.name = value;
                        }
                        if let Some(dir) = data_dir {
                            save_workflow_folders(dir, &state.folders, &state.folder_placement);
                        }
                    }
                }
                WorkflowTextInputTarget::EditStepName { node_id } => {
                    state.push_undo_snapshot();
                    if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                        if value.is_empty() {
                            node.fields.remove("stepName");
                        } else {
                            node.fields
                                .insert("stepName".to_string(), WorkflowFieldValue::Text(value));
                        }
                        state.revision = state.revision.saturating_add(1);
                    }
                    if let Some(rt) = runtime {
                        persist_graph_to_runtime(state, rt, lang);
                    }
                }
                WorkflowTextInputTarget::EditNodeField { node_id, field_key } => {
                    state.push_undo_snapshot();
                    if let Some(node) = state.graph.nodes.iter_mut().find(|n| n.id == node_id) {
                        node.fields
                            .insert(field_key, WorkflowFieldValue::Text(value));
                        state.revision = state.revision.saturating_add(1);
                    }
                    if let Some(rt) = runtime {
                        persist_graph_to_runtime(state, rt, lang);
                    }
                }
                WorkflowTextInputTarget::SearchAddMenu => {
                    state.add_menu_open = false;
                    state.add_menu_query.clear();
                }
                WorkflowTextInputTarget::SearchNodes => {
                    let q = state.search_query.trim().to_ascii_lowercase();
                    if !q.is_empty() {
                        if let Some(hit) = state.display_graph().nodes.iter().find(|n| {
                            display_step_name(n, lang).to_ascii_lowercase().contains(&q)
                                || n.id.to_ascii_lowercase().contains(&q)
                                || node_summary_text(n).to_ascii_lowercase().contains(&q)
                        }) {
                            let nid = hit.id.clone();
                            apply_workflow_ui_action(
                                state,
                                WorkflowUiAction::FocusNode(nid),
                                runtime,
                                data_dir,
                                lang,
                            );
                        }
                    }
                    state.active_text_input = WorkflowTextInputTarget::SearchNodes;
                }
                WorkflowTextInputTarget::ImportJson => {
                    state.input_buffer = value;
                    apply_workflow_ui_action(
                        state,
                        WorkflowUiAction::ConfirmImportJson,
                        runtime,
                        data_dir,
                        lang,
                    );
                }
                WorkflowTextInputTarget::None => {}
            }
        }
        WorkflowUiAction::CancelTextInput => {
            if state.active_text_input == WorkflowTextInputTarget::SearchNodes {
                state.search_open = false;
                state.search_query.clear();
            }
            if state.active_text_input == WorkflowTextInputTarget::SearchAddMenu {
                state.add_menu_open = false;
                state.add_menu_query.clear();
            }
            if state.active_text_input == WorkflowTextInputTarget::ImportJson {
                state.import_dialog_open = false;
                state.import_error = None;
            }
            state.active_text_input = WorkflowTextInputTarget::None;
            state.input_buffer.clear();
        }
        WorkflowUiAction::ZoomIn => state.zoom_in(),
        WorkflowUiAction::ZoomOut => state.zoom_out(),
        WorkflowUiAction::ZoomTo(z) => {
            let (_, _, vw, vh) = state.viewport_bounds.get();
            state.zoom_at(z, vw * 0.5, vh * 0.5);
            state.zoom_menu_open = false;
        }
        WorkflowUiAction::ToggleZoomMenu => {
            let next = !state.zoom_menu_open;
            state.close_transient_menus();
            state.zoom_menu_open = next;
        }
        WorkflowUiAction::FitToView => {
            state.zoom_menu_open = false;
            state.fit_to_live_viewport();
        }
        WorkflowUiAction::TidyLayout => {
            if state.preview_version_id.is_none() {
                state.apply_tidy_layout();
                state.fit_to_live_viewport();
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::ToggleMinimap => {
            state.minimap_visible = !state.minimap_visible;
        }
        WorkflowUiAction::ClickMinimapAt {
            local_x,
            local_y,
            width,
            height,
        } => {
            let (wx, wy) = minimap_local_to_world(state, local_x, local_y, width, height);
            state.pan_to_world_center(wx, wy);
        }
        WorkflowUiAction::ToggleHud => {
            state.hud_visible = !state.hud_visible;
        }
        WorkflowUiAction::Undo => {
            if state.preview_version_id.is_none() && state.undo() {
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::Redo => {
            if state.preview_version_id.is_none() && state.redo() {
                if let Some(rt) = runtime {
                    persist_graph_to_runtime(state, rt, lang);
                }
            }
        }
        WorkflowUiAction::ToggleSearch => {
            state.search_open = !state.search_open;
            if state.search_open {
                state.close_transient_menus();
                state.active_text_input = WorkflowTextInputTarget::SearchNodes;
            } else {
                state.search_query.clear();
                if state.active_text_input == WorkflowTextInputTarget::SearchNodes {
                    state.active_text_input = WorkflowTextInputTarget::None;
                }
            }
        }
        WorkflowUiAction::PanBy(dx, dy) => {
            state.pan_by(dx, dy);
        }
    }
}

/// Handles pointer down on the canvas viewport background (panning, marquee select, or freehand ink drawing/erasing).
pub fn handle_canvas_pointer_down(
    state: &mut WorkflowCanvasState,
    pos_x: f32,
    pos_y: f32,
) {
    state.close_transient_menus();
    if state.active_text_input != WorkflowTextInputTarget::None {
        state.active_text_input = WorkflowTextInputTarget::None;
        state.input_buffer.clear();
    }
    let (lx, ly) = state.window_to_local(pos_x, pos_y);
    state.pointer_canvas_pos = Some((lx, ly));
    if state.preview_version_id.is_none()
        && matches!(
            state.active_tool,
            WorkflowInkTool::Pen | WorkflowInkTool::Highlighter
        )
    {
        let wx = ((lx - state.pan_x) / state.zoom.max(0.1)) as f64;
        let wy = ((ly - state.pan_y) / state.zoom.max(0.1)) as f64;
        let sid = format!("stroke-{}", uuid::Uuid::new_v4().simple());
        let brush = if state.active_tool == WorkflowInkTool::Highlighter {
            "highlighter"
        } else {
            "pen"
        };
        let width = if state.active_tool == WorkflowInkTool::Highlighter {
            14.0
        } else {
            3.0
        };
        let stroke = WorkflowStroke {
            id: sid.clone(),
            brush: brush.to_string(),
            color: state.ink_color_hex.trim_start_matches('#').to_string(),
            width,
            points: vec![WorkflowPoint { x: wx, y: wy }],
        };
        if state.add_stroke(stroke).is_ok() {
            state.pointer_drag = Some(WorkflowPointerDrag::DrawStroke { stroke_id: sid });
        }
        return;
    }
    if state.preview_version_id.is_none() && state.active_tool == WorkflowInkTool::Eraser {
        let wx = ((lx - state.pan_x) / state.zoom.max(0.1)) as f64;
        let wy = ((ly - state.pan_y) / state.zoom.max(0.1)) as f64;
        let before = state.graph.strokes.len();
        state.graph.strokes.retain(|s| {
            !s.points
                .iter()
                .any(|p| (p.x - wx).hypot(p.y - wy) < 28.0)
        });
        if state.graph.strokes.len() != before {
            state.revision = state.revision.saturating_add(1);
        }
        return;
    }
    state.clear_selection();
    state.connecting_from = None;
    if state.active_tool == WorkflowInkTool::Pan || state.preview_version_id.is_some() {
        state.pointer_drag = Some(WorkflowPointerDrag::PanCanvas {
            last_x: pos_x,
            last_y: pos_y,
        });
    } else {
        state.pointer_drag = Some(WorkflowPointerDrag::MarqueeSelect {
            start_x: lx,
            start_y: ly,
            cur_x: lx,
            cur_y: ly,
        });
    }
}

/// Handles pointer down on an individual workflow node card (select + initiate drag-to-move).
pub fn handle_node_pointer_down(
    state: &mut WorkflowCanvasState,
    node_id: &str,
    additive: bool,
    pos_x: f32,
    pos_y: f32,
) {
    state.close_transient_menus();
    let already_selected = state.selected_node_ids.iter().any(|id| id == node_id);
    if !already_selected || additive {
        state.select_node(node_id, additive);
    }
    if state.preview_version_id.is_some() || state.active_tool == WorkflowInkTool::Pan {
        state.pointer_drag = Some(WorkflowPointerDrag::PanCanvas {
            last_x: pos_x,
            last_y: pos_y,
        });
        return;
    }
    let locked = state
        .graph
        .nodes
        .iter()
        .find(|n| n.id == node_id)
        .is_some_and(|n| n.locked == Some(true));
    if !locked {
        state.pointer_drag = Some(WorkflowPointerDrag::MoveNode {
            node_id: node_id.to_string(),
            last_x: pos_x,
            last_y: pos_y,
            moved: false,
        });
    }
}

/// Handles pointer movement during active canvas pan, node drag, marquee select, connecting wire, or ink stroke drawing.
/// Returns `true` if visual state changed.
pub fn handle_canvas_pointer_move(
    state: &mut WorkflowCanvasState,
    pos_x: f32,
    pos_y: f32,
) -> bool {
    let (lx, ly) = state.window_to_local(pos_x, pos_y);
    state.pointer_canvas_pos = Some((lx, ly));
    let Some(drag) = state.pointer_drag.clone() else {
        return state.connecting_from.is_some();
    };
    match drag {
        WorkflowPointerDrag::PanCanvas { last_x, last_y } => {
            let dx = pos_x - last_x;
            let dy = pos_y - last_y;
            state.pan_by(dx, dy);
            state.pointer_drag = Some(WorkflowPointerDrag::PanCanvas {
                last_x: pos_x,
                last_y: pos_y,
            });
            true
        }
        WorkflowPointerDrag::MoveNode {
            node_id,
            last_x,
            last_y,
            moved,
        } => {
            let dx = (pos_x - last_x) / state.zoom.max(0.1);
            let dy = (pos_y - last_y) / state.zoom.max(0.1);
            if dx.abs() < 0.01 && dy.abs() < 0.01 {
                return false;
            }
            if !moved {
                state.push_undo_snapshot();
            }
            let move_ids: BTreeSet<String> = if state.selected_node_ids.iter().any(|id| id == &node_id) {
                state.selected_node_ids.iter().cloned().collect()
            } else {
                BTreeSet::from([node_id.clone()])
            };
            for node in &mut state.graph.nodes {
                if move_ids.contains(&node.id) && node.locked != Some(true) {
                    node.at.x += f64::from(dx);
                    node.at.y += f64::from(dy);
                }
            }
            state.pointer_drag = Some(WorkflowPointerDrag::MoveNode {
                node_id,
                last_x: pos_x,
                last_y: pos_y,
                moved: true,
            });
            true
        }
        WorkflowPointerDrag::DrawStroke { stroke_id } => {
            let wx = ((lx - state.pan_x) / state.zoom.max(0.1)) as f64;
            let wy = ((ly - state.pan_y) / state.zoom.max(0.1)) as f64;
            if let Some(stroke) = state.graph.strokes.iter_mut().find(|s| s.id == stroke_id) {
                if stroke.points.len() < 4000 {
                    stroke.points.push(WorkflowPoint { x: wx, y: wy });
                }
            }
            true
        }
        WorkflowPointerDrag::MarqueeSelect {
            start_x, start_y, ..
        } => {
            state.pointer_drag = Some(WorkflowPointerDrag::MarqueeSelect {
                start_x,
                start_y,
                cur_x: lx,
                cur_y: ly,
            });
            true
        }
    }
}

/// Finishes any active pointer drag and persists node moves / ink strokes.
pub fn handle_canvas_pointer_up(
    state: &mut WorkflowCanvasState,
    runtime: Option<&FabushiBotFusionRuntime>,
    lang: &str,
) -> bool {
    let Some(drag) = state.pointer_drag.take() else {
        return false;
    };
    if let WorkflowPointerDrag::MarqueeSelect {
        start_x,
        start_y,
        cur_x,
        cur_y,
    } = &drag
    {
        if (cur_x - start_x).abs() > 4.0 || (cur_y - start_y).abs() > 4.0 {
            let min_lx = start_x.min(*cur_x);
            let max_lx = start_x.max(*cur_x);
            let min_ly = start_y.min(*cur_y);
            let max_ly = start_y.max(*cur_y);
            let z = state.zoom.max(0.05);
            let wx0 = (min_lx - state.pan_x) / z;
            let wy0 = (min_ly - state.pan_y) / z;
            let wx1 = (max_lx - state.pan_x) / z;
            let wy1 = (max_ly - state.pan_y) / z;
            state.selected_node_ids = state
                .display_graph()
                .nodes
                .iter()
                .filter(|n| {
                    let (nw, nh) = node_dimensions(n);
                    let nx0 = n.at.x as f32;
                    let ny0 = n.at.y as f32;
                    let nx1 = nx0 + nw;
                    let ny1 = ny0 + nh;
                    nx0 <= wx1 && nx1 >= wx0 && ny0 <= wy1 && ny1 >= wy0
                })
                .map(|n| n.id.clone())
                .collect();
        }
    }
    let should_save = matches!(
        drag,
        WorkflowPointerDrag::MoveNode { moved: true, .. } | WorkflowPointerDrag::DrawStroke { .. }
    );
    if should_save {
        state.revision = state.revision.saturating_add(1);
        if let Some(rt) = runtime {
            persist_graph_to_runtime(state, rt, lang);
        }
    }
    true
}

/// Handles wheel zoom / pan on the workflow canvas.
pub fn handle_canvas_scroll_wheel(
    state: &mut WorkflowCanvasState,
    delta_x: f32,
    delta_y: f32,
    is_zoom_gesture: bool,
) {
    if is_zoom_gesture {
        let factor = if delta_y < 0.0 { 1.08 } else { 1.0 / 1.08 };
        let (ax, ay) = state.pointer_canvas_pos.unwrap_or_else(|| {
            let (_, _, vw, vh) = state.viewport_bounds.get();
            (vw * 0.5, vh * 0.5)
        });
        state.zoom_at(state.zoom * factor, ax, ay);
    } else {
        state.pan_by(delta_x, delta_y);
    }
}

/// Renders the clean segmented dual-view switcher (`画布编排` | `列表与历史`) shared by both
/// the window-hosted topbar and standalone fallback header in `OpenBotPage::Workflows`.
pub fn render_workflow_view_mode_switcher<V: 'static>(
    mode: WorkflowStudioViewMode,
    palette: &OpenBotPalette,
    lang: &str,
    cx: &mut Context<V>,
    on_switch: impl Fn(&mut V, WorkflowStudioViewMode, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let on_switch: Rc<dyn Fn(&mut V, WorkflowStudioViewMode, &mut Context<V>)> = Rc::new(on_switch);
    let is_dark = palette.scheme == OpenBotColorScheme::Dark;
    let track_bg = if is_dark { rgb(0x1f232c) } else { rgb(0xdbe0e8) };
    let active_bg = if is_dark { rgb(0x313847) } else { rgb(0xffffff) };
    let border_col = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.09 }
    };
    let text_pri = pal_rgba(
        palette,
        "--openbot-text-primary",
        if is_dark { 0xf8fafc } else { 0x111827 },
    );
    let text_mut = pal_rgba(
        palette,
        "--openbot-text-muted",
        if is_dark { 0x8e95a3 } else { 0x6b7280 },
    );
    let accent = pal_rgba(palette, "--openbot-accent", 0x2563eb);

    let seg = |id: &'static str,
               target: WorkflowStudioViewMode,
               icon: IconName,
               label: &'static str,
               cx: &mut Context<V>| {
        let active = mode == target;
        let cb = Rc::clone(&on_switch);
        div()
            .id(id)
            .h(px(22.0))
            .px(px(9.0))
            .rounded(px(6.0))
            .bg(if active { active_bg } else { Rgba::default() })
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(11.5))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if active { text_pri } else { text_mut })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    cb(this, target, cx);
                }),
            )
            .child(tg_icon_rgba(icon, 12.0, if active { accent } else { text_mut }))
            .child(label)
    };

    div()
        .id("wfn-dual-view-switcher")
        .h(px(26.0))
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(track_bg)
        .border_1()
        .border_color(border_col)
        .flex()
        .items_center()
        .gap(px(2.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(seg(
            "wfn-view-seg-canvas",
            WorkflowStudioViewMode::Canvas,
            IconName::WorkflowGraph,
            tr_str(lang, "画布编排", "Canvas"),
            cx,
        ))
        .child(seg(
            "wfn-view-seg-automations",
            WorkflowStudioViewMode::Automations,
            IconName::WorkflowLayoutGrid,
            tr_str(lang, "列表与历史", "List & History"),
            cx,
        ))
}

/// Renders Fabushi's clean 38px window-chrome topbar for the unified Dual-View Workflows &
/// Automations Studio (`[← →]`, segmented `[画布编排 | 列表与历史]`, Canvas tabs & Run HUD in
/// Canvas mode, or `Fabushi 自动化` + `+ 新建自动化` in List & History mode).
#[allow(clippy::too_many_arguments)]
pub fn render_workflow_window_topbar<V: 'static>(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    lang: &str,
    can_back: bool,
    can_forward: bool,
    cx: &mut Context<V>,
    on_back: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_forward: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_action: impl Fn(&mut V, WorkflowUiAction, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let on_action: Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)> = Rc::new(on_action);
    let is_dark = palette.scheme == OpenBotColorScheme::Dark;
    let bg_frame = pal_rgba(palette, "--openbot-bg-frame", if is_dark { 0x0d0d0d } else { 0xe8e8eb });
    let bg_chrome = if is_dark { rgb(0x15181e) } else { rgb(0xe8eaef) };
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", if is_dark { 0x212121 } else { 0xffffff });
    let bg_raised = pal_rgba(palette, "--openbot-bg-surface-raised", if is_dark { 0x242424 } else { 0xfcfcfc });
    let bg_hover = pal_rgba(
        palette,
        "--openbot-bg-control-hover",
        if is_dark { 0x242934 } else { 0xdce0e8 },
    );
    let border_hair = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.09 }
    };
    let border_strong = pal_rgba(palette, "--openbot-border-strong", if is_dark { 0x3b3b40 } else { 0xd4d4d8 });
    let text_pri = pal_rgba(
        palette,
        "--openbot-text-primary",
        if is_dark { 0xf8fafc } else { 0x111827 },
    );
    let text_mut = pal_rgba(
        palette,
        "--openbot-text-muted",
        if is_dark { 0x8e95a3 } else { 0x6b7280 },
    );
    let cta_bg = pal_rgba(palette, "--openbot-surface-light", if is_dark { 0xf0f0f0 } else { 0x1c1c1e });
    let cta_fg = pal_rgba(palette, "--openbot-text-on-light", if is_dark { 0x141414 } else { 0xffffff });
    let accent = pal_rgba(palette, "--openbot-accent", 0x2563eb);
    let success = pal_rgba(palette, "--openbot-success", 0x31cf76);
    let warning = pal_rgba(palette, "--openbot-warning", 0xff9412);
    let danger = pal_rgba(palette, "--openbot-danger", 0xfd2f3b);
    let accent_soft = Rgba {
        a: if is_dark { 0.2 } else { 0.12 },
        ..accent
    };

    let nav_btn = |id: &'static str,
                   enabled: bool,
                   glyph: &'static str,
                   handler: Box<dyn Fn(&mut V, &mut Context<V>)>,
                   cx: &mut Context<V>| {
        div()
            .id(id)
            .w(px(24.0))
            .h(px(24.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .text_color(if enabled {
                text_pri
            } else {
                Rgba { a: 0.35, ..text_mut }
            })
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(bg_hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            handler(this, cx);
                        }),
                    )
            })
            .child(glyph)
    };

    let a_mode = Rc::clone(&on_action);
    let mode_switcher = render_workflow_view_mode_switcher(
        state.view_mode,
        palette,
        lang,
        cx,
        move |this, next_mode, cx| {
            a_mode(this, WorkflowUiAction::SetViewMode(next_mode), cx);
        },
    );

    if state.view_mode == WorkflowStudioViewMode::Canvas {
        // Connected WorkflowTabs strip + `+` button in Canvas mode
        let mut tabs_row = div()
            .id("wfn-window-tabs-strip")
            .h_full()
            .flex()
            .items_end()
            .gap(px(2.0));

        if state.has_active_workflow {
            let tab_ids: Vec<String> =
                if state.open_tab_ids.is_empty() && !state.workflow_id.is_empty() {
                    vec![state.workflow_id.clone()]
                } else {
                    state.open_tab_ids.clone()
                };
            let show_close = tab_ids.len() > 1;
            for tid in tab_ids.iter().take(6) {
                let is_cur = tid == &state.workflow_id;
                let tab_title = if is_cur {
                    if state.title.trim().is_empty() {
                        tr_str(lang, "未命名工作流", "Untitled workflow").to_string()
                    } else {
                        state.title.clone()
                    }
                } else {
                    state
                        .library
                        .iter()
                        .find(|w| w.id == *tid)
                        .map(|w| w.title.clone())
                        .unwrap_or_else(|| tid.clone())
                };
                let a_sel = Rc::clone(&on_action);
                let a_close = Rc::clone(&on_action);
                let tid_sel = tid.clone();
                let tid_close = tid.clone();

                let tab_body = div()
                    .id(SharedString::from(format!("wfn-win-tab-{tid}")))
                    .h(px(30.0))
                    .max_w(px(164.0))
                    .pl(px(9.0))
                    .pr(px(if show_close { 4.0 } else { 10.0 }))
                    .rounded_t(px(8.0))
                    .bg(if is_cur { bg_frame } else { Rgba::default() })
                    .cursor_pointer()
                    .when(!is_cur, |el| el.hover(move |s| s.bg(bg_hover)))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_sel(this, WorkflowUiAction::SelectWorkflow(tid_sel.clone()), cx);
                        }),
                    )
                    .child(tg_icon_rgba(
                        IconName::WorkflowGraph,
                        12.0,
                        if is_cur { accent } else { text_mut },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.0))
                            .font_weight(if is_cur {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_cur { text_pri } else { text_mut })
                            .child(tab_title),
                    )
                    .when(show_close, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("wfn-win-tab-x-{tid}")))
                                .w(px(16.0))
                                .h(px(16.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(bg_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.0))
                                .text_color(text_mut)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_close(
                                            this,
                                            WorkflowUiAction::CloseTab(tid_close.clone()),
                                            cx,
                                        );
                                    }),
                                )
                                .child("×"),
                        )
                    });

                if is_cur {
                    tabs_row = tabs_row.child(
                        div()
                            .h_full()
                            .flex()
                            .items_end()
                            .child(render_tab_concave_fillet(true, 8.0, bg_frame, border_hair))
                            .child(tab_body)
                            .child(render_tab_concave_fillet(false, 8.0, bg_frame, border_hair)),
                    );
                } else {
                    tabs_row = tabs_row.child(tab_body);
                }
            }

            let a_new_tab = Rc::clone(&on_action);
            tabs_row = tabs_row.child(
                div()
                    .id("wfn-win-tab-new")
                    .mb(px(5.0))
                    .ml(px(4.0))
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded(px(7.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(bg_hover))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_new_tab(this, WorkflowUiAction::CreateNewWorkflow, cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::WorkflowPlus, 14.0, text_mut)),
            );
        }

        let previewing = state.preview_version_id.is_some();
        let loop_set =
            workflow_loop_edges(&state.display_graph().nodes, &state.display_graph().edges);
        let right_hud = if state.has_active_workflow {
            Some(render_workflow_right_hud_group(
                state,
                lang,
                previewing,
                &loop_set,
                true,
                bg_surface,
                bg_raised,
                bg_hover,
                border_hair,
                border_strong,
                text_pri,
                text_mut,
                cta_bg,
                cta_fg,
                accent,
                success,
                warning,
                danger,
                cx,
                &on_action,
            ))
        } else {
            let a_new = Rc::clone(&on_action);
            Some(
                div().child(
                    div()
                        .id("wfn-win-new-canvas-wf")
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(7.0))
                        .bg(accent_soft)
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_new(this, WorkflowUiAction::CreateNewWorkflow, cx);
                            }),
                        )
                        .child(tr_str(lang, "+ 新建工作流", "+ New Workflow")),
                ),
            )
        };

        return div()
            .id("wfn-window-topbar")
            .w_full()
            .h_full()
            .bg(bg_chrome)
            .pl(px(if cfg!(target_os = "macos") { 24.0 } else { 8.0 }))
            .pr(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(nav_btn(
                                "wfn-nav-back",
                                can_back,
                                "←",
                                Box::new(on_back),
                                cx,
                            ))
                            .child(nav_btn(
                                "wfn-nav-fwd",
                                can_forward,
                                "→",
                                Box::new(on_forward),
                                cx,
                            )),
                    )
                    .child(mode_switcher)
                    .child(tabs_row),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .when_some(right_hud, |el, hud| el.child(hud));
    }

    let a_new = Rc::clone(&on_action);

    div()
        .id("wfn-window-topbar")
        .w_full()
        .h_full()
        .bg(bg_chrome)
        .pl(px(if cfg!(target_os = "macos") { 24.0 } else { 8.0 }))
        .pr(px(12.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .h_full()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(nav_btn(
                            "wfn-nav-back",
                            can_back,
                            "←",
                            Box::new(on_back),
                            cx,
                        ))
                        .child(nav_btn(
                            "wfn-nav-fwd",
                            can_forward,
                            "→",
                            Box::new(on_forward),
                            cx,
                        )),
                )
                .child(mode_switcher)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon_rgba(IconName::WorkflowGraph, 14.0, accent))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .child(tr_str(lang, "Fabushi 自动化", "Fabushi Automations")),
                        ),
                ),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        )
        .child(
            div()
                .id("wfn-win-new-automation")
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .bg(accent_soft)
                .cursor_pointer()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_new(this, WorkflowUiAction::CreateNewWorkflow, cx);
                    }),
                )
                .child(tr_str(lang, "+ 新建自动化", "+ New Automation")),
        )
}

/// Renders the complete 1:1 OpenBot interactive `WorkflowsPage` + `WorkflowCanvas` surface.
#[allow(clippy::too_many_arguments)]
pub fn render_workflow_canvas_interactive<V: 'static>(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    lang: &str,
    now_sec: f64,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, WorkflowUiAction, &mut Context<V>) + 'static,
    on_canvas_down: impl Fn(&mut V, f32, f32, &mut Context<V>) + 'static,
    on_node_down: impl Fn(&mut V, String, bool, f32, f32, &mut Context<V>) + 'static,
    on_pointer_move: impl Fn(&mut V, f32, f32, &mut Context<V>) + 'static,
    on_pointer_up: impl Fn(&mut V, &mut Context<V>) + 'static,
    on_scroll: impl Fn(&mut V, f32, f32, bool, &mut Context<V>) + 'static,
) -> Div {
    let on_action: Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)> = Rc::new(on_action);
    let on_canvas_down = Rc::new(on_canvas_down);
    let on_node_down: Rc<dyn Fn(&mut V, String, bool, f32, f32, &mut Context<V>)> =
        Rc::new(on_node_down);
    let on_pointer_move = Rc::new(on_pointer_move);
    let on_pointer_up = Rc::new(on_pointer_up);
    let on_scroll = Rc::new(on_scroll);

    let is_dark = palette.scheme == OpenBotColorScheme::Dark;
    let bg_frame = pal_rgba(palette, "--openbot-bg-frame", if is_dark { 0x0d0d0d } else { 0xe8e8eb });
    let bg_surface = pal_rgba(palette, "--openbot-bg-surface", if is_dark { 0x212121 } else { 0xffffff });
    let bg_raised = pal_rgba(
        palette,
        "--openbot-bg-surface-raised",
        if is_dark { 0x242424 } else { 0xfcfcfc },
    );
    let bg_glass = if is_dark {
        Rgba { r: 0.13, g: 0.13, b: 0.13, a: 0.86 }
    } else {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.86 }
    };
    let bg_hover = pal_rgba(
        palette,
        "--openbot-bg-control-hover",
        if is_dark { 0x2f2f32 } else { 0xececee },
    );
    let bg_active = pal_rgba(
        palette,
        "--openbot-bg-control-active",
        if is_dark { 0x38383c } else { 0xe2e2e5 },
    );
    let border_hair = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.09 }
    };
    let border_strong = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.11 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.13 }
    };
    let text_pri = pal_rgba(palette, "--openbot-text-primary", if is_dark { 0xffffff } else { 0x141414 });
    let text_sec = pal_rgba(palette, "--openbot-text-secondary", if is_dark { 0xd4d4d8 } else { 0x3f3f46 });
    let text_mut = pal_rgba(palette, "--openbot-text-muted", if is_dark { 0x979797 } else { 0x71717a });
    let cta_bg = pal_rgba(palette, "--openbot-surface-light", if is_dark { 0xf0f0f0 } else { 0x1c1c1e });
    let cta_fg = pal_rgba(palette, "--openbot-text-on-light", if is_dark { 0x141414 } else { 0xffffff });
    let accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let success = pal_rgba(palette, "--openbot-success", 0x31cf76);
    let warning = pal_rgba(palette, "--openbot-warning", 0xff9412);
    let danger = pal_rgba(palette, "--openbot-danger", 0xfd2f3b);

    // 1. Empty workspace welcome canvas (`WorkflowsEmpty.tsx` 1:1)
    if !state.has_active_workflow {
        return render_workflows_empty_surface(
            state,
            palette,
            lang,
            bg_frame,
            bg_surface,
            bg_raised,
            border_strong,
            text_pri,
            text_mut,
            cta_bg,
            cta_fg,
            accent,
            cx,
            on_action,
        );
    }

    let graph = state.display_graph();
    let loop_set: BTreeSet<String> = workflow_loop_edges(&graph.nodes, &graph.edges);
    let hud_step_map: HashMap<&str, &WorkflowHudStep> = state
        .hud_run
        .as_ref()
        .map(|run| run.steps.iter().map(|s| (s.node_id.as_str(), s)).collect())
        .unwrap_or_default();
    let showing_start = state.showing_start_templates();
    let previewing = state.preview_version_id.is_some();

    // 2. Interactive dot-grid canvas stage
    let paint_state = state.clone();
    let paint_loops = loop_set.clone();
    let paint_palette = palette.clone();
    let cd = on_canvas_down.clone();
    let pm = on_pointer_move.clone();
    let pu = on_pointer_up.clone();
    let sc = on_scroll.clone();

    let mut stage = div()
        .id("openbot-workflow-canvas-stage")
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(bg_frame)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cd(this, f32::from(ev.position.x), f32::from(ev.position.y), cx);
            }),
        )
        .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
            pm(this, f32::from(ev.position.x), f32::from(ev.position.y), cx);
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                pu(this, cx);
            }),
        )
        .on_scroll_wheel(cx.listener(move |this, ev: &ScrollWheelEvent, _, cx| {
            let delta = ev.delta.pixel_delta(px(20.0));
            let zoom_gesture = ev.modifiers.control || ev.modifiers.platform;
            sc(this, f32::from(delta.x), f32::from(delta.y), zoom_gesture, cx);
        }))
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

    // 3. OpenBot Node Cards on the canvas (inline editable + floating .wfn-toolbar + external circular ports)
    for node in &graph.nodes {
        let step = hud_step_map.get(node.id.as_str()).copied();
        stage = stage.child(render_interactive_node_card(
            node,
            state,
            step,
            palette,
            lang,
            now_sec,
            cx,
            &on_action,
            &on_node_down,
        ));
    }

    // 4. OpenBot `WorkflowStart` 3x2 template picker + 6th equal `空白画布` card when active workflow has 0 nodes
    if showing_start {
        stage = stage.child(render_workflow_start_overlay(
            palette,
            lang,
            bg_frame,
            bg_surface,
            bg_raised,
            border_hair,
            text_pri,
            text_mut,
            cx,
            &on_action,
        ));
    }

    // 5. Connecting-port banner hint
    if let Some(ref conn) = state.connecting_from {
        let a_cancel = on_action.clone();
        let src_name = graph
            .nodes
            .iter()
            .find(|n| n.id == conn.from_node_id)
            .map(|n| display_step_name(n, lang))
            .unwrap_or_else(|| conn.from_node_id.clone());
        stage = stage.child(
            div()
                .id("wfn-connect-banner")
                .absolute()
                .top(px(if state.window_topbar_hosted { 14.0 } else { 62.0 }))
                .left(px(0.0))
                .right(px(0.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(999.0))
                        .bg(bg_glass)
                        .border_1()
                        .border_color(accent)
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(text_pri)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(format!(
                            "{} {} → {}",
                            tr_str(lang, "正在连接", "Connecting"),
                            src_name,
                            tr_str(lang, "点击目标节点的左侧端口", "Click any target node's left port")
                        ))
                        .child(
                            div()
                                .id("wfn-connect-cancel")
                                .cursor_pointer()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(bg_hover)
                                .text_size(px(11.0))
                                .text_color(text_mut)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_cancel(this, WorkflowUiAction::CancelConnect, cx);
                                    }),
                                )
                                .child(tr_str(lang, "取消", "Cancel")),
                        ),
                ),
        );
    }

    // 6. Top Floating Corner / Header (compact 28px glass `所有工作流 N ∨` when window topbar hosts tabs)
    stage = stage.child(render_top_hud_bar(
        state,
        palette,
        lang,
        previewing,
        &loop_set,
        bg_glass,
        bg_surface,
        bg_raised,
        bg_hover,
        bg_active,
        border_hair,
        border_strong,
        text_pri,
        text_sec,
        text_mut,
        cta_bg,
        cta_fg,
        accent,
        success,
        warning,
        danger,
        cx,
        &on_action,
    ));

    // 6b. Floating Live Execution Trace HUD (top-right under run pill): shows Fabushi internal
    // engine badge, 0-Token / Dry-Run badges, per-step real output/error traces, and Resume Checkpoint.
    if !showing_start && state.hud_visible {
        if let Some(ref run) = state.hud_run {
            let is_zh = lang.starts_with("zh");
            let runtime_label = if run.runtime.is_empty()
                || run.runtime == fabushi_harness::FABUSHI_INTERNAL_RUNTIME
            {
                tr_str(lang, "Fabushi 内部引擎", "Fabushi Internal")
            } else {
                run.runtime.as_str()
            };
            let mut trace_card = div()
                .id("wfn-live-trace-hud")
                .absolute()
                .top(px(58.0))
                .right(px(14.0))
                .w(px(320.0))
                .max_h(px(280.0))
                .overflow_y_scroll()
                .p(px(10.0))
                .rounded(px(12.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(5.0))
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(Rgba { a: 0.16, ..accent })
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .child(runtime_label.to_string()),
                        )
                        .when(run.llm_tokens_used == 0, |el| {
                            el.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(Rgba { a: 0.16, ..success })
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(success)
                                    .child("0 Token"),
                            )
                        })
                        .when(run.dry_run, |el| {
                            el.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(Rgba { a: 0.18, ..warning })
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(warning)
                                    .child(tr_str(lang, "试跑 Dry-Run", "Dry-Run")),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(text_mut)
                                .child(format!("{:?}", run.status)),
                        ),
                );

            if let Some(ref cp_run_id) = run.pending_checkpoint_run_id {
                let cp_rid = cp_run_id.clone();
                let a_cp = on_action.clone();
                let cp_text = run.checkpoint_message.clone().unwrap_or_else(|| {
                    tr_str(
                        lang,
                        "暂停等待人工接管（登录/验证码/审批）",
                        "Paused for human takeover (login/CAPTCHA/approval)",
                    )
                    .to_string()
                });
                trace_card = trace_card.child(
                    div()
                        .p(px(7.0))
                        .rounded(px(8.0))
                        .bg(Rgba { a: 0.14, ..warning })
                        .border_1()
                        .border_color(warning)
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(warning)
                                .child(cp_text),
                        )
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .child(
                                    div()
                                        .id("wfn-hud-resume-checkpoint-btn")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(cta_bg)
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cta_fg)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                a_cp(
                                                    this,
                                                    WorkflowUiAction::ResumeCheckpoint {
                                                        run_id: cp_rid.clone(),
                                                        approve: true,
                                                    },
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(tr_str(lang, "继续执行", "Resume Checkpoint")),
                                ),
                        ),
                );
            }

            for step in &run.steps {
                let st_col = match step.status {
                    WorkflowStepStatus::Done => success,
                    WorkflowStepStatus::Failed => danger,
                    WorkflowStepStatus::Approval | WorkflowStepStatus::Running => warning,
                    _ => text_mut,
                };
                let detail = step
                    .output_preview
                    .as_deref()
                    .or(step.error.as_deref())
                    .map(|s| {
                        let clipped: String = s.chars().take(180).collect();
                        clipped
                    });
                let mut row = div()
                    .px(px(7.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .bg(bg_surface)
                    .border_1()
                    .border_color(border_hair)
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(11.0))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_pri)
                                    .child(step.label.clone()),
                            )
                            .child(
                                div()
                                    .text_color(st_col)
                                    .child(if is_zh {
                                        match step.status {
                                            WorkflowStepStatus::Done => "完成".to_string(),
                                            WorkflowStepStatus::Failed => "失败".to_string(),
                                            WorkflowStepStatus::Approval => "待接管/审批".to_string(),
                                            WorkflowStepStatus::Running => "运行中".to_string(),
                                            WorkflowStepStatus::Stopped => "已停止".to_string(),
                                            other => format!("{other:?}"),
                                        }
                                    } else {
                                        format!("{:?}", step.status)
                                    }),
                            ),
                    );
                if let Some(d) = detail {
                    row = row.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(text_sec)
                            .child(d),
                    );
                }
                trace_card = trace_card.child(row);
            }
            stage = stage.child(trace_card);
        }
    }

    // 7. Floating `WorkflowSearch` panel (`⌘F`) — bottom-center directly above tool dock
    if state.search_open {
        stage = stage.child(render_workflow_search_popover(
            state,
            palette,
            lang,
            bg_glass,
            bg_raised,
            bg_hover,
            border_strong,
            text_pri,
            text_mut,
            accent,
            cx,
            &on_action,
        ));
    }

    // 8. Bottom-Center Floating Tool Dock (`wfn-hud-tools`) + Sub-Toolbars + Searchable `WorkflowAddMenu`
    if !showing_start && !previewing && state.hud_visible {
        stage = stage.child(render_bottom_tool_dock(
            state,
            palette,
            lang,
            bg_glass,
            bg_surface,
            bg_raised,
            bg_hover,
            bg_active,
            border_hair,
            border_strong,
            text_pri,
            text_mut,
            cta_bg,
            cta_fg,
            accent,
            cx,
            &on_action,
        ));
    }

    // 9. Floating `WorkflowVersionBar` when previewing a historical revision
    if previewing {
        let a_back = on_action.clone();
        let a_restore = on_action.clone();
        let ver_label = state
            .preview_version_id
            .as_deref()
            .and_then(|vid| state.versions.iter().find(|v| v.id == vid))
            .map(|v| format!("{} · {}", v.label, v.created_at))
            .unwrap_or_else(|| tr_str(lang, "历史版本", "Version").to_string());
        stage = stage.child(
            div()
                .id("wfn-version-bar")
                .absolute()
                .bottom(px(16.0))
                .left(px(0.0))
                .right(px(0.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .h(px(40.0))
                        .px(px(12.0))
                        .rounded(px(12.0))
                        .bg(bg_glass)
                        .border_1()
                        .border_color(border_strong)
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(tg_icon_rgba(IconName::Lock, 13.0, text_mut))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_pri)
                                .child(format!(
                                    "{} · {ver_label}",
                                    tr_str(lang, "版本预览（只读）", "Version preview (read-only)")
                                )),
                        )
                        .child(
                            div()
                                .id("wfn-ver-back")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(7.0))
                                .bg(bg_hover)
                                .text_size(px(12.0))
                                .text_color(text_pri)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_back(this, WorkflowUiAction::CloseVersionPreview, cx);
                                    }),
                                )
                                .child(tr_str(lang, "返回", "Back")),
                        )
                        .child(
                            div()
                                .id("wfn-ver-restore")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(7.0))
                                .bg(cta_bg)
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cta_fg)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_restore(this, WorkflowUiAction::RestorePreviewVersion, cx);
                                    }),
                                )
                                .child(tr_str(lang, "设为当前版本", "Make current")),
                        ),
                ),
        );
    }

    // 10. Bottom-Left Floating `WorkflowZoomMenu` + stacked Click-to-Pan `WorkflowMinimap` directly above it
    if !showing_start && state.hud_visible {
        stage = stage.child(render_zoom_menu_hud(
            state,
            palette,
            &loop_set,
            lang,
            bg_glass,
            bg_hover,
            bg_active,
            border_hair,
            border_strong,
            text_pri,
            text_mut,
            cta_bg,
            cta_fg,
            cx,
            &on_action,
        ));
    }

    // 11. Inline Folder Name / Import JSON Dialogs
    if matches!(
        state.active_text_input,
        WorkflowTextInputTarget::NewFolder | WorkflowTextInputTarget::RenameFolder { .. }
    ) {
        stage = stage.child(render_folder_name_dialog(
            state,
            lang,
            bg_surface,
            bg_raised,
            bg_hover,
            border_strong,
            text_pri,
            text_mut,
            cta_bg,
            cta_fg,
            accent,
            cx,
            &on_action,
        ));
    }
    if state.import_dialog_open {
        stage = stage.child(render_import_workflow_dialog(
            state,
            lang,
            bg_surface,
            bg_raised,
            bg_hover,
            border_strong,
            text_pri,
            text_mut,
            cta_bg,
            cta_fg,
            accent,
            danger,
            cx,
            &on_action,
        ));
    }

    // 12. Floating `WorkflowDeleteUndoToast` or Status Toast
    if let Some(ref undo) = state.deleted_undo {
        let a_undo = on_action.clone();
        let a_dismiss = on_action.clone();
        stage = stage.child(
            div()
                .id("wfn-delete-undo-toast")
                .absolute()
                .bottom(px(16.0))
                .right(px(16.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(10.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(format!(
                            "{} {}",
                            undo.title,
                            tr_str(lang, "已删除", "deleted")
                        )),
                )
                .child(
                    div()
                        .id("wfn-delete-undo-btn")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(cta_bg)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cta_fg)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_undo(this, WorkflowUiAction::UndoDeleteWorkflow, cx);
                            }),
                        )
                        .child(tr_str(lang, "撤销", "Undo")),
                )
                .child(
                    div()
                        .id("wfn-delete-undo-close")
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(text_mut)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_dismiss(this, WorkflowUiAction::DismissDeleteUndo, cx);
                            }),
                        )
                        .child("×"),
                ),
        );
    } else if let Some(ref toast_msg) = state.status_toast {
        let a_dismiss = on_action.clone();
        stage = stage.child(
            div()
                .id("wfn-status-toast")
                .absolute()
                .bottom(px(16.0))
                .right(px(16.0))
                .max_w(px(380.0))
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(10.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(8.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(text_pri)
                        .child(toast_msg.clone()),
                )
                .child(
                    div()
                        .id("wfn-status-toast-close")
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(text_mut)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_dismiss(this, WorkflowUiAction::DismissToast, cx);
                            }),
                        )
                        .child("×"),
                ),
        );
    }

    div().size_full().flex().flex_col().bg(bg_frame).child(stage)
}

#[allow(clippy::too_many_arguments)]
fn render_workflows_empty_surface<V: 'static>(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    lang: &str,
    bg_frame: Rgba,
    bg_surface: Rgba,
    bg_raised: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    cta_bg: Rgba,
    cta_fg: Rgba,
    accent: Rgba,
    cx: &mut Context<V>,
    on_action: Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Div {
    let a_new = on_action.clone();
    let a_import = on_action.clone();
    let a_undo = on_action.clone();
    let paint_palette = palette.clone();

    let mut root = div()
        .id("openbot-workflows-empty")
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(bg_frame)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _cx| {
                    paint_empty_ambient_dag(bounds, &paint_palette, window);
                },
            )
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(14.0))
                .px(px(24.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(26.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_mut)
                                .child(tr_str(lang, "步骤只需设置一次。", "Set up the steps once.")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(28.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .child(tr_str(lang, "然后让它", "Then let it"))
                                .child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(1.0))
                                        .rounded(px(8.0))
                                        .bg(Rgba { a: 0.14, ..accent })
                                        .text_color(accent)
                                        .child(tr_str(lang, "运行", "run")),
                                )
                                .child(tr_str(lang, "。", ".")),
                        ),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(text_mut)
                        .child(tr_str(
                            lang,
                            "触发器启动工作流。每一步把结果交给下一步。",
                            "Triggers start a workflow. Each step hands its result to the next.",
                        )),
                )
                .child(
                    div()
                        .mt(px(8.0))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .id("wfn-empty-create-btn")
                                .cursor_pointer()
                                .h(px(36.0))
                                .px(px(16.0))
                                .rounded(px(10.0))
                                .bg(cta_bg)
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cta_fg)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_new(this, WorkflowUiAction::CreateNewWorkflow, cx);
                                    }),
                                )
                                .child(tg_icon_rgba(IconName::WorkflowPlus, 14.0, cta_fg))
                                .child(tr_str(lang, "新建工作流", "New workflow")),
                        )
                        .child(
                            div()
                                .id("wfn-empty-import-btn")
                                .cursor_pointer()
                                .h(px(36.0))
                                .px(px(14.0))
                                .rounded(px(10.0))
                                .bg(bg_surface)
                                .border_1()
                                .border_color(border_strong)
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(13.0))
                                .text_color(text_pri)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_import(this, WorkflowUiAction::OpenImportDialog, cx);
                                    }),
                                )
                                .child(tg_icon_rgba(IconName::WorkflowUpload, 13.0, text_mut))
                                .child(tr_str(lang, "导入工作流", "Import workflow")),
                        ),
                ),
        );

    if let Some(ref undo) = state.deleted_undo {
        root = root.child(
            div()
                .id("wfn-empty-undo-toast")
                .absolute()
                .bottom(px(20.0))
                .right(px(20.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(bg_surface)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(format!(
                            "{} {}",
                            undo.title,
                            tr_str(lang, "已删除", "deleted")
                        )),
                )
                .child(
                    div()
                        .id("wfn-empty-undo-btn")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(cta_bg)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cta_fg)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_undo(this, WorkflowUiAction::UndoDeleteWorkflow, cx);
                            }),
                        )
                        .child(tr_str(lang, "撤销", "Undo")),
                ),
        );
    }

    if state.import_dialog_open {
        root = root.child(render_import_workflow_dialog(
            state,
            lang,
            bg_surface,
            bg_raised,
            bg_raised,
            border_strong,
            text_pri,
            text_mut,
            cta_bg,
            cta_fg,
            accent,
            pal_rgba(palette, "--openbot-danger", 0xfd2f3b),
            cx,
            &on_action,
        ));
    }

    div().size_full().flex().flex_col().bg(bg_frame).child(root)
}

/// Exact 1:1 OpenBot `WorkflowStart` ("从模板开始") 3×2 grid:
/// 5 mini-DAG template cards + 6th equal `空白画布` card inside the same 3×2 grid.
#[allow(clippy::too_many_arguments)]
fn render_workflow_start_overlay<V: 'static>(
    palette: &OpenBotPalette,
    lang: &str,
    bg_frame: Rgba,
    bg_surface: Rgba,
    bg_raised: Rgba,
    border_hair: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let is_zh = lang.starts_with("zh");
    let is_dark = palette.scheme == OpenBotColorScheme::Dark;
    let card_border = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.06 }
    } else {
        border_hair
    };
    let card_hover_border = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.12 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.14 }
    };
    let plus_tile_bg = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.06 }
    };

    let make_template_card = |tmpl: WorkflowTemplateSpec, cx: &mut Context<V>| {
        let a_pick = on_action.clone();
        let tid = tmpl.id;
        let title = if is_zh { tmpl.title_zh } else { tmpl.title_en };
        let brief = if is_zh { tmpl.brief_zh } else { tmpl.brief_en };
        let pal_clone = palette.clone();
        div()
            .id(SharedString::from(format!("wfn-template-{tid}")))
            .cursor_pointer()
            .flex_1()
            .min_w(px(220.0))
            .min_h(px(214.0))
            .p(px(8.0))
            .rounded(px(14.0))
            .bg(bg_surface)
            .border_1()
            .border_color(card_border)
            .hover(move |s| s.bg(bg_raised).border_color(card_hover_border))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_pick(this, WorkflowUiAction::ApplyTemplate(tid), cx);
                }),
            )
            .child(
                div()
                    .w_full()
                    .h(px(116.0))
                    .rounded(px(8.0))
                    .bg(bg_frame)
                    .overflow_hidden()
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _cx| {
                                paint_template_mini_graph(bounds, tid, &pal_clone, window);
                            },
                        )
                        .size_full(),
                    ),
            )
            .child(
                div()
                    .px(px(8.0))
                    .pb(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(text_mut)
                            .child(brief),
                    ),
            )
    };

    let a_blank = on_action.clone();
    let pal_blank = palette.clone();
    let blank_card = div()
        .id("wfn-start-blank-btn")
        .cursor_pointer()
        .flex_1()
        .min_w(px(220.0))
        .min_h(px(214.0))
        .p(px(8.0))
        .rounded(px(14.0))
        .bg(bg_surface)
        .border_1()
        .border_color(card_border)
        .hover(move |s| s.bg(bg_raised).border_color(card_hover_border))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                a_blank(this, WorkflowUiAction::StartBlankCanvas, cx);
            }),
        )
        .child(
            div()
                .relative()
                .w_full()
                .h(px(116.0))
                .rounded(px(8.0))
                .bg(bg_frame)
                .overflow_hidden()
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _cx| {
                            paint_template_mini_graph(bounds, "blank", &pal_blank, window);
                        },
                    )
                    .size_full(),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(6.0))
                                .bg(plus_tile_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon_rgba(IconName::WorkflowPlus, 13.0, text_mut)),
                        ),
                ),
        )
        .child(
            div()
                .px(px(8.0))
                .pb(px(8.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_pri)
                        .child(tr_str(lang, "空白画布", "Blank canvas")),
                ),
        );

    let row1 = div()
        .w_full()
        .flex()
        .gap(px(16.0))
        .child(make_template_card(OPENBOT_WORKFLOW_TEMPLATES[0], cx))
        .child(make_template_card(OPENBOT_WORKFLOW_TEMPLATES[1], cx))
        .child(make_template_card(OPENBOT_WORKFLOW_TEMPLATES[2], cx));

    let row2 = div()
        .w_full()
        .flex()
        .gap(px(16.0))
        .child(make_template_card(OPENBOT_WORKFLOW_TEMPLATES[3], cx))
        .child(make_template_card(OPENBOT_WORKFLOW_TEMPLATES[4], cx))
        .child(blank_card);

    div()
        .id("wfn-start-overlay")
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px(px(32.0))
        .py(px(36.0))
        .child(
            div()
                .w_full()
                .max_w(px(920.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(26.0))
                .child(
                    div()
                        .text_size(px(24.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_pri)
                        .child(tr_str(lang, "从模板开始", "Start from a template")),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(16.0))
                        .child(row1)
                        .child(row2),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_workflow_right_hud_group<V: 'static>(
    state: &WorkflowCanvasState,
    lang: &str,
    previewing: bool,
    loop_set: &BTreeSet<String>,
    transparent_chrome: bool,
    bg_surface: Rgba,
    bg_raised: Rgba,
    bg_hover: Rgba,
    border_hair: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    cta_bg: Rgba,
    cta_fg: Rgba,
    accent: Rgba,
    success: Rgba,
    warning: Rgba,
    danger: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Div {
    let is_zh = lang.starts_with("zh");
    let pill_h = if transparent_chrome { 28.0 } else { 34.0 };
    let mut right_group = div().relative().flex().items_center().gap(px(6.0));

    if !loop_set.is_empty() {
        right_group = right_group.child(
            div()
                .h(px(pill_h))
                .px(px(9.0))
                .rounded(px(9.0))
                .bg(bg_surface)
                .border_1()
                .border_color(warning)
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .text_color(warning)
                .child(format!(
                    "{} {}",
                    loop_set.len(),
                    tr_str(lang, "条回环边", "loop edge(s)")
                )),
        );
    }

    if let Some(run_num) = state.viewing_run_number {
        let a_latest = on_action.clone();
        right_group = right_group.child(
            div()
                .h(px(pill_h))
                .px(px(9.0))
                .rounded(px(9.0))
                .bg(bg_surface)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(tg_icon_rgba(IconName::WorkflowHistory, 12.0, text_mut))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_pri)
                        .child(if is_zh {
                            format!("第 {run_num} 次运行")
                        } else {
                            format!("Run #{run_num}")
                        }),
                )
                .child(
                    div()
                        .id("wfn-view-latest-btn")
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(text_mut)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_latest(this, WorkflowUiAction::ViewRun(None), cx);
                            }),
                        )
                        .child("×"),
                ),
        );
    }

    if state.paused {
        let a_resume = on_action.clone();
        right_group = right_group.child(
            div()
                .h(px(pill_h))
                .px(px(9.0))
                .rounded(px(9.0))
                .bg(bg_surface)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(warning)
                        .child(tr_str(lang, "已暂停", "Paused")),
                )
                .child(
                    div()
                        .id("wfn-hud-resume-btn")
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .hover(move |s| s.bg(bg_hover))
                        .text_size(px(11.0))
                        .text_color(text_pri)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_resume(this, WorkflowUiAction::TogglePaused, cx);
                            }),
                        )
                        .child(tg_icon_rgba(IconName::Play, 11.0, text_pri)),
                ),
        );
    }

    if !previewing {
        if let Some((ref run_id, ref appr_nid)) = state.pending_approval {
            let a_focus = on_action.clone();
            let a_ok = on_action.clone();
            let a_no = on_action.clone();
            let nid_f = appr_nid.clone();
            let rid_ok = run_id.clone();
            let nid_ok = appr_nid.clone();
            let rid_no = run_id.clone();
            let nid_no = appr_nid.clone();
            right_group = right_group.child(
                div()
                    .h(px(pill_h))
                    .px(px(9.0))
                    .rounded(px(9.0))
                    .bg(bg_surface)
                    .border_1()
                    .border_color(warning)
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("wfn-hud-approval-focus")
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .text_color(warning)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_focus(this, WorkflowUiAction::FocusNode(nid_f.clone()), cx);
                                }),
                            )
                            .child(tg_icon_rgba(IconName::WorkflowUserCheck, 12.0, warning))
                            .child(tr_str(lang, "待审批", "Approval")),
                    )
                    .child(
                        div()
                            .id("wfn-hud-approve-btn")
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(cta_bg)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cta_fg)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_ok(
                                        this,
                                        WorkflowUiAction::DecideApproval {
                                            run_id: rid_ok.clone(),
                                            node_id: nid_ok.clone(),
                                            approve: true,
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "批准", "Approve")),
                    )
                    .child(
                        div()
                            .id("wfn-hud-reject-btn")
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(bg_hover))
                            .text_size(px(11.0))
                            .text_color(danger)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_no(
                                        this,
                                        WorkflowUiAction::DecideApproval {
                                            run_id: rid_no.clone(),
                                            node_id: nid_no.clone(),
                                            approve: false,
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "拒绝", "Reject")),
                    ),
            );
        }

        let has_steps = state.graph.nodes.iter().any(|n| n.kind.is_step());
        let is_running = state
            .hud_run
            .as_ref()
            .is_some_and(|r| r.status == WorkflowRunStatus::Running);
        if !state.past_runs.is_empty() || has_steps || is_running {
            let a_hist = on_action.clone();
            let a_run = on_action.clone();
            let a_stop = on_action.clone();
            let mut run_pill = div()
                .h(px(pill_h))
                .px(px(if transparent_chrome { 0.0 } else { 4.0 }))
                .rounded(px(10.0))
                .when(!transparent_chrome, |el| {
                    el.bg(bg_surface).border_1().border_color(border_strong)
                })
                .flex()
                .items_center()
                .gap(px(5.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

            if !state.past_runs.is_empty() {
                run_pill = run_pill
                    .child(
                        div()
                            .id("wfn-hud-history-btn")
                            .h(px(26.0))
                            .px(px(8.0))
                            .rounded(px(7.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(bg_hover))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(12.0))
                            .text_color(text_pri)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_hist(this, WorkflowUiAction::ToggleRunsMenu, cx);
                                }),
                            )
                            .child(tg_icon_rgba(IconName::WorkflowHistory, 13.0, text_mut))
                            .child(tr_str(lang, "历史", "History"))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(text_mut)
                                    .child(format!("{}", state.past_runs.len())),
                            ),
                    )
                    .child(div().w(px(1.0)).h(px(14.0)).bg(border_hair));
            }

            if is_running {
                run_pill = run_pill.child(
                    div()
                        .id("wfn-hud-stop-btn")
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .cursor_pointer()
                        .bg(Rgba { a: 0.16, ..danger })
                        .border_1()
                        .border_color(danger)
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(danger)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_stop(this, WorkflowUiAction::StopRun, cx);
                            }),
                        )
                        .child("■")
                        .child(tr_str(lang, "停止", "Stop")),
                );
            } else if has_steps {
                let a_dry = on_action.clone();
                run_pill = run_pill
                    .child(
                        div()
                            .id("wfn-hud-dry-run-btn")
                            .h(px(26.0))
                            .px(px(9.0))
                            .rounded(px(7.0))
                            .cursor_pointer()
                            .bg(bg_hover)
                            .border_1()
                            .border_color(border_hair)
                            .text_color(text_pri)
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_dry(
                                        this,
                                        WorkflowUiAction::DryRunWorkflow { from_node_id: None },
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "试跑 (Dry-Run)", "Test Run")),
                    )
                    .child(
                        div()
                            .id("wfn-hud-run-btn")
                            .h(px(26.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .cursor_pointer()
                            .bg(cta_bg)
                            .text_color(cta_fg)
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_run(
                                        this,
                                        WorkflowUiAction::RunWorkflow { from_node_id: None },
                                        cx,
                                    );
                                }),
                            )
                            .child(tg_icon_rgba(IconName::Play, 11.0, cta_fg))
                            .child(tr_str(lang, "运行工作流", "Run workflow")),
                    );
            }
            right_group = right_group.child(run_pill);
        }

        if state.runs_menu_open {
            let mut menu = div()
                .id("wfn-runs-history-menu")
                .absolute()
                .top(px(pill_h + 8.0))
                .right(px(0.0))
                .w(px(240.0))
                .max_h(px(300.0))
                .overflow_y_scroll()
                .p(px(5.0))
                .rounded(px(12.0))
                .bg(bg_surface)
                .border_1()
                .border_color(border_strong)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            let a_lat = on_action.clone();
            menu = menu
                .child(
                    div()
                        .id("wfn-run-item-latest")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .hover(move |s| s.bg(bg_hover))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(12.0))
                        .text_color(text_pri)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_lat(this, WorkflowUiAction::ViewRun(None), cx);
                            }),
                        )
                        .child(tr_str(lang, "最新结果", "Latest results"))
                        .when(state.viewing_run_number.is_none(), |el| {
                            el.child(tg_icon_rgba(IconName::SelectCheck, 12.0, accent))
                        }),
                )
                .child(div().h(px(1.0)).mx(px(4.0)).my(px(2.0)).bg(border_hair));

            for run in &state.past_runs {
                let num = run.number;
                let selected = state.viewing_run_number == Some(num);
                let a_sel = on_action.clone();
                let st_col = match run.status {
                    WorkflowRunStatus::Done => success,
                    WorkflowRunStatus::Failed => danger,
                    WorkflowRunStatus::Running => accent,
                    WorkflowRunStatus::Approval | WorkflowRunStatus::Stopping => warning,
                    WorkflowRunStatus::Stopped => text_mut,
                };
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("wfn-run-item-{num}")))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .hover(move |s| s.bg(bg_hover))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_sel(this, WorkflowUiAction::ViewRun(Some(num)), cx);
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(text_pri)
                                .child(if is_zh {
                                    format!("第 {num} 次运行")
                                } else {
                                    format!("Run #{num}")
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(st_col)
                                        .child(format!("{:?}", run.status)),
                                )
                                .when(selected, |el| {
                                    el.child(tg_icon_rgba(IconName::SelectCheck, 12.0, accent))
                                }),
                        ),
                );
            }
            right_group = right_group.child(menu);
        }
    }

    let _ = bg_raised;
    right_group
}

#[allow(clippy::too_many_arguments)]
fn render_top_hud_bar<V: 'static>(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    lang: &str,
    previewing: bool,
    loop_set: &BTreeSet<String>,
    bg_glass: Rgba,
    bg_surface: Rgba,
    bg_raised: Rgba,
    bg_hover: Rgba,
    bg_active: Rgba,
    border_hair: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_sec: Rgba,
    text_mut: Rgba,
    cta_bg: Rgba,
    cta_fg: Rgba,
    accent: Rgba,
    success: Rgba,
    warning: Rgba,
    danger: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let a_toggle_sw = on_action.clone();
    let a_commit = on_action.clone();
    let a_cancel = on_action.clone();

    // Compact 28px frosted-glass OpenBot `WorkflowCorner` (`⊞ 所有工作流 N ∨`) matching image.png 1:1
    let corner_pill = if state.active_text_input == WorkflowTextInputTarget::RenameWorkflow {
        div()
            .id("wfn-corner-rename")
            .h(px(30.0))
            .px(px(8.0))
            .rounded(px(9.0))
            .bg(bg_glass)
            .border_1()
            .border_color(accent)
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(176.0))
                    .cursor_text()
                    .flex()
                    .items_center()
                    .child(crate::components::ui::render_single_line_input_text(
                        crate::components::ui::SingleLineInputProps {
                            text: &state.input_buffer,
                            preedit: None,
                            placeholder: "",
                            focused: true,
                            masked: false,
                            selected_all: false,
                            font_size_px: 12.5,
                            text_color: text_pri,
                            placeholder_color: text_mut,
                            caret_color: accent,
                            preedit_color: text_pri,
                            preedit_underline_color: Rgba { a: 0.72, ..accent },
                            selection_bg: Rgba { a: 0.25, ..accent },
                            anchor_key: crate::components::ui::ImeAnchorKey::OpenBotInput,
                        },
                    )),
            )
            .child(
                div()
                    .id("wfn-corner-rename-ok")
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .bg(cta_bg)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cta_fg)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_commit(this, WorkflowUiAction::CommitTextInput, cx);
                        }),
                    )
                    .child(tr_str(lang, "确定", "Save")),
            )
            .child(
                div()
                    .id("wfn-corner-rename-cancel")
                    .cursor_pointer()
                    .px(px(5.0))
                    .text_size(px(11.5))
                    .text_color(text_mut)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_cancel(this, WorkflowUiAction::CancelTextInput, cx);
                        }),
                    )
                    .child("×"),
            )
    } else {
        div()
            .id("wfn-corner-trigger")
            .relative()
            .h(px(28.0))
            .px(px(9.0))
            .rounded(px(8.0))
            .bg(bg_glass)
            .border_1()
            .border_color(border_hair)
            .cursor_pointer()
            .hover(move |s| s.bg(bg_hover))
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_toggle_sw(this, WorkflowUiAction::ToggleSwitcher, cx);
                }),
            )
            .child(tg_icon_rgba(IconName::WorkflowLayoutGrid, 13.0, text_sec))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_pri)
                    .child(tr_str(lang, "所有工作流", "All workflows")),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(text_mut)
                    .child(format!("{}", state.library.len().max(1))),
            )
            .child(tg_icon_rgba(IconName::ChevronDown, 11.0, text_mut))
    };

    // When hosted inside AppShell's window chrome, render ONLY the compact corner pill at top:10 left:10!
    if state.window_topbar_hosted {
        let mut corner_wrap = div()
            .id("wfn-hud-corner-wrap")
            .absolute()
            .top(px(10.0))
            .left(px(10.0))
            .flex()
            .flex_col()
            .items_start()
            .child(corner_pill);
        if state.switcher_open {
            corner_wrap = corner_wrap.child(render_workflow_switcher_menu(
                state,
                lang,
                bg_surface,
                bg_raised,
                bg_hover,
                bg_active,
                border_hair,
                border_strong,
                text_pri,
                text_mut,
                accent,
                danger,
                cx,
                on_action,
            ));
        }
        return corner_wrap;
    }

    // Standalone fallback: render corner + inline tabs + right HUD inside canvas
    let mut tabs_bar = div()
        .id("wfn-tabs-pill")
        .h(px(34.0))
        .px(px(4.0))
        .rounded(px(10.0))
        .bg(bg_glass)
        .border_1()
        .border_color(border_strong)
        .flex()
        .items_center()
        .gap(px(2.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    let tab_ids: Vec<String> = if state.open_tab_ids.is_empty() && !state.workflow_id.is_empty() {
        vec![state.workflow_id.clone()]
    } else {
        state.open_tab_ids.clone()
    };
    let show_close = tab_ids.len() > 1;
    for tid in tab_ids {
        let is_cur = tid == state.workflow_id;
        let tab_title = if is_cur {
            state.title.clone()
        } else {
            state
                .library
                .iter()
                .find(|w| w.id == tid)
                .map(|w| w.title.clone())
                .unwrap_or_else(|| tid.clone())
        };
        let a_sel = on_action.clone();
        let a_mid = on_action.clone();
        let a_close = on_action.clone();
        let tid_sel = tid.clone();
        let tid_mid = tid.clone();
        let tid_close = tid.clone();
        tabs_bar = tabs_bar.child(
            div()
                .id(SharedString::from(format!("wfn-tab-{tid}")))
                .h(px(26.0))
                .max_w(px(176.0))
                .pl(px(8.0))
                .pr(px(if show_close { 4.0 } else { 9.0 }))
                .rounded(px(7.0))
                .cursor_pointer()
                .when(is_cur, |el| el.bg(bg_active))
                .when(!is_cur, |el| el.hover(move |s| s.bg(bg_hover)))
                .flex()
                .items_center()
                .gap(px(5.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_sel(this, WorkflowUiAction::SelectWorkflow(tid_sel.clone()), cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_mid(this, WorkflowUiAction::CloseTab(tid_mid.clone()), cx);
                    }),
                )
                .child(tg_icon_rgba(
                    IconName::WorkflowGraph,
                    13.0,
                    if is_cur { text_pri } else { text_mut },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(if is_cur {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_cur { text_pri } else { text_mut })
                        .child(tab_title),
                )
                .when(show_close, |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("wfn-tab-close-{tid}")))
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(bg_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .text_color(text_mut)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_close(this, WorkflowUiAction::CloseTab(tid_close.clone()), cx);
                                }),
                            )
                            .child("×"),
                    )
                }),
        );
    }

    let a_new_tab = on_action.clone();
    tabs_bar = tabs_bar.child(
        div()
            .id("wfn-tab-new-btn")
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(7.0))
            .cursor_pointer()
            .hover(move |s| s.bg(bg_hover))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_new_tab(this, WorkflowUiAction::CreateNewWorkflow, cx);
                }),
            )
            .child(tg_icon_rgba(IconName::WorkflowPlus, 14.0, text_mut)),
    );

    let mut left_group = div()
        .relative()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(corner_pill)
        .child(tabs_bar);

    if state.switcher_open {
        left_group = left_group.child(render_workflow_switcher_menu(
            state,
            lang,
            bg_surface,
            bg_raised,
            bg_hover,
            bg_active,
            border_hair,
            border_strong,
            text_pri,
            text_mut,
            accent,
            danger,
            cx,
            on_action,
        ));
    }

    let right_group = render_workflow_right_hud_group(
        state,
        lang,
        previewing,
        loop_set,
        false,
        bg_glass,
        bg_raised,
        bg_hover,
        border_hair,
        border_strong,
        text_pri,
        text_mut,
        cta_bg,
        cta_fg,
        accent,
        success,
        warning,
        danger,
        cx,
        on_action,
    );

    let _ = palette;
    div()
        .id("wfn-hud-top-bar")
        .absolute()
        .top(px(12.0))
        .left(px(12.0))
        .right(px(12.0))
        .flex()
        .items_start()
        .justify_between()
        .gap(px(12.0))
        .child(left_group)
        .child(right_group)
}

#[allow(clippy::too_many_arguments)]
fn render_workflow_switcher_menu<V: 'static>(
    state: &WorkflowCanvasState,
    lang: &str,
    bg_surface: Rgba,
    bg_raised: Rgba,
    bg_hover: Rgba,
    bg_active: Rgba,
    border_hair: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    accent: Rgba,
    danger: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let is_zh = lang.starts_with("zh");
    let valid_folder_ids: BTreeSet<&str> = state.folders.iter().map(|f| f.id.as_str()).collect();
    let folder_of = |wf_id: &str| -> Option<&str> {
        state
            .folder_placement
            .get(wf_id)
            .map(String::as_str)
            .filter(|fid| valid_folder_ids.contains(fid))
    };

    let mut menu = div()
        .id("wfn-switcher-dropdown")
        .absolute()
        .top(px(44.0))
        .left(px(0.0))
        .w(px(268.0))
        .max_h(px(460.0))
        .overflow_y_scroll()
        .p(px(6.0))
        .rounded(px(12.0))
        .bg(bg_surface)
        .border_1()
        .border_color(border_strong)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(8.0))
                .py(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text_mut)
                .child(tr_str(lang, "工作流", "Workflows")),
        );

    // Folders section
    for folder in &state.folders {
        let fid = folder.id.clone();
        let expanded = state.switcher_expanded_folder.as_deref() == Some(fid.as_str());
        let in_folder: Vec<&WorkflowSummary> = state
            .library
            .iter()
            .filter(|w| folder_of(&w.id) == Some(fid.as_str()))
            .collect();
        let a_exp = on_action.clone();
        let a_ren = on_action.clone();
        let a_del = on_action.clone();
        let fid_exp = fid.clone();
        let fid_ren = fid.clone();
        let fid_del = fid.clone();
        menu = menu.child(
            div()
                .id(SharedString::from(format!("wfn-folder-row-{fid}")))
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_exp(this, WorkflowUiAction::ToggleFolderExpand(fid_exp.clone()), cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(tg_icon_rgba(IconName::FolderAll, 14.0, text_mut))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(text_pri)
                                .child(folder.name.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(text_mut)
                                .child(format!("{}", in_folder.len())),
                        )
                        .child(tg_icon_rgba(
                            if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            11.0,
                            text_mut,
                        )),
                ),
        );
        if expanded {
            for wf in in_folder {
                menu = menu.child(render_switcher_workflow_row(
                    wf,
                    &state.workflow_id,
                    true,
                    is_zh,
                    bg_hover,
                    bg_active,
                    text_pri,
                    text_mut,
                    accent,
                    cx,
                    on_action,
                ));
            }
            menu = menu.child(
                div()
                    .pl(px(22.0))
                    .pr(px(8.0))
                    .py(px(3.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-folder-ren-{fid}")))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(text_mut)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_ren(
                                        this,
                                        WorkflowUiAction::StartRenameFolder(fid_ren.clone()),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "重命名", "Rename")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-folder-del-{fid}")))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(danger)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_del(
                                        this,
                                        WorkflowUiAction::DeleteFolder(fid_del.clone()),
                                        cx,
                                    );
                                }),
                            )
                            .child(tr_str(lang, "删除文件夹", "Delete folder")),
                    ),
            );
        }
    }

    // Root workflows (unassigned to a folder)
    for wf in state.library.iter().filter(|w| folder_of(&w.id).is_none()) {
        menu = menu.child(render_switcher_workflow_row(
            wf,
            &state.workflow_id,
            false,
            is_zh,
            bg_hover,
            bg_active,
            text_pri,
            text_mut,
            accent,
            cx,
            on_action,
        ));
    }

    // Create + Import
    let a_new = on_action.clone();
    let a_imp = on_action.clone();
    menu = menu
        .child(
            div()
                .id("wfn-sw-new")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(accent)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_new(this, WorkflowUiAction::CreateNewWorkflow, cx);
                    }),
                )
                .child("+")
                .child(tr_str(lang, "新建工作流", "New workflow")),
        )
        .child(
            div()
                .id("wfn-sw-import")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(12.5))
                .text_color(text_pri)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_imp(this, WorkflowUiAction::OpenImportDialog, cx);
                    }),
                )
                .child(tg_icon_rgba(IconName::WorkflowUpload, 13.0, text_mut))
                .child(tr_str(lang, "导入工作流", "Import workflow")),
        )
        .child(div().h(px(1.0)).mx(px(4.0)).my(px(3.0)).bg(border_hair));

    // Version history collapsible section
    if !state.versions.is_empty() {
        let a_ver_tog = on_action.clone();
        menu = menu.child(
            div()
                .id("wfn-sw-versions-toggle")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .justify_between()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_ver_tog(this, WorkflowUiAction::ToggleVersionsSubmenu, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(tg_icon_rgba(IconName::WorkflowHistory, 13.0, text_mut))
                        .child(tr_str(lang, "版本历史", "Version history")),
                )
                .child(tg_icon_rgba(
                    if state.switcher_versions_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    11.0,
                    text_mut,
                )),
        );
        if state.switcher_versions_open {
            for ver in state.versions.iter().take(8) {
                let vid = ver.id.clone();
                let active_v = state.preview_version_id.as_deref() == Some(vid.as_str());
                let a_pv = on_action.clone();
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("wfn-sw-ver-{vid}")))
                        .cursor_pointer()
                        .pl(px(24.0))
                        .pr(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .when(active_v, |el| el.bg(bg_active))
                        .hover(move |s| s.bg(bg_hover))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.5))
                        .text_color(text_pri)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_pv(this, WorkflowUiAction::PreviewVersion(vid.clone()), cx);
                            }),
                        )
                        .child(format!("r{} ({:?})", ver.revision, ver.kind))
                        .child(div().text_color(text_mut).child(ver.label.clone())),
                );
            }
        }
    }

    // Rename, Move to folder, Pause/Resume, Duplicate, Export, Delete
    let a_ren = on_action.clone();
    let a_mv_tog = on_action.clone();
    let a_pause = on_action.clone();
    let a_dup = on_action.clone();
    let a_exp = on_action.clone();
    let a_del = on_action.clone();

    menu = menu
        .child(
            div()
                .id("wfn-sw-rename")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_size(px(12.5))
                .text_color(text_pri)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_ren(this, WorkflowUiAction::StartRenameWorkflow, cx);
                    }),
                )
                .child(tg_icon_rgba(IconName::Edit, 13.0, text_mut))
                .child(tr_str(lang, "重命名", "Rename")),
        )
        .child(
            div()
                .id("wfn-sw-move-toggle")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .justify_between()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_mv_tog(this, WorkflowUiAction::ToggleMoveSubmenu, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(tg_icon_rgba(IconName::WorkflowFolder, 13.0, text_mut))
                        .child(tr_str(lang, "移动到文件夹", "Move to folder")),
                )
                .child(tg_icon_rgba(
                    if state.switcher_move_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    11.0,
                    text_mut,
                )),
        );

    if state.switcher_move_open {
        let cur_folder = folder_of(&state.workflow_id);
        for folder in &state.folders {
            let fid = folder.id.clone();
            let checked = cur_folder == Some(fid.as_str());
            let a_place = on_action.clone();
            menu = menu.child(
                div()
                    .id(SharedString::from(format!("wfn-sw-mv-{fid}")))
                    .cursor_pointer()
                    .pl(px(24.0))
                    .pr(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .hover(move |s| s.bg(bg_hover))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(12.0))
                    .text_color(text_pri)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_place(
                                this,
                                WorkflowUiAction::MoveWorkflowToFolder(Some(fid.clone())),
                                cx,
                            );
                        }),
                    )
                    .child(folder.name.clone())
                    .when(checked, |el| {
                        el.child(tg_icon_rgba(IconName::SelectCheck, 12.0, accent))
                    }),
            );
        }
        let a_none = on_action.clone();
        let a_newf = on_action.clone();
        menu = menu
            .child(
                div()
                    .id("wfn-sw-mv-none")
                    .cursor_pointer()
                    .pl(px(24.0))
                    .pr(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .hover(move |s| s.bg(bg_hover))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(12.0))
                    .text_color(text_mut)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_none(this, WorkflowUiAction::MoveWorkflowToFolder(None), cx);
                        }),
                    )
                    .child(tr_str(lang, "无文件夹", "No folder"))
                    .when(cur_folder.is_none(), |el| {
                        el.child(tg_icon_rgba(IconName::SelectCheck, 12.0, accent))
                    }),
            )
            .child(
                div()
                    .id("wfn-sw-new-folder")
                    .cursor_pointer()
                    .pl(px(24.0))
                    .pr(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .hover(move |s| s.bg(bg_hover))
                    .text_size(px(12.0))
                    .text_color(accent)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_newf(this, WorkflowUiAction::StartNewFolder, cx);
                        }),
                    )
                    .child(tr_str(lang, "+ 新建文件夹", "+ New folder")),
            );
    }

    let _ = bg_raised;
    menu.child(
        div()
            .id("wfn-sw-pause")
            .cursor_pointer()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .hover(move |s| s.bg(bg_hover))
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(px(12.5))
            .text_color(text_pri)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_pause(this, WorkflowUiAction::TogglePaused, cx);
                }),
            )
            .child(tg_icon_rgba(
                if state.paused { IconName::Play } else { IconName::Pause },
                13.0,
                text_mut,
            ))
            .child(if state.paused {
                tr_str(lang, "恢复", "Resume")
            } else {
                tr_str(lang, "暂停", "Pause")
            }),
    )
    .child(
        div()
            .id("wfn-sw-dup")
            .cursor_pointer()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .hover(move |s| s.bg(bg_hover))
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(px(12.5))
            .text_color(text_pri)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_dup(this, WorkflowUiAction::DuplicateCurrent, cx);
                }),
            )
            .child(tg_icon_rgba(IconName::WorkflowCopyPlus, 13.0, text_mut))
            .child(tr_str(lang, "创建副本", "Duplicate")),
    )
    .child(
        div()
            .id("wfn-sw-export")
            .cursor_pointer()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .hover(move |s| s.bg(bg_hover))
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(px(12.5))
            .text_color(text_pri)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_exp(this, WorkflowUiAction::ExportCurrent, cx);
                }),
            )
            .child(tg_icon_rgba(IconName::WorkflowDownload, 13.0, text_mut))
            .child(tr_str(lang, "导出", "Export")),
    )
    .child(div().h(px(1.0)).mx(px(4.0)).my(px(3.0)).bg(border_hair))
    .child(
        div()
            .id("wfn-sw-delete")
            .cursor_pointer()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .hover(move |s| s.bg(bg_hover))
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(danger)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_del(this, WorkflowUiAction::DeleteCurrentWorkflow, cx);
                }),
            )
            .child(tg_icon_rgba(IconName::DeleteTrash, 13.0, danger))
            .child(tr_str(lang, "删除工作流", "Delete workflow")),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_switcher_workflow_row<V: 'static>(
    wf: &WorkflowSummary,
    current_id: &str,
    indented: bool,
    is_zh: bool,
    bg_hover: Rgba,
    bg_active: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    accent: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let is_cur = wf.id == current_id;
    let wid = wf.id.clone();
    let a_open = on_action.clone();
    let trailing = if wf.paused == Some(true) {
        if is_zh {
            "已暂停".to_string()
        } else {
            "Paused".to_string()
        }
    } else if is_zh {
        format!("{} 个步骤", wf.steps)
    } else {
        format!("{} steps", wf.steps)
    };
    div()
        .id(SharedString::from(format!("wfn-sw-item-{}", wf.id)))
        .cursor_pointer()
        .pl(px(if indented { 22.0 } else { 8.0 }))
        .pr(px(8.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .when(is_cur, |el| el.bg(bg_active))
        .when(!is_cur, |el| el.hover(move |s| s.bg(bg_hover)))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                a_open(this, WorkflowUiAction::SelectWorkflow(wid.clone()), cx);
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(14.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(is_cur, |el| {
                            el.child(tg_icon_rgba(IconName::SelectCheck, 12.0, accent))
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(wf.title.clone()),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(text_mut)
                .child(trailing),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_interactive_node_card<V: 'static>(
    node: &WorkflowNode,
    state: &WorkflowCanvasState,
    hud_step: Option<&WorkflowHudStep>,
    palette: &OpenBotPalette,
    lang: &str,
    now_sec: f64,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
    on_node_down: &Rc<dyn Fn(&mut V, String, bool, f32, f32, &mut Context<V>)>,
) -> Stateful<Div> {
    let is_zh = lang.starts_with("zh");
    let is_dark = palette.scheme == OpenBotColorScheme::Dark;
    let previewing = state.preview_version_id.is_some();
    let (nw, nh) = node_dimensions(node);
    let sx = (node.at.x as f32) * state.zoom + state.pan_x;
    let sy = (node.at.y as f32) * state.zoom + state.pan_y;
    let sw = (nw * state.zoom).max(176.0);
    let sh = (nh * state.zoom).max(92.0);
    let selected = state.selected_node_ids.iter().any(|id| id == &node.id);
    let is_locked = node.locked == Some(true);
    let read_only = previewing || is_locked;
    let is_connecting_target = state
        .connecting_from
        .as_ref()
        .is_some_and(|c| c.from_node_id != node.id && !node.kind.ports().inputs.is_empty());

    let kind_accent = node_kind_accent(node.kind, palette);
    let sel_accent = pal_rgba(palette, "--openbot-accent", 0x007cf7);
    let text_pri = pal_rgba(palette, "--openbot-text-primary", if is_dark { 0xffffff } else { 0x141414 });
    let text_sec = pal_rgba(palette, "--openbot-text-secondary", if is_dark { 0xd4d4d8 } else { 0x3f3f46 });
    let text_mut = pal_rgba(palette, "--openbot-text-muted", if is_dark { 0x8e8e93 } else { 0x71717a });
    let cta_bg = pal_rgba(palette, "--openbot-surface-light", if is_dark { 0xf0f0f0 } else { 0x1c1c1e });
    let cta_fg = pal_rgba(palette, "--openbot-text-on-light", if is_dark { 0x141414 } else { 0xffffff });
    let bg_glass = if is_dark {
        Rgba { r: 0.13, g: 0.13, b: 0.13, a: 0.88 }
    } else {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.88 }
    };
    let bg_hover = pal_rgba(
        palette,
        "--openbot-bg-control-hover",
        if is_dark { 0x2f2f32 } else { 0xececee },
    );
    let border_hair = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.08 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.09 }
    };
    let border_strong = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.14 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.14 }
    };
    let success = pal_rgba(palette, "--openbot-success", 0x31cf76);
    let danger = pal_rgba(palette, "--openbot-danger", 0xfd2f3b);

    let border_col = if selected {
        sel_accent
    } else if is_connecting_target {
        sel_accent
    } else if let Some(step) = hud_step {
        match step.status {
            WorkflowStepStatus::Running | WorkflowStepStatus::Approval | WorkflowStepStatus::Failed => {
                step_status_color(step.status, palette)
            }
            _ => border_hair,
        }
    } else {
        border_hair
    };

    let card_bg = match node.kind {
        WorkflowNodeKind::Note => {
            let tone_hex = node_field_str(node, "tone");
            let base = parse_hex_rgb(
                if tone_hex.is_empty() { "#e5a50a" } else { tone_hex },
                0xe5a50a,
            );
            if is_dark {
                Rgba { r: base.r * 0.22 + 0.10, g: base.g * 0.22 + 0.09, b: base.b * 0.22 + 0.08, a: 0.96 }
            } else {
                Rgba { r: base.r * 0.18 + 0.82, g: base.g * 0.18 + 0.82, b: base.b * 0.18 + 0.82, a: 0.98 }
            }
        }
        WorkflowNodeKind::Shape => {
            let fill_hex = node_field_str(node, "fill");
            let base = parse_hex_rgb(
                if fill_hex.is_empty() { "#3987e5" } else { fill_hex },
                0x3987e5,
            );
            Rgba { a: if is_dark { 0.16 } else { 0.12 }, ..base }
        }
        WorkflowNodeKind::Text => Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 },
        _ => pal_rgba(
            palette,
            "--openbot-bg-surface",
            if is_dark { 0x1c1c1e } else { 0xffffff },
        ),
    };
    let field_bg = if is_dark {
        Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.045 }
    } else {
        Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.035 }
    };
    let ports = node.kind.ports();

    // 1. Floating frosted-glass `.wfn-toolbar` directly above selected node
    let show_toolbar = selected && !previewing && state.selected_node_ids.len() == 1;
    let floating_toolbar = show_toolbar.then(|| {
        let a_run = on_action.clone();
        let a_dup = on_action.clone();
        let a_lock = on_action.clone();
        let a_disc = on_action.clone();
        let a_del = on_action.clone();
        let nid_run = node.id.clone();
        let nid_disc = node.id.clone();
        div()
            .id(SharedString::from(format!("wfn-node-tb-{}", node.id)))
            .absolute()
            .top(px(-38.0))
            .left(px(0.0))
            .right(px(0.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .h(px(30.0))
                    .px(px(4.0))
                    .rounded(px(9.0))
                    .bg(bg_glass)
                    .border_1()
                    .border_color(border_strong)
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(node.kind.is_step() && !is_locked, |bar| {
                        bar.child(
                            div()
                                .id(SharedString::from(format!("wfn-tb-run-{}", node.id)))
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(bg_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_run(
                                            this,
                                            WorkflowUiAction::RunWorkflow {
                                                from_node_id: Some(nid_run.clone()),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(tg_icon_rgba(IconName::Play, 12.0, text_pri)),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-tb-dup-{}", node.id)))
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(bg_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_dup(this, WorkflowUiAction::DuplicateSelected, cx);
                                }),
                            )
                            .child(tg_icon_rgba(IconName::WorkflowCopyPlus, 13.0, text_pri)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-tb-lock-{}", node.id)))
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(bg_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_lock(this, WorkflowUiAction::ToggleLockSelected, cx);
                                }),
                            )
                            .child(tg_icon_rgba(
                                if is_locked { IconName::WorkflowUnlock } else { IconName::Lock },
                                13.0,
                                if is_locked { sel_accent } else { text_pri },
                            )),
                    )
                    .when(node.kind.is_step() && !is_locked, |bar| {
                        bar.child(
                            div()
                                .id(SharedString::from(format!("wfn-tb-disc-{}", node.id)))
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(bg_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_disc(
                                            this,
                                            WorkflowUiAction::DisconnectNodeEdges(nid_disc.clone()),
                                            cx,
                                        );
                                    }),
                                )
                                .child(tg_icon_rgba(IconName::Close, 12.0, text_mut)),
                        )
                    })
                    .when(!is_locked, |bar| {
                        bar.child(div().w(px(1.0)).h(px(14.0)).mx(px(1.0)).bg(border_hair))
                            .child(
                                div()
                                    .id(SharedString::from(format!("wfn-tb-del-{}", node.id)))
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(bg_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            a_del(this, WorkflowUiAction::DeleteSelected, cx);
                                        }),
                                    )
                                    .child(tg_icon_rgba(IconName::DeleteTrash, 13.0, danger)),
                            )
                    }),
            )
    });

    // 2. External OpenBot `.wfn-label` above `.wfn-card` (editable stepName, NO raw node.id!)
    let editing_name = matches!(
        &state.active_text_input,
        WorkflowTextInputTarget::EditStepName { node_id } if node_id == &node.id
    );
    let step_title = display_step_name(node, lang);
    let a_edit_name = on_action.clone();
    let nid_name = node.id.clone();

    let mut external_label = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(4.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .min_w(px(0.0))
                .child(if node.kind == WorkflowNodeKind::Agent {
                    let mut av_props =
                        AgentAvatarProps::new(node.agent_id().unwrap_or(node.id.as_str()))
                            .with_size(16.0);
                    av_props.dark_scheme = is_dark;
                    av_props.reduced_motion = state.reduced_motion;
                    if let Some(step) = hud_step {
                        av_props.mood = match step.status {
                            WorkflowStepStatus::Running => AvatarMood::Working,
                            WorkflowStepStatus::Approval => AvatarMood::Waiting,
                            WorkflowStepStatus::Failed => AvatarMood::Failed,
                            WorkflowStepStatus::Done => AvatarMood::Responded,
                            _ => AvatarMood::Idle,
                        };
                    }
                    render_agent_avatar(&av_props, None, now_sec).into_any_element()
                } else {
                    tg_icon_rgba(node_kind_icon(node.kind), 13.0, kind_accent).into_any_element()
                })
                .child(if editing_name {
                    div()
                        .id(SharedString::from(format!("wfn-label-name-{}", node.id)))
                        .w(px(160.0))
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(crate::components::ui::render_single_line_input_text(
                            crate::components::ui::SingleLineInputProps {
                                text: &state.input_buffer,
                                preedit: None,
                                placeholder: &step_title,
                                focused: true,
                                masked: false,
                                selected_all: false,
                                font_size_px: 12.0,
                                text_color: text_pri,
                                placeholder_color: text_mut,
                                caret_color: sel_accent,
                                preedit_color: text_pri,
                                preedit_underline_color: Rgba { a: 0.72, ..sel_accent },
                                selection_bg: Rgba { a: 0.25, ..sel_accent },
                                anchor_key: crate::components::ui::ImeAnchorKey::OpenBotInput,
                            },
                        ))
                } else {
                    div()
                        .id(SharedString::from(format!("wfn-label-name-{}", node.id)))
                        .truncate()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if selected { text_pri } else { text_sec })
                        .when(!read_only, |el| {
                            el.cursor_text().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    crate::components::ui::notify_caret_activity();
                                    a_edit_name(
                                        this,
                                        WorkflowUiAction::StartEditStepName(nid_name.clone()),
                                        cx,
                                    );
                                }),
                            )
                        })
                        .child(step_title)
                })
                .when(is_locked, |el| {
                    el.child(tg_icon_rgba(IconName::Lock, 11.0, text_mut))
                }),
        );

    if let Some(step) = hud_step {
        let sc = step_status_color(step.status, palette);
        external_label = external_label.child(
            div()
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.5))
                .rounded(px(999.0))
                .bg(Rgba { a: 0.16, ..sc })
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(sc)
                .child(localized_step_status(step.status, lang)),
        );
    }

    // Helper closure for inline-editable text box inside card
    let render_inline_field = |field_key: &'static str,
                               placeholder: &'static str,
                               min_h_px: f32,
                               cx: &mut Context<V>| {
        let is_editing = matches!(
            &state.active_text_input,
            WorkflowTextInputTarget::EditNodeField { node_id, field_key: fk }
                if node_id == &node.id && fk == field_key
        );
        let raw_val = node_field_str(node, field_key);
        let a_start = on_action.clone();
        let a_ok = on_action.clone();
        let nid_f = node.id.clone();
        div()
            .id(SharedString::from(format!("wfn-field-{}-{field_key}", node.id)))
            .w_full()
            .min_h(px(min_h_px))
            .p(px(9.0))
            .rounded(px(10.0))
            .bg(field_bg)
            .border_1()
            .border_color(if is_editing { sel_accent } else { border_hair })
            .flex()
            .flex_col()
            .gap(px(4.0))
            .when(!read_only && !is_editing, |el| {
                el.cursor_text().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        crate::components::ui::notify_caret_activity();
                        a_start(
                            this,
                            WorkflowUiAction::StartEditNodeField {
                                node_id: nid_f.clone(),
                                field_key: field_key.to_string(),
                            },
                            cx,
                        );
                    }),
                )
            })
            .when(is_editing, |el| {
                el.cursor_text()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .child(if is_editing {
                let pre = crate::components::ui::active_shell_ime_preedit_for(
                    crate::components::ui::ImeAnchorKey::OpenBotInput,
                );
                let has_pre = pre.as_deref().is_some_and(|s| !s.is_empty());
                let empty_edit = state.input_buffer.is_empty() && !has_pre;
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .when(empty_edit, |el| {
                        el.child(crate::components::ui::blinking_caret(
                            px(15.0),
                            sel_accent,
                            crate::components::ui::ImeAnchorKey::OpenBotInput,
                            false,
                        ))
                        .child(div().ml(px(2.0)).text_color(text_mut).child(placeholder))
                    })
                    .when(!empty_edit, |el| {
                        el.when(!state.input_buffer.is_empty(), |r| {
                            r.child(div().text_color(text_pri).child(state.input_buffer.clone()))
                        })
                        .when_some(pre.filter(|s| !s.is_empty()), |r, p| {
                            r.child(
                                div()
                                    .border_b_1()
                                    .border_color(Rgba { a: 0.72, ..sel_accent })
                                    .text_color(text_pri)
                                    .child(p),
                            )
                        })
                        .child(crate::components::ui::blinking_caret(
                            px(15.0),
                            sel_accent,
                            crate::components::ui::ImeAnchorKey::OpenBotInput,
                            has_pre,
                        ))
                    })
            } else {
                div()
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(if raw_val.is_empty() {
                        text_mut
                    } else {
                        text_pri
                    })
                    .child(if raw_val.is_empty() {
                        placeholder.to_string()
                    } else {
                        raw_val.to_string()
                    })
            })
            .when(is_editing, |el| {
                el.child(
                    div()
                        .flex()
                        .justify_end()
                        .child(
                            div()
                                .id(SharedString::from(format!("wfn-field-ok-{}-{field_key}", node.id)))
                                .cursor_pointer()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(cta_bg)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cta_fg)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_ok(this, WorkflowUiAction::CommitTextInput, cx);
                                    }),
                                )
                                .child(tr_str(lang, "完成", "Done")),
                        ),
                )
            })
    };

    // Helper for full-width monochrome primary `.wfn-run` action button at card bottom
    let render_card_run_btn = |label: &'static str, cx: &mut Context<V>| {
        let a_run = on_action.clone();
        let nid_r = node.id.clone();
        div()
            .id(SharedString::from(format!("wfn-card-run-{}", node.id)))
            .w_full()
            .h(px(30.0))
            .rounded(px(8.0))
            .bg(if read_only { field_bg } else { cta_bg })
            .when(!read_only, |el| {
                el.cursor_pointer().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_run(
                            this,
                            WorkflowUiAction::RunWorkflow {
                                from_node_id: Some(nid_r.clone()),
                            },
                            cx,
                        );
                    }),
                )
            })
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if read_only { text_mut } else { cta_fg })
            .child(label)
            .child(tg_icon_rgba(
                IconName::Play,
                11.0,
                if read_only { text_mut } else { cta_fg },
            ))
    };

    // 3. Build specialized OpenBot card interior per WorkflowNodeKind
    let mut card_inner = div()
        .w_full()
        .min_h(px((sh - 24.0).max(64.0)))
        .p(px(10.0))
        .rounded(px(match node.kind {
            WorkflowNodeKind::Shape => match node_field_str(node, "shape") {
                "circle" | "pill" => 999.0,
                "rectangle" => 4.0,
                _ => 14.0,
            },
            WorkflowNodeKind::Note => 10.0,
            WorkflowNodeKind::Text => 8.0,
            _ => 16.0,
        }))
        .bg(card_bg)
        .when(node.kind != WorkflowNodeKind::Text || selected, |el| {
            el.border_1().border_color(border_col)
        })
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(8.0));

    let picker_is = |key: &str| {
        state
            .open_node_picker
            .as_ref()
            .is_some_and(|(nid, k)| nid == &node.id && k == key)
    };

    match node.kind {
        WorkflowNodeKind::Trigger => {
            let cur_trig = {
                let raw = node_field_str(node, "trigger");
                if raw.is_empty() { "manual" } else { raw }
            };
            let trig_lbl = TRIGGER_TYPES
                .iter()
                .find(|(k, _, _)| *k == cur_trig)
                .map(|(_, z, e)| if is_zh { *z } else { *e })
                .unwrap_or(cur_trig);
            let a_tog = on_action.clone();
            let nid_t = node.id.clone();

            let mut settings_box = div()
                .rounded(px(10.0))
                .bg(field_bg)
                .border_1()
                .border_color(border_hair)
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!("wfn-trig-pick-{}", node.id)))
                        .px(px(10.0))
                        .py(px(7.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .when(!read_only, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(bg_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_tog(
                                            this,
                                            WorkflowUiAction::ToggleNodePicker {
                                                node_id: nid_t.clone(),
                                                key: "trigger".to_string(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                        })
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(text_mut)
                                .child(tr_str(lang, "触发方式", "Trigger")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_pri)
                                .child(trig_lbl.to_string())
                                .child(tg_icon_rgba(IconName::ChevronDown, 11.0, text_mut)),
                        ),
                );

            if picker_is("trigger") {
                let mut opts = div()
                    .p(px(4.0))
                    .border_t_1()
                    .border_color(border_hair)
                    .flex()
                    .flex_wrap()
                    .gap(px(4.0));
                for &(val, z, e) in &TRIGGER_TYPES {
                    let active = cur_trig == val;
                    let a_set = on_action.clone();
                    let nid_s = node.id.clone();
                    opts = opts.child(
                        div()
                            .id(SharedString::from(format!("wfn-trig-opt-{}-{val}", node.id)))
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(if active { cta_bg } else { card_bg })
                            .text_size(px(11.0))
                            .text_color(if active { cta_fg } else { text_sec })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_set(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_s.clone(),
                                            field_key: "trigger".to_string(),
                                            value: val.to_string(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(if is_zh { z } else { e }),
                    );
                }
                settings_box = settings_box.child(opts);
            }

            if cur_trig == "schedule" {
                let raw_cron = node_field_str(node, "schedule_cron");
                let raw_tz = node_field_str(node, "timezone");
                let cur_tz = if raw_tz.is_empty() {
                    "Asia/Shanghai"
                } else {
                    raw_tz
                };
                let catch_up_enabled = node_field_str(node, "misfire_policy") != "skip";
                let sched_summary = if !raw_cron.is_empty() {
                    format!("{raw_cron} ({cur_tz})")
                } else {
                    format_schedule_summary(node.schedule.as_ref(), lang)
                };
                let next_preview_txt = crate::views::app_shell::workflow_executors::extract_trigger_schedule_spec(node)
                    .and_then(|(spec, _)| {
                        fabushi_harness::preview_next_runs_formatted(
                            &spec,
                            chrono::Utc::now().timestamp_millis(),
                            1,
                        )
                        .ok()
                        .and_then(|v| v.into_iter().next())
                        .map(|p| p.rfc3339)
                    });
                let a_stog = on_action.clone();
                let nid_st = node.id.clone();
                let a_mis = on_action.clone();
                let nid_mis = node.id.clone();
                settings_box = settings_box
                    .child(div().h(px(1.0)).bg(border_hair))
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-sched-pick-{}", node.id)))
                            .px(px(10.0))
                            .py(px(7.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .when(!read_only, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(bg_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            a_stog(
                                                this,
                                                WorkflowUiAction::ToggleNodePicker {
                                                    node_id: nid_st.clone(),
                                                    key: "schedule".to_string(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                            })
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(text_mut)
                                    .child(tr_str(lang, "计划", "Schedule")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(text_pri)
                                    .child(sched_summary),
                            ),
                    );
                if picker_is("schedule") {
                    let presets =
                        fabushi_ui_specs::contracts::workflows::format_workflow_schedule_presets(
                            is_zh,
                        );
                    let mut prow = div()
                        .p(px(5.0))
                        .border_t_1()
                        .border_color(border_hair)
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0));
                    for (idx, (preset, label, _cron_expr)) in presets.into_iter().enumerate() {
                        let a_sc = on_action.clone();
                        let nid_sc = node.id.clone();
                        let cfg = preset.to_schedule_config();
                        prow = prow.child(
                            div()
                                .id(SharedString::from(format!("wfn-sched-p-{}-{idx}", node.id)))
                                .cursor_pointer()
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(card_bg)
                                .hover(move |s| s.bg(bg_hover))
                                .text_size(px(11.0))
                                .text_color(text_sec)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_sc(
                                            this,
                                            WorkflowUiAction::SetTriggerScheduleConfig {
                                                node_id: nid_sc.clone(),
                                                config: cfg.clone(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(label),
                        );
                    }
                    let mut tz_row = div().flex().flex_wrap().gap(px(4.0)).pt(px(4.0));
                    for tz_name in ["Asia/Shanghai", "UTC", "America/New_York", "Asia/Tokyo"] {
                        let active = cur_tz == tz_name;
                        let a_tz = on_action.clone();
                        let nid_tz = node.id.clone();
                        tz_row = tz_row.child(
                            div()
                                .id(SharedString::from(format!(
                                    "wfn-sched-tz-{}-{tz_name}",
                                    node.id
                                )))
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(if active { cta_bg } else { card_bg })
                                .text_size(px(10.5))
                                .text_color(if active { cta_fg } else { text_sec })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_tz(
                                            this,
                                            WorkflowUiAction::SetNodeFieldValue {
                                                node_id: nid_tz.clone(),
                                                field_key: "timezone".to_string(),
                                                value: tz_name.to_string(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(tz_name),
                        );
                    }
                    settings_box = settings_box
                        .child(prow)
                        .child(
                            div()
                                .px(px(6.0))
                                .pb(px(6.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(render_inline_field(
                                    "schedule_cron",
                                    tr_str(
                                        lang,
                                        "自定义 Cron (如 0 9 1 * *)",
                                        "Custom Cron (e.g. 0 9 1 * *)",
                                    ),
                                    26.0,
                                    cx,
                                ))
                                .child(tz_row),
                        );
                }
                settings_box = settings_box
                    .child(div().h(px(1.0)).bg(border_hair))
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-misfire-{}", node.id)))
                            .px(px(10.0))
                            .py(px(5.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .when(!read_only, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(bg_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            a_mis(
                                                this,
                                                WorkflowUiAction::ToggleTriggerMisfireCatchUp {
                                                    node_id: nid_mis.clone(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                            })
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(text_mut)
                                    .child(tr_str(lang, "休眠补跑", "Wake Catch-Up")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(if catch_up_enabled { sel_accent } else { text_mut })
                                    .child(if catch_up_enabled {
                                        tr_str(lang, "唤醒后补跑一次", "Run once on wake")
                                    } else {
                                        tr_str(lang, "跳过错过", "Skip missed")
                                    }),
                            ),
                    );
                if let Some(next_at) = next_preview_txt {
                    settings_box = settings_box.child(
                        div()
                            .px(px(10.0))
                            .pb(px(6.0))
                            .text_size(px(10.5))
                            .text_color(text_mut)
                            .child(if is_zh {
                                format!("下次执行: {next_at}")
                            } else {
                                format!("Next run: {next_at}")
                            }),
                    );
                }
            } else if cur_trig != "manual" {
                let ev = node_field_str(node, "event");
                let ev_txt = if ev.is_empty() {
                    tr_str(lang, "接收事件后自动触发", "Starts automatically on event")
                } else {
                    ev
                };
                settings_box = settings_box
                    .child(div().h(px(1.0)).bg(border_hair))
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(text_mut)
                                    .child(tr_str(lang, "事件", "Event")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(text_pri)
                                    .child(ev_txt.to_string()),
                            ),
                    );
            }

            let run_lbl = if cur_trig == "manual" {
                tr_str(lang, "运行工作流", "Run workflow")
            } else {
                tr_str(lang, "立即运行", "Run now")
            };
            card_inner = card_inner
                .child(settings_box)
                .child(render_card_run_btn(run_lbl, cx));
        }
        WorkflowNodeKind::Agent => {
            let cur_aid = node.agent_id().unwrap_or("");
            let agent_name = state
                .available_agents
                .iter()
                .find(|(id, _)| id == cur_aid)
                .map(|(_, name)| name.clone())
                .unwrap_or_else(|| {
                    if cur_aid.is_empty() {
                        tr_str(lang, "选择智能体", "Choose agent").to_string()
                    } else {
                        cur_aid.to_string()
                    }
                });
            let cur_plugin_id = node_plugin_app_id(node).unwrap_or("");
            let cur_plugin_auto_id = node_plugin_automation_id(node).unwrap_or("");
            let cur_plugin_name = state.plugin_display_name(cur_plugin_id);
            let plugin_indigo = rgb(if is_dark { 0xa78bfa } else { 0x6d28d9 });
            let a_atog = on_action.clone();
            let a_ptog = on_action.clone();
            let nid_a = node.id.clone();
            let nid_p = node.id.clone();
            let mut av = AgentAvatarProps::new(if cur_aid.is_empty() { "default" } else { cur_aid })
                .with_size(14.0);
            av.dark_scheme = is_dark;
            av.reduced_motion = state.reduced_motion;

            let pills_row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(5.0))
                .child(
                    div()
                        .id(SharedString::from(format!("wfn-agent-pill-{}", node.id)))
                        .h(px(24.0))
                        .px(px(7.0))
                        .rounded(px(999.0))
                        .bg(field_bg)
                        .border_1()
                        .border_color(border_hair)
                        .when(!read_only, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(bg_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_atog(
                                            this,
                                            WorkflowUiAction::ToggleNodePicker {
                                                node_id: nid_a.clone(),
                                                key: "agent".to_string(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                        })
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(render_agent_avatar(&av, None, now_sec))
                        .child(
                            div()
                                .max_w(px(120.0))
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(text_pri)
                                .child(agent_name),
                        )
                        .child(tg_icon_rgba(IconName::ChevronDown, 10.0, text_mut)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "wfn-agent-plugin-pill-{}",
                            node.id
                        )))
                        .h(px(24.0))
                        .px(px(7.0))
                        .rounded(px(999.0))
                        .bg(if cur_plugin_id.is_empty() {
                            field_bg
                        } else {
                            Rgba { a: 0.16, ..plugin_indigo }
                        })
                        .border_1()
                        .border_color(if cur_plugin_id.is_empty() {
                            border_hair
                        } else {
                            plugin_indigo
                        })
                        .when(!read_only, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(bg_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_ptog(
                                            this,
                                            WorkflowUiAction::ToggleNodePicker {
                                                node_id: nid_p.clone(),
                                                key: "agent_plugin".to_string(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                        })
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(10.5))
                        .font_weight(if cur_plugin_id.is_empty() {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::SEMIBOLD
                        })
                        .text_color(if cur_plugin_id.is_empty() {
                            text_mut
                        } else {
                            plugin_indigo
                        })
                        .child(if cur_plugin_id.is_empty() {
                            tr_str(lang, "🔌 挂载插件", "🔌 Bind Plugin").to_string()
                        } else if cur_plugin_auto_id.is_empty() {
                            format!("🔌 {cur_plugin_name}")
                        } else {
                            format!("🔌 {cur_plugin_name}::{cur_plugin_auto_id}")
                        })
                        .child(tg_icon_rgba(
                            IconName::ChevronDown,
                            10.0,
                            if cur_plugin_id.is_empty() {
                                text_mut
                            } else {
                                plugin_indigo
                            },
                        )),
                )
                .child(
                    div()
                        .h(px(24.0))
                        .px(px(7.0))
                        .rounded(px(999.0))
                        .bg(field_bg)
                        .flex()
                        .items_center()
                        .text_size(px(10.5))
                        .text_color(text_mut)
                        .child(
                            if node_field_str(node, "model").is_empty() {
                                tr_str(lang, "自动模型", "Auto")
                            } else {
                                node_field_str(node, "model")
                            }
                            .to_string(),
                        ),
                );

            card_inner = card_inner
                .child(render_inline_field(
                    "task",
                    tr_str(lang, "输入智能体任务指令…", "Describe what the agent should do…"),
                    64.0,
                    cx,
                ))
                .child(pills_row);

            if !cur_plugin_id.is_empty() {
                card_inner = card_inner.child(
                    div()
                        .text_size(px(10.0))
                        .text_color(plugin_indigo)
                        .child(tr_str(
                            lang,
                            "此节点由该 Bot 负责，协同调用挂载插件执行",
                            "This Bot operates the bound plugin app",
                        )),
                );
            }

            if picker_is("agent") && !state.available_agents.is_empty() {
                let mut opts = div().flex().flex_wrap().gap(px(4.0));
                for (aid, aname) in state.available_agents.iter().take(6) {
                    let active = cur_aid == aid;
                    let a_set = on_action.clone();
                    let nid_s = node.id.clone();
                    let aid_c = aid.clone();
                    opts = opts.child(
                        div()
                            .id(SharedString::from(format!("wfn-apick-{}-{aid}", node.id)))
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(if active { cta_bg } else { field_bg })
                            .text_size(px(11.0))
                            .text_color(if active { cta_fg } else { text_sec })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_set(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_s.clone(),
                                            field_key: "agentId".to_string(),
                                            value: aid_c.clone(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(aname.clone()),
                    );
                }
                card_inner = card_inner.child(opts);
            }

            if picker_is("agent_plugin") {
                let mut opts = div().flex().flex_wrap().gap(px(4.0));
                let a_clr = on_action.clone();
                let nid_clr = node.id.clone();
                opts = opts.child(
                    div()
                        .id(SharedString::from(format!("wfn-aplg-none-{}", node.id)))
                        .cursor_pointer()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(if cur_plugin_id.is_empty() {
                            cta_bg
                        } else {
                            field_bg
                        })
                        .text_size(px(10.5))
                        .text_color(if cur_plugin_id.is_empty() {
                            cta_fg
                        } else {
                            text_sec
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_clr(
                                    this,
                                    WorkflowUiAction::SetNodePlugin {
                                        node_id: nid_clr.clone(),
                                        app_id: None,
                                        automation_id: None,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, "不挂载插件", "No plugin")),
                );
                if state.available_plugins.is_empty() {
                    opts = opts.child(
                        div()
                            .px(px(6.0))
                            .py(px(3.0))
                            .text_size(px(10.5))
                            .text_color(text_mut)
                            .child(tr_str(
                                lang,
                                "暂无已安装 .zip 插件",
                                "No installed .zip plugins yet",
                            )),
                    );
                } else {
                    for plug in state.available_plugins.iter().take(8) {
                        let active = cur_plugin_id == plug.app_id;
                        let a_set = on_action.clone();
                        let nid_s = node.id.clone();
                        let pid = plug.app_id.clone();
                        let first_auto = plug.automation_ids.first().cloned();
                        opts = opts.child(
                            div()
                                .id(SharedString::from(format!(
                                    "wfn-aplg-{}-{}",
                                    node.id, plug.app_id
                                )))
                                .cursor_pointer()
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(if active { cta_bg } else { field_bg })
                                .text_size(px(10.5))
                                .text_color(if active { cta_fg } else { text_sec })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_set(
                                            this,
                                            WorkflowUiAction::SetNodePlugin {
                                                node_id: nid_s.clone(),
                                                app_id: Some(pid.clone()),
                                                automation_id: first_auto.clone(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(format!("🔌 {}", plug.name)),
                        );
                    }
                }
                card_inner = card_inner.child(opts);

                // Optional automation_id selector for the currently bound plugin
                if let Some(bound_plug) = state
                    .available_plugins
                    .iter()
                    .find(|p| p.app_id == cur_plugin_id)
                {
                    if bound_plug.automation_ids.len() > 1 {
                        let mut auto_row = div().flex().flex_wrap().gap(px(4.0));
                        for aid in &bound_plug.automation_ids {
                            let active = cur_plugin_auto_id == aid;
                            let a_set = on_action.clone();
                            let nid_s = node.id.clone();
                            let pid = bound_plug.app_id.clone();
                            let aid_c = aid.clone();
                            auto_row = auto_row.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "wfn-aplg-auto-{}-{aid}",
                                        node.id
                                    )))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(if active { plugin_indigo } else { field_bg })
                                    .text_size(px(10.0))
                                    .text_color(if active { cta_fg } else { text_sec })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            a_set(
                                                this,
                                                WorkflowUiAction::SetNodePlugin {
                                                    node_id: nid_s.clone(),
                                                    app_id: Some(pid.clone()),
                                                    automation_id: Some(aid_c.clone()),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(aid.clone()),
                            );
                        }
                        card_inner = card_inner.child(auto_row);
                    }
                }
            }

            card_inner = card_inner.child(render_card_run_btn(
                tr_str(lang, "运行步骤", "Run step"),
                cx,
            ));
        }
        WorkflowNodeKind::Llm => {
            let cur_model = node_field_str(node, "model");
            let cur_effort = node_field_str(node, "effort");
            let a_mtog = on_action.clone();
            let nid_m = node.id.clone();
            card_inner = card_inner
                .child(render_inline_field(
                    "prompt",
                    tr_str(lang, "输入大模型提示词…", "Write instructions for the model…"),
                    64.0,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("wfn-llm-model-{}", node.id)))
                                .h(px(24.0))
                                .px(px(8.0))
                                .rounded(px(999.0))
                                .bg(field_bg)
                                .border_1()
                                .border_color(border_hair)
                                .when(!read_only, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(bg_hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                a_mtog(
                                                    this,
                                                    WorkflowUiAction::ToggleNodePicker {
                                                        node_id: nid_m.clone(),
                                                        key: "model".to_string(),
                                                    },
                                                    cx,
                                                );
                                            }),
                                        )
                                })
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(11.0))
                                .text_color(text_pri)
                                .child(if cur_model.is_empty() {
                                    tr_str(lang, "自动模型", "Auto model").to_string()
                                } else {
                                    cur_model.to_string()
                                })
                                .child(tg_icon_rgba(IconName::ChevronDown, 10.0, text_mut)),
                        )
                        .when(!cur_effort.is_empty(), |el| {
                            el.child(
                                div()
                                    .h(px(24.0))
                                    .px(px(7.0))
                                    .rounded(px(999.0))
                                    .bg(field_bg)
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.5))
                                    .text_color(text_mut)
                                    .child(cur_effort.to_string()),
                            )
                        }),
                );

            if picker_is("model") {
                let mut opts = div().flex().flex_wrap().gap(px(4.0));
                for model_id in ["gpt-5.4", "claude-sonnet-4-6", "gemini-2.5-pro", "deepseek-r1"] {
                    let active = cur_model == model_id;
                    let a_set = on_action.clone();
                    let nid_s = node.id.clone();
                    opts = opts.child(
                        div()
                            .id(SharedString::from(format!("wfn-mopt-{}-{model_id}", node.id)))
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(if active { cta_bg } else { field_bg })
                            .text_size(px(11.0))
                            .text_color(if active { cta_fg } else { text_sec })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_set(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_s.clone(),
                                            field_key: "model".to_string(),
                                            value: model_id.to_string(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(model_id),
                    );
                }
                card_inner = card_inner.child(opts);
            }

            card_inner = card_inner.child(render_card_run_btn(tr_str(lang, "运行", "Run"), cx));
        }
        WorkflowNodeKind::Run => {
            let cur_mode = {
                let raw = node_field_str(node, "runMode");
                let raw = if raw.is_empty() {
                    node_field_str(node, "run_mode")
                } else {
                    raw
                };
                if !raw.is_empty() {
                    raw
                } else if node_plugin_app_id(node).is_some() {
                    "plugin_app"
                } else if !node_field_str(node, "computer_app_json").is_empty()
                    || !node_field_str(node, "computer_app").is_empty()
                    || !node_field_str(node, "computer_steps_json").is_empty()
                    || !node_field_str(node, "computer_steps").is_empty()
                    || !node_field_str(node, "computer_target_app").is_empty()
                {
                    "computer_script"
                } else if !node_field_str(node, "browser_url").is_empty()
                    || !node_field_str(node, "browser_steps_json").is_empty()
                {
                    "browser_script"
                } else if !node_field_str(node, "inline_script").is_empty()
                    || !node_field_str(node, "script_program").is_empty()
                {
                    "shell_script"
                } else if !node_field_str(node, "http_url").is_empty() {
                    "http_fetch"
                } else if !node_field_str(node, "tool_name").is_empty() {
                    "tool_call"
                } else {
                    "shell_script"
                }
            };
            let cur_target = {
                let raw = node_field_str(node, "target");
                if raw.is_empty() { "auto" } else { raw }
            };
            let mut mode_row = div().flex().flex_wrap().gap(px(4.0));
            for (mid, zh_lbl, en_lbl) in [
                ("plugin_app", "🔌 插件应用", "🔌 Plugin"),
                ("computer_script", "电脑/软件", "Computer"),
                ("browser_script", "浏览器脚本", "Browser"),
                ("shell_script", "纯脚本", "Script"),
                ("http_fetch", "HTTP", "HTTP"),
                ("tool_call", "工具调用", "Tool"),
            ] {
                let active = cur_mode == mid;
                let a_mode = on_action.clone();
                let nid_m = node.id.clone();
                mode_row = mode_row.child(
                    div()
                        .id(SharedString::from(format!("wfn-run-mode-{}-{mid}", node.id)))
                        .when(!read_only, |el| {
                            el.cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_mode(
                                        this,
                                        WorkflowUiAction::SetRunNodeMode {
                                            node_id: nid_m.clone(),
                                            run_mode: mid.to_string(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                        })
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(if active { cta_bg } else { field_bg })
                        .border_1()
                        .border_color(if active { cta_bg } else { border_hair })
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active { cta_fg } else { text_sec })
                        .child(if is_zh { zh_lbl } else { en_lbl }),
                );
            }
            card_inner = card_inner.child(mode_row);

            match cur_mode {
                "plugin_app" => {
                    let cur_pid = node_plugin_app_id(node).unwrap_or("");
                    let cur_auto_id = node_plugin_automation_id(node).unwrap_or("");
                    let plugin_name = state.plugin_display_name(cur_pid);
                    let plugin_indigo = rgb(if is_dark { 0xa78bfa } else { 0x6d28d9 });
                    let a_ptog = on_action.clone();
                    let nid_p = node.id.clone();

                    let badge_text = if cur_pid.is_empty() {
                        tr_str(lang, "🔌 插件: 请选择已安装插件", "🔌 Plugin: Select installed plugin")
                            .to_string()
                    } else {
                        if is_zh {
                            format!("🔌 插件: {plugin_name}")
                        } else {
                            format!("🔌 Plugin: {plugin_name}")
                        }
                    };

                    card_inner = card_inner.child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!("wfn-run-plugin-pick-{}", node.id)))
                                    .h(px(26.0))
                                    .px(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(Rgba { a: 0.16, ..plugin_indigo })
                                    .border_1()
                                    .border_color(plugin_indigo)
                                    .when(!read_only, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.bg(bg_hover))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    a_ptog(
                                                        this,
                                                        WorkflowUiAction::ToggleNodePicker {
                                                            node_id: nid_p.clone(),
                                                            key: "plugin_app".to_string(),
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                    })
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(plugin_indigo)
                                    .child(badge_text)
                                    .child(tg_icon_rgba(IconName::ChevronDown, 10.0, plugin_indigo)),
                            )
                            .child(
                                div()
                                    .h(px(22.0))
                                    .px(px(6.5))
                                    .rounded(px(999.0))
                                    .bg(Rgba { a: 0.16, ..kind_accent })
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(kind_accent)
                                    .child("0 Token"),
                            ),
                    );

                    if picker_is("plugin_app") {
                        let mut opts = div().flex().flex_wrap().gap(px(4.0));
                        if state.available_plugins.is_empty() {
                            opts = opts.child(
                                div()
                                    .px(px(7.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(field_bg)
                                    .text_size(px(10.5))
                                    .text_color(text_mut)
                                    .child(tr_str(
                                        lang,
                                        "暂无已安装 .zip 插件（可在「列表与历史」导入 .zip 插件）",
                                        "No installed .zip plugins yet (import .zip in List & History)",
                                    )),
                            );
                        } else {
                            for plug in state.available_plugins.iter().take(10) {
                                let active = cur_pid == plug.app_id;
                                let a_set = on_action.clone();
                                let nid_s = node.id.clone();
                                let pid = plug.app_id.clone();
                                let first_auto = plug.automation_ids.first().cloned();
                                let tag = if plug.has_zero_token_automations {
                                    " · 0 Token"
                                } else if plug.has_ui {
                                    " · UI"
                                } else {
                                    ""
                                };
                                opts = opts.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "wfn-rplg-{}-{}",
                                            node.id, plug.app_id
                                        )))
                                        .cursor_pointer()
                                        .px(px(7.0))
                                        .py(px(3.5))
                                        .rounded(px(6.0))
                                        .bg(if active { cta_bg } else { field_bg })
                                        .border_1()
                                        .border_color(if active { cta_bg } else { border_hair })
                                        .text_size(px(10.5))
                                        .text_color(if active { cta_fg } else { text_sec })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                a_set(
                                                    this,
                                                    WorkflowUiAction::SetNodePlugin {
                                                        node_id: nid_s.clone(),
                                                        app_id: Some(pid.clone()),
                                                        automation_id: first_auto.clone(),
                                                    },
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(format!("🔌 {}{tag}", plug.name)),
                                );
                            }
                        }
                        card_inner = card_inner.child(opts);
                    }

                    // Show automation_id selector chips if the chosen plugin exposes automations
                    if let Some(selected_plug) = state
                        .available_plugins
                        .iter()
                        .find(|p| p.app_id == cur_pid)
                    {
                        if !selected_plug.automation_ids.is_empty() {
                            let mut auto_row = div().flex().items_center().flex_wrap().gap(px(4.0));
                            let a_def = on_action.clone();
                            let nid_def = node.id.clone();
                            let pid_def = selected_plug.app_id.clone();
                            auto_row = auto_row.child(
                                div()
                                    .id(SharedString::from(format!("wfn-rplg-auto-def-{}", node.id)))
                                    .when(!read_only, |el| {
                                        el.cursor_pointer().on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                a_def(
                                                    this,
                                                    WorkflowUiAction::SetNodePlugin {
                                                        node_id: nid_def.clone(),
                                                        app_id: Some(pid_def.clone()),
                                                        automation_id: None,
                                                    },
                                                    cx,
                                                );
                                            }),
                                        )
                                    })
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(if cur_auto_id.is_empty() {
                                        cta_bg
                                    } else {
                                        field_bg
                                    })
                                    .text_size(px(10.0))
                                    .text_color(if cur_auto_id.is_empty() {
                                        cta_fg
                                    } else {
                                        text_sec
                                    })
                                    .child(tr_str(lang, "默认入口", "Default")),
                            );
                            for aid in &selected_plug.automation_ids {
                                let active = cur_auto_id == aid;
                                let a_set = on_action.clone();
                                let nid_s = node.id.clone();
                                let pid = selected_plug.app_id.clone();
                                let aid_c = aid.clone();
                                auto_row = auto_row.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "wfn-rplg-auto-{}-{aid}",
                                            node.id
                                        )))
                                        .when(!read_only, |el| {
                                            el.cursor_pointer().on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    a_set(
                                                        this,
                                                        WorkflowUiAction::SetNodePlugin {
                                                            node_id: nid_s.clone(),
                                                            app_id: Some(pid.clone()),
                                                            automation_id: Some(aid_c.clone()),
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            )
                                        })
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .bg(if active { plugin_indigo } else { field_bg })
                                        .text_size(px(10.0))
                                        .text_color(if active { cta_fg } else { text_sec })
                                        .child(aid.clone()),
                                );
                            }
                            card_inner = card_inner.child(auto_row);
                        }
                    }

                    card_inner = card_inner
                        .child(render_inline_field(
                            "pluginParams",
                            tr_str(
                                lang,
                                "插件输入参数 JSON (如 {\"symbol\":\"AAPL\"}，自动接收上游输出)…",
                                "Plugin params JSON (e.g. {\"symbol\":\"AAPL\"}, receives upstream output)…",
                            ),
                            40.0,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(text_mut)
                                .child(tr_str(
                                    lang,
                                    "调用已安装 .zip 插件 · 0 Token · 支持 exit 0/10/20 协议",
                                    "Invokes installed .zip plugin · 0 Token · exit 0/10/20 protocol",
                                )),
                        );
                }
                "computer_script" => {
                    card_inner = card_inner
                        .child(render_inline_field(
                            "computer_target_app",
                            tr_str(
                                lang,
                                "目标桌面软件名称 (如 Excel / 微信 / Finder)",
                                "Target desktop app (e.g. Excel / Finder / Safari)",
                            ),
                            28.0,
                            cx,
                        ))
                        .child(render_inline_field(
                            "computer_steps",
                            tr_str(
                                lang,
                                "电脑自动化步骤 JSON (0 Token，可由对话蒸馏生成)…",
                                "ComputerStep JSON array (0 Token, distillable from chat)…",
                            ),
                            62.0,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(text_mut)
                                .child(tr_str(
                                    lang,
                                    "CUA 2.0 后台优先 · 0 Token · 严格遵循授权与急停开关",
                                    "CUA 2.0 background-first · 0 Token · honors kill-switch",
                                )),
                        );
                }
                "browser_script" => {
                    card_inner = card_inner
                        .child(render_inline_field(
                            "browser_url",
                            tr_str(
                                lang,
                                "目标网址 (内置浏览器，如 https://etax.chinatax.gov.cn)",
                                "Target URL (built-in browser, e.g. https://...)",
                            ),
                            28.0,
                            cx,
                        ))
                        .child(render_inline_field(
                            "session_namespace",
                            tr_str(
                                lang,
                                "Cookie 持久化命名空间 (如 tax_company_a)",
                                "Persistent cookie namespace (e.g. tax_company_a)",
                            ),
                            26.0,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(text_mut)
                                .child(tr_str(
                                    lang,
                                    "内置浏览器 · 自动检测登录/验证码并暂停人工接管",
                                    "Built-in browser · auto-checkpoint on login/CAPTCHA",
                                )),
                        );
                }
                "shell_script" => {
                    let cur_interp = {
                        let raw = node_field_str(node, "interpreter");
                        if raw.is_empty() { "python3" } else { raw }
                    };
                    let mut interp_row = div().flex().items_center().gap(px(4.0));
                    for interp in ["python3", "node", "sh", "bash"] {
                        let active = cur_interp == interp;
                        let a_in = on_action.clone();
                        let nid_in = node.id.clone();
                        interp_row = interp_row.child(
                            div()
                                .id(SharedString::from(format!(
                                    "wfn-run-interp-{}-{interp}",
                                    node.id
                                )))
                                .when(!read_only, |el| {
                                    el.cursor_pointer().on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            a_in(
                                                this,
                                                WorkflowUiAction::SetNodeFieldValue {
                                                    node_id: nid_in.clone(),
                                                    field_key: "interpreter".to_string(),
                                                    value: interp.to_string(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                })
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(if active { cta_bg } else { field_bg })
                                .text_size(px(10.0))
                                .text_color(if active { cta_fg } else { text_sec })
                                .child(interp),
                        );
                    }
                    card_inner = card_inner
                        .child(interp_row)
                        .child(render_inline_field(
                            "inline_script",
                            tr_str(
                                lang,
                                "内部纯脚本代码 (0 Token，托管于 ~/.fabushi/workflows/)…",
                                "Inline script (0 Token, managed inside ~/.fabushi/workflows/)…",
                            ),
                            62.0,
                            cx,
                        ));
                }
                "http_fetch" => {
                    let cur_method = {
                        let raw = node_field_str(node, "http_method");
                        if raw.is_empty() { "GET" } else { raw }
                    };
                    let mut method_row = div().flex().items_center().gap(px(4.0));
                    for m in ["GET", "POST", "PUT"] {
                        let active = cur_method.eq_ignore_ascii_case(m);
                        let a_m = on_action.clone();
                        let nid_m = node.id.clone();
                        method_row = method_row.child(
                            div()
                                .id(SharedString::from(format!("wfn-run-http-{}-{m}", node.id)))
                                .when(!read_only, |el| {
                                    el.cursor_pointer().on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            a_m(
                                                this,
                                                WorkflowUiAction::SetNodeFieldValue {
                                                    node_id: nid_m.clone(),
                                                    field_key: "http_method".to_string(),
                                                    value: m.to_string(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                })
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(if active { cta_bg } else { field_bg })
                                .text_size(px(10.0))
                                .text_color(if active { cta_fg } else { text_sec })
                                .child(m),
                        );
                    }
                    card_inner = card_inner
                        .child(method_row)
                        .child(render_inline_field(
                            "http_url",
                            tr_str(
                                lang,
                                "安全 HTTP URL (SSRF 校验)…",
                                "Safe HTTP URL (SSRF-hardened)…",
                            ),
                            34.0,
                            cx,
                        ));
                }
                _ => {
                    card_inner = card_inner
                        .child(render_inline_field(
                            "tool_name",
                            tr_str(lang, "工具名 (MCP / 内部工具)…", "Tool name (MCP / harness)…"),
                            28.0,
                            cx,
                        ))
                        .child(render_inline_field(
                            "op",
                            tr_str(
                                lang,
                                "参数 JSON 或指令…",
                                "Arguments JSON or operation…",
                            ),
                            42.0,
                            cx,
                        ));
                }
            }

            let a_ttog = on_action.clone();
            let nid_t = node.id.clone();
            card_inner = card_inner.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .h(px(22.0))
                            .px(px(7.0))
                            .rounded(px(999.0))
                            .bg(Rgba { a: 0.16, ..kind_accent })
                            .flex()
                            .items_center()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(kind_accent)
                            .child("0-Token"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-run-target-{}", node.id)))
                            .h(px(22.0))
                            .px(px(8.0))
                            .rounded(px(999.0))
                            .bg(field_bg)
                            .border_1()
                            .border_color(border_hair)
                            .when(!read_only, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(bg_hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            a_ttog(
                                                this,
                                                WorkflowUiAction::ToggleNodePicker {
                                                    node_id: nid_t.clone(),
                                                    key: "target".to_string(),
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                            })
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.0))
                            .text_color(text_pri)
                            .child(cur_target.to_string())
                            .child(tg_icon_rgba(IconName::ChevronDown, 10.0, text_mut)),
                    ),
            );
            if picker_is("target") {
                let mut opts = div().flex().flex_wrap().gap(px(4.0));
                for target_id in ["auto", "desktop", "remote-daemon", "mobile-web-view", "http-only"] {
                    let active = cur_target == target_id;
                    let a_set = on_action.clone();
                    let nid_s = node.id.clone();
                    opts = opts.child(
                        div()
                            .id(SharedString::from(format!("wfn-topt-{}-{target_id}", node.id)))
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(if active { cta_bg } else { field_bg })
                            .text_size(px(11.0))
                            .text_color(if active { cta_fg } else { text_sec })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_set(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_s.clone(),
                                            field_key: "target".to_string(),
                                            value: target_id.to_string(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(target_id),
                    );
                }
                card_inner = card_inner.child(opts);
            }
            card_inner = card_inner.child(render_card_run_btn(tr_str(lang, "运行", "Run"), cx));
        }
        WorkflowNodeKind::Prompt => {
            card_inner = card_inner.child(render_inline_field(
                "text",
                tr_str(lang, "输入提示词文本…", "Write prompt text…"),
                78.0,
                cx,
            ));
        }
        WorkflowNodeKind::Condition => {
            let taken = hud_step.and_then(|s| s.branch);
            let branch_row = |br: WorkflowBranch, label: &'static str, col: Rgba, cx: &mut Context<V>| {
                let a_start = on_action.clone();
                let nid_b = node.id.clone();
                let is_taken = taken == Some(br);
                div()
                    .relative()
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .bg(if is_taken { Rgba { a: 0.14, ..col } } else { field_bg })
                    .border_1()
                    .border_color(if is_taken { col } else { border_hair })
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_taken { col } else { text_pri })
                            .child(label)
                            .when(is_taken, |el| {
                                el.child(tg_icon_rgba(IconName::SelectCheck, 11.0, col))
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("wfn-out-{}-{}", node.id, br.as_str())))
                            .cursor_pointer()
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded_full()
                            .bg(card_bg)
                            .border_1()
                            .border_color(col)
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_start(
                                        this,
                                        WorkflowUiAction::StartConnectFrom {
                                            node_id: nid_b.clone(),
                                            port_type: WorkflowPortType::Text,
                                            branch: Some(br),
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(col)),
                    )
            };

            card_inner = card_inner
                .child(render_inline_field(
                    "rule",
                    tr_str(lang, "输入判断条件（是 / 否）…", "Write yes/no condition rule…"),
                    52.0,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(branch_row(
                            WorkflowBranch::Yes,
                            tr_str(lang, "是", "Yes"),
                            success,
                            cx,
                        ))
                        .child(branch_row(
                            WorkflowBranch::No,
                            tr_str(lang, "否", "No"),
                            danger,
                            cx,
                        )),
                )
                .child(render_card_run_btn(tr_str(lang, "运行", "Run"), cx));
        }
        WorkflowNodeKind::Approval => {
            let approval_pair = state
                .pending_approval
                .as_ref()
                .filter(|(_, nid)| nid == &node.id)
                .cloned();
            card_inner = card_inner.child(render_inline_field(
                "question",
                tr_str(lang, "输入需要人工确认的问题…", "What should the reviewer approve?"),
                56.0,
                cx,
            ));
            if let Some((run_id, appr_nid)) = approval_pair {
                let a_ok = on_action.clone();
                let a_no = on_action.clone();
                let r1 = run_id.clone();
                let n1 = appr_nid.clone();
                card_inner = card_inner.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("wfn-node-approve-{}", node.id)))
                                .cursor_pointer()
                                .flex_1()
                                .h(px(30.0))
                                .rounded(px(8.0))
                                .bg(cta_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cta_fg)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_ok(
                                            this,
                                            WorkflowUiAction::DecideApproval {
                                                run_id: r1.clone(),
                                                node_id: n1.clone(),
                                                approve: true,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "批准", "Approve")),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("wfn-node-reject-{}", node.id)))
                                .cursor_pointer()
                                .flex_1()
                                .h(px(30.0))
                                .rounded(px(8.0))
                                .bg(field_bg)
                                .border_1()
                                .border_color(danger)
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(danger)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_no(
                                            this,
                                            WorkflowUiAction::DecideApproval {
                                                run_id: run_id.clone(),
                                                node_id: appr_nid.clone(),
                                                approve: false,
                                            },
                                            cx,
                                        );
                                    }),
                                )
                                .child(tr_str(lang, "拒绝", "Reject")),
                        ),
                );
            }
        }
        WorkflowNodeKind::Output => {
            let cur_target = {
                let raw = node_field_str(node, "target");
                if raw.is_empty() { "notify" } else { raw }
            };
            let target_lbl = OUTPUT_TARGETS
                .iter()
                .find(|(k, _, _)| *k == cur_target)
                .map(|(_, z, e)| if is_zh { *z } else { *e })
                .unwrap_or(cur_target);
            let a_otog = on_action.clone();
            let nid_o = node.id.clone();

            let mut target_box = div()
                .rounded(px(10.0))
                .bg(field_bg)
                .border_1()
                .border_color(border_hair)
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!("wfn-out-pick-{}", node.id)))
                        .px(px(10.0))
                        .py(px(7.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .when(!read_only, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(bg_hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_otog(
                                            this,
                                            WorkflowUiAction::ToggleNodePicker {
                                                node_id: nid_o.clone(),
                                                key: "target".to_string(),
                                            },
                                            cx,
                                        );
                                    }),
                                )
                        })
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(text_mut)
                                .child(tr_str(lang, "发送到", "Deliver to")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_pri)
                                .child(target_lbl.to_string())
                                .child(tg_icon_rgba(IconName::ChevronDown, 11.0, text_mut)),
                        ),
                );
            if picker_is("target") {
                let mut opts = div()
                    .p(px(4.0))
                    .border_t_1()
                    .border_color(border_hair)
                    .flex()
                    .flex_wrap()
                    .gap(px(4.0));
                for &(val, z, e) in &OUTPUT_TARGETS {
                    let active = cur_target == val;
                    let a_set = on_action.clone();
                    let nid_s = node.id.clone();
                    opts = opts.child(
                        div()
                            .id(SharedString::from(format!("wfn-oopt-{}-{val}", node.id)))
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(if active { cta_bg } else { card_bg })
                            .text_size(px(11.0))
                            .text_color(if active { cta_fg } else { text_sec })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_set(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_s.clone(),
                                            field_key: "target".to_string(),
                                            value: val.to_string(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(if is_zh { z } else { e }),
                    );
                }
                target_box = target_box.child(opts);
            }

            let out_field = if !node_field_str(node, "title").is_empty() && node_field_str(node, "message").is_empty() {
                "title"
            } else {
                "message"
            };
            card_inner = card_inner
                .child(target_box)
                .child(render_inline_field(
                    out_field,
                    tr_str(lang, "输出标题或消息内容…", "Title or message to send…"),
                    44.0,
                    cx,
                ))
                .child(render_card_run_btn(tr_str(lang, "运行", "Run"), cx));
        }
        WorkflowNodeKind::Image => {
            let media = {
                let raw = node_field_str(node, "media");
                if raw.is_empty() { "image" } else { raw }
            };
            let aspect = {
                let raw = node_field_str(node, "aspect");
                if raw.is_empty() { "1:1" } else { raw }
            };
            let a_med = on_action.clone();
            let nid_m = node.id.clone();
            let next_media = if media == "video" { "image" } else { "video" };

            let mut aspect_row = div().flex().items_center().gap(px(4.0)).child(
                div()
                    .id(SharedString::from(format!("wfn-img-med-{}", node.id)))
                    .h(px(22.0))
                    .px(px(7.0))
                    .rounded(px(999.0))
                    .bg(field_bg)
                    .when(!read_only, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(bg_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_med(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_m.clone(),
                                            field_key: "media".to_string(),
                                            value: next_media.to_string(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                    })
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(10.5))
                    .text_color(text_pri)
                    .child(tg_icon_rgba(
                        if media == "video" {
                            IconName::WorkflowFilm
                        } else {
                            IconName::WorkflowImage
                        },
                        11.0,
                        kind_accent,
                    ))
                    .child(if media == "video" {
                        tr_str(lang, "视频", "Video")
                    } else {
                        tr_str(lang, "图片", "Image")
                    }),
            );
            for ratio in ["1:1", "16:9", "9:16"] {
                let active = aspect == ratio;
                let a_ar = on_action.clone();
                let nid_ar = node.id.clone();
                aspect_row = aspect_row.child(
                    div()
                        .id(SharedString::from(format!("wfn-img-ar-{}-{ratio}", node.id)))
                        .h(px(22.0))
                        .px(px(6.0))
                        .rounded(px(6.0))
                        .bg(if active { cta_bg } else { field_bg })
                        .when(!read_only, |el| {
                            el.cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_ar(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_ar.clone(),
                                            field_key: "aspect".to_string(),
                                            value: ratio.to_string(),
                                        },
                                        cx,
                                    );
                                }),
                            )
                        })
                        .flex()
                        .items_center()
                        .text_size(px(10.5))
                        .text_color(if active { cta_fg } else { text_mut })
                        .child(ratio),
                );
            }

            card_inner = card_inner
                .child(
                    div()
                        .w_full()
                        .h(px(64.0))
                        .rounded(px(9.0))
                        .bg(Rgba { r: 0.05, g: 0.05, b: 0.06, a: 0.72 })
                        .border_1()
                        .border_color(border_hair)
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .child(tg_icon_rgba(
                            if media == "video" {
                                IconName::WorkflowFilm
                            } else {
                                IconName::WorkflowImage
                            },
                            18.0,
                            Rgba { a: 0.7, ..kind_accent },
                        ))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(text_mut)
                                .child(aspect.to_string()),
                        ),
                )
                .child(aspect_row)
                .child(render_inline_field(
                    "prompt",
                    tr_str(lang, "描述要生成的画面…", "Describe the image or video…"),
                    46.0,
                    cx,
                ))
                .child(render_card_run_btn(tr_str(lang, "生成", "Generate"), cx));
        }
        WorkflowNodeKind::Asset => {
            card_inner = card_inner.child(render_inline_field(
                "fileId",
                tr_str(lang, "输入素材路径或文件 ID…", "File path or asset ID…"),
                52.0,
                cx,
            ));
        }
        WorkflowNodeKind::Note => {
            card_inner = card_inner.child(render_inline_field(
                "text",
                tr_str(lang, "写下便签内容…", "Write a sticky note…"),
                96.0,
                cx,
            ));
            if selected && !read_only {
                let mut tones = div().flex().items_center().gap(px(5.0));
                for hex in NOTE_TONES {
                    let a_t = on_action.clone();
                    let nid_n = node.id.clone();
                    let hs = hex.to_string();
                    tones = tones.child(
                        div()
                            .id(SharedString::from(format!("wfn-ntone-{}-{hex}", node.id)))
                            .cursor_pointer()
                            .w(px(14.0))
                            .h(px(14.0))
                            .rounded_full()
                            .bg(parse_hex_rgb(hex, 0xe5a50a))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    a_t(
                                        this,
                                        WorkflowUiAction::SetNodeFieldValue {
                                            node_id: nid_n.clone(),
                                            field_key: "tone".to_string(),
                                            value: hs.clone(),
                                        },
                                        cx,
                                    );
                                }),
                            ),
                    );
                }
                card_inner = card_inner.child(tones);
            }
        }
        WorkflowNodeKind::Shape => {
            card_inner = card_inner.child(render_inline_field(
                "text",
                tr_str(lang, "输入区块标签…", "Shape label…"),
                68.0,
                cx,
            ));
        }
        WorkflowNodeKind::Text => {
            card_inner = card_inner.child(render_inline_field(
                "text",
                tr_str(lang, "画布标题文本…", "Canvas text…"),
                36.0,
                cx,
            ));
        }
    }

    // Inline `ResultField` preview when a step has output
    if let Some(step) = hud_step {
        if let Some(ref preview) = step.output_preview {
            if !preview.trim().is_empty() {
                let clipped: String = if preview.chars().count() > 96 {
                    format!("{}…", preview.chars().take(95).collect::<String>())
                } else {
                    preview.clone()
                };
                let sc = step_status_color(step.status, palette);
                card_inner = card_inner.child(
                    div()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(Rgba { a: 0.10, ..sc })
                        .border_1()
                        .border_color(Rgba { a: 0.24, ..sc })
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(text_sec)
                        .child(clipped),
                );
            }
        }
    }

    // 4. External circular `.wfn-ports` outside left & right card edges
    let mut card_shell = div().relative().w_full().child(card_inner);

    if !ports.inputs.is_empty() {
        let mut left_col = div()
            .absolute()
            .left(px(-13.0))
            .top(px(0.0))
            .bottom(px(0.0))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(6.0));
        for (pi, &p) in ports.inputs.iter().enumerate() {
            let a_conn = on_action.clone();
            let target_id = node.id.clone();
            let pc = port_color(p, palette);
            left_col = left_col.child(
                div()
                    .id(SharedString::from(format!("wfn-in-{}-{pi}", node.id)))
                    .cursor_pointer()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(if is_connecting_target {
                        Rgba { a: 0.26, ..pc }
                    } else {
                        bg_glass
                    })
                    .border_1()
                    .border_color(if is_connecting_target { pc } else { border_strong })
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_conn(
                                this,
                                WorkflowUiAction::CompleteConnectTo {
                                    target_node_id: target_id.clone(),
                                },
                                cx,
                            );
                        }),
                    )
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(pc)),
            );
        }
        card_shell = card_shell.child(left_col);
    }

    if node.kind != WorkflowNodeKind::Condition && !ports.outputs.is_empty() {
        let mut right_col = div()
            .absolute()
            .right(px(-13.0))
            .top(px(0.0))
            .bottom(px(0.0))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(6.0));
        for (pi, &p) in ports.outputs.iter().enumerate() {
            let a_start = on_action.clone();
            let nid = node.id.clone();
            let pc = port_color(p, palette);
            right_col = right_col.child(
                div()
                    .id(SharedString::from(format!("wfn-out-{}-{pi}", node.id)))
                    .cursor_pointer()
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded_full()
                    .bg(bg_glass)
                    .border_1()
                    .border_color(border_strong)
                    .hover(move |s| s.border_color(pc))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_start(
                                this,
                                WorkflowUiAction::StartConnectFrom {
                                    node_id: nid.clone(),
                                    port_type: p,
                                    branch: None,
                                },
                                cx,
                            );
                        }),
                    )
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(pc)),
            );
        }
        card_shell = card_shell.child(right_col);
    }

    let nd = on_node_down.clone();
    let nid_down = node.id.clone();
    div()
        .id(SharedString::from(format!("wfn-node-{}", node.id)))
        .absolute()
        .left(px(sx))
        .top(px(sy))
        .w(px(sw))
        .cursor_grab()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                nd(
                    this,
                    nid_down.clone(),
                    ev.modifiers.shift,
                    f32::from(ev.position.x),
                    f32::from(ev.position.y),
                    cx,
                );
            }),
        )
        .when_some(floating_toolbar, |el, tb| el.child(tb))
        .child(external_label)
        .child(card_shell)
}

#[allow(clippy::too_many_arguments)]
fn render_bottom_tool_dock<V: 'static>(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    lang: &str,
    bg_glass: Rgba,
    bg_surface: Rgba,
    bg_raised: Rgba,
    bg_hover: Rgba,
    bg_active: Rgba,
    border_hair: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    cta_bg: Rgba,
    cta_fg: Rgba,
    accent: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let mut container = div()
        .id("wfn-bottom-dock-wrap")
        .absolute()
        .bottom(px(14.0))
        .left(px(0.0))
        .right(px(0.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.0));

    // Searchable `WorkflowAddMenu` popover directly above dock with `.wfn-menu-icon` tinted tiles
    if state.add_menu_open {
        let q = state.add_menu_query.trim().to_ascii_lowercase();
        let groups: [(&str, &[(&str, &str, WorkflowNodeKind, Option<&'static str>)]); 3] = [
            (
                tr_str(lang, "输入", "Inputs"),
                &[
                    ("触发器", "Trigger", WorkflowNodeKind::Trigger, None),
                    ("提示词", "Prompt", WorkflowNodeKind::Prompt, None),
                    ("素材", "Asset", WorkflowNodeKind::Asset, None),
                ],
            ),
            (
                tr_str(lang, "步骤", "Steps"),
                &[
                    (
                        "🔌 插件应用",
                        "🔌 Plugin App",
                        WorkflowNodeKind::Run,
                        Some("plugin_app"),
                    ),
                    ("运行块", "Run (0-Token)", WorkflowNodeKind::Run, None),
                    ("大模型", "LLM", WorkflowNodeKind::Llm, None),
                    ("智能体", "Agent", WorkflowNodeKind::Agent, None),
                    ("图片", "Image", WorkflowNodeKind::Image, None),
                    ("视频", "Video", WorkflowNodeKind::Image, Some("video")),
                ],
            ),
            (
                tr_str(lang, "流程", "Flow"),
                &[
                    ("条件判断", "Condition", WorkflowNodeKind::Condition, None),
                    ("人工审批", "Approval", WorkflowNodeKind::Approval, None),
                    ("输出交付", "Output", WorkflowNodeKind::Output, None),
                ],
            ),
        ];
        let is_zh = lang.starts_with("zh");
        let mut pop = div()
            .id("wfn-add-node-popover")
            .w(px(330.0))
            .p(px(10.0))
            .rounded(px(14.0))
            .bg(bg_surface)
            .border_1()
            .border_color(border_strong)
            .flex()
            .flex_col()
            .gap(px(9.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(30.0))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .bg(bg_raised)
                    .border_1()
                    .border_color(if state.active_text_input == WorkflowTextInputTarget::SearchAddMenu {
                        accent
                    } else {
                        border_hair
                    })
                    .cursor_text()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(tg_icon_rgba(IconName::Search, 12.0, accent))
                    .child(crate::components::ui::render_single_line_input_text(
                        crate::components::ui::SingleLineInputProps {
                            text: &state.add_menu_query,
                            preedit: None,
                            placeholder: tr_str(lang, "搜索要添加的节点…", "Search nodes to add…"),
                            focused: true,
                            masked: false,
                            selected_all: false,
                            font_size_px: 12.0,
                            text_color: text_pri,
                            placeholder_color: text_mut,
                            caret_color: accent,
                            preedit_color: text_pri,
                            preedit_underline_color: Rgba { a: 0.72, ..accent },
                            selection_bg: Rgba { a: 0.25, ..accent },
                            anchor_key: crate::components::ui::ImeAnchorKey::OpenBotInput,
                        },
                    )),
            );

        let mut any_match = false;
        for (group_lbl, items) in groups {
            let filtered: Vec<_> = items
                .iter()
                .copied()
                .filter(|&(lz, le, _, _)| {
                    q.is_empty()
                        || lz.to_ascii_lowercase().contains(&q)
                        || le.to_ascii_lowercase().contains(&q)
                })
                .collect();
            if filtered.is_empty() {
                continue;
            }
            any_match = true;
            let mut row = div().flex().flex_wrap().gap(px(6.0));
            for (lbl_z, lbl_e, kind, preset) in filtered {
                let a_add = on_action.clone();
                let icon_col = node_kind_accent(kind, palette);
                let icon_name = if preset == Some("video") {
                    IconName::WorkflowFilm
                } else {
                    node_kind_icon(kind)
                };
                row = row.child(
                    div()
                        .id(SharedString::from(format!(
                            "wfn-add-kind-{:?}-{}",
                            kind,
                            preset.unwrap_or("std")
                        )))
                        .cursor_pointer()
                        .pl(px(5.0))
                        .pr(px(10.0))
                        .py(px(5.0))
                        .rounded(px(9.0))
                        .bg(bg_raised)
                        .border_1()
                        .border_color(border_hair)
                        .hover(move |s| s.bg(bg_hover))
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_pri)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_add(this, WorkflowUiAction::AddNode { kind, preset }, cx);
                            }),
                        )
                        .child(
                            div()
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded(px(6.0))
                                .bg(Rgba { a: 0.18, ..icon_col })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon_rgba(icon_name, 13.0, icon_col)),
                        )
                        .child(if is_zh { lbl_z } else { lbl_e }),
                );
            }
            pop = pop.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_mut)
                            .child(group_lbl),
                    )
                    .child(row),
            );
        }
        if !any_match {
            pop = pop.child(
                div()
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(text_mut)
                    .child(tr_str(lang, "没有匹配的节点类型", "No matching node kinds")),
            );
        }
        container = container.child(pop);
    }

    // Floating sub-toolbars (`wfn-hud-sub`) for Draw / Note / Shape
    match state.sub_tool_panel {
        WorkflowSubToolPanel::Draw => {
            let mut sub = div()
                .id("wfn-subbar-draw")
                .h(px(36.0))
                .px(px(6.0))
                .rounded(px(12.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(3.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for (tool, icon) in [
                (WorkflowInkTool::Pen, IconName::ComposePen),
                (WorkflowInkTool::Highlighter, IconName::WorkflowHighlighter),
                (WorkflowInkTool::Eraser, IconName::WorkflowEraser),
            ] {
                let active = state.active_tool == tool;
                let a_t = on_action.clone();
                sub = sub.child(
                    div()
                        .id(SharedString::from(format!("wfn-draw-{:?}", tool)))
                        .cursor_pointer()
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded(px(7.0))
                        .when(active, |el| el.bg(bg_active))
                        .when(!active, |el| el.hover(move |s| s.bg(bg_hover)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_t(this, WorkflowUiAction::SetTool(tool), cx);
                            }),
                        )
                        .child(tg_icon_rgba(icon, 14.0, if active { text_pri } else { text_mut })),
                );
            }
            sub = sub.child(div().w(px(1.0)).h(px(16.0)).mx(px(2.0)).bg(border_hair));
            for hex in INK_SWATCHES {
                let active = state.ink_color_hex.eq_ignore_ascii_case(hex);
                let a_col = on_action.clone();
                let hex_s = hex.to_string();
                sub = sub.child(
                    div()
                        .id(SharedString::from(format!("wfn-ink-{hex}")))
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if active { text_pri } else { border_hair })
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_col(this, WorkflowUiAction::SetInkColor(hex_s.clone()), cx);
                            }),
                        )
                        .child(
                            div()
                                .w(px(12.0))
                                .h(px(12.0))
                                .rounded_full()
                                .bg(parse_hex_rgb(hex, 0x42a0ff)),
                        ),
                );
            }
            container = container.child(sub);
        }
        WorkflowSubToolPanel::Note => {
            let mut sub = div()
                .id("wfn-subbar-note")
                .h(px(36.0))
                .px(px(8.0))
                .rounded(px(12.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for hex in NOTE_TONES {
                let a_pick = on_action.clone();
                let a_add = on_action.clone();
                let hex_s = hex.to_string();
                sub = sub.child(
                    div()
                        .id(SharedString::from(format!("wfn-note-tone-{hex}")))
                        .cursor_pointer()
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded(px(5.0))
                        .bg(parse_hex_rgb(hex, 0xe5a50a))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_pick(this, WorkflowUiAction::SetNoteTone(hex_s.clone()), cx);
                                a_add(
                                    this,
                                    WorkflowUiAction::AddNode {
                                        kind: WorkflowNodeKind::Note,
                                        preset: None,
                                    },
                                    cx,
                                );
                            }),
                        ),
                );
            }
            container = container.child(sub);
        }
        WorkflowSubToolPanel::Shape => {
            let mut sub = div()
                .id("wfn-subbar-shape")
                .h(px(36.0))
                .px(px(6.0))
                .rounded(px(12.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .flex()
                .items_center()
                .gap(px(3.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for (kind_key, lbl_z, lbl_e) in SHAPE_KINDS {
                let active = state.shape_kind == kind_key;
                let a_set = on_action.clone();
                let a_add = on_action.clone();
                sub = sub.child(
                    div()
                        .id(SharedString::from(format!("wfn-shape-{kind_key}")))
                        .cursor_pointer()
                        .h(px(26.0))
                        .px(px(7.0))
                        .rounded(px(7.0))
                        .when(active, |el| el.bg(bg_active))
                        .when(!active, |el| el.hover(move |s| s.bg(bg_hover)))
                        .flex()
                        .items_center()
                        .text_size(px(11.0))
                        .text_color(if active { text_pri } else { text_mut })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_set(
                                    this,
                                    WorkflowUiAction::SetShapeKind(kind_key.to_string()),
                                    cx,
                                );
                                a_add(
                                    this,
                                    WorkflowUiAction::AddNode {
                                        kind: WorkflowNodeKind::Shape,
                                        preset: None,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(tr_str(lang, lbl_z, lbl_e)),
                );
            }
            sub = sub.child(div().w(px(1.0)).h(px(16.0)).mx(px(2.0)).bg(border_hair));
            for hex in SHAPE_FILLS {
                let active = state.shape_fill_hex.eq_ignore_ascii_case(hex);
                let a_f = on_action.clone();
                let hs = hex.to_string();
                sub = sub.child(
                    div()
                        .id(SharedString::from(format!("wfn-sfill-{hex}")))
                        .cursor_pointer()
                        .w(px(18.0))
                        .h(px(18.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if active { text_pri } else { border_hair })
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_f(this, WorkflowUiAction::SetShapeFill(hs.clone()), cx);
                            }),
                        )
                        .child(
                            div()
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded_full()
                                .bg(parse_hex_rgb(hex, 0x3987e5)),
                        ),
                );
            }
            container = container.child(sub);
        }
        WorkflowSubToolPanel::None => {}
    }

    // Main floating frosted-glass icon tool dock (`wfn-hud-tools`, h: 44px, rounded: 16px)
    let icon_tool_btn = |id: &'static str,
                         icon: IconName,
                         tint: Rgba,
                         active: bool,
                         action: WorkflowUiAction,
                         cx: &mut Context<V>| {
        let cb = on_action.clone();
        div()
            .id(id)
            .cursor_pointer()
            .w(px(32.0))
            .h(px(32.0))
            .rounded(px(9.0))
            .when(active, |el| el.bg(bg_active))
            .when(!active, |el| el.hover(move |s| s.bg(bg_hover)))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    cb(this, action.clone(), cx);
                }),
            )
            .child(tg_icon_rgba(icon, 15.0, tint))
    };

    let select_active = state.active_tool == WorkflowInkTool::Select
        && state.sub_tool_panel == WorkflowSubToolPanel::None;
    let pan_active = state.active_tool == WorkflowInkTool::Pan;
    let draw_active = matches!(
        state.active_tool,
        WorkflowInkTool::Pen | WorkflowInkTool::Highlighter | WorkflowInkTool::Eraser
    ) || state.sub_tool_panel == WorkflowSubToolPanel::Draw;
    let ink_tint = parse_hex_rgb(&state.ink_color_hex, 0x42a0ff);
    let note_tint = parse_hex_rgb(&state.note_tone_hex, 0xe5a50a);
    let shape_tint = parse_hex_rgb(&state.shape_fill_hex, 0x3987e5);
    let a_add_menu = on_action.clone();

    let dock = div()
        .id("wfn-hud-tools")
        .h(px(44.0))
        .px(px(6.0))
        .rounded(px(16.0))
        .bg(bg_glass)
        .border_1()
        .border_color(border_strong)
        .flex()
        .items_center()
        .gap(px(3.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(icon_tool_btn(
            "wfn-tool-select",
            IconName::WorkflowCursor,
            if select_active { text_pri } else { text_mut },
            select_active,
            WorkflowUiAction::SetTool(WorkflowInkTool::Select),
            cx,
        ))
        .child(icon_tool_btn(
            "wfn-tool-pan",
            IconName::WorkflowHand,
            if pan_active { text_pri } else { text_mut },
            pan_active,
            WorkflowUiAction::SetTool(WorkflowInkTool::Pan),
            cx,
        ))
        .child(div().w(px(1.0)).h(px(18.0)).mx(px(2.0)).bg(border_hair))
        .child(icon_tool_btn(
            "wfn-tool-draw",
            IconName::ComposePen,
            ink_tint,
            draw_active,
            WorkflowUiAction::ToggleSubToolPanel(WorkflowSubToolPanel::Draw),
            cx,
        ))
        .child(icon_tool_btn(
            "wfn-tool-note",
            IconName::WorkflowStickyNote,
            note_tint,
            state.sub_tool_panel == WorkflowSubToolPanel::Note,
            WorkflowUiAction::ToggleSubToolPanel(WorkflowSubToolPanel::Note),
            cx,
        ))
        .child(icon_tool_btn(
            "wfn-tool-shape",
            IconName::WorkflowShapes,
            shape_tint,
            state.sub_tool_panel == WorkflowSubToolPanel::Shape,
            WorkflowUiAction::ToggleSubToolPanel(WorkflowSubToolPanel::Shape),
            cx,
        ))
        .child(icon_tool_btn(
            "wfn-tool-text",
            IconName::WorkflowType,
            text_mut,
            false,
            WorkflowUiAction::AddNode {
                kind: WorkflowNodeKind::Text,
                preset: None,
            },
            cx,
        ))
        .child(div().w(px(1.0)).h(px(18.0)).mx(px(2.0)).bg(border_hair))
        .child(icon_tool_btn(
            "wfn-tool-search",
            IconName::Search,
            if state.search_open { text_pri } else { text_mut },
            state.search_open,
            WorkflowUiAction::ToggleSearch,
            cx,
        ))
        .child(
            div()
                .id("wfn-tool-add-node")
                .cursor_pointer()
                .h(px(32.0))
                .px(px(12.0))
                .ml(px(3.0))
                .rounded(px(10.0))
                .bg(cta_bg)
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(cta_fg)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_add_menu(this, WorkflowUiAction::ToggleAddMenu, cx);
                    }),
                )
                .child(tg_icon_rgba(IconName::WorkflowPlus, 13.0, cta_fg))
                .child(tr_str(lang, "添加节点", "Add node")),
        );

    container.child(dock)
}

#[allow(clippy::too_many_arguments)]
fn render_zoom_menu_hud<V: 'static>(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    loop_set: &BTreeSet<String>,
    _lang: &str,
    bg_glass: Rgba,
    bg_hover: Rgba,
    bg_active: Rgba,
    border_hair: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    cta_bg: Rgba,
    cta_fg: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let a_out = on_action.clone();
    let a_tog = on_action.clone();
    let a_in = on_action.clone();
    let a_fit = on_action.clone();
    let a_tidy = on_action.clone();
    let a_mm = on_action.clone();
    let can_tidy = state.graph.nodes.len() > 1 && state.preview_version_id.is_none();

    let mut wrap = div()
        .id("wfn-zoom-hud-wrap")
        .absolute()
        .left(px(14.0))
        .bottom(px(14.0))
        .flex()
        .flex_col()
        .items_start()
        .gap(px(8.0));

    // Clickable `WorkflowMinimap` stacked directly above the bottom-left zoom bar (1:1 OpenBot)
    if state.minimap_visible {
        let mm_state = state.clone();
        let mm_loops = loop_set.clone();
        let mm_palette = palette.clone();
        let vp_bounds = state.viewport_bounds.clone();
        let a_pan = on_action.clone();
        let mm_w = 184.0_f32;
        let mm_h = 114.0_f32;
        wrap = wrap.child(
            div()
                .id("wfn-minimap")
                .w(px(mm_w))
                .h(px(mm_h))
                .rounded(px(12.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let (ox, oy, _, vh) = vp_bounds.get();
                        let mm_origin_x = ox + 14.0;
                        let mm_origin_y = oy + vh - 14.0 - 34.0 - 8.0 - mm_h;
                        let local_x = (f32::from(ev.position.x) - mm_origin_x).clamp(0.0, mm_w);
                        let local_y = (f32::from(ev.position.y) - mm_origin_y).clamp(0.0, mm_h);
                        a_pan(
                            this,
                            WorkflowUiAction::ClickMinimapAt {
                                local_x,
                                local_y,
                                width: mm_w,
                                height: mm_h,
                            },
                            cx,
                        );
                    }),
                )
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _cx| {
                            paint_workflow_minimap(
                                bounds,
                                &mm_state,
                                &mm_loops,
                                &mm_palette,
                                window,
                            );
                        },
                    )
                    .size_full(),
                ),
        );
    }

    if state.zoom_menu_open {
        let mut presets = div().flex().items_center().gap(px(4.0));
        for p in WORKFLOW_ZOOM_PRESETS {
            let cur = (p - state.zoom).abs() < 0.02;
            let a_z = on_action.clone();
            presets = presets.child(
                div()
                    .id(SharedString::from(format!("wfn-zoom-preset-{}", (p * 100.0) as u32)))
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(if cur { cta_bg } else { bg_hover })
                    .text_size(px(11.0))
                    .font_weight(if cur { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if cur { cta_fg } else { text_pri })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_z(this, WorkflowUiAction::ZoomTo(p), cx);
                        }),
                    )
                    .child(format!("{}%", (p * 100.0).round() as u32)),
            );
        }
        wrap = wrap.child(
            div()
                .id("wfn-zoom-presets-pop")
                .p(px(7.0))
                .rounded(px(11.0))
                .bg(bg_glass)
                .border_1()
                .border_color(border_strong)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(presets),
        );
    }

    let bar = div()
        .id("wfn-hud-zoom")
        .h(px(34.0))
        .px(px(4.0))
        .rounded(px(11.0))
        .bg(bg_glass)
        .border_1()
        .border_color(border_strong)
        .flex()
        .items_center()
        .gap(px(2.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("wfn-zoom-out")
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(7.0))
                .when(state.zoom > WORKFLOW_ZOOM_MIN + 0.01, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_out(this, WorkflowUiAction::ZoomOut, cx);
                            }),
                        )
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.0))
                .text_color(text_pri)
                .child("−"),
        )
        .child(
            div()
                .id("wfn-zoom-pct")
                .cursor_pointer()
                .h(px(26.0))
                .px(px(6.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(text_pri)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_tog(this, WorkflowUiAction::ToggleZoomMenu, cx);
                    }),
                )
                .child(format!("{}%", (state.zoom * 100.0).round() as u32)),
        )
        .child(
            div()
                .id("wfn-zoom-in")
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(7.0))
                .when(state.zoom < WORKFLOW_ZOOM_MAX - 0.01, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_in(this, WorkflowUiAction::ZoomIn, cx);
                            }),
                        )
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.0))
                .text_color(text_pri)
                .child("+"),
        )
        .child(div().w(px(1.0)).h(px(16.0)).mx(px(2.0)).bg(border_hair))
        .child(
            div()
                .id("wfn-zoom-fit")
                .cursor_pointer()
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(7.0))
                .hover(move |s| s.bg(bg_hover))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_fit(this, WorkflowUiAction::FitToView, cx);
                    }),
                )
                .child(tg_icon_rgba(IconName::WorkflowScan, 13.0, text_mut)),
        )
        .when(can_tidy, |el| {
            el.child(
                div()
                    .id("wfn-zoom-tidy")
                    .cursor_pointer()
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded(px(7.0))
                    .hover(move |s| s.bg(bg_hover))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_tidy(this, WorkflowUiAction::TidyLayout, cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::WorkflowNetwork, 13.0, text_mut)),
            )
        })
        .child(
            div()
                .id("wfn-zoom-minimap")
                .cursor_pointer()
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(7.0))
                .when(state.minimap_visible, |el| el.bg(bg_active))
                .when(!state.minimap_visible, |el| el.hover(move |s| s.bg(bg_hover)))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        a_mm(this, WorkflowUiAction::ToggleMinimap, cx);
                    }),
                )
                .child(tg_icon_rgba(
                    IconName::WorkflowMap,
                    13.0,
                    if state.minimap_visible { text_pri } else { text_mut },
                )),
        );

    wrap.child(bar)
}

#[allow(clippy::too_many_arguments)]
fn render_workflow_search_popover<V: 'static>(
    state: &WorkflowCanvasState,
    palette: &OpenBotPalette,
    lang: &str,
    bg_glass: Rgba,
    bg_raised: Rgba,
    bg_hover: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    accent: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let q = state.search_query.trim().to_ascii_lowercase();
    let matches: Vec<&WorkflowNode> = state
        .display_graph()
        .nodes
        .iter()
        .filter(|n| {
            q.is_empty()
                || display_step_name(n, lang).to_ascii_lowercase().contains(&q)
                || n.id.to_ascii_lowercase().contains(&q)
                || node_summary_text(n).to_ascii_lowercase().contains(&q)
                || localized_kind_label(n.kind, lang)
                    .to_ascii_lowercase()
                    .contains(&q)
        })
        .take(8)
        .collect();
    let a_close = on_action.clone();

    let mut box_el = div()
        .id("wfn-search-popover")
        .w(px(340.0))
        .p(px(10.0))
        .rounded(px(14.0))
        .bg(bg_glass)
        .border_1()
        .border_color(border_strong)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(bg_raised)
                .border_1()
                .border_color(accent)
                .cursor_text()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(tg_icon_rgba(IconName::Search, 12.0, accent))
                .child(crate::components::ui::render_single_line_input_text(
                    crate::components::ui::SingleLineInputProps {
                        text: &state.search_query,
                        preedit: None,
                        placeholder: tr_str(
                            lang,
                            "搜索步骤、提示词和结果…",
                            "Search steps & prompts…",
                        ),
                        focused: true,
                        masked: false,
                        selected_all: false,
                        font_size_px: 12.5,
                        text_color: text_pri,
                        placeholder_color: text_mut,
                        caret_color: accent,
                        preedit_color: text_pri,
                        preedit_underline_color: Rgba { a: 0.72, ..accent },
                        selection_bg: Rgba { a: 0.25, ..accent },
                        anchor_key: crate::components::ui::ImeAnchorKey::OpenBotInput,
                    },
                ))
                .child(
                    div()
                        .id("wfn-search-close")
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(text_mut)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                a_close(this, WorkflowUiAction::ToggleSearch, cx);
                            }),
                        )
                        .child("×"),
                ),
        );

    if matches.is_empty() {
        box_el = box_el.child(
            div()
                .px(px(6.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .text_color(text_mut)
                .child(tr_str(lang, "没有匹配的步骤", "No matching steps")),
        );
    } else {
        for node in matches {
            let nid = node.id.clone();
            let a_focus = on_action.clone();
            let kind_col = node_kind_accent(node.kind, palette);
            box_el = box_el.child(
                div()
                    .id(SharedString::from(format!("wfn-search-hit-{nid}")))
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .hover(move |s| s.bg(bg_hover))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            a_focus(this, WorkflowUiAction::FocusNode(nid.clone()), cx);
                        }),
                    )
                    .child(
                        div()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(6.0))
                            .bg(Rgba { a: 0.18, ..kind_col })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon_rgba(node_kind_icon(node.kind), 12.0, kind_col)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_pri)
                                    .child(display_step_name(node, lang)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(text_mut)
                                    .child(node_summary_text(node)),
                            ),
                    ),
            );
        }
    }

    // Bottom-center floating directly above the tool dock (1:1 OpenBot `WorkflowSearch.tsx`)
    div()
        .id("wfn-search-popover-wrap")
        .absolute()
        .bottom(px(68.0))
        .left(px(0.0))
        .right(px(0.0))
        .flex()
        .justify_center()
        .child(box_el)
}

#[allow(clippy::too_many_arguments)]
fn render_folder_name_dialog<V: 'static>(
    state: &WorkflowCanvasState,
    lang: &str,
    bg_surface: Rgba,
    bg_raised: Rgba,
    bg_hover: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    cta_bg: Rgba,
    cta_fg: Rgba,
    accent: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let is_rename = matches!(
        state.active_text_input,
        WorkflowTextInputTarget::RenameFolder { .. }
    );
    let a_ok = on_action.clone();
    let a_cancel = on_action.clone();
    div()
        .id("wfn-folder-dialog-backdrop")
        .absolute()
        .inset_0()
        .bg(Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.36,
        })
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w(px(320.0))
                .p(px(16.0))
                .rounded(px(14.0))
                .bg(bg_surface)
                .border_1()
                .border_color(border_strong)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(if is_rename {
                            tr_str(lang, "重命名文件夹", "Rename folder")
                        } else {
                            tr_str(lang, "新建文件夹", "New folder")
                        }),
                )
                .child(
                    div()
                        .cursor_text()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(bg_raised)
                        .border_1()
                        .border_color(accent)
                        .flex()
                        .items_center()
                        .child(crate::components::ui::render_single_line_input_text(
                            crate::components::ui::SingleLineInputProps {
                                text: &state.input_buffer,
                                preedit: None,
                                placeholder: "",
                                focused: true,
                                masked: false,
                                selected_all: false,
                                font_size_px: 13.0,
                                text_color: text_pri,
                                placeholder_color: text_mut,
                                caret_color: accent,
                                preedit_color: text_pri,
                                preedit_underline_color: Rgba { a: 0.72, ..accent },
                                selection_bg: Rgba { a: 0.25, ..accent },
                                anchor_key: crate::components::ui::ImeAnchorKey::OpenBotInput,
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("wfn-folder-dlg-cancel")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .hover(move |s| s.bg(bg_hover))
                                .text_size(px(12.5))
                                .text_color(text_mut)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_cancel(this, WorkflowUiAction::CancelTextInput, cx);
                                    }),
                                )
                                .child(tr_str(lang, "取消", "Cancel")),
                        )
                        .child(
                            div()
                                .id("wfn-folder-dlg-save")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(cta_bg)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cta_fg)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_ok(this, WorkflowUiAction::CommitTextInput, cx);
                                    }),
                                )
                                .child(tr_str(lang, "确定", "Confirm")),
                        ),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_import_workflow_dialog<V: 'static>(
    state: &WorkflowCanvasState,
    lang: &str,
    bg_surface: Rgba,
    bg_raised: Rgba,
    bg_hover: Rgba,
    border_strong: Rgba,
    text_pri: Rgba,
    text_mut: Rgba,
    cta_bg: Rgba,
    cta_fg: Rgba,
    accent: Rgba,
    danger: Rgba,
    cx: &mut Context<V>,
    on_action: &Rc<dyn Fn(&mut V, WorkflowUiAction, &mut Context<V>)>,
) -> Stateful<Div> {
    let a_ok = on_action.clone();
    let a_cancel = on_action.clone();
    div()
        .id("wfn-import-dialog-backdrop")
        .absolute()
        .inset_0()
        .bg(Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.40,
        })
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w(px(440.0))
                .p(px(16.0))
                .rounded(px(14.0))
                .bg(bg_surface)
                .border_1()
                .border_color(border_strong)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_pri)
                        .child(tr_str(
                            lang,
                            "导入工作流 (.fabushi-workflow.json / .openbot-workflow.json)",
                            "Import workflow (.fabushi-workflow.json / .openbot-workflow.json)",
                        )),
                )
                .child({
                    let pre = crate::components::ui::active_shell_ime_preedit_for(
                        crate::components::ui::ImeAnchorKey::OpenBotInput,
                    );
                    let has_pre = pre.as_deref().is_some_and(|s| !s.is_empty());
                    let is_empty = state.input_buffer.is_empty() && !has_pre;
                    div()
                        .id("wfn-import-textarea")
                        .cursor_text()
                        .min_h(px(120.0))
                        .max_h(px(200.0))
                        .overflow_y_scroll()
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(bg_raised)
                        .border_1()
                        .border_color(accent)
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .text_size(px(12.0))
                        .when(is_empty, |el| {
                            el.child(crate::components::ui::blinking_caret(
                                px(15.0),
                                accent,
                                crate::components::ui::ImeAnchorKey::OpenBotInput,
                                false,
                            ))
                            .child(
                                div().ml(px(2.0)).text_color(text_mut).child(tr_str(
                                    lang,
                                    "粘贴 .fabushi-workflow.json（兼容 .openbot-workflow.json）内容后点击导入…",
                                    "Paste .fabushi-workflow.json (or legacy .openbot-workflow.json) contents and click Import…",
                                )),
                            )
                        })
                        .when(!is_empty, |el| {
                            el.when(!state.input_buffer.is_empty(), |r| {
                                r.child(div().text_color(text_pri).child(state.input_buffer.clone()))
                            })
                            .when_some(pre.filter(|s| !s.is_empty()), |r, p| {
                                r.child(
                                    div()
                                        .border_b_1()
                                        .border_color(Rgba { a: 0.72, ..accent })
                                        .text_color(text_pri)
                                        .child(p),
                                )
                            })
                            .child(crate::components::ui::blinking_caret(
                                px(15.0),
                                accent,
                                crate::components::ui::ImeAnchorKey::OpenBotInput,
                                has_pre,
                            ))
                        })
                })
                .when_some(state.import_error.clone(), |el, err| {
                    el.child(div().text_size(px(11.5)).text_color(danger).child(err))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("wfn-import-cancel")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .hover(move |s| s.bg(bg_hover))
                                .text_size(px(12.5))
                                .text_color(text_mut)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_cancel(this, WorkflowUiAction::CloseImportDialog, cx);
                                    }),
                                )
                                .child(tr_str(lang, "取消", "Cancel")),
                        )
                        .child(
                            div()
                                .id("wfn-import-confirm")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(cta_bg)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cta_fg)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        a_ok(this, WorkflowUiAction::ConfirmImportJson, cx);
                                    }),
                                )
                                .child(tr_str(lang, "导入", "Import")),
                        ),
                ),
        )
}

#[cfg(test)]
mod schedule_and_run_mode_tests {
    use super::*;
    use std::sync::Arc;
    use crate::views::app_shell::fabushi_local_harness::FabushiLocalHarness;
    use crate::views::app_shell::workflow_executors::{
        HarnessRoutineStepExecutor, HarnessWorkflowStepExecutor,
    };
    use fabushi_ui_specs::contracts::workflows::{
        WorkflowEdge, WorkflowPoint, WorkflowPortType, WorkflowScheduleConfig,
    };

    #[tokio::test]
    async fn trigger_monthly_cron_schedule_run_node_mode_and_dry_run_hud_work() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let harness = FabushiLocalHarness::open_ephemeral(tmp.path(), tmp.path(), None)
            .expect("open harness");
        let wf_service = harness.workflow_service();
        let handle = tokio::runtime::Handle::current();
        let rt = FabushiBotFusionRuntime::open(&tmp.path().join("fusion"))
            .expect("open fusion runtime")
            .with_workflow_service(Arc::clone(&wf_service))
            .with_workflow_executor(Arc::new(HarnessWorkflowStepExecutor::new(
                Arc::clone(&wf_service),
                handle.clone(),
            )))
            .with_routine_executor(Arc::new(HarnessRoutineStepExecutor::new(
                Arc::clone(&wf_service),
                handle,
            )));

        let mut state = WorkflowCanvasState::default();
        state.has_active_workflow = true;
        state.workflow_id = "wf_tax_ui_1".to_string();
        state.title = "月度税务核对".to_string();
        state.graph = WorkflowGraph {
            nodes: vec![
                WorkflowNode {
                    id: "trig-1".to_string(),
                    kind: WorkflowNodeKind::Trigger,
                    at: WorkflowPoint { x: 40.0, y: 40.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::new(),
                    schedule: None,
                },
                WorkflowNode {
                    id: "run-1".to_string(),
                    kind: WorkflowNodeKind::Run,
                    at: WorkflowPoint { x: 320.0, y: 40.0 },
                    size: None,
                    locked: None,
                    fields: BTreeMap::from([(
                        "inline_script".to_string(),
                        WorkflowFieldValue::Text(
                            "echo studio_dry:$FABUSHI_WORKFLOW_DRY_RUN".to_string(),
                        ),
                    )]),
                    schedule: None,
                },
            ],
            edges: vec![WorkflowEdge {
                id: "edge-1".to_string(),
                from: "trig-1".to_string(),
                to: "run-1".to_string(),
                port_type: WorkflowPortType::Json,
                branch: None,
            }],
            strokes: Vec::new(),
        };

        // 1. Apply Monthly 1st 09:00 Asia/Shanghai schedule config via UI action.
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::SetTriggerScheduleConfig {
                node_id: "trig-1".to_string(),
                config: WorkflowScheduleConfig::monthly_first_shanghai(),
            },
            Some(rt.as_ref()),
            Some(tmp.path()),
            "zh",
        );
        let trig = state
            .graph
            .nodes
            .iter()
            .find(|n| n.id == "trig-1")
            .expect("trig-1");
        assert_eq!(node_field_str(trig, "schedule_cron"), "0 9 1 * *");
        assert_eq!(node_field_str(trig, "timezone"), "Asia/Shanghai");
        assert_eq!(node_field_str(trig, "misfire_policy"), "run_once_on_wake");

        // 2. Toggle misfire catch-up policy cleanly.
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::ToggleTriggerMisfireCatchUp {
                node_id: "trig-1".to_string(),
            },
            Some(rt.as_ref()),
            Some(tmp.path()),
            "zh",
        );
        let trig = state
            .graph
            .nodes
            .iter()
            .find(|n| n.id == "trig-1")
            .expect("trig-1");
        assert_eq!(node_field_str(trig, "misfire_policy"), "skip");

        // 3. Switch Run node mode to shell_script with `sh` interpreter & run DryRunWorkflow.
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::SetRunNodeMode {
                node_id: "run-1".to_string(),
                run_mode: "shell_script".to_string(),
            },
            Some(rt.as_ref()),
            Some(tmp.path()),
            "zh",
        );
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::SetNodeFieldValue {
                node_id: "run-1".to_string(),
                field_key: "interpreter".to_string(),
                value: "sh".to_string(),
            },
            Some(rt.as_ref()),
            Some(tmp.path()),
            "zh",
        );
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::DryRunWorkflow { from_node_id: None },
            Some(rt.as_ref()),
            Some(tmp.path()),
            "zh",
        );

        let hud = state.hud_run.as_ref().expect("hud_run populated");
        assert!(hud.dry_run);
        assert_eq!(hud.runtime, fabushi_harness::FABUSHI_INTERNAL_RUNTIME);
        assert_eq!(hud.llm_tokens_used, 0);
        assert_eq!(hud.status, WorkflowRunStatus::Done);
        let run_step = hud
            .steps
            .iter()
            .find(|s| s.node_id == "run-1")
            .expect("run-1 step trace");
        assert!(
            run_step
                .output_preview
                .as_deref()
                .unwrap_or("")
                .contains("studio_dry:1")
        );
    }

    #[core::prelude::v1::test]
    fn plugin_app_add_node_and_bot_plugin_binding_actions_work() {
        let mut state = WorkflowCanvasState::new("Plugin Orchestration");
        state.available_plugins = vec![
            InstalledPluginPickerItem {
                app_id: "com.fabushi.price-feed".to_string(),
                slug: "price-feed".to_string(),
                name: "Price Feed".to_string(),
                has_ui: false,
                has_zero_token_automations: true,
                automation_ids: vec!["fetch".to_string()],
                ..Default::default()
            },
            InstalledPluginPickerItem {
                app_id: "com.fabushi.tax-bot".to_string(),
                slug: "tax-bot".to_string(),
                name: "Tax Helper".to_string(),
                has_ui: true,
                has_zero_token_automations: true,
                automation_ids: vec!["audit".to_string(), "report".to_string()],
                ..Default::default()
            },
        ];

        // 1. Add a first-class 🔌 插件应用 node from the + Add Node menu.
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::AddNode {
                kind: WorkflowNodeKind::Run,
                preset: Some("plugin_app"),
            },
            None,
            None,
            "zh-CN",
        );
        let plugin_node = state
            .graph
            .nodes
            .iter()
            .find(|n| n.kind == WorkflowNodeKind::Run)
            .expect("plugin Run node added");
        assert_eq!(node_field_str(plugin_node, "runMode"), "plugin_app");
        assert_eq!(node_field_str(plugin_node, "run_mode"), "plugin_app");
        assert_eq!(
            node_field_str(plugin_node, "pluginAppId"),
            "com.fabushi.price-feed"
        );
        assert_eq!(node_field_str(plugin_node, "pluginAutomationId"), "fetch");

        // 2. Add a Bot (Agent) node and bind a plugin to it via SetNodePlugin.
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::AddNode {
                kind: WorkflowNodeKind::Agent,
                preset: None,
            },
            None,
            None,
            "zh-CN",
        );
        let agent_id = state
            .graph
            .nodes
            .iter()
            .find(|n| n.kind == WorkflowNodeKind::Agent)
            .expect("agent node added")
            .id
            .clone();
        apply_workflow_ui_action(
            &mut state,
            WorkflowUiAction::SetNodePlugin {
                node_id: agent_id.clone(),
                app_id: Some("com.fabushi.tax-bot".to_string()),
                automation_id: Some("report".to_string()),
            },
            None,
            None,
            "zh-CN",
        );
        let agent_node = state
            .graph
            .nodes
            .iter()
            .find(|n| n.id == agent_id)
            .expect("agent node");
        assert_eq!(
            node_field_str(agent_node, "pluginAppId"),
            "com.fabushi.tax-bot"
        );
        assert_eq!(node_field_str(agent_node, "pluginAutomationId"), "report");
    }
}
