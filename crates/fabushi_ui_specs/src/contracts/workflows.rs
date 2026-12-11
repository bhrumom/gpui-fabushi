//! Pure-Rust workflow graph contracts.

use super::limits::{INPUT_LIMITS, is_bounded_string, is_identifier, non_null_option};
use super::routines::RoutineSchedule;
pub use super::workflow_ops::{
    LEGACY_WORKFLOW_FILE_FORMAT, WORKFLOW_FILE_EXTENSION, WORKFLOW_FILE_FORMAT,
    WORKFLOW_FILE_VERSION, WORKFLOW_FORMAT, WORKFLOW_MAX_VERSIONS, WorkflowDetail,
    WorkflowLastRunSummary, WorkflowRunStatus, WorkflowStepStatus, WorkflowSummary,
    WorkflowVersionKind, workflow_edge_problem, workflow_graph_has_unknown_key,
    workflow_graph_problem, workflow_graph_problem_at, workflow_loop_edges,
};
pub use super::workflow_runtime::{
    AUTOMATION_PROTOCOL_VERSION, AutomationArtifactSpec, AutomationExitOutcome,
    AutomationScriptInputSpec, AutomationScriptOutputSpec, ENV_FABUSHI_INPUT, ENV_FABUSHI_OUTPUT,
    ENV_FABUSHI_STATE_FILE, EXIT_CODE_NEEDS_HUMAN, EXIT_CODE_NO_OP, EXIT_CODE_SUCCESS,
    MAX_WORKFLOW_INTERVAL_SECS, MIN_WORKFLOW_INTERVAL_SECS, Pep723ScriptMetadataSpec,
    SCRIPT_STATE_KV_KEY, WorkflowDryRunPermissionSummarySpec, WorkflowKvAction,
    WorkflowMisfirePolicy, WorkflowRunNodeConfig, WorkflowRunSummarySpec, WorkflowScheduleConfig,
    WorkflowSchedulePreset, WorkflowStepTraceSpec, contains_external_os_scheduler_reference,
    format_workflow_schedule_presets, parse_pep723_inline_metadata, validate_cron_expression,
    validate_iana_timezone, validate_workflow_schedule,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const WORKFLOW_MAX_COORDINATE: f64 = 1_000_000.0;
pub const WORKFLOW_MAX_SIZE: f64 = 100_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowNodeKind {
    Text,
    Prompt,
    Asset,
    Llm,
    Agent,
    Image,
    Trigger,
    Run,
    Condition,
    Approval,
    Output,
    Note,
    Shape,
}

impl WorkflowNodeKind {
    pub const ALL: [Self; 13] = [
        Self::Text,
        Self::Prompt,
        Self::Asset,
        Self::Llm,
        Self::Agent,
        Self::Image,
        Self::Trigger,
        Self::Run,
        Self::Condition,
        Self::Approval,
        Self::Output,
        Self::Note,
        Self::Shape,
    ];

    pub const ANNOTATIONS: [Self; 3] = [Self::Text, Self::Note, Self::Shape];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Prompt => "prompt",
            Self::Asset => "asset",
            Self::Llm => "llm",
            Self::Agent => "agent",
            Self::Image => "image",
            Self::Trigger => "trigger",
            Self::Run => "run",
            Self::Condition => "condition",
            Self::Approval => "approval",
            Self::Output => "output",
            Self::Note => "note",
            Self::Shape => "shape",
        }
    }

    pub const fn is_step(self) -> bool {
        !matches!(self, Self::Text | Self::Note | Self::Shape)
    }

    /// Returns `true` when this node executes deterministically with zero LLM tokens.
    pub const fn is_zero_token(self) -> bool {
        !matches!(self, Self::Llm | Self::Agent | Self::Image)
    }

    pub const fn ports(self) -> WorkflowNodePorts {
        workflow_ports(self)
    }
}

