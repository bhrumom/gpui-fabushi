//! Ergonomic convenience constructors and static capability inspectors for [`DurableWorkflow`]
//! and [`WorkflowRunOptions`].

use std::collections::BTreeMap;

use bot_browser::script_app::AutomationScriptApp;

use crate::workflows::computer_bridge::ComputerScriptApp;
use crate::workflows::model::{
    BrowserExecutionTarget, DurableWorkflow, FlowNode, FlowNodeKind, RunOp, SelfHealPolicy,
    WorkflowRunOptions,
};

impl DurableWorkflow {
    /// Convenience builder creating a 2-node zero-token workflow (`Trigger -> Run(ShellScript)`)
    /// for running a local Python/Shell script directly without invoking any LLM.
    pub fn single_script(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
        timeout_secs: Option<u64>,
    ) -> Self {
        let name_str = name.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token script workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_script",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::ShellScript {
                            program: program.into(),
                            args,
                            interpreter: None,
                            inline_script: None,
                            cwd,
                            env,
                            timeout_secs,
                            allow_workspace_write: true,
                            output_key: Some("script".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node zero-token workflow storing an inline script
    /// (`sh`, `bash`, `python3`, `node`) materialized inside Fabushi's managed workflow directory.
    pub fn inline_script(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        interpreter: impl Into<String>,
        inline_script: impl Into<String>,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        timeout_secs: Option<u64>,
    ) -> Self {
        let name_str = name.into();
        let interp = interpreter.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token managed inline script workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_script",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::ShellScript {
                            program: interp.clone(),
                            args,
                            interpreter: Some(interp),
                            inline_script: Some(inline_script.into()),
                            cwd: None,
                            env,
                            timeout_secs,
                            allow_workspace_write: true,
                            output_key: Some("script".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node zero-token browser automation workflow
    /// (`Trigger -> Run(BrowserScript)`) with persistent session cookies and protected-page checkpointing.
    pub fn browser_script(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        app: AutomationScriptApp,
        params: BTreeMap<String, String>,
        session_namespace: Option<String>,
    ) -> Self {
        let wf_id = workflow_id.into();
        let name_str = name.into();
        let ns = session_namespace.or_else(|| Some(format!("wf:{wf_id}")));
        Self {
            workflow_id: wf_id,
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token browser script workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_browser",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::BrowserScript {
                            app,
                            params,
                            route: BrowserExecutionTarget::Auto,
                            has_http_fallback: false,
                            session_namespace: ns,
                            auto_checkpoint_on_protected_page: true,
                            output_key: Some("browser".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node zero-token computer/software automation workflow
    /// (`Trigger -> Run(ComputerScript)`) executing deterministically at 0 LLM tokens.
    pub fn computer_script(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        app: ComputerScriptApp,
        params: BTreeMap<String, String>,
    ) -> Self {
        let name_str = name.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token computer automation workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_computer",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::ComputerScript {
                            app,
                            params,
                            auto_checkpoint_on_blocked: true,
                            output_key: Some("computer".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node AI prompt workflow (`Trigger -> AiStep`).
    pub fn ai_prompt(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        prompt_template: impl Into<String>,
        model: Option<String>,
        max_tokens: Option<u32>,
    ) -> Self {
        let name_str = name.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("AI prompt workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "ai_step",
                    name_str,
                    FlowNodeKind::AiStep {
                        prompt_template: prompt_template.into(),
                        model,
                        max_tokens,
                        bound_plugin_app_ids: Vec::new(),
                        bound_plugin_automation_id: None,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node zero-token cross-platform headless WASM automation
    /// (`Trigger -> Run(WasmAutomation)`) bound to an installed `.zip` plugin's `logic/plugin.wasm`.
    pub fn wasm_automation(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        app_id: impl Into<String>,
        automation_id: impl Into<String>,
        params: BTreeMap<String, String>,
    ) -> Self {
        let name_str = name.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token headless WASM plugin automation: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_wasm",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::WasmAutomation {
                            app_id: app_id.into(),
                            automation_id: automation_id.into(),
                            params,
                            output_key: Some("wasm".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Convenience builder creating a 2-node zero-token workflow (`Trigger -> Run(PluginInvoke)`)
    /// invoking an installed `.zip` plugin app's registered automation.
    pub fn plugin_invoke(
        workflow_id: impl Into<String>,
        name: impl Into<String>,
        source: impl Into<String>,
        app_id: impl Into<String>,
        automation_id: Option<String>,
        params: BTreeMap<String, String>,
    ) -> Self {
        let name_str = name.into();
        Self {
            workflow_id: workflow_id.into(),
            name: name_str.clone(),
            version: 1,
            description: format!("Zero-token plugin invocation workflow: {name_str}"),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: source.into(),
                    },
                ),
                FlowNode::new(
                    "run_plugin",
                    name_str,
                    FlowNodeKind::Run {
                        ops: vec![RunOp::PluginInvoke {
                            app_id: app_id.into(),
                            automation_id,
                            params,
                            output_key: Some("plugin".to_string()),
                        }],
                        max_loop_items: 64,
                    },
                ),
            ],
            self_heal: SelfHealPolicy::default(),
        }
    }

    /// Returns `true` if any `Run` node contains a `RunOp::ComputerScript` (including inside `ForEach`).
    pub fn has_computer_script(&self) -> bool {
        self.any_run_op(|op| matches!(op, RunOp::ComputerScript { .. }))
    }

    /// Returns `true` if any `Run` node contains a `RunOp::BrowserScript` (including inside `ForEach`).
    pub fn has_browser_script(&self) -> bool {
        self.any_run_op(|op| matches!(op, RunOp::BrowserScript { .. }))
    }

    /// Returns `true` if any `Run` node contains a `RunOp::ShellScript` (including inside `ForEach`).
    pub fn has_shell_script(&self) -> bool {
        self.any_run_op(|op| matches!(op, RunOp::ShellScript { .. }))
    }

    /// Returns `true` if any `Run` node contains a `RunOp::WasmAutomation` (including inside `ForEach`).
    pub fn has_wasm_automation(&self) -> bool {
        self.any_run_op(|op| matches!(op, RunOp::WasmAutomation { .. }))
    }

    /// Returns `true` if any `Run` node contains a `RunOp::PluginInvoke` (including inside `ForEach`).
    pub fn has_plugin_invoke(&self) -> bool {
        self.any_run_op(|op| matches!(op, RunOp::PluginInvoke { .. }))
    }

    /// Returns `true` if any node in this workflow is an `AiStep`.
    pub fn has_ai_step(&self) -> bool {
        self.nodes
            .iter()
            .any(|n| matches!(n.kind, FlowNodeKind::AiStep { .. }))
    }

    fn any_run_op<F>(&self, pred: F) -> bool
    where
        F: Fn(&RunOp) -> bool + Copy,
    {
        self.nodes.iter().any(|node| match &node.kind {
            FlowNodeKind::Run { ops, .. } => ops_contain_match(ops, pred),
            _ => false,
        })
    }
}

fn ops_contain_match<F>(ops: &[RunOp], pred: F) -> bool
where
    F: Fn(&RunOp) -> bool + Copy,
{
    ops.iter().any(|op| {
        pred(op)
            || match op {
                RunOp::ForEach { body, .. } => ops_contain_match(body, pred),
                _ => false,
            }
    })
}

impl WorkflowRunOptions {
    /// Attaches owning bot/user and target chat metadata to this run options payload.
    pub fn with_owner(
        mut self,
        owner_bot_id: Option<String>,
        owner_user_id: Option<String>,
        target_chat_id: Option<i64>,
    ) -> Self {
        self.owner_bot_id = owner_bot_id;
        self.owner_user_id = owner_user_id;
        self.target_chat_id = target_chat_id;
        self
    }
}
