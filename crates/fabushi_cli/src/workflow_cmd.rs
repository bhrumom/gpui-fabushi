//! Native `fabushi workflow` CLI subcommands powered directly by Layer-1
//! `fabushi_harness::FabushiWorkflowService` on the local `~/.fabushi/fabushi_state.db` store.
//!
//! Replaces the broken legacy `platform workflow-save|workflow-run` shim with real local
//! workflow CRUD, fail-closed validation, dry-run & live execution (0 LLM tokens for pure
//! scripts), pause/resume, persistent run history, and timezone-aware cron schedule previews.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use fabushi_harness::apps::package_workflow_record_as_plugin;
use fabushi_harness::{
    BrandConfigPaths, BrandEnvResolver, ComputerScriptApp, ComputerStep, CreateWorkflowInput,
    DurableWorkflow, ExecutionSurface, FABUSHI_INTERNAL_RUNTIME, FabushiStateDb,
    FabushiWorkflowService, FlowNode, FlowNodeKind, MisfirePolicy, QuickComputerWorkflowRequest,
    QuickScriptWorkflowRequest, RunOp, SafeWorkflowHttpClient, ScheduleSpec,
    VaultWorkflowSecretResolver, WorkflowExecutionMode, WorkflowRecord, WorkflowRunStatus,
    WorkflowServiceError, distill_computer_steps_to_app, format_schedule_timestamp,
    preview_next_runs_formatted, validate_workflow,
};
use serde_json::{Map, Value, json};

use crate::cli_parser::{
    CliCommand, GlobalConsumeResult, GlobalOptions, OutputFormat, ParsedCli, split_flag_eq,
    take_flag_val, try_consume_global,
};
use crate::envelope::{CliOutcome, format_json, ok_envelope};
use crate::error::CliError;

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowCliCommand {
    pub data_dir: Option<PathBuf>,
    pub desktop_account: Option<String>,
    pub op: WorkflowCliOp,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkflowCliOp {
    List {
        enabled_only: bool,
    },
    Show {
        workflow_id: String,
    },
    Create {
        workflow_id: Option<String>,
        name: Option<String>,
        description: Option<String>,
        script_file: Option<PathBuf>,
        inline_script: Option<String>,
        interpreter: Option<String>,
        program: Option<String>,
        args: Vec<String>,
        cwd: Option<String>,
        timeout_secs: Option<u64>,
        workflow_file: Option<PathBuf>,
        computer_app_file: Option<PathBuf>,
        computer_steps_json: Option<String>,
        target_app: Option<String>,
        computer_node_id: Option<String>,
        prompt: Option<String>,
        model: Option<String>,
        max_tokens: Option<u32>,
        mode: Option<String>,
        cron: Option<String>,
        delay_secs: Option<u64>,
        run_at_ms: Option<i64>,
        timezone: Option<String>,
        misfire: Option<String>,
        target_chat_id: Option<i64>,
        deliver_to_chat: Option<bool>,
        enabled: bool,
    },
    Validate {
        workflow_file: PathBuf,
        mode: Option<String>,
        cron: Option<String>,
        delay_secs: Option<u64>,
        run_at_ms: Option<i64>,
        timezone: Option<String>,
    },
    Run {
        workflow_id: String,
        dry_run: bool,
        inputs: Value,
    },
    Pause {
        workflow_id: String,
    },
    Resume {
        workflow_id: String,
    },
    Delete {
        workflow_id: String,
    },
    Runs {
        workflow_id: String,
        limit: usize,
    },
    SchedulePreview {
        cron: String,
        timezone: Option<String>,
        count: usize,
    },
    Package {
        workflow_id: String,
        out_path: PathBuf,
        skill_file: Option<PathBuf>,
        ui_html_file: Option<PathBuf>,
        ui_schema_file: Option<PathBuf>,
    },
    Kv {
        workflow_id: String,
        kv_op: WorkflowKvOp,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkflowKvOp {
    Get {
        key: String,
    },
    Set {
        key: String,
        raw_value: String,
        force_string: bool,
    },
    List,
}

/// Parses `fabushi workflow <subcommand> [options]`.
pub fn parse_workflow_args(
    args: &[String],
    mut idx: usize,
    mut opts: GlobalOptions,
    mut help_requested: bool,
) -> Result<ParsedCli, CliError> {
    let mut data_dir: Option<PathBuf> = None;
    let mut desktop_account: Option<String> = None;
    let mut version_requested = false;

    while idx < args.len() && args[idx].starts_with('-') {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        if flag == "--data-dir" {
            let val = take_flag_val(args, &mut idx, flag, eq_val)?;
            data_dir = Some(PathBuf::from(val));
            idx += 1;
            continue;
        }
        if flag == "--desktop-account" {
            let val = take_flag_val(args, &mut idx, flag, eq_val)?;
            desktop_account = Some(validate_desktop_account_slug(&val)?);
            idx += 1;
            continue;
        }
        match try_consume_global(args, &mut idx, &mut opts)? {
            GlobalConsumeResult::Consumed => idx += 1,
            GlobalConsumeResult::HelpFlag => {
                help_requested = true;
                idx += 1;
            }
            GlobalConsumeResult::VersionFlag => {
                version_requested = true;
                idx += 1;
            }
            GlobalConsumeResult::NotGlobal => {
                return Err(CliError::Usage(format!(
                    "Unknown flag '{raw}' before workflow subcommand. Run 'fabushi workflow --help' for usage."
                )));
            }
        }
    }

    if version_requested && idx >= args.len() {
        return Ok(ParsedCli {
            options: opts.clone(),
            command: CliCommand::Version {
                envelope: opts.output_format == Some(OutputFormat::Json),
            },
        });
    }

    if help_requested || idx >= args.len() {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("workflow".into()),
            },
        });
    }

    let action = args[idx].to_ascii_lowercase();
    idx += 1;

    if matches!(action.as_str(), "help" | "-h" | "--help") {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("workflow".into()),
            },
        });
    }

    // Consume shared global & action-specific flags cleanly.
    let mut positionals: Vec<String> = Vec::new();
    let mut enabled_only = false;
    let mut workflow_id_flag: Option<String> = None;
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut script_file: Option<PathBuf> = None;
    let mut inline_script: Option<String> = None;
    let mut interpreter: Option<String> = None;
    let mut program: Option<String> = None;
    let mut script_args: Vec<String> = Vec::new();
    let mut cwd: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut workflow_file: Option<PathBuf> = None;
    let mut computer_app_file: Option<PathBuf> = None;
    let mut computer_steps_json: Option<String> = None;
    let mut target_app: Option<String> = None;
    let mut computer_node_id: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut model: Option<String> = None;
    let mut max_tokens: Option<u32> = None;
    let mut mode: Option<String> = None;
    let mut cron: Option<String> = None;
    let mut delay_secs: Option<u64> = None;
    let mut run_at_ms: Option<i64> = None;
    let mut timezone: Option<String> = None;
    let mut misfire: Option<String> = None;
    let mut target_chat_id: Option<i64> = None;
    let mut deliver_to_chat: Option<bool> = None;
    let mut enabled = true;
    let mut dry_run = false;
    let mut inputs: Value = Value::Null;
    let mut limit: usize = 20;
    let mut count: usize = 5;
    let mut value_flag: Option<String> = None;
    let mut force_string = false;
    let mut out_path_flag: Option<PathBuf> = None;
    let mut skill_file_flag: Option<PathBuf> = None;
    let mut ui_html_file_flag: Option<PathBuf> = None;
    let mut ui_schema_file_flag: Option<PathBuf> = None;
    let mut raw_positionals_only = false;

    while idx < args.len() {
        let raw = &args[idx];
        if raw_positionals_only {
            positionals.push(raw.clone());
            idx += 1;
            continue;
        }
        if raw == "--" {
            raw_positionals_only = true;
            idx += 1;
            continue;
        }
        if !raw.starts_with('-') || raw == "-" {
            positionals.push(raw.clone());
            idx += 1;
            continue;
        }
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--data-dir" => {
                data_dir = Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            "--desktop-account" => {
                let val = take_flag_val(args, &mut idx, flag, eq_val)?;
                desktop_account = Some(validate_desktop_account_slug(&val)?);
                idx += 1;
            }
            "--enabled-only" => {
                enabled_only = true;
                idx += 1;
            }
            "--id" | "--workflow-id" => {
                workflow_id_flag = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--name" => {
                name = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--description" | "--desc" => {
                description = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--script-file" => {
                script_file = Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            "--inline" | "--inline-script" => {
                inline_script = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--interpreter" => {
                interpreter = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--program" => {
                program = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--arg" => {
                script_args.push(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--cwd" => {
                cwd = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--timeout-secs" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                let secs = raw_val.trim().parse::<u64>().map_err(|_| {
                    CliError::Validation(format!(
                        "Invalid integer for '--timeout-secs': '{raw_val}'"
                    ))
                })?;
                timeout_secs = Some(secs);
                idx += 1;
            }
            "--file" | "-f" => {
                workflow_file = Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            "--computer-app" => {
                computer_app_file = Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            "--computer-steps" => {
                computer_steps_json = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--target-app" => {
                target_app = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--computer-node-id" => {
                computer_node_id = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--prompt" => {
                prompt = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--model" => {
                model = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--max-tokens" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                let toks = raw_val.trim().parse::<u32>().map_err(|_| {
                    CliError::Validation(format!(
                        "Invalid integer for '--max-tokens': '{raw_val}'"
                    ))
                })?;
                max_tokens = Some(toks);
                idx += 1;
            }
            "--mode" | "--execution-mode" => {
                mode = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--cron" | "--schedule" => {
                cron = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--delay-secs" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                let secs = raw_val.trim().parse::<u64>().map_err(|_| {
                    CliError::Validation(format!(
                        "Invalid positive integer for '--delay-secs': '{raw_val}'"
                    ))
                })?;
                if secs == 0 {
                    return Err(CliError::Validation(
                        "'--delay-secs' must be greater than 0".into(),
                    ));
                }
                delay_secs = Some(secs);
                idx += 1;
            }
            "--run-at-ms" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                let ts = raw_val.trim().parse::<i64>().map_err(|_| {
                    CliError::Validation(format!(
                        "Invalid integer timestamp for '--run-at-ms': '{raw_val}'"
                    ))
                })?;
                run_at_ms = Some(ts);
                idx += 1;
            }
            "--tz" | "--timezone" => {
                timezone = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--misfire" | "--misfire-policy" => {
                misfire = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--target-chat-id" | "--chat-id" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                let cid = raw_val.trim().parse::<i64>().map_err(|_| {
                    CliError::Validation(format!(
                        "Invalid integer for '--target-chat-id': '{raw_val}'"
                    ))
                })?;
                target_chat_id = Some(cid);
                idx += 1;
            }
            "--deliver-to-chat" => {
                deliver_to_chat = Some(true);
                idx += 1;
            }
            "--no-deliver-to-chat" => {
                deliver_to_chat = Some(false);
                idx += 1;
            }
            "--disabled" => {
                enabled = false;
                idx += 1;
            }
            "--dry-run" => {
                dry_run = true;
                idx += 1;
            }
            "--inputs" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                inputs = serde_json::from_str(&raw_val).map_err(|e| {
                    CliError::Validation(format!("Invalid JSON for '--inputs': {e}"))
                })?;
                idx += 1;
            }
            "--limit" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                limit = raw_val.trim().parse::<usize>().map_err(|_| {
                    CliError::Validation(format!("Invalid integer for '--limit': '{raw_val}'"))
                })?;
                idx += 1;
            }
            "--count" | "-n" => {
                let raw_val = take_flag_val(args, &mut idx, flag, eq_val)?;
                count = raw_val.trim().parse::<usize>().map_err(|_| {
                    CliError::Validation(format!("Invalid integer for '--count': '{raw_val}'"))
                })?;
                idx += 1;
            }
            "--value" => {
                value_flag = Some(take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--string" => {
                force_string = true;
                idx += 1;
            }
            "--out" | "-o" => {
                out_path_flag = Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            "--skill-file" | "--skill" => {
                skill_file_flag = Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            "--ui-html" => {
                ui_html_file_flag = Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            "--ui-schema" => {
                ui_schema_file_flag =
                    Some(PathBuf::from(take_flag_val(args, &mut idx, flag, eq_val)?));
                idx += 1;
            }
            _ => match try_consume_global(args, &mut idx, &mut opts)? {
                GlobalConsumeResult::Consumed => idx += 1,
                GlobalConsumeResult::HelpFlag => {
                    help_requested = true;
                    idx += 1;
                }
                GlobalConsumeResult::VersionFlag => {
                    version_requested = true;
                    idx += 1;
                }
                GlobalConsumeResult::NotGlobal => {
                    return Err(CliError::Usage(format!(
                        "Unknown flag '{raw}' for 'workflow {action}'. Run 'fabushi workflow --help' for usage."
                    )));
                }
            },
        }
    }

    if version_requested {
        return Ok(ParsedCli {
            options: opts.clone(),
            command: CliCommand::Version {
                envelope: opts.output_format == Some(OutputFormat::Json),
            },
        });
    }
    if help_requested {
        return Ok(ParsedCli {
            options: opts,
            command: CliCommand::Help {
                topic: Some("workflow".into()),
            },
        });
    }

    let op = match action.as_str() {
        "list" | "ls" => WorkflowCliOp::List { enabled_only },
        "show" | "get" | "info" => {
            let workflow_id = workflow_id_flag
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi workflow show <workflow_id> [--json]".into())
                })?;
            WorkflowCliOp::Show { workflow_id }
        }
        "create" | "save" | "workflow-save" => WorkflowCliOp::Create {
            workflow_id: workflow_id_flag,
            name,
            description,
            script_file,
            inline_script,
            interpreter,
            program,
            args: script_args,
            cwd,
            timeout_secs,
            workflow_file: workflow_file.or_else(|| positionals.first().map(PathBuf::from)),
            computer_app_file,
            computer_steps_json,
            target_app,
            computer_node_id,
            prompt,
            model,
            max_tokens,
            mode,
            cron,
            delay_secs,
            run_at_ms,
            timezone,
            misfire,
            target_chat_id,
            deliver_to_chat,
            enabled,
        },
        "validate" => {
            let file = workflow_file
                .or_else(|| positionals.first().map(PathBuf::from))
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi workflow validate <workflow.json> [--cron <expr> | --delay-secs <N> | --run-at-ms <MS>] [--tz <iana>] [--json]"
                            .into(),
                    )
                })?;
            WorkflowCliOp::Validate {
                workflow_file: file,
                mode,
                cron,
                delay_secs,
                run_at_ms,
                timezone,
            }
        }
        "run" | "workflow-run" => {
            let workflow_id = workflow_id_flag
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi workflow run <workflow_id> [--dry-run] [--inputs JSON] [--json]"
                            .into(),
                    )
                })?;
            WorkflowCliOp::Run {
                workflow_id,
                dry_run,
                inputs,
            }
        }
        "pause" => {
            let workflow_id = workflow_id_flag
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| CliError::Usage("Usage: fabushi workflow pause <workflow_id>".into()))?;
            WorkflowCliOp::Pause { workflow_id }
        }
        "resume" => {
            let workflow_id = workflow_id_flag
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi workflow resume <workflow_id>".into())
                })?;
            WorkflowCliOp::Resume { workflow_id }
        }
        "delete" | "rm" | "remove" => {
            let workflow_id = workflow_id_flag
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi workflow delete <workflow_id>".into())
                })?;
            WorkflowCliOp::Delete { workflow_id }
        }
        "runs" | "history" => {
            let workflow_id = workflow_id_flag
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi workflow runs <workflow_id> [--limit N] [--json]".into(),
                    )
                })?;
            WorkflowCliOp::Runs {
                workflow_id,
                limit: limit.clamp(1, 200),
            }
        }
        "schedule-preview" | "preview-schedule" => {
            let expr = cron
                .or_else(|| delay_secs.map(|s| format!("delay:{s}")))
                .or_else(|| run_at_ms.map(|ms| format!("once:{ms}")))
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi workflow schedule-preview \"<cron>\" [--tz Asia/Shanghai] [--count 5] | --delay-secs <N> | --run-at-ms <MS>"
                            .into(),
                    )
                })?;
            WorkflowCliOp::SchedulePreview {
                cron: expr,
                timezone,
                count: count.clamp(1, 50),
            }
        }
        "package" | "export-plugin" | "pack" => {
            let workflow_id = workflow_id_flag
                .or_else(|| positionals.first().cloned())
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi workflow package <workflow_id> --out <file.zip> [--skill-file <SKILL.md>] [--ui-html <index.html>] [--ui-schema <schema.json>] [--json]"
                            .into(),
                    )
                })?;
            let out_path = out_path_flag.ok_or_else(|| {
                CliError::Usage(
                    "Missing required --out <file.zip>. Usage: fabushi workflow package <workflow_id> --out <file.zip>"
                        .into(),
                )
            })?;
            WorkflowCliOp::Package {
                workflow_id,
                out_path,
                skill_file: skill_file_flag,
                ui_html_file: ui_html_file_flag,
                ui_schema_file: ui_schema_file_flag,
            }
        }
        "kv" | "state" => {
            let sub = positionals
                .first()
                .map(|s| s.to_ascii_lowercase())
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi workflow kv <get|set|list> <workflow_id> [key] [value] [--string] [--json]"
                            .into(),
                    )
                })?;
            let mut rest_idx = 1usize;
            let workflow_id = if let Some(id) = workflow_id_flag {
                id
            } else {
                let id = positionals.get(rest_idx).cloned().ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi workflow kv <get|set|list> <workflow_id> [key] [value]"
                            .into(),
                    )
                })?;
                rest_idx += 1;
                id
            };
            validate_kv_segment("workflow_id", &workflow_id)?;
            let kv_op = match sub.as_str() {
                "get" => {
                    let key = positionals.get(rest_idx).cloned().ok_or_else(|| {
                        CliError::Usage(
                            "Usage: fabushi workflow kv get <workflow_id> <key> [--json|--output text]"
                                .into(),
                        )
                    })?;
                    validate_kv_segment("key", &key)?;
                    WorkflowKvOp::Get { key }
                }
                "set" => {
                    let key = positionals.get(rest_idx).cloned().ok_or_else(|| {
                        CliError::Usage(
                            "Usage: fabushi workflow kv set <workflow_id> <key> <value> [--string] [--json]"
                                .into(),
                        )
                    })?;
                    validate_kv_segment("key", &key)?;
                    let raw_value = value_flag
                        .or_else(|| positionals.get(rest_idx + 1).cloned())
                        .ok_or_else(|| {
                            CliError::Usage(
                                "Usage: fabushi workflow kv set <workflow_id> <key> <value> [--string] [--json]"
                                    .into(),
                            )
                        })?;
                    WorkflowKvOp::Set {
                        key,
                        raw_value,
                        force_string,
                    }
                }
                "list" | "ls" => WorkflowKvOp::List,
                other => {
                    return Err(CliError::Usage(format!(
                        "Unknown workflow kv action '{other}' (expected get|set|list)"
                    )));
                }
            };
            WorkflowCliOp::Kv { workflow_id, kv_op }
        }
        other => {
            return Err(CliError::UnknownCommand(format!(
                "Unknown workflow action '{other}' (expected list|show|create|validate|run|pause|resume|delete|runs|schedule-preview|package|kv)"
            )));
        }
    };

    Ok(ParsedCli {
        options: opts,
        command: CliCommand::Workflow(WorkflowCliCommand {
            data_dir,
            desktop_account,
            op,
        }),
    })
}