pub const fn is_workflow_step_kind(kind: WorkflowNodeKind) -> bool {
    kind.is_step()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowPortType {
    Text,
    Json,
    Image,
    File,
}

impl WorkflowPortType {
    pub const ALL: [Self; 4] = [Self::Text, Self::Json, Self::Image, Self::File];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
            Self::Image => "image",
            Self::File => "file",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowBranch {
    Yes,
    No,
}

impl WorkflowBranch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkflowNodePorts {
    pub inputs: &'static [WorkflowPortType],
    pub outputs: &'static [WorkflowPortType],
}

const ALL_PORTS: [WorkflowPortType; 4] = WorkflowPortType::ALL;
const TEXT_JSON_PORTS: [WorkflowPortType; 2] = [WorkflowPortType::Text, WorkflowPortType::Json];
const TEXT_PORTS: [WorkflowPortType; 1] = [WorkflowPortType::Text];
const IMAGE_OUT_PORTS: [WorkflowPortType; 2] = [WorkflowPortType::Image, WorkflowPortType::File];
const EMPTY_PORTS: [WorkflowPortType; 0] = [];

pub const fn workflow_ports(kind: WorkflowNodeKind) -> WorkflowNodePorts {
    match kind {
        WorkflowNodeKind::Trigger => WorkflowNodePorts {
            inputs: &EMPTY_PORTS,
            outputs: &TEXT_JSON_PORTS,
        },
        WorkflowNodeKind::Prompt => WorkflowNodePorts {
            inputs: &EMPTY_PORTS,
            outputs: &TEXT_PORTS,
        },
        WorkflowNodeKind::Asset => WorkflowNodePorts {
            inputs: &EMPTY_PORTS,
            outputs: &ALL_PORTS,
        },
        WorkflowNodeKind::Run => WorkflowNodePorts {
            inputs: &ALL_PORTS,
            outputs: &ALL_PORTS,
        },
        WorkflowNodeKind::Llm | WorkflowNodeKind::Agent => WorkflowNodePorts {
            inputs: &ALL_PORTS,
            outputs: &TEXT_JSON_PORTS,
        },
        WorkflowNodeKind::Image => WorkflowNodePorts {
            inputs: &ALL_PORTS,
            outputs: &IMAGE_OUT_PORTS,
        },
        WorkflowNodeKind::Condition | WorkflowNodeKind::Approval => WorkflowNodePorts {
            inputs: &TEXT_JSON_PORTS,
            outputs: &TEXT_JSON_PORTS,
        },
        WorkflowNodeKind::Output => WorkflowNodePorts {
            inputs: &ALL_PORTS,
            outputs: &EMPTY_PORTS,
        },
        WorkflowNodeKind::Text | WorkflowNodeKind::Note | WorkflowNodeKind::Shape => {
            WorkflowNodePorts {
                inputs: &EMPTY_PORTS,
                outputs: &EMPTY_PORTS,
            }
        }
    }
}

pub const WORKFLOW_PORTS: [(WorkflowNodeKind, WorkflowNodePorts); 13] = [
    (
        WorkflowNodeKind::Trigger,
        workflow_ports(WorkflowNodeKind::Trigger),
    ),
    (WorkflowNodeKind::Run, workflow_ports(WorkflowNodeKind::Run)),
    (
        WorkflowNodeKind::Prompt,
        workflow_ports(WorkflowNodeKind::Prompt),
    ),
    (
        WorkflowNodeKind::Asset,
        workflow_ports(WorkflowNodeKind::Asset),
    ),
    (WorkflowNodeKind::Llm, workflow_ports(WorkflowNodeKind::Llm)),
    (
        WorkflowNodeKind::Agent,
        workflow_ports(WorkflowNodeKind::Agent),
    ),
    (
        WorkflowNodeKind::Image,
        workflow_ports(WorkflowNodeKind::Image),
    ),
    (
        WorkflowNodeKind::Condition,
        workflow_ports(WorkflowNodeKind::Condition),
    ),
    (
        WorkflowNodeKind::Approval,
        workflow_ports(WorkflowNodeKind::Approval),
    ),
    (
        WorkflowNodeKind::Output,
        workflow_ports(WorkflowNodeKind::Output),
    ),
    (
        WorkflowNodeKind::Text,
        workflow_ports(WorkflowNodeKind::Text),
    ),
    (
        WorkflowNodeKind::Note,
        workflow_ports(WorkflowNodeKind::Note),
    ),
    (
        WorkflowNodeKind::Shape,
        workflow_ports(WorkflowNodeKind::Shape),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowTriggerType {
    Manual,
    Schedule,
    Webhook,
    Message,
    #[serde(rename = "github")]
    GitHub,
    Discord,
    Telegram,
    Slack,
}

pub const WORKFLOW_TRIGGER_TYPES: [&str; 8] = [
    "manual", "schedule", "webhook", "message", "github", "discord", "telegram", "slack",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkflowOutputTarget {
    Notify,
    Channel,
    File,
    #[serde(rename = "github")]
    GitHub,
    Discord,
    Telegram,
    Slack,
    ChatChannel,
}

pub const WORKFLOW_OUTPUT_TARGETS: [&str; 8] = [
    "notify",
    "channel",
    "file",
    "github",
    "discord",
    "telegram",
    "slack",
    "chat-channel",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WorkflowFieldValue {
    Bool(bool),
    Number(f64),
    Text(String),
}

pub type WorkflowFields = BTreeMap<String, WorkflowFieldValue>;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorkflowPoint {
    pub x: f64,
    pub y: f64,
}

impl WorkflowPoint {
    pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.x.abs() <= WORKFLOW_MAX_COORDINATE
            && self.y.abs() <= WORKFLOW_MAX_COORDINATE
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WorkflowNodeSize {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub width: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub height: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub font: Option<f64>,
}

impl WorkflowNodeSize {
    pub fn is_valid(self) -> bool {
        let dim_ok =
            |v: Option<f64>| v.is_none_or(|n| n.is_finite() && n > 0.0 && n <= WORKFLOW_MAX_SIZE);
        dim_ok(self.width) && dim_ok(self.height) && dim_ok(self.font)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowNode {
    pub id: String,
    pub kind: WorkflowNodeKind,
    pub at: WorkflowPoint,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub size: Option<WorkflowNodeSize>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub locked: Option<bool>,
    pub fields: WorkflowFields,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub schedule: Option<RoutineSchedule>,
}

impl WorkflowNode {
    pub fn is_valid(&self) -> bool {
        is_identifier(&self.id)
            && self.at.is_valid()
            && self.size.is_none_or(WorkflowNodeSize::is_valid)
            && self.fields.len() <= INPUT_LIMITS.workflow_node_fields
            && self.fields.iter().all(|(k, v)| {
                !k.is_empty()
                    && is_bounded_string(k, 64)
                    && match v {
                        WorkflowFieldValue::Bool(_) => true,
                        WorkflowFieldValue::Number(n) => n.is_finite(),
                        WorkflowFieldValue::Text(s) => {
                            is_bounded_string(s, INPUT_LIMITS.workflow_node_text)
                        }
                    }
            })
            && self
                .schedule
                .as_ref()
                .is_none_or(|s| self.kind == WorkflowNodeKind::Trigger && s.is_valid())
    }

    pub fn agent_id(&self) -> Option<&str> {
        if self.kind != WorkflowNodeKind::Agent {
            return None;
        }
        match self.fields.get("agentId")? {
            WorkflowFieldValue::Text(s) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(rename = "type")]
    pub port_type: WorkflowPortType,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "non_null_option"
    )]
    pub branch: Option<WorkflowBranch>,
}

impl WorkflowEdge {
    pub fn is_valid(&self) -> bool {
        is_identifier(&self.id)
            && is_identifier(&self.from)
            && is_identifier(&self.to)
            && self.from != self.to
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStroke {
    pub id: String,
    pub brush: String,
    pub color: String,
    pub width: f64,
    pub points: Vec<WorkflowPoint>,
}

impl WorkflowStroke {
    pub fn is_valid(&self) -> bool {
        is_identifier(&self.id)
            && is_identifier(&self.brush)
            && is_identifier(&self.color)
            && self.width.is_finite()
            && self.width > 0.0
            && self.width <= WORKFLOW_MAX_SIZE
            && self.points.len() <= INPUT_LIMITS.workflow_stroke_points
            && self.points.iter().copied().all(WorkflowPoint::is_valid)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorkflowGraph {
    pub nodes: Vec<WorkflowNode>,
    pub edges: Vec<WorkflowEdge>,
    pub strokes: Vec<WorkflowStroke>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkflowGraphProblem {
    Annotation,
    Port,
    Branch,
    ConditionBranch,
    Duplicate,
}

impl WorkflowGraph {
    pub fn validate(&self) -> Result<(), String> {
        let mut ids = std::collections::HashSet::with_capacity(self.nodes.len());
        for node in &self.nodes {
            if node.id.trim().is_empty() || !ids.insert(node.id.as_str()) {
                return Err(format!("invalid or duplicate node id: {}", node.id));
            }
        }
        for edge in &self.edges {
            if !ids.contains(edge.from.as_str()) || !ids.contains(edge.to.as_str()) {
                return Err(format!(
                    "edge references missing node: {} -> {}",
                    edge.from, edge.to
                ));
            }
        }
        Ok(())
    }
}

/// Target execution surface for cross-device (desktop, server, mobile) durable workflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkflowExecutionTarget {
    #[default]
    Auto,
    Desktop,
    RemoteDaemon,
    MobileWebView,
    HttpOnly,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_node_and_json_port_are_zero_token_and_serializable() {
        assert!(WorkflowNodeKind::Run.is_step());
        assert!(WorkflowNodeKind::Run.is_zero_token());
        assert!(WorkflowNodeKind::Trigger.is_zero_token());
        assert!(!WorkflowNodeKind::Llm.is_zero_token());
        assert!(!WorkflowNodeKind::Agent.is_zero_token());
        assert_eq!(WorkflowNodeKind::Run.as_str(), "run");
        assert_eq!(WorkflowPortType::Json.as_str(), "json");
        assert!(WorkflowNodeKind::Run.ports().inputs.contains(&WorkflowPortType::Json));
        assert!(WorkflowNodeKind::Run.ports().outputs.contains(&WorkflowPortType::Json));

        let target: WorkflowExecutionTarget =
            serde_json::from_str(r#""mobile-web-view""#).expect("deserialize target");
        assert_eq!(target, WorkflowExecutionTarget::MobileWebView);
    }

    #[test]
    fn monthly_first_shanghai_preset_formats_validates_and_round_trips() {
        let cfg = WorkflowScheduleConfig::monthly_first_shanghai();
        assert_eq!(cfg.to_cron_expression(), "0 9 1 * *");
        assert_eq!(cfg.timezone(), Some("Asia/Shanghai"));
        assert_eq!(cfg.misfire_policy(), WorkflowMisfirePolicy::RunOnceOnWake);
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.format_summary(true), "每月 1 日 09:00 (Asia/Shanghai)");
        assert_eq!(
            cfg.format_summary(false),
            "Monthly day 1 09:00 (Asia/Shanghai)"
        );

        let raw = serde_json::to_string(&cfg).expect("serialize monthly schedule");
        let back: WorkflowScheduleConfig =
            serde_json::from_str(&raw).expect("deserialize monthly schedule");
        assert_eq!(back, cfg);

        let presets = format_workflow_schedule_presets(true);
        assert_eq!(presets.len(), 6);
        assert_eq!(
            presets[0].0,
            WorkflowSchedulePreset::MonthlyFirstNineAmShanghai
        );
        assert_eq!(presets[0].2, "0 9 1 * *");
    }

    #[test]
    fn cron_and_timezone_validation_accepts_valid_and_rejects_malformed() {
        assert!(validate_cron_expression("0 9 1 * *").is_ok());
        assert!(validate_cron_expression("*/15 8-18 1,15 * 1-5").is_ok());
        assert!(validate_cron_expression("@monthly").is_ok());
        assert!(validate_cron_expression("@every 30m").is_ok());

        assert!(validate_cron_expression("").is_err());
        assert!(validate_cron_expression("0 9 1 *").is_err());
        assert!(validate_cron_expression("60 9 1 * *").is_err());
        assert!(validate_cron_expression("0 24 1 * *").is_err());
        assert!(validate_cron_expression("0 9 0 * *").is_err());
        assert!(validate_cron_expression("@every 0s").is_err());
        assert!(validate_cron_expression("@bogus").is_err());

        assert!(validate_iana_timezone("Asia/Shanghai").is_ok());
        assert!(validate_iana_timezone("UTC").is_ok());
        assert!(validate_iana_timezone("../etc/passwd").is_err());
        assert!(validate_iana_timezone("Asia/Shang hai").is_err());

        let bad_monthly = WorkflowScheduleConfig::Monthly {
            day_of_month: 32,
            hour: 9,
            minute: 0,
            timezone: Some("Asia/Shanghai".into()),
            misfire_policy: WorkflowMisfirePolicy::Skip,
        };
        assert!(bad_monthly.validate().is_err());

        let bad_interval = WorkflowScheduleConfig::Interval {
            every_secs: 2,
            misfire_policy: WorkflowMisfirePolicy::Skip,
        };
        assert!(bad_interval.validate().is_err());
    }

    #[test]
    fn run_node_config_and_run_summary_spec_round_trip_and_block_external_timers() {
        let browser_cfg = WorkflowRunNodeConfig::BrowserScript {
            script_app_id: Some("tax_filing_monthly".into()),
            script_name: Some("月度报税脚本".into()),
            session_namespace: Some("etax_company_a".into()),
            target: WorkflowExecutionTarget::Desktop,
            auto_checkpoint_on_protected_page: true,
            params: BTreeMap::from([("period".into(), "2026-12".into())]),
            output_key: Some("filing_result".into()),
        };
        assert!(browser_cfg.is_zero_token());
        assert_eq!(browser_cfg.op_kind_str(), "browser_script");
        assert!(browser_cfg.validate().is_ok());
        let raw_b = serde_json::to_string(&browser_cfg).unwrap();
        let parsed_b: WorkflowRunNodeConfig = serde_json::from_str(&raw_b).unwrap();
        assert_eq!(parsed_b, browser_cfg);

        let bad_shell = WorkflowRunNodeConfig::ShellScript {
            interpreter: Some("bash".into()),
            inline_script: Some(
                "launchctl bootstrap gui/501 ~/Library/LaunchAgents/tax.plist".into(),
            ),
            program: None,
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(30),
            allow_workspace_write: false,
            output_key: None,
        };
        assert!(bad_shell.validate().is_err());

        let summary = WorkflowRunSummarySpec {
            run_id: "wfrun_01".into(),
            status: "paused_for_takeover".into(),
            runtime: "fabushi_internal".into(),
            llm_tokens_used: 0,
            dry_run: true,
            duration_ms: 420,
            step_traces: vec![WorkflowStepTraceSpec {
                node_id: "step_browser".into(),
                node_kind: "run".into(),
                status: "checkpoint_paused".into(),
                duration_ms: 410,
                attempts: 1,
                exit_code: None,
                stdout_preview: None,
                stderr_preview: None,
                output_preview: Some("AUTH_REQUIRED".into()),
                screenshot_path: Some("/tmp/checkpoint.png".into()),
                checkpoint_reason: Some("请完成税务局扫码登录".into()),
                error: None,
            }],
            checkpoint_message: Some("请完成税务局扫码登录".into()),
            next_run_at: Some("2027-01-01T09:00:00+08:00".into()),
        };
        let raw_s = serde_json::to_string(&summary).unwrap();
        let parsed_s: WorkflowRunSummarySpec = serde_json::from_str(&raw_s).unwrap();
        assert_eq!(parsed_s, summary);
    }
}