const WORKFLOW_STATE_DB_FILENAME: &str = "fabushi_state.db";
const LAST_DESKTOP_DATA_DIR_FILENAME: &str = "last_desktop_data_dir.txt";

fn validate_desktop_account_slug(raw: &str) -> Result<String, CliError> {
    let slug = raw.trim();
    if slug.is_empty()
        || slug == "."
        || slug == ".."
        || slug.contains(['/', '\\', '\0', ':'])
    {
        return Err(CliError::Validation(format!(
            "Invalid --desktop-account slug '{raw}': expected a single account directory name (e.g. 'a1b2c3d4e5f6_u10001')."
        )));
    }
    let mut components = Path::new(slug).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(slug.to_string()),
        _ => Err(CliError::Validation(format!(
            "Invalid --desktop-account slug '{raw}': expected a single account directory name."
        ))),
    }
}

fn validate_kv_segment(label: &str, raw: &str) -> Result<(), CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains([':', '\0', '\r', '\n'])
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(CliError::Validation(format!(
            "Invalid workflow kv {label} '{raw}': must be non-empty (<= 128 chars) with no ':', whitespace, or control characters."
        )));
    }
    Ok(())
}

fn read_valid_desktop_breadcrumb_dir(primary_dir: &Path) -> Option<PathBuf> {
    let breadcrumb_path = primary_dir.join(LAST_DESKTOP_DATA_DIR_FILENAME);
    let raw = std::fs::read_to_string(breadcrumb_path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.is_dir() && candidate.join(WORKFLOW_STATE_DB_FILENAME).is_file() {
        Some(candidate)
    } else {
        None
    }
}

fn resolve_workflow_data_dir_with_env<F>(
    explicit: Option<&Path>,
    desktop_account: Option<&str>,
    lookup: F,
) -> Result<PathBuf, CliError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if let Some(raw_slug) = desktop_account {
        let slug = validate_desktop_account_slug(raw_slug)?;
        let desktop_app_dir = lookup("GPUI_TELEGRAM_CONFIG_DIR")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                BrandConfigPaths::detect_with_env(|k| lookup(k))
                    .map(|paths| paths.home_dir().join(".config").join("gpui_telegram"))
            })
            .ok_or_else(|| {
                CliError::Validation(format!(
                    "Cannot resolve --desktop-account '{slug}': HOME/USERPROFILE (or GPUI_TELEGRAM_CONFIG_DIR) is not set."
                ))
            })?;
        return Ok(desktop_app_dir.join("accounts").join(slug));
    }
    if let Some(resolved) = BrandEnvResolver::resolve_with_lookup("DATA_DIR", |k| lookup(k)) {
        let trimmed = resolved.value.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    if let Some(paths) = BrandConfigPaths::detect_with_env(|k| lookup(k)) {
        let primary_dir = paths.primary_config_dir();
        if !primary_dir.join(WORKFLOW_STATE_DB_FILENAME).is_file() {
            if let Some(desktop_dir) = read_valid_desktop_breadcrumb_dir(primary_dir) {
                return Ok(desktop_dir);
            }
        }
        return Ok(primary_dir.to_path_buf());
    }
    Ok(std::env::temp_dir().join(".fabushi"))
}

fn resolve_workflow_data_dir(
    explicit: Option<&Path>,
    desktop_account: Option<&str>,
) -> Result<PathBuf, CliError> {
    resolve_workflow_data_dir_with_env(explicit, desktop_account, |k| std::env::var(k).ok())
}

fn open_local_workflow_service(data_dir: &Path) -> Result<FabushiWorkflowService, CliError> {
    std::fs::create_dir_all(data_dir).map_err(|e| {
        CliError::Execution(format!(
            "Failed to create Fabushi data directory '{}': {e}",
            data_dir.display()
        ))
    })?;
    let db_path = data_dir.join(WORKFLOW_STATE_DB_FILENAME);
    let workflows_root = data_dir.join("workflows");
    std::fs::create_dir_all(&workflows_root).map_err(|e| {
        CliError::Execution(format!(
            "Failed to create Fabushi workflows directory '{}': {e}",
            workflows_root.display()
        ))
    })?;
    let state_db = Arc::new(FabushiStateDb::open(&db_path).map_err(|e| {
        CliError::Execution(format!(
            "Failed to open FabushiStateDb at '{}': {e}",
            db_path.display()
        ))
    })?);
    let mut svc = FabushiWorkflowService::new(state_db, workflows_root)
        .with_default_surface(ExecutionSurface::Desktop)
        .with_secret_resolver(Arc::new(
            VaultWorkflowSecretResolver::open_default_os_keyring(),
        ));
    if let Ok(http) = SafeWorkflowHttpClient::default_client() {
        svc = svc.with_http_client(Arc::new(http));
    }
    Ok(svc)
}

fn map_wf_err(err: WorkflowServiceError) -> CliError {
    match err {
        WorkflowServiceError::Validation(msg)
        | WorkflowServiceError::AlreadyExists(msg)
        | WorkflowServiceError::ScriptMaterialization(msg) => CliError::Validation(msg),
        WorkflowServiceError::NotFound(id) => {
            CliError::Validation(format!("Workflow '{id}' not found"))
        }
        WorkflowServiceError::RunNotFound(id) => {
            CliError::Validation(format!("Workflow run '{id}' not found"))
        }
        other => CliError::Execution(other.to_string()),
    }
}

fn parse_misfire_opt(raw: Option<&str>) -> Result<MisfirePolicy, CliError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(MisfirePolicy::default()),
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "skip" => Ok(MisfirePolicy::Skip),
            "run_once_on_wake" | "run_once" | "catch_up" => Ok(MisfirePolicy::RunOnceOnWake {
                misfire_grace_secs: None,
            }),
            other => Err(CliError::Validation(format!(
                "Invalid --misfire '{other}' (expected 'run_once_on_wake' or 'skip')"
            ))),
        },
    }
}

fn infer_interpreter_from_file(path: &Path, content: &str) -> Option<&'static str> {
    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "py" => return Some("python3"),
            "js" | "mjs" | "cjs" => return Some("node"),
            "bash" => return Some("bash"),
            "sh" => return Some("sh"),
            _ => {}
        }
    }
    if let Some(first_line) = content.lines().next() {
        if let Some(shebang) = first_line.strip_prefix("#!") {
            let lower = shebang.to_ascii_lowercase();
            if lower.contains("python") {
                return Some("python3");
            }
            if lower.contains("node") {
                return Some("node");
            }
            if lower.contains("bash") {
                return Some("bash");
            }
            if lower.contains("sh") {
                return Some("sh");
            }
        }
    }
    None
}

fn read_text_file_or_stdin(path: &Path) -> Result<String, CliError> {
    if path.as_os_str() == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CliError::Execution(format!("Failed reading workflow JSON from stdin: {e}")))?;
        return Ok(buf);
    }
    std::fs::read_to_string(path).map_err(|e| {
        CliError::Validation(format!("Failed to read file '{}': {e}", path.display()))
    })
}

struct LoadedWorkflowSpec {
    workflow: DurableWorkflow,
    mode: Option<WorkflowExecutionMode>,
    schedule: Option<ScheduleSpec>,
    misfire_policy: Option<MisfirePolicy>,
    enabled: Option<bool>,
    target_chat_id: Option<i64>,
    deliver_to_chat: Option<bool>,
}

fn load_workflow_spec_file(path: &Path) -> Result<LoadedWorkflowSpec, CliError> {
    let raw = read_text_file_or_stdin(path)?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| {
        CliError::Validation(format!(
            "Invalid workflow JSON in '{}': {e}",
            path.display()
        ))
    })?;
    if val.get("workflow").is_some() {
        let input: CreateWorkflowInput = serde_json::from_value(val).map_err(|e| {
            CliError::Validation(format!(
                "Invalid CreateWorkflowInput JSON in '{}': {e}",
                path.display()
            ))
        })?;
        return Ok(LoadedWorkflowSpec {
            workflow: input.workflow,
            mode: Some(input.mode),
            schedule: input.schedule,
            misfire_policy: Some(input.misfire_policy),
            enabled: Some(input.enabled),
            target_chat_id: input.target_chat_id,
            deliver_to_chat: Some(input.deliver_to_chat),
        });
    }
    let wf: DurableWorkflow = serde_json::from_value(val).map_err(|e| {
        CliError::Validation(format!(
            "Invalid DurableWorkflow JSON in '{}': {e}",
            path.display()
        ))
    })?;
    Ok(LoadedWorkflowSpec {
        workflow: wf,
        mode: None,
        schedule: None,
        misfire_policy: None,
        enabled: None,
        target_chat_id: None,
        deliver_to_chat: None,
    })
}

fn build_cli_schedule(
    cron: Option<String>,
    delay_secs: Option<u64>,
    run_at_ms: Option<i64>,
    timezone: Option<String>,
) -> Result<Option<ScheduleSpec>, CliError> {
    let count = usize::from(cron.is_some())
        + usize::from(delay_secs.is_some())
        + usize::from(run_at_ms.is_some());
    if count > 1 {
        return Err(CliError::Validation(
            "Specify at most one of --cron, --delay-secs, or --run-at-ms".into(),
        ));
    }
    if let Some(expression) = cron {
        return Ok(Some(ScheduleSpec::Cron {
            expression,
            timezone,
        }));
    }
    if let Some(secs) = delay_secs {
        if secs == 0 {
            return Err(CliError::Validation(
                "'--delay-secs' must be greater than 0".into(),
            ));
        }
        return Ok(Some(ScheduleSpec::after_secs(secs)));
    }
    if let Some(ts) = run_at_ms {
        return Ok(Some(ScheduleSpec::OnceAt { run_at_ms: ts }));
    }
    Ok(None)
}

fn workflow_kind_label(rec: &WorkflowRecord) -> &'static str {
    if rec.workflow.has_plugin_invoke() {
        if rec.workflow.has_ai_step() {
            "hybrid_workflow"
        } else {
            "plugin_invoke"
        }
    } else if rec.workflow.has_wasm_automation() {
        "wasm_automation"
    } else if rec.workflow.has_computer_script() {
        "computer_script"
    } else if rec.workflow.has_browser_script() {
        "browser_script"
    } else {
        rec.mode.as_str()
    }
}

fn collect_cli_plugin_invokes(ops: &[RunOp], out: &mut Vec<String>) {
    for op in ops {
        match op {
            RunOp::PluginInvoke {
                app_id,
                automation_id,
                ..
            } => {
                let app = app_id.trim();
                if app.is_empty() {
                    continue;
                }
                let formatted = match automation_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(aid) => format!("{app}::{aid}"),
                    None => app.to_string(),
                };
                if !out.iter().any(|existing| existing == &formatted) {
                    out.push(formatted);
                }
            }
            RunOp::ForEach { body, .. } => collect_cli_plugin_invokes(body, out),
            _ => {}
        }
    }
}

fn collect_cli_workflow_plugin_refs(wf: &DurableWorkflow) -> (Vec<String>, Vec<String>) {
    let mut invoked = Vec::new();
    let mut bound = Vec::new();
    for node in &wf.nodes {
        match &node.kind {
            FlowNodeKind::Run { ops, .. } => collect_cli_plugin_invokes(ops, &mut invoked),
            FlowNodeKind::AiStep {
                bound_plugin_app_ids,
                ..
            } => {
                for raw in bound_plugin_app_ids {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && !bound.iter().any(|existing| existing == trimmed) {
                        bound.push(trimmed.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    (invoked, bound)
}

fn format_run_op_summary(op: &RunOp) -> String {
    match op {
        RunOp::PluginInvoke {
            app_id,
            automation_id,
            ..
        } => match automation_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(aid) => format!("plugin_invoke {app_id}::{aid}"),
            None => format!("plugin_invoke {app_id}"),
        },
        RunOp::WasmAutomation {
            app_id,
            automation_id,
            ..
        } => format!("wasm_automation {app_id}::{automation_id}"),
        RunOp::ShellScript {
            interpreter,
            program,
            ..
        } => {
            let runner = interpreter
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(program.as_str());
            format!("shell_script {runner}")
        }
        RunOp::BrowserScript { app, .. } => format!("browser_script {}", app.name),
        RunOp::ComputerScript { app, .. } => format!("computer_script {}", app.name),
        RunOp::HttpFetch { method, url, .. } => {
            format!("http_fetch {} {}", method.to_ascii_uppercase(), url)
        }
        RunOp::ToolCall { tool_name, .. } => format!("tool_call {tool_name}"),
        RunOp::Transform { output_key, .. } => match output_key.as_deref() {
            Some(k) if !k.trim().is_empty() => format!("transform -> {k}"),
            _ => "transform".to_string(),
        },
        RunOp::KvGet { key, .. } => format!("kv_get {key}"),
        RunOp::KvSet { key, .. } => format!("kv_set {key}"),
        RunOp::KvDedupe { state_key, .. } => format!("kv_dedupe {state_key}"),
        RunOp::Sleep { duration_ms } => format!("sleep {duration_ms}ms"),
        RunOp::WaitEvent { event_key } => format!("wait_event {event_key}"),
        RunOp::ForEach {
            items_expr, body, ..
        } => {
            let inner = body
                .iter()
                .map(format_run_op_summary)
                .collect::<Vec<_>>()
                .join("; ");
            format!("for_each({items_expr}) [{inner}]")
        }
    }
}

fn format_flow_node_summary(node: &FlowNode) -> String {
    match &node.kind {
        FlowNodeKind::Trigger { source } => format!("trigger ({source})"),
        FlowNodeKind::Run { ops, .. } => {
            if ops.is_empty() {
                "run (empty)".to_string()
            } else {
                ops.iter()
                    .map(format_run_op_summary)
                    .collect::<Vec<_>>()
                    .join(" ; ")
            }
        }
        FlowNodeKind::AiStep {
            model,
            bound_plugin_app_ids,
            bound_plugin_automation_id,
            ..
        } => {
            let mut parts = vec!["ai_step".to_string()];
            if let Some(m) = model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(format!("model={m}"));
            }
            let bound: Vec<&str> = bound_plugin_app_ids
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !bound.is_empty() {
                parts.push(format!("bound_plugins=[{}]", bound.join(", ")));
            }
            if let Some(aid) = bound_plugin_automation_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(format!("bound_automation={aid}"));
            }
            parts.join(" ")
        }
        FlowNodeKind::Approval { reason_template } => format!("approval ({reason_template})"),
    }
}

fn render_workflow_show_text(rec: &WorkflowRecord, val: &Value) -> String {
    let mut out = String::new();
    let state = if rec.enabled { "enabled" } else { "paused" };
    let next = val["next_run_formatted"].as_str().unwrap_or("manual");
    let kind = workflow_kind_label(rec);
    let _ = writeln!(out, "Workflow: {} ({})", rec.name, rec.workflow_id);
    let _ = writeln!(
        out,
        "Mode: {} | Kind: {} | Status: {} | Zero-Token: {} | Next: {}",
        rec.mode.as_str(),
        kind,
        state,
        rec.mode.is_strictly_zero_token(),
        next
    );
    if !rec.description.trim().is_empty() {
        let _ = writeln!(out, "Description: {}", rec.description.trim());
    }
    if let Some(app_id) = rec
        .source_plugin_app_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let auto_suffix = rec
            .source_plugin_automation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|aid| format!("::{aid}"))
            .unwrap_or_default();
        let ui_suffix = if rec.has_plugin_ui { " (has_ui)" } else { "" };
        let _ = writeln!(out, "Source Plugin: {app_id}{auto_suffix}{ui_suffix}");
    }
    let _ = writeln!(out, "Nodes ({}):", rec.workflow.nodes.len());
    for (idx, node) in rec.workflow.nodes.iter().enumerate() {
        let deps = if node.depends_on.is_empty() {
            String::new()
        } else {
            format!(" (after: {})", node.depends_on.join(", "))
        };
        let summary = format_flow_node_summary(node);
        let _ = writeln!(
            out,
            "  {}. [{}] {}{}: {}",
            idx + 1,
            node.id,
            node.title,
            deps,
            summary
        );
    }
    if let Some(runs) = val.get("runs").and_then(Value::as_array) {
        if !runs.is_empty() {
            let _ = writeln!(out, "Recent Runs ({}):", runs.len());
            for r in runs.iter().take(5) {
                let rid = r["run_id"].as_str().unwrap_or("");
                let st = r["status"].as_str().unwrap_or("");
                let toks = r["llm_tokens_used"].as_u64().unwrap_or(0);
                let _ = writeln!(out, "  - {rid}\t{st}\ttokens={toks}");
            }
        }
    }
    out
}

fn enrich_record_json(svc: &FabushiWorkflowService, rec: &WorkflowRecord) -> Value {
    let next_ms = if rec.enabled {
        svc.scheduler()
            .get_job(&format!("wfjob_{}", rec.workflow_id))
            .ok()
            .flatten()
            .and_then(|j| j.next_run_at_ms)
            .or_else(|| {
                rec.schedule
                    .as_ref()
                    .and_then(|spec| svc.preview_schedule(spec, 1).ok())
                    .and_then(|mut v| v.pop().map(|p| p.timestamp_ms))
            })
    } else {
        None
    };
    let tz = match &rec.schedule {
        Some(ScheduleSpec::Cron { timezone, .. }) => timezone.as_deref(),
        _ => None,
    };
    let next_formatted = next_ms.and_then(|ms| format_schedule_timestamp(ms, tz).ok());
    let (invoked_plugins, bound_plugin_app_ids) = collect_cli_workflow_plugin_refs(&rec.workflow);

    let mut map = match serde_json::to_value(rec) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    map.insert(
        "runtime".to_string(),
        Value::String(FABUSHI_INTERNAL_RUNTIME.to_string()),
    );
    map.insert(
        "kind_label".to_string(),
        Value::String(workflow_kind_label(rec).to_string()),
    );
    map.insert(
        "zero_token".to_string(),
        Value::Bool(rec.mode.is_strictly_zero_token()),
    );
    map.insert(
        "has_computer_script".to_string(),
        Value::Bool(rec.workflow.has_computer_script()),
    );
    map.insert(
        "has_browser_script".to_string(),
        Value::Bool(rec.workflow.has_browser_script()),
    );
    map.insert(
        "has_shell_script".to_string(),
        Value::Bool(rec.workflow.has_shell_script()),
    );
    map.insert(
        "has_wasm_automation".to_string(),
        Value::Bool(rec.workflow.has_wasm_automation()),
    );
    map.insert(
        "has_plugin_invoke".to_string(),
        Value::Bool(rec.workflow.has_plugin_invoke()),
    );
    map.insert(
        "has_ai_step".to_string(),
        Value::Bool(rec.workflow.has_ai_step()),
    );
    map.insert("invoked_plugins".to_string(), json!(invoked_plugins));
    map.insert(
        "bound_plugin_app_ids".to_string(),
        json!(bound_plugin_app_ids),
    );
    map.insert(
        "source_plugin_app_id".to_string(),
        rec.source_plugin_app_id
            .clone()
            .map_or(Value::Null, Value::String),
    );
    map.insert(
        "source_plugin_automation_id".to_string(),
        rec.source_plugin_automation_id
            .clone()
            .map_or(Value::Null, Value::String),
    );
    map.insert("has_plugin_ui".to_string(), Value::Bool(rec.has_plugin_ui));
    map.insert(
        "next_run_at_ms".to_string(),
        next_ms.map_or(Value::Null, |ms| json!(ms)),
    );
    map.insert(
        "next_run_formatted".to_string(),
        next_formatted.map_or(Value::Null, Value::String),
    );
    Value::Object(map)
}

fn render_outcome(
    opts: &GlobalOptions,
    data: Value,
    exit_code: i32,
    text_fn: impl FnOnce(&Value) -> String,
) -> Result<CliOutcome, CliError> {
    let stdout = if opts.output_format == Some(OutputFormat::Text) {
        text_fn(&data)
    } else {
        format_json(&ok_envelope(data), opts.pretty)?
    };
    Ok(CliOutcome { stdout, exit_code })
}

/// Executes a parsed `fabushi workflow` command against the local Fabushi state store.
pub async fn execute_workflow_command(
    opts: &GlobalOptions,
    cmd: WorkflowCliCommand,
) -> Result<CliOutcome, CliError> {
    let data_dir =
        resolve_workflow_data_dir(cmd.data_dir.as_deref(), cmd.desktop_account.as_deref())?;

    match cmd.op {
        WorkflowCliOp::SchedulePreview {
            cron,
            timezone,
            count,
        } => {
            let spec = if let Some(rest) = cron.strip_prefix("delay:") {
                let secs = rest.trim().parse::<u64>().map_err(|_| {
                    CliError::Validation(format!("Invalid delay seconds in '{cron}'"))
                })?;
                if secs == 0 {
                    return Err(CliError::Validation(
                        "'--delay-secs' must be greater than 0".into(),
                    ));
                }
                ScheduleSpec::after_secs(secs)
            } else if let Some(rest) = cron.strip_prefix("once:") {
                let run_at_ms = rest.trim().parse::<i64>().map_err(|_| {
                    CliError::Validation(format!("Invalid once timestamp in '{cron}'"))
                })?;
                ScheduleSpec::OnceAt { run_at_ms }
            } else {
                ScheduleSpec::Cron {
                    expression: cron,
                    timezone,
                }
            };
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let runs = preview_next_runs_formatted(&spec, now_ms, count)
                .map_err(|e| CliError::Validation(e.to_string()))?;
            let data = json!({
                "schedule": spec,
                "count": runs.len(),
                "runs": runs,
            });
            render_outcome(opts, data, 0, |val| {
                let mut out = String::new();
                if let Some(arr) = val.get("runs").and_then(Value::as_array) {
                    for (idx, item) in arr.iter().enumerate() {
                        let ts = item.get("rfc3339").and_then(Value::as_str).unwrap_or("");
                        let tz = item.get("timezone").and_then(Value::as_str).unwrap_or("");
                        let _ = writeln!(out, "{}. {} ({})", idx + 1, ts, tz);
                    }
                }
                out
            })
        }
        WorkflowCliOp::Validate {
            workflow_file,
            mode,
            cron,
            delay_secs,
            run_at_ms,
            timezone,
        } => {
            let loaded = load_workflow_spec_file(&workflow_file)?;
            let wf = loaded.workflow;
            let eff_mode = match mode.as_deref() {
                Some(raw) => WorkflowExecutionMode::parse(raw).ok_or_else(|| {
                    CliError::Validation(format!(
                        "Invalid --mode '{raw}' (expected script|browser_script|computer_script|workflow|hybrid|ai_prompt)"
                    ))
                })?,
                None => loaded.mode.unwrap_or(WorkflowExecutionMode::ZeroTokenWorkflow),
            };
            let cli_sched = build_cli_schedule(cron, delay_secs, run_at_ms, timezone)?;
            let eff_sched = cli_sched.or(loaded.schedule);
            let report = validate_workflow(&wf, eff_mode, eff_sched.as_ref());
            let exit_code = if report.valid { 0 } else { 2 };
            let data = json!({
                "valid": report.valid,
                "workflow_id": wf.workflow_id,
                "mode": eff_mode.as_str(),
                "has_computer_script": wf.has_computer_script(),
                "has_browser_script": wf.has_browser_script(),
                "has_plugin_invoke": wf.has_plugin_invoke(),
                "has_ai_step": wf.has_ai_step(),
                "issues": report.issues,
            });
            render_outcome(opts, data, exit_code, |val| {
                if val.get("valid").and_then(Value::as_bool) == Some(true) {
                    format!(
                        "VALID: workflow '{}' ({})",
                        val["workflow_id"].as_str().unwrap_or(""),
                        val["mode"].as_str().unwrap_or("")
                    )
                } else {
                    let mut out = format!(
                        "INVALID: workflow '{}'\n",
                        val["workflow_id"].as_str().unwrap_or("")
                    );
                    if let Some(issues) = val.get("issues").and_then(Value::as_array) {
                        for issue in issues {
                            let code = issue["code"].as_str().unwrap_or("error");
                            let field = issue["field"].as_str().unwrap_or("");
                            let msg = issue["message"].as_str().unwrap_or("");
                            let _ = writeln!(out, "  - [{code}] {field}: {msg}");
                        }
                    }
                    out
                }
            })
        }
        WorkflowCliOp::List { enabled_only } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let records = svc
                .list_workflows(None, None, enabled_only)
                .map_err(map_wf_err)?;
            let workflows: Vec<Value> = records
                .iter()
                .map(|r| enrich_record_json(&svc, r))
                .collect();
            let data = json!({
                "data_dir": data_dir.display().to_string(),
                "runtime": FABUSHI_INTERNAL_RUNTIME,
                "workflows": workflows,
                "total": workflows.len(),
            });
            render_outcome(opts, data, 0, |val| {
                let mut out = String::new();
                let list = val
                    .get("workflows")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if list.is_empty() {
                    return "No workflows found.\n".to_string();
                }
                for wf in list {
                    let id = wf["workflow_id"].as_str().unwrap_or("");
                    let name = wf["name"].as_str().unwrap_or("");
                    let kind = wf["kind_label"]
                        .as_str()
                        .or_else(|| wf["mode"].as_str())
                        .unwrap_or("");
                    let state = if wf["enabled"].as_bool().unwrap_or(false) {
                        "enabled"
                    } else {
                        "paused"
                    };
                    let next = wf["next_run_formatted"].as_str().unwrap_or("manual");
                    let chat_note = match (
                        wf["deliver_to_chat"].as_bool().unwrap_or(false),
                        wf["target_chat_id"].as_i64(),
                    ) {
                        (true, Some(cid)) => format!("\tchat={cid}"),
                        _ => String::new(),
                    };
                    let plugin_note = match wf["source_plugin_app_id"].as_str() {
                        Some(app_id) if !app_id.trim().is_empty() => {
                            if wf["has_plugin_ui"].as_bool().unwrap_or(false) {
                                format!("\tplugin={app_id}+ui")
                            } else {
                                format!("\tplugin={app_id}")
                            }
                        }
                        _ => String::new(),
                    };
                    let _ = writeln!(
                        out,
                        "{id}\t{state}\t{kind}\t{next}\t{name}{chat_note}{plugin_note}"
                    );
                }
                out
            })
        }
        WorkflowCliOp::Show { workflow_id } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let rec = svc
                .get_workflow(&workflow_id)
                .map_err(map_wf_err)?
                .ok_or_else(|| {
                    CliError::Validation(format!("Workflow '{workflow_id}' not found"))
                })?;
            let runs = svc.list_runs(Some(&workflow_id), 10).unwrap_or_default();
            let next_runs = rec
                .schedule
                .as_ref()
                .filter(|_| rec.enabled)
                .and_then(|s| svc.preview_schedule(s, 3).ok())
                .unwrap_or_default();
            let node_summaries: Vec<Value> = rec
                .workflow
                .nodes
                .iter()
                .map(|node| {
                    let mut entry = json!({
                        "id": node.id,
                        "title": node.title,
                        "kind": node.kind.kind_name(),
                        "depends_on": node.depends_on,
                        "summary": format_flow_node_summary(node),
                    });
                    if let FlowNodeKind::AiStep {
                        bound_plugin_app_ids,
                        bound_plugin_automation_id,
                        ..
                    } = &node.kind
                    {
                        if let Some(obj) = entry.as_object_mut() {
                            if !bound_plugin_app_ids.is_empty() {
                                obj.insert(
                                    "bound_plugin_app_ids".to_string(),
                                    json!(bound_plugin_app_ids),
                                );
                            }
                            if let Some(aid) = bound_plugin_automation_id {
                                obj.insert(
                                    "bound_plugin_automation_id".to_string(),
                                    json!(aid),
                                );
                            }
                        }
                    }
                    entry
                })
                .collect();
            let mut dto = enrich_record_json(&svc, &rec);
            if let Some(obj) = dto.as_object_mut() {
                obj.insert("node_summaries".to_string(), json!(node_summaries));
                obj.insert("runs".to_string(), json!(runs));
                obj.insert("next_runs".to_string(), json!(next_runs));
            }
            render_outcome(opts, dto, 0, |val| render_workflow_show_text(&rec, val))
        }
        WorkflowCliOp::Create {
            workflow_id,
            name,
            description,
            script_file,
            inline_script,
            interpreter,
            program,
            args,
            cwd,
            timeout_secs,
            workflow_file,
            computer_app_file,
            computer_steps_json,
            target_app,
            computer_node_id,
            prompt,
            model,
            max_tokens,
            mode,
            cron,
            delay_secs,
            run_at_ms,
            timezone,
            misfire,
            target_chat_id,
            deliver_to_chat,
            enabled,
        } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let cli_schedule = build_cli_schedule(cron, delay_secs, run_at_ms, timezone)?;
            let cli_misfire = parse_misfire_opt(misfire.as_deref())?;

            let record = if let Some(wf_path) = workflow_file {
                let loaded = load_workflow_spec_file(&wf_path)?;
                let mut wf = loaded.workflow;
                if let Some(id) = workflow_id {
                    wf.workflow_id = id;
                }
                if let Some(n) = name {
                    wf.name = n;
                }
                if let Some(d) = description {
                    wf.description = d;
                }
                let eff_mode = match mode.as_deref() {
                    Some(raw) => WorkflowExecutionMode::parse(raw).ok_or_else(|| {
                        CliError::Validation(format!("Invalid --mode '{raw}'"))
                    })?,
                    None => loaded.mode.unwrap_or(WorkflowExecutionMode::ZeroTokenWorkflow),
                };
                let eff_sched = cli_schedule.or(loaded.schedule);
                let eff_misfire = if misfire.is_some() {
                    cli_misfire
                } else {
                    loaded.misfire_policy.unwrap_or_default()
                };
                let eff_enabled = if !enabled {
                    false
                } else {
                    loaded.enabled.unwrap_or(true)
                };
                let eff_chat = target_chat_id.or(loaded.target_chat_id);
                let eff_deliver = deliver_to_chat
                    .or(loaded.deliver_to_chat)
                    .unwrap_or(eff_chat.is_some());
                svc.create_workflow(CreateWorkflowInput {
                    owner_bot_id: None,
                    owner_user_id: None,
                    target_chat_id: eff_chat,
                    deliver_to_chat: eff_deliver,
                    mode: eff_mode,
                    workflow: wf,
                    schedule: eff_sched,
                    misfire_policy: eff_misfire,
                    enabled: eff_enabled,
                    source_plugin_app_id: None,
                    source_plugin_automation_id: None,
                    has_plugin_ui: false,
                })
                .map_err(map_wf_err)?
            } else if computer_app_file.is_some() || computer_steps_json.is_some() {
                let eff_deliver = deliver_to_chat.unwrap_or(target_chat_id.is_some());
                let desc = description.unwrap_or_default();
                let app = if let Some(app_path) = computer_app_file {
                    let raw = read_text_file_or_stdin(&app_path)?;
                    serde_json::from_str::<ComputerScriptApp>(&raw).map_err(|e| {
                        CliError::Validation(format!(
                            "Invalid ComputerScriptApp JSON in '{}': {e}",
                            app_path.display()
                        ))
                    })?
                } else {
                    let steps_raw = computer_steps_json.unwrap_or_default();
                    let raw_text = if let Some(file_path) = steps_raw.strip_prefix('@') {
                        read_text_file_or_stdin(Path::new(file_path))?
                    } else {
                        steps_raw
                    };
                    let steps: Vec<ComputerStep> = serde_json::from_str(&raw_text).map_err(|e| {
                        CliError::Validation(format!("Invalid --computer-steps JSON array: {e}"))
                    })?;
                    let app_name = name
                        .clone()
                        .unwrap_or_else(|| "Fabushi Computer Workflow".to_string());
                    distill_computer_steps_to_app(
                        None,
                        app_name,
                        desc.clone(),
                        target_app,
                        computer_node_id,
                        steps,
                        Vec::new(),
                    )
                    .map_err(CliError::Validation)?
                };
                let wf_name = name.unwrap_or_else(|| app.name.clone());
                svc.create_computer_script_workflow(QuickComputerWorkflowRequest {
                    workflow_id,
                    name: wf_name,
                    description: desc,
                    owner_bot_id: None,
                    owner_user_id: None,
                    target_chat_id,
                    deliver_to_chat: eff_deliver,
                    app,
                    params: BTreeMap::new(),
                    auto_checkpoint_on_blocked: true,
                    schedule: cli_schedule,
                    misfire_policy: cli_misfire,
                    enabled,
                })
                .map_err(map_wf_err)?
            } else if let Some(prompt_text) = prompt {
                let wf_name = name.ok_or_else(|| {
                    CliError::Usage("Missing required --name <name> for --prompt workflow".into())
                })?;
                let eff_deliver = deliver_to_chat.unwrap_or(target_chat_id.is_some());
                let wf_id = workflow_id.unwrap_or_else(|| {
                    let nanos = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    format!("wf_ai_{nanos}")
                });
                let trigger_src = if cli_schedule.is_some() {
                    "schedule"
                } else {
                    "manual"
                };
                let mut wf = DurableWorkflow::ai_prompt(
                    wf_id,
                    wf_name,
                    trigger_src,
                    prompt_text,
                    model,
                    max_tokens,
                );
                if let Some(d) = description.filter(|s| !s.trim().is_empty()) {
                    wf.description = d;
                }
                let eff_mode = match mode.as_deref() {
                    Some(raw) => WorkflowExecutionMode::parse(raw).ok_or_else(|| {
                        CliError::Validation(format!("Invalid --mode '{raw}'"))
                    })?,
                    None => WorkflowExecutionMode::AiPrompt,
                };
                svc.create_workflow(CreateWorkflowInput {
                    owner_bot_id: None,
                    owner_user_id: None,
                    target_chat_id,
                    deliver_to_chat: eff_deliver,
                    mode: eff_mode,
                    workflow: wf,
                    schedule: cli_schedule,
                    misfire_policy: cli_misfire,
                    enabled,
                    source_plugin_app_id: None,
                    source_plugin_automation_id: None,
                    has_plugin_ui: false,
                })
                .map_err(map_wf_err)?
            } else {
                let wf_name = name.ok_or_else(|| {
                    CliError::Usage(
                        "Missing required --name <name> (or pass --file <workflow.json> / --computer-app <app.json>)"
                            .into(),
                    )
                })?;

                let (final_inline, final_interp, final_prog) = if let Some(sf) = script_file {
                    let content = std::fs::read_to_string(&sf).map_err(|e| {
                        CliError::Validation(format!(
                            "Failed to read --script-file '{}': {e}",
                            sf.display()
                        ))
                    })?;
                    let inferred = interpreter
                        .clone()
                        .or_else(|| infer_interpreter_from_file(&sf, &content).map(str::to_string));
                    if let Some(interp) = inferred {
                        (Some(content), Some(interp), None)
                    } else {
                        (None, None, Some(sf.to_string_lossy().to_string()))
                    }
                } else {
                    (inline_script, interpreter, program)
                };

                if final_inline.is_none() && final_prog.is_none() {
                    return Err(CliError::Usage(
                        "Provide --inline <code>, --script-file <path>, --program <bin>, --computer-app <path>, --computer-steps <json>, --prompt <text>, or --file <workflow.json>"
                            .into(),
                    ));
                }

                let eff_deliver = deliver_to_chat.unwrap_or(target_chat_id.is_some());
                svc.create_quick_script_workflow(QuickScriptWorkflowRequest {
                    workflow_id,
                    name: wf_name,
                    description: description.unwrap_or_default(),
                    owner_bot_id: None,
                    owner_user_id: None,
                    target_chat_id,
                    deliver_to_chat: eff_deliver,
                    interpreter: final_interp,
                    inline_script: final_inline,
                    program: final_prog,
                    args,
                    cwd,
                    env: BTreeMap::new(),
                    timeout_secs,
                    schedule: cli_schedule,
                    misfire_policy: cli_misfire,
                    enabled,
                })
                .map_err(map_wf_err)?
            };

            let data = enrich_record_json(&svc, &record);
            render_outcome(opts, data, 0, |val| {
                format!(
                    "Created workflow '{}' ({}) kind={} next_run={}\n",
                    val["workflow_id"].as_str().unwrap_or(""),
                    val["name"].as_str().unwrap_or(""),
                    val["kind_label"]
                        .as_str()
                        .or_else(|| val["mode"].as_str())
                        .unwrap_or(""),
                    val["next_run_formatted"].as_str().unwrap_or("manual"),
                )
            })
        }
        WorkflowCliOp::Run {
            workflow_id,
            dry_run,
            inputs,
        } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let report = svc
                .run_workflow_now(&workflow_id, dry_run, inputs)
                .await
                .map_err(map_wf_err)?;
            let exit_code = if report.status == WorkflowRunStatus::Failed {
                1
            } else {
                0
            };
            let mut data = serde_json::to_value(&report).map_err(|e| {
                CliError::Execution(format!("Failed to serialize WorkflowRunReport: {e}"))
            })?;
            if let Some(obj) = data.as_object_mut() {
                obj.insert(
                    "skipped".to_string(),
                    Value::Bool(report.status == WorkflowRunStatus::Skipped),
                );
                obj.insert(
                    "needs_takeover".to_string(),
                    Value::Bool(report.status == WorkflowRunStatus::PausedForTakeover),
                );
            }
            render_outcome(opts, data, exit_code, |val| {
                let status = val["status"].as_str().unwrap_or("");
                let mut out = format!(
                    "Run {} workflow={} status={} dry_run={} tokens={} duration_ms={} runtime={}\n",
                    val["run_id"].as_str().unwrap_or(""),
                    val["workflow_id"].as_str().unwrap_or(""),
                    status,
                    val["dry_run"].as_bool().unwrap_or(false),
                    val["llm_tokens_used"].as_u64().unwrap_or(0),
                    val["duration_ms"].as_u64().unwrap_or(0),
                    val["runtime"].as_str().unwrap_or(FABUSHI_INTERNAL_RUNTIME),
                );
                if status == "skipped" {
                    let _ = writeln!(
                        out,
                        "  SKIPPED (exit 10, no-op — no changes detected, no notification sent)"
                    );
                } else if status == "paused_for_takeover" {
                    let reason = val["pending_takeover"]["reason"]
                        .as_str()
                        .unwrap_or("Human interaction required");
                    let url_note = val["pending_takeover"]["page_url"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(|u| format!(" ({u})"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "  PAUSED_FOR_TAKEOVER (exit 20): {reason}{url_note}"
                    );
                }
                if let Some(traces) = val.get("traces").and_then(Value::as_array) {
                    for trace in traces {
                        let nid = trace["node_id"].as_str().unwrap_or("");
                        let st = trace["status"].as_str().unwrap_or("");
                        let _ = writeln!(out, "  [{st}] {nid}");
                        if let Some(stdout) = trace.get("stdout_preview").and_then(Value::as_str) {
                            if !stdout.trim().is_empty() {
                                let _ = writeln!(out, "    stdout: {}", stdout.trim());
                            }
                        }
                        if let Some(err) = trace.get("error").and_then(Value::as_str) {
                            let _ = writeln!(out, "    error: {err}");
                        }
                    }
                }
                out
            })
        }
        WorkflowCliOp::Pause { workflow_id } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let rec = svc.pause_workflow(&workflow_id).map_err(map_wf_err)?;
            let data = enrich_record_json(&svc, &rec);
            render_outcome(opts, data, 0, |val| {
                format!(
                    "Paused workflow '{}'\n",
                    val["workflow_id"].as_str().unwrap_or("")
                )
            })
        }
        WorkflowCliOp::Resume { workflow_id } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let rec = svc.resume_workflow(&workflow_id).map_err(map_wf_err)?;
            let data = enrich_record_json(&svc, &rec);
            render_outcome(opts, data, 0, |val| {
                format!(
                    "Resumed workflow '{}' next_run={}\n",
                    val["workflow_id"].as_str().unwrap_or(""),
                    val["next_run_formatted"].as_str().unwrap_or("manual"),
                )
            })
        }
        WorkflowCliOp::Delete { workflow_id } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let deleted = svc.delete_workflow(&workflow_id).map_err(map_wf_err)?;
            let data = json!({
                "workflow_id": workflow_id,
                "deleted": deleted,
            });
            render_outcome(opts, data, 0, |val| {
                format!(
                    "Deleted workflow '{}': {}\n",
                    val["workflow_id"].as_str().unwrap_or(""),
                    val["deleted"].as_bool().unwrap_or(false),
                )
            })
        }
        WorkflowCliOp::Runs { workflow_id, limit } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let _ = svc
                .get_workflow(&workflow_id)
                .map_err(map_wf_err)?
                .ok_or_else(|| {
                    CliError::Validation(format!("Workflow '{workflow_id}' not found"))
                })?;
            let runs = svc
                .list_runs(Some(&workflow_id), limit)
                .map_err(map_wf_err)?;
            let data = json!({
                "workflow_id": workflow_id,
                "runs": runs,
                "total": runs.len(),
            });
            render_outcome(opts, data, 0, |val| {
                let mut out = String::new();
                let list = val
                    .get("runs")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if list.is_empty() {
                    return "No runs recorded.\n".to_string();
                }
                for r in list {
                    let rid = r["run_id"].as_str().unwrap_or("");
                    let st = r["status"].as_str().unwrap_or("");
                    let dry = r["dry_run"].as_bool().unwrap_or(false);
                    let toks = r["llm_tokens_used"].as_u64().unwrap_or(0);
                    let extra = match st {
                        "skipped" => "\tno_op(exit=10)".to_string(),
                        "paused_for_takeover" => {
                            let reason = r["pending_takeover"]["reason"]
                                .as_str()
                                .unwrap_or("needs_human");
                            format!("\ttakeover(exit=20)={reason}")
                        }
                        _ => String::new(),
                    };
                    let _ = writeln!(out, "{rid}\t{st}\tdry_run={dry}\ttokens={toks}{extra}");
                }
                out
            })
        }
        WorkflowCliOp::Package {
            workflow_id,
            out_path,
            skill_file,
            ui_html_file,
            ui_schema_file,
        } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let rec = svc
                .get_workflow(&workflow_id)
                .map_err(map_wf_err)?
                .ok_or_else(|| {
                    CliError::Validation(format!("Workflow '{workflow_id}' not found"))
                })?;
            let skill_markdown = match skill_file {
                Some(path) => Some(read_text_file_or_stdin(&path)?),
                None => Some(format!(
                    "---\nname: {}\ndescription: {}\n---\n\n# {}\n\n{}\n",
                    rec.workflow_id,
                    if rec.description.trim().is_empty() {
                        format!("Fabushi automation plugin for {}", rec.name)
                    } else {
                        rec.description.clone()
                    },
                    rec.name,
                    if rec.description.trim().is_empty() {
                        "Standard Fabushi zero-token automation plugin (`fabushi.automation/v1`)."
                    } else {
                        rec.description.as_str()
                    },
                )),
            };
            let ui_html = match ui_html_file {
                Some(path) => Some(read_text_file_or_stdin(&path)?),
                None => None,
            };
            let ui_schema = match ui_schema_file {
                Some(path) => {
                    let raw = read_text_file_or_stdin(&path)?;
                    let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
                        CliError::Validation(format!(
                            "Invalid --ui-schema JSON in '{}': {e}",
                            path.display()
                        ))
                    })?;
                    Some(parsed)
                }
                None => None,
            };

            let packaged =
                package_workflow_record_as_plugin(&rec, skill_markdown, ui_html, ui_schema, None)
                    .map_err(|e| {
                        CliError::Validation(format!(
                            "Failed packaging workflow '{workflow_id}' as .zip plugin: {e}"
                        ))
                    })?;

            if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CliError::Execution(format!(
                        "Failed creating parent directory '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
            fabushi_harness::atomic_io::write_file_atomic(&out_path, &packaged.zip_bytes, false)
                .map_err(|e| {
                    CliError::Execution(format!(
                        "Failed writing plugin archive '{}': {e}",
                        out_path.display()
                    ))
                })?;

            let data = json!({
                "workflow_id": rec.workflow_id,
                "app_id": packaged.manifest.id,
                "slug": packaged.manifest.slug,
                "name": packaged.manifest.name,
                "version": packaged.manifest.version,
                "out_path": out_path.display().to_string(),
                "package_sha256": packaged.package_sha256,
                "file_count": packaged.file_count,
                "size_bytes": packaged.zip_bytes.len(),
                "requires_desktop": packaged.requires_desktop,
                "has_ui": packaged.has_ui,
            });
            render_outcome(opts, data, 0, |val| {
                format!(
                    "Packaged workflow '{}' -> {} (app_id={}, files={}, sha256={}, ui={}, desktop_only={})\n",
                    val["workflow_id"].as_str().unwrap_or(""),
                    val["out_path"].as_str().unwrap_or(""),
                    val["app_id"].as_str().unwrap_or(""),
                    val["file_count"].as_u64().unwrap_or(0),
                    val["package_sha256"].as_str().unwrap_or(""),
                    val["has_ui"].as_bool().unwrap_or(false),
                    val["requires_desktop"].as_bool().unwrap_or(false),
                )
            })
        }
        WorkflowCliOp::Kv { workflow_id, kv_op } => {
            let svc = open_local_workflow_service(&data_dir)?;
            let store = svc.engine().state_store();
            match kv_op {
                WorkflowKvOp::Get { key } => {
                    let found_val = store.kv_get(&workflow_id, &key).map_err(|e| {
                        CliError::Execution(format!(
                            "Failed to read workflow KV '{workflow_id}:{key}': {e}"
                        ))
                    })?;
                    let found = found_val.is_some();
                    let data = json!({
                        "workflow_id": workflow_id,
                        "key": key,
                        "found": found,
                        "value": found_val,
                    });
                    render_outcome(opts, data, 0, |val| {
                        if val["found"].as_bool() != Some(true) {
                            return String::new();
                        }
                        match &val["value"] {
                            Value::String(s) => format!("{s}\n"),
                            other => format!("{other}\n"),
                        }
                    })
                }
                WorkflowKvOp::Set {
                    key,
                    raw_value,
                    force_string,
                } => {
                    let value = if force_string {
                        Value::String(raw_value)
                    } else {
                        serde_json::from_str::<Value>(&raw_value)
                            .unwrap_or(Value::String(raw_value))
                    };
                    store.kv_set(&workflow_id, &key, &value).map_err(|e| {
                        CliError::Execution(format!(
                            "Failed to write workflow KV '{workflow_id}:{key}': {e}"
                        ))
                    })?;
                    let data = json!({
                        "workflow_id": workflow_id,
                        "key": key,
                        "stored": true,
                        "value": value,
                    });
                    render_outcome(opts, data, 0, |val| {
                        format!(
                            "OK {}:{}\n",
                            val["workflow_id"].as_str().unwrap_or(""),
                            val["key"].as_str().unwrap_or(""),
                        )
                    })
                }
                WorkflowKvOp::List => {
                    let entries = store.kv_snapshot(&workflow_id).map_err(|e| {
                        CliError::Execution(format!(
                            "Failed to list workflow KV for '{workflow_id}': {e}"
                        ))
                    })?;
                    let total = entries.len();
                    let data = json!({
                        "workflow_id": workflow_id,
                        "entries": entries,
                        "total": total,
                    });
                    render_outcome(opts, data, 0, |val| {
                        let mut out = String::new();
                        if let Some(obj) = val.get("entries").and_then(Value::as_object) {
                            if obj.is_empty() {
                                return "No workflow KV entries.\n".to_string();
                            }
                            for (k, v) in obj {
                                let rendered = match v {
                                    Value::String(s) => s.clone(),
                                    other => other.to_string(),
                                };
                                let _ = writeln!(out, "{k}\t{rendered}");
                            }
                        }
                        out
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_cli_with_args_outcome;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    #[tokio::test]
    async fn cli_workflow_create_validate_run_and_schedule_preview_end_to_end() {
        let td = tempfile::Builder::new()
            .prefix("fabushi_cli_wf_")
            .tempdir()
            .expect("tempdir");
        let data_dir = td.path().display().to_string();

        // 1. schedule-preview for monthly 1st 09:00 Asia/Shanghai
        let prev = run_cli_with_args_outcome(&args(&[
            "workflow",
            "schedule-preview",
            "0 9 1 * *",
            "--tz",
            "Asia/Shanghai",
            "--count",
            "4",
            "--json",
        ]))
        .await
        .expect("schedule-preview");
        assert_eq!(prev.exit_code, 0);
        let prev_val: Value = serde_json::from_str(&prev.stdout).expect("preview json");
        assert_eq!(prev_val["success"], true);
        assert_eq!(prev_val["data"]["count"], 4);
        assert!(
            prev_val["data"]["runs"][0]["rfc3339"]
                .as_str()
                .unwrap()
                .contains("+08:00")
        );

        // 2. create a zero-token inline script workflow with monthly schedule
        let created = run_cli_with_args_outcome(&args(&[
            "workflow",
            "create",
            "--data-dir",
            &data_dir,
            "--name",
            "Monthly Tax Check",
            "--interpreter",
            "sh",
            "--inline",
            "echo CLI_WORKFLOW_OK:$FABUSHI_WORKFLOW_DRY_RUN",
            "--cron",
            "0 9 1 * *",
            "--tz",
            "Asia/Shanghai",
            "--json",
        ]))
        .await
        .expect("workflow create");
        assert_eq!(created.exit_code, 0);
        let created_val: Value = serde_json::from_str(&created.stdout).expect("create json");
        let wf_id = created_val["data"]["workflow_id"]
            .as_str()
            .expect("workflow_id")
            .to_string();
        assert_eq!(created_val["data"]["mode"], "zero_token_script");
        assert!(created_val["data"]["next_run_at_ms"].as_i64().is_some());

        // 3. list & show return the created workflow
        let listed = run_cli_with_args_outcome(&args(&[
            "workflow",
            "list",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow list");
        assert_eq!(listed.exit_code, 0);
        let list_val: Value = serde_json::from_str(&listed.stdout).expect("list json");
        assert_eq!(list_val["data"]["total"], 1);

        let shown = run_cli_with_args_outcome(&args(&[
            "workflow",
            "show",
            &wf_id,
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow show");
        assert_eq!(shown.exit_code, 0);
        let show_val: Value = serde_json::from_str(&shown.stdout).expect("show json");
        assert_eq!(show_val["data"]["workflow_id"], wf_id);

        // 4. dry-run and live run execute internally at 0 LLM tokens
        let dry = run_cli_with_args_outcome(&args(&[
            "workflow",
            "run",
            &wf_id,
            "--dry-run",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow dry-run");
        assert_eq!(dry.exit_code, 0);
        let dry_val: Value = serde_json::from_str(&dry.stdout).expect("dry json");
        assert_eq!(dry_val["data"]["dry_run"], true);
        assert_eq!(dry_val["data"]["llm_tokens_used"], 0);
        assert_eq!(dry_val["data"]["runtime"], FABUSHI_INTERNAL_RUNTIME);

        let live = run_cli_with_args_outcome(&args(&[
            "workflow",
            "run",
            &wf_id,
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow live run");
        assert_eq!(live.exit_code, 0);
        let live_val: Value = serde_json::from_str(&live.stdout).expect("live json");
        assert_eq!(live_val["data"]["status"], "completed");
        assert_eq!(live_val["data"]["llm_tokens_used"], 0);
        let stdout_combined = live_val["data"]["traces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("stdout_preview").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            stdout_combined.contains("CLI_WORKFLOW_OK:0"),
            "expected script output, got: {stdout_combined}"
        );

        // 5. runs history, pause, resume, delete
        let runs_out = run_cli_with_args_outcome(&args(&[
            "workflow",
            "runs",
            &wf_id,
            "--limit",
            "5",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow runs");
        assert_eq!(runs_out.exit_code, 0);
        let runs_val: Value = serde_json::from_str(&runs_out.stdout).expect("runs json");
        assert_eq!(runs_val["data"]["total"], 2);

        let paused = run_cli_with_args_outcome(&args(&[
            "workflow",
            "pause",
            &wf_id,
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow pause");
        assert_eq!(paused.exit_code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&paused.stdout).unwrap()["data"]["enabled"],
            false
        );

        let resumed = run_cli_with_args_outcome(&args(&[
            "workflow",
            "resume",
            &wf_id,
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow resume");
        assert_eq!(resumed.exit_code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&resumed.stdout).unwrap()["data"]["enabled"],
            true
        );

        // 6. validate catches forbidden external OS scheduler (launchctl) with exit_code=2
        let bad_wf_path = td.path().join("bad_launchd_workflow.json");
        let bad_wf = DurableWorkflow::inline_script(
            "wf_bad_timer",
            "Bad Timer",
            "schedule",
            "sh",
            "launchctl bootstrap gui/501 ~/Library/LaunchAgents/bad.plist",
            Vec::new(),
            BTreeMap::new(),
            None,
        );
        std::fs::write(&bad_wf_path, serde_json::to_string_pretty(&bad_wf).unwrap())
            .expect("write bad workflow json");
        let validated = run_cli_with_args_outcome(&args(&[
            "workflow",
            "validate",
            &bad_wf_path.display().to_string(),
            "--json",
        ]))
        .await
        .expect("workflow validate");
        assert_eq!(validated.exit_code, 2);
        let val_json: Value = serde_json::from_str(&validated.stdout).expect("validate json");
        assert_eq!(val_json["data"]["valid"], false);
        assert!(
            val_json["data"]["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["code"] == "external_os_scheduler_forbidden")
        );

        let deleted = run_cli_with_args_outcome(&args(&[
            "workflow",
            "delete",
            &wf_id,
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow delete");
        assert_eq!(deleted.exit_code, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&deleted.stdout).unwrap()["data"]["deleted"],
            true
        );
    }

    #[test]
    fn cli_workflow_parser_supports_all_subcommands_and_help() {
        let registry = crate::registry::build_default_registry();
        let schema = crate::registry::default_cli_schema(&registry);

        let parsed_create = crate::cli_parser::parse_args(
            &args(&[
                "workflow",
                "create",
                "--name",
                "Tax Script",
                "--script-file",
                "/tmp/tax.py",
                "--interpreter",
                "python3",
                "--cron",
                "0 9 1 * *",
                "--tz",
                "Asia/Shanghai",
                "--json",
            ]),
            &registry,
            &schema,
            None,
        )
        .expect("parse create");
        assert!(matches!(
            parsed_create.command,
            CliCommand::Workflow(WorkflowCliCommand {
                op: WorkflowCliOp::Create {
                    name: Some(ref n),
                    interpreter: Some(ref interp),
                    cron: Some(ref c),
                    timezone: Some(ref tz),
                    ..
                },
                ..
            }) if n == "Tax Script" && interp == "python3" && c == "0 9 1 * *" && tz == "Asia/Shanghai"
        ));

        let parsed_run = crate::cli_parser::parse_args(
            &args(&["workflow", "run", "wf_123", "--dry-run", "--json"]),
            &registry,
            &schema,
            None,
        )
        .expect("parse run");
        assert!(matches!(
            parsed_run.command,
            CliCommand::Workflow(WorkflowCliCommand {
                op: WorkflowCliOp::Run {
                    ref workflow_id,
                    dry_run: true,
                    ..
                },
                ..
            }) if workflow_id == "wf_123"
        ));

        let parsed_preview = crate::cli_parser::parse_args(
            &args(&[
                "workflow",
                "schedule-preview",
                "0 9 1 * *",
                "--tz",
                "Asia/Shanghai",
                "--count",
                "5",
            ]),
            &registry,
            &schema,
            None,
        )
        .expect("parse schedule-preview");
        assert!(matches!(
            parsed_preview.command,
            CliCommand::Workflow(WorkflowCliCommand {
                op: WorkflowCliOp::SchedulePreview {
                    ref cron,
                    timezone: Some(ref tz),
                    count: 5,
                },
                ..
            }) if cron == "0 9 1 * *" && tz == "Asia/Shanghai"
        ));

        let parsed_pre_acct = crate::cli_parser::parse_args(
            &args(&[
                "workflow",
                "--desktop-account",
                "a1b2c3d4e5f6_u10001",
                "list",
                "--json",
            ]),
            &registry,
            &schema,
            None,
        )
        .expect("parse pre-subcommand --desktop-account");
        assert!(matches!(
            parsed_pre_acct.command,
            CliCommand::Workflow(WorkflowCliCommand {
                data_dir: None,
                desktop_account: Some(ref slug),
                op: WorkflowCliOp::List { enabled_only: false },
            }) if slug == "a1b2c3d4e5f6_u10001"
        ));

        let parsed_post_acct = crate::cli_parser::parse_args(
            &args(&["workflow", "show", "wf_123", "--desktop-account=acct_42"]),
            &registry,
            &schema,
            None,
        )
        .expect("parse post-subcommand --desktop-account");
        assert!(matches!(
            parsed_post_acct.command,
            CliCommand::Workflow(WorkflowCliCommand {
                data_dir: None,
                desktop_account: Some(ref slug),
                op: WorkflowCliOp::Show { ref workflow_id },
            }) if slug == "acct_42" && workflow_id == "wf_123"
        ));

        for bad_slug in ["", ".", "..", "../escape", "a/b", r"a\b", "C:drive"] {
            let err = crate::cli_parser::parse_args(
                &args(&["workflow", "list", "--desktop-account", bad_slug]),
                &registry,
                &schema,
                None,
            )
            .expect_err("invalid --desktop-account slug must fail validation");
            assert!(
                matches!(err, CliError::Validation(_)),
                "expected Validation error for slug '{bad_slug}', got {err:?}"
            );
        }

        let help = crate::help::format_topic_help(&schema, Some("workflow")).expect("workflow help");
        assert!(help.contains("schedule-preview"));
        assert!(help.contains("validate"));
        assert!(help.contains("--dry-run"));
        assert!(help.contains("--desktop-account"));
        assert!(help.contains("last_desktop_data_dir.txt"));
    }

    #[test]
    fn cli_workflow_data_dir_resolution_precedence_and_desktop_discovery() {
        use std::collections::HashMap;

        let td = tempfile::Builder::new()
            .prefix("fabushi_cli_wf_resolve_")
            .tempdir()
            .expect("tempdir");
        let home = td.path().join("home");
        let primary_dir = home.join(".fabushi");
        let desktop_acct_dir = home
            .join(".config")
            .join("gpui_telegram")
            .join("accounts")
            .join("deadbeef1234_u42");
        let env_data_dir = td.path().join("env_data");
        let explicit_dir = td.path().join("explicit_data");
        std::fs::create_dir_all(&primary_dir).expect("mkdir primary");
        std::fs::create_dir_all(&desktop_acct_dir).expect("mkdir desktop account");

        let mut env: HashMap<String, String> = HashMap::new();
        env.insert("HOME".to_string(), home.display().to_string());

        // 1. Default without DB or breadcrumb resolves canonical ~/.fabushi.
        let resolved =
            resolve_workflow_data_dir_with_env(None, None, |k| env.get(k).cloned()).expect("default");
        assert_eq!(resolved, primary_dir);

        // 2. Breadcrumb pointing to a directory WITHOUT fabushi_state.db is ignored.
        let breadcrumb = primary_dir.join(LAST_DESKTOP_DATA_DIR_FILENAME);
        std::fs::write(&breadcrumb, format!("{}\n", desktop_acct_dir.display()))
            .expect("write breadcrumb");
        let resolved = resolve_workflow_data_dir_with_env(None, None, |k| env.get(k).cloned())
            .expect("breadcrumb without db");
        assert_eq!(resolved, primary_dir);

        // 3. Once Desktop's fabushi_state.db exists (and ~/.fabushi/fabushi_state.db does not),
        //    CLI auto-discovers the Desktop directory from last_desktop_data_dir.txt.
        std::fs::write(
            desktop_acct_dir.join(WORKFLOW_STATE_DB_FILENAME),
            b"placeholder",
        )
        .expect("touch desktop db");
        let resolved = resolve_workflow_data_dir_with_env(None, None, |k| env.get(k).cloned())
            .expect("breadcrumb discovery");
        assert_eq!(resolved, desktop_acct_dir);

        // 4. FABUSHI_DATA_DIR overrides breadcrumb discovery and canonical ~/.fabushi.
        env.insert(
            "FABUSHI_DATA_DIR".to_string(),
            env_data_dir.display().to_string(),
        );
        let resolved = resolve_workflow_data_dir_with_env(None, None, |k| env.get(k).cloned())
            .expect("env override");
        assert_eq!(resolved, env_data_dir);

        // 5. Explicit --desktop-account <slug> resolves ~/.config/gpui_telegram/accounts/<slug>
        //    even when FABUSHI_DATA_DIR is set, and respects GPUI_TELEGRAM_CONFIG_DIR.
        let resolved = resolve_workflow_data_dir_with_env(
            None,
            Some("deadbeef1234_u42"),
            |k| env.get(k).cloned(),
        )
        .expect("desktop account override");
        assert_eq!(resolved, desktop_acct_dir);

        let custom_cfg = td.path().join("custom_desktop_cfg");
        let mut custom_env = env.clone();
        custom_env.insert(
            "GPUI_TELEGRAM_CONFIG_DIR".to_string(),
            custom_cfg.display().to_string(),
        );
        let resolved = resolve_workflow_data_dir_with_env(
            None,
            Some("acct_99"),
            |k| custom_env.get(k).cloned(),
        )
        .expect("desktop account with custom config dir");
        assert_eq!(resolved, custom_cfg.join("accounts").join("acct_99"));

        // Windows USERPROFILE fallback works when HOME is absent.
        let mut win_env: HashMap<String, String> = HashMap::new();
        win_env.insert("USERPROFILE".to_string(), home.display().to_string());
        let resolved = resolve_workflow_data_dir_with_env(
            None,
            Some("deadbeef1234_u42"),
            |k| win_env.get(k).cloned(),
        )
        .expect("desktop account via USERPROFILE");
        assert_eq!(resolved, desktop_acct_dir);

        // Missing HOME/USERPROFILE/GPUI_TELEGRAM_CONFIG_DIR fails closed for --desktop-account.
        let empty_env: HashMap<String, String> = HashMap::new();
        let err = resolve_workflow_data_dir_with_env(
            None,
            Some("deadbeef1234_u42"),
            |k| empty_env.get(k).cloned(),
        )
        .expect_err("missing home must fail for --desktop-account");
        assert!(matches!(err, CliError::Validation(_)));

        // Invalid slug fails closed even if called directly.
        let err = resolve_workflow_data_dir_with_env(
            None,
            Some("../escape"),
            |k| env.get(k).cloned(),
        )
        .expect_err("traversal slug must fail");
        assert!(matches!(err, CliError::Validation(_)));

        // 6. Explicit --data-dir has highest precedence over everything.
        let resolved = resolve_workflow_data_dir_with_env(
            Some(&explicit_dir),
            Some("deadbeef1234_u42"),
            |k| env.get(k).cloned(),
        )
        .expect("explicit data-dir");
        assert_eq!(resolved, explicit_dir);

        // 7. Once canonical ~/.fabushi/fabushi_state.db exists, it takes precedence over
        //    last_desktop_data_dir.txt when neither --data-dir nor FABUSHI_DATA_DIR is set.
        env.remove("FABUSHI_DATA_DIR");
        std::fs::write(primary_dir.join(WORKFLOW_STATE_DB_FILENAME), b"placeholder")
            .expect("touch primary db");
        let resolved = resolve_workflow_data_dir_with_env(None, None, |k| env.get(k).cloned())
            .expect("canonical primary db wins");
        assert_eq!(resolved, primary_dir);
    }

    #[tokio::test]
    async fn cli_workflow_computer_script_delay_secs_and_delivery_metadata() {
        let td = tempfile::Builder::new()
            .prefix("fabushi_cli_wf_v234_")
            .tempdir()
            .expect("tempdir");
        let data_dir = td.path().display().to_string();

        // 1. schedule-preview with --delay-secs emits a OnceAt preview.
        let prev = run_cli_with_args_outcome(&args(&[
            "workflow",
            "schedule-preview",
            "--delay-secs",
            "60",
            "--json",
        ]))
        .await
        .expect("schedule-preview --delay-secs");
        assert_eq!(prev.exit_code, 0);
        let prev_val: Value = serde_json::from_str(&prev.stdout).expect("preview json");
        assert_eq!(prev_val["data"]["schedule"]["kind"], "once_at");
        assert_eq!(prev_val["data"]["count"], 1);

        // 2. Create a 0-token computer_script workflow with --delay-secs & chat delivery metadata.
        let created = run_cli_with_args_outcome(&args(&[
            "workflow",
            "create",
            "--data-dir",
            &data_dir,
            "--name",
            "Desktop Numbers Export",
            "--target-app",
            "Numbers",
            "--computer-steps",
            r#"[{"kind":"launch_app","app_name":"Numbers"},{"kind":"hotkey","keys":["cmd","s"]}]"#,
            "--delay-secs",
            "120",
            "--target-chat-id",
            "42",
            "--deliver-to-chat",
            "--json",
        ]))
        .await
        .expect("create computer_script workflow");
        assert_eq!(created.exit_code, 0);
        let created_val: Value = serde_json::from_str(&created.stdout).expect("created json");
        let wf_id = created_val["data"]["workflow_id"]
            .as_str()
            .expect("workflow_id")
            .to_string();
        assert_eq!(created_val["data"]["kind_label"], "computer_script");
        assert_eq!(created_val["data"]["zero_token"], true);
        assert_eq!(created_val["data"]["has_computer_script"], true);
        assert_eq!(created_val["data"]["target_chat_id"], 42);
        assert_eq!(created_val["data"]["deliver_to_chat"], true);
        assert_eq!(created_val["data"]["schedule"]["kind"], "once_at");

        // 3. List in text output displays computer_script kind and chat=42.
        let listed_text = run_cli_with_args_outcome(&args(&[
            "workflow",
            "list",
            "--data-dir",
            &data_dir,
            "--output",
            "text",
        ]))
        .await
        .expect("list text");
        assert_eq!(listed_text.exit_code, 0);
        assert!(listed_text.stdout.contains(&wf_id));
        assert!(listed_text.stdout.contains("computer_script"));
        assert!(listed_text.stdout.contains("chat=42"));

        // 4. Create an ai_prompt workflow with --prompt & --delay-secs.
        let ai_created = run_cli_with_args_outcome(&args(&[
            "workflow",
            "create",
            "--data-dir",
            &data_dir,
            "--name",
            "Morning Digest",
            "--prompt",
            "Summarize unread tasks",
            "--delay-secs",
            "45",
            "--target-chat-id",
            "42",
            "--json",
        ]))
        .await
        .expect("create ai_prompt workflow");
        assert_eq!(ai_created.exit_code, 0);
        let ai_val: Value = serde_json::from_str(&ai_created.stdout).expect("ai json");
        assert_eq!(ai_val["data"]["mode"], "ai_prompt");
        assert_eq!(ai_val["data"]["has_ai_step"], true);
        assert_eq!(ai_val["data"]["target_chat_id"], 42);
        assert_eq!(ai_val["data"]["deliver_to_chat"], true);
    }

    #[tokio::test]
    async fn cli_workflow_kv_get_set_list_isolated_state() {
        let td = tempfile::Builder::new()
            .prefix("fabushi_cli_wf_kv_")
            .tempdir()
            .expect("tempdir");
        let data_dir = td.path().display().to_string();

        // 1. Get missing key returns found=false and empty text output.
        let miss = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "get",
            "wf_alpha",
            "cursor",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("kv get missing");
        assert_eq!(miss.exit_code, 0);
        let miss_val: Value = serde_json::from_str(&miss.stdout).expect("miss json");
        assert_eq!(miss_val["data"]["found"], false);
        assert_eq!(miss_val["data"]["value"], Value::Null);

        // 2. Set string cursor and structured JSON object.
        let set_cursor = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "set",
            "wf_alpha",
            "cursor",
            "2026-12-11T08:00:00Z",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("kv set cursor");
        assert_eq!(set_cursor.exit_code, 0);
        let set_val: Value = serde_json::from_str(&set_cursor.stdout).expect("set json");
        assert_eq!(set_val["data"]["stored"], true);
        assert_eq!(set_val["data"]["value"], "2026-12-11T08:00:00Z");

        let set_json = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "set",
            "wf_alpha",
            "seen_ids",
            r#"["id1","id2"]"#,
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("kv set json");
        assert_eq!(set_json.exit_code, 0);

        let set_forced_str = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "set",
            "wf_alpha",
            "raw_num",
            "00123",
            "--string",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("kv set --string");
        assert_eq!(set_forced_str.exit_code, 0);
        let forced_val: Value = serde_json::from_str(&set_forced_str.stdout).expect("forced json");
        assert_eq!(forced_val["data"]["value"], "00123");

        // 3. Get in text mode returns clean raw string for scripts.
        let get_txt = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "get",
            "wf_alpha",
            "cursor",
            "--data-dir",
            &data_dir,
            "--output",
            "text",
        ]))
        .await
        .expect("kv get text");
        assert_eq!(get_txt.exit_code, 0);
        assert_eq!(get_txt.stdout, "2026-12-11T08:00:00Z\n");

        // 4. List returns all 3 keys for wf_alpha and 0 for isolated wf_beta.
        let list_alpha = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "list",
            "wf_alpha",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("kv list alpha");
        assert_eq!(list_alpha.exit_code, 0);
        let list_val: Value = serde_json::from_str(&list_alpha.stdout).expect("list json");
        assert_eq!(list_val["data"]["total"], 3);
        assert_eq!(list_val["data"]["entries"]["seen_ids"], json!(["id1", "id2"]));

        let list_beta = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "list",
            "wf_beta",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("kv list beta");
        assert_eq!(list_beta.exit_code, 0);
        let beta_val: Value = serde_json::from_str(&list_beta.stdout).expect("beta json");
        assert_eq!(beta_val["data"]["total"], 0);

        // 5. Reject namespace injection via ':' in workflow_id or key.
        let bad = run_cli_with_args_outcome(&args(&[
            "workflow",
            "kv",
            "get",
            "wf_alpha:cursor",
            "x",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await;
        assert!(bad.is_err(), "colon in workflow_id must be rejected");
    }

    #[tokio::test]
    async fn cli_workflow_package_and_exit_10_20_formatting() {
        let td = tempfile::Builder::new()
            .prefix("fabushi_cli_wf_pkg_")
            .tempdir()
            .expect("tempdir");
        let data_dir = td.path().display().to_string();

        // 1. Create a script exiting with 10 (NO_OP / Skipped).
        let skip_script = "printf '{\"status\":\"skipped\",\"summary\":\"no new items\",\"notify\":false}' > \"$FABUSHI_OUTPUT\"; exit 10";
        let c1 = run_cli_with_args_outcome(&args(&[
            "workflow",
            "create",
            "--data-dir",
            &data_dir,
            "--id",
            "wf_noop_watch",
            "--name",
            "No-op Watcher",
            "--interpreter",
            "sh",
            "--inline",
            skip_script,
            "--cron",
            "0 8 * * *",
            "--tz",
            "Asia/Shanghai",
            "--json",
        ]))
        .await
        .expect("create noop");
        assert_eq!(c1.exit_code, 0);

        let run_skip_txt = run_cli_with_args_outcome(&args(&[
            "workflow",
            "run",
            "wf_noop_watch",
            "--data-dir",
            &data_dir,
            "--output",
            "text",
        ]))
        .await
        .expect("run skip text");
        assert_eq!(run_skip_txt.exit_code, 0);
        assert!(
            run_skip_txt.stdout.contains("status=skipped")
                && run_skip_txt.stdout.contains("SKIPPED (exit 10"),
            "expected clear exit-10 skipped output, got:\n{}",
            run_skip_txt.stdout
        );

        // 2. Create a script exiting with 20 (NEEDS_HUMAN / PausedForTakeover).
        let human_script = "printf '{\"status\":\"needs_human\",\"checkpoint_reason\":\"2FA login required\",\"checkpoint_url\":\"https://example.com/login\"}' > \"$FABUSHI_OUTPUT\"; exit 20";
        let c2 = run_cli_with_args_outcome(&args(&[
            "workflow",
            "create",
            "--data-dir",
            &data_dir,
            "--id",
            "wf_takeover_watch",
            "--name",
            "Portal Takeover",
            "--interpreter",
            "sh",
            "--inline",
            human_script,
            "--json",
        ]))
        .await
        .expect("create takeover");
        assert_eq!(c2.exit_code, 0);

        let run_human_txt = run_cli_with_args_outcome(&args(&[
            "workflow",
            "run",
            "wf_takeover_watch",
            "--data-dir",
            &data_dir,
            "--output",
            "text",
        ]))
        .await
        .expect("run takeover text");
        assert_eq!(run_human_txt.exit_code, 0);
        assert!(
            run_human_txt.stdout.contains("status=paused_for_takeover")
                && run_human_txt.stdout.contains("PAUSED_FOR_TAKEOVER (exit 20)")
                && run_human_txt.stdout.contains("2FA login required"),
            "expected clear exit-20 takeover output, got:\n{}",
            run_human_txt.stdout
        );

        // 3. Package wf_noop_watch into a standard .zip plugin with optional UI HTML.
        let ui_path = td.path().join("dashboard.html");
        std::fs::write(
            &ui_path,
            "<!doctype html><html><body><h1>Watcher UI</h1></body></html>",
        )
        .expect("write ui");
        let zip_out = td.path().join("dist").join("noop-watcher.zip");
        let pkg = run_cli_with_args_outcome(&args(&[
            "workflow",
            "package",
            "wf_noop_watch",
            "--out",
            &zip_out.display().to_string(),
            "--ui-html",
            &ui_path.display().to_string(),
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow package");
        assert_eq!(pkg.exit_code, 0);
        let pkg_val: Value = serde_json::from_str(&pkg.stdout).expect("pkg json");
        assert_eq!(pkg_val["data"]["has_ui"], true);
        assert_eq!(pkg_val["data"]["requires_desktop"], true);
        assert!(zip_out.is_file(), "packaged .zip must exist");

        let raw_zip = std::fs::read(&zip_out).expect("read packaged zip");
        let policy = fabushi_harness::apps::FappVerificationPolicy::default().allow_local_dev(true);
        let normalized = fabushi_harness::apps::normalize_plugin_archive_for_local_install(
            &raw_zip,
            Some("noop-watcher.zip"),
            &policy,
        )
        .expect("packaged .zip must pass standard plugin archive normalization");
        assert!(normalized.has_zero_token_automations);
        assert!(normalized.has_plugin_ui());
        assert_eq!(normalized.discovered_automations.len(), 1);
    }

    #[tokio::test]
    async fn cli_workflow_show_renders_plugin_invoke_and_ai_step_bound_plugins() {
        let td = tempfile::Builder::new()
            .prefix("fabushi_cli_wf_plugin_show_")
            .tempdir()
            .expect("tempdir");
        let data_dir = td.path().display().to_string();

        let mut plug_a = FlowNode::new(
            "fetch_step",
            "Fetch Feed Plugin",
            FlowNodeKind::Run {
                ops: vec![RunOp::PluginInvoke {
                    app_id: "com.fabushi.script-fetcher".to_string(),
                    automation_id: Some("pull_daily".to_string()),
                    params: BTreeMap::new(),
                    output_key: Some("feed".to_string()),
                }],
                max_loop_items: 64,
            },
        );
        plug_a.depends_on = vec!["trigger".to_string()];

        let mut plug_b = FlowNode::new(
            "normalize_step",
            "Normalize Plugin",
            FlowNodeKind::Run {
                ops: vec![RunOp::PluginInvoke {
                    app_id: "com.fabushi.normalizer".to_string(),
                    automation_id: None,
                    params: BTreeMap::new(),
                    output_key: Some("norm".to_string()),
                }],
                max_loop_items: 64,
            },
        );
        plug_b.depends_on = vec!["fetch_step".to_string()];

        let mut bot_step = FlowNode::new(
            "bot_step",
            "Bot Publisher",
            FlowNodeKind::AiStep {
                prompt_template: "Review and publish {{ $steps.normalize_step.norm.summary }}"
                    .to_string(),
                model: Some("gpt-5".to_string()),
                max_tokens: Some(1024),
                bound_plugin_app_ids: vec![
                    "com.fabushi.script-fetcher".to_string(),
                    "com.fabushi.publisher".to_string(),
                ],
                bound_plugin_automation_id: Some("publish_post".to_string()),
            },
        );
        bot_step.depends_on = vec!["normalize_step".to_string()];

        let wf = DurableWorkflow {
            workflow_id: "wf_cli_plugin_chain".to_string(),
            name: "Plugin Chain + Bot".to_string(),
            version: 1,
            description: "Multi-node plugin invoke and Bot+Plugin pipeline".to_string(),
            nodes: vec![
                FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: "manual".to_string(),
                    },
                ),
                plug_a,
                plug_b,
                bot_step,
            ],
            self_heal: Default::default(),
        };

        let wf_path = td.path().join("plugin_chain.json");
        std::fs::write(&wf_path, serde_json::to_string_pretty(&wf).unwrap())
            .expect("write plugin chain workflow json");

        let created = run_cli_with_args_outcome(&args(&[
            "workflow",
            "create",
            "--file",
            &wf_path.display().to_string(),
            "--mode",
            "hybrid_workflow",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("create hybrid plugin workflow");
        assert_eq!(created.exit_code, 0);

        // 1. Text mode renders `plugin_invoke <app_id>[::<automation_id>]` and `bound_plugins=[...]`.
        let show_txt = run_cli_with_args_outcome(&args(&[
            "workflow",
            "show",
            "wf_cli_plugin_chain",
            "--data-dir",
            &data_dir,
            "--output",
            "text",
        ]))
        .await
        .expect("workflow show text");
        assert_eq!(show_txt.exit_code, 0);
        assert!(
            show_txt
                .stdout
                .contains("plugin_invoke com.fabushi.script-fetcher::pull_daily"),
            "expected plugin_invoke with automation_id in text output:\n{}",
            show_txt.stdout
        );
        assert!(
            show_txt
                .stdout
                .contains("plugin_invoke com.fabushi.normalizer"),
            "expected plugin_invoke without automation_id in text output:\n{}",
            show_txt.stdout
        );
        assert!(
            show_txt
                .stdout
                .contains("bound_plugins=[com.fabushi.script-fetcher, com.fabushi.publisher]"),
            "expected AiStep bound_plugins in text output:\n{}",
            show_txt.stdout
        );
        assert!(
            show_txt.stdout.contains("bound_automation=publish_post"),
            "expected AiStep bound_automation in text output:\n{}",
            show_txt.stdout
        );

        // 2. JSON mode exposes `has_plugin_invoke`, `invoked_plugins`, `bound_plugin_app_ids`, and `node_summaries`.
        let show_json = run_cli_with_args_outcome(&args(&[
            "workflow",
            "show",
            "wf_cli_plugin_chain",
            "--data-dir",
            &data_dir,
            "--json",
        ]))
        .await
        .expect("workflow show json");
        assert_eq!(show_json.exit_code, 0);
        let val: Value = serde_json::from_str(&show_json.stdout).expect("parse show json");
        assert_eq!(val["data"]["has_plugin_invoke"], true);
        assert_eq!(
            val["data"]["invoked_plugins"],
            json!([
                "com.fabushi.script-fetcher::pull_daily",
                "com.fabushi.normalizer"
            ])
        );
        assert_eq!(
            val["data"]["bound_plugin_app_ids"],
            json!(["com.fabushi.script-fetcher", "com.fabushi.publisher"])
        );
        let summaries = val["data"]["node_summaries"]
            .as_array()
            .expect("node_summaries");
        assert_eq!(summaries.len(), 4);
        assert_eq!(
            summaries[1]["summary"],
            json!("plugin_invoke com.fabushi.script-fetcher::pull_daily")
        );
        assert_eq!(
            summaries[2]["summary"],
            json!("plugin_invoke com.fabushi.normalizer")
        );
        assert_eq!(
            summaries[3]["bound_plugin_app_ids"],
            json!(["com.fabushi.script-fetcher", "com.fabushi.publisher"])
        );
    }
}

