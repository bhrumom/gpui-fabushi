//! Unified Fabushi Harness CLI commands hitting canonical `/api/v1/fabushi/*` REST & RPC v3
//! endpoints (replacing legacy parallel `orca_commands*.rs` stacks with zero `orca_core` dep).

use reqwest::Method;
use serde_json::{Value, json};

use crate::cli_parser::{
    GlobalConsumeResult, GlobalOptions, OutputFormat, split_flag_eq, try_consume_global,
};
use crate::envelope::{CliOutcome, format_json, ok_envelope};
use crate::error::CliError;
use crate::ipc_client::FabushiBackendClient;
use crate::unified_parser::{UnifiedCommand, UnifiedParseOutcome};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FabushiHarnessCliCommand {
    pub namespace: String,
    pub subcommand: String,
    pub args: Vec<String>,
}

/// Peeks the first non-flag token starting at `idx`.
pub fn peek_subcommand<'a>(args: &'a [String], mut idx: usize) -> Option<&'a str> {
    while idx < args.len() {
        let raw = &args[idx];
        if !raw.starts_with('-') {
            return Some(raw.as_str());
        }
        let (flag, eq_val) = split_flag_eq(raw);
        if eq_val.is_none()
            && matches!(
                flag,
                "-s" | "--server"
                    | "--server-url"
                    | "-t"
                    | "--token"
                    | "--socket"
                    | "--socket-path"
                    | "--user-id"
                    | "--approval-token"
                    | "--format"
                    | "--output"
            )
        {
            idx += 2;
        } else {
            idx += 1;
        }
    }
    None
}

/// Parses canonical Fabushi harness namespaces (`harness`, `rpc`, `bot`, `orchestration`,
/// `workspace`/`worktree`, `webhooks`, `automations`, `artifacts`, `ide`, `plugins`) as well as
/// thin legacy compatibility namespaces (`orca`, `hermes`).
pub fn parse_harness_command(
    head: &str,
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut namespace = match head {
        "worktrees" => "worktree".to_string(),
        "workspaces" | "workspace" => "workspace".to_string(),
        "webhook" => "webhooks".to_string(),
        "automation" => "automations".to_string(),
        "artifact" => "artifacts".to_string(),
        "plugin" => "plugins".to_string(),
        "moment" => "moments".to_string(),
        "site" | "sites" => "federation".to_string(),
        other => other.to_string(),
    };

    let mut rest: Vec<String> = Vec::new();
    let mut version_requested = false;

    while idx < args.len() {
        match try_consume_global(args, &mut idx, opts)? {
            GlobalConsumeResult::Consumed => {
                idx += 1;
            }
            GlobalConsumeResult::HelpFlag => {
                help_requested = true;
                idx += 1;
            }
            GlobalConsumeResult::VersionFlag => {
                version_requested = true;
                idx += 1;
            }
            GlobalConsumeResult::NotGlobal => {
                rest.push(args[idx].clone());
                idx += 1;
            }
        }
    }

    if version_requested {
        return Ok(UnifiedParseOutcome::Version);
    }

    // Unwrap legacy `orca <ns> ...` / `hermes <ns> ...` or `workspace ide <subcmd>`
    if matches!(namespace.as_str(), "orca" | "hermes") {
        if let Some(first) = rest.first().cloned() {
            rest.remove(0);
            namespace = first;
        } else {
            return Ok(UnifiedParseOutcome::Help("harness".into()));
        }
    }
    if namespace == "workspace" {
        match rest.first().map(String::as_str) {
            Some("ide") => {
                rest.remove(0);
                namespace = "ide".to_string();
            }
            Some(_) => {
                namespace = "worktree".to_string();
            }
            None => {
                return Ok(UnifiedParseOutcome::Help("workspace".into()));
            }
        }
    }

    if help_requested || rest.is_empty() {
        return Ok(UnifiedParseOutcome::Help(namespace));
    }

    let subcommand = rest.remove(0);
    if matches!(subcommand.as_str(), "help" | "-h" | "--help") {
        return Ok(UnifiedParseOutcome::Help(namespace));
    }

    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Harness(
        FabushiHarnessCliCommand {
            namespace,
            subcommand,
            args: rest,
        },
    )))
}

fn flag_value(args: &[String], names: &[&str]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let (flag, eq_val) = split_flag_eq(&args[i]);
        if names.contains(&flag) {
            if let Some(v) = eq_val {
                return Some(v.to_string());
            }
            return args.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

fn first_positional(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        if raw.starts_with('-') {
            let (_, eq_val) = split_flag_eq(raw);
            i += if eq_val.is_none() && args.get(i + 1).is_some_and(|n| !n.starts_with('-')) {
                2
            } else {
                1
            };
        } else {
            return Some(raw.clone());
        }
    }
    None
}

fn parse_json_flag(args: &[String], flag_names: &[&str]) -> Result<Value, CliError> {
    match flag_value(args, flag_names) {
        Some(raw) => serde_json::from_str(&raw)
            .map_err(|e| CliError::Validation(format!("Invalid JSON payload: {e}"))),
        None => Ok(json!({})),
    }
}

fn render(opts: &GlobalOptions, data: Value) -> Result<CliOutcome, CliError> {
    if opts.output_format == Some(OutputFormat::Text) {
        Ok(CliOutcome::ok(
            serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string()),
        ))
    } else {
        Ok(CliOutcome::ok(format_json(
            &ok_envelope(data),
            opts.pretty,
        )?))
    }
}

pub async fn execute_harness_command(
    opts: &GlobalOptions,
    backend: &FabushiBackendClient,
    cmd: FabushiHarnessCliCommand,
) -> Result<CliOutcome, CliError> {
    if cmd.namespace == "computer" {
        return crate::computer_cmd::execute_computer_diagnostic(
            opts,
            cmd.subcommand.as_str(),
            &cmd.args,
        )
        .await;
    }
    if cmd.namespace == "proactive" {
        return crate::proactive_cmd::execute_proactive_command(
            opts,
            backend,
            cmd.subcommand.as_str(),
            &cmd.args,
        )
        .await;
    }
    if cmd.namespace == "moments" {
        return crate::proactive_cmd::execute_moments_command(
            opts,
            backend,
            cmd.subcommand.as_str(),
            &cmd.args,
        )
        .await;
    }

    let http = backend.http_client()?;
    let token = backend.require_token()?;

    let val: Value = match (cmd.namespace.as_str(), cmd.subcommand.as_str()) {
        // --- Canonical Fabushi Harness Diagnostics & Tool Catalog ---
        ("harness", "status") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/harness/status",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("harness", "overview") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/harness/overview",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("harness", "tools") => {
            let mut q = Vec::new();
            if let Some(query) = flag_value(&cmd.args, &["--query", "-q"]) {
                q.push(("q", query));
            }
            if let Some(limit) = flag_value(&cmd.args, &["--limit"]) {
                q.push(("limit", limit));
            }
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/harness/tools",
                Some(token),
                None,
                &q,
            )
            .await?
        }
        // --- Unified RPC v3 ---
        ("rpc", method) => {
            let params = parse_json_flag(&cmd.args, &["--params", "--json-body"])?;
            let body = json!({ "method": method, "params": params, "protocol_version": 3, "caller_scope": "cli", });
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/rpc",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        // --- Agents / Bots Fleet ---
        ("bot" | "agent", "list") => {
            http.request_json(Method::GET, "/api/v1/fabushi/bots", Some(token), None, &[])
                .await?
        }
        ("bot" | "agent", "create") => {
            let mut body = parse_json_flag(&cmd.args, &["--body", "--params"])?;
            if let Some(name) = flag_value(&cmd.args, &["--name"]) {
                body["name"] = Value::String(name);
            }
            if let Some(agent) = flag_value(&cmd.args, &["--agent"]) {
                body["agent"] = Value::String(agent);
            }
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/bots",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("bot" | "agent", "get") => {
            let id = flag_value(&cmd.args, &["--bot", "--id"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| CliError::Validation("Missing bot id".into()))?;
            let path = format!("/api/v1/fabushi/bots/{id}");
            http.request_json(Method::GET, &path, Some(token), None, &[])
                .await?
        }
        ("bot" | "agent", "delete") => {
            let id = flag_value(&cmd.args, &["--bot", "--id"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| CliError::Validation("Missing bot id".into()))?;
            let path = format!("/api/v1/fabushi/bots/{id}");
            http.request_json(Method::DELETE, &path, Some(token), None, &[])
                .await?
        }
        ("bot" | "agent", "memory") => {
            let id = flag_value(&cmd.args, &["--bot", "--id"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| CliError::Validation("Missing bot id".into()))?;
            let path = format!("/api/v1/fabushi/bots/{id}/memory");
            http.request_json(Method::GET, &path, Some(token), None, &[])
                .await?
        }
        ("bot" | "agent", "item-add" | "items") => {
            let id = flag_value(&cmd.args, &["--bot", "--id"])
                .ok_or_else(|| CliError::Validation("Missing --bot <id>".into()))?;
            let path = format!("/api/v1/fabushi/bots/{id}/items");
            if cmd.subcommand == "item-add" {
                let mut body = parse_json_flag(&cmd.args, &["--body", "--params"])?;
                if let Some(title) = flag_value(&cmd.args, &["--title"]) {
                    body["title"] = Value::String(title);
                }
                http.request_json(Method::POST, &path, Some(token), Some(&body), &[])
                    .await?
            } else {
                http.request_json(Method::GET, &path, Some(token), None, &[])
                    .await?
            }
        }
        // --- Worktrees ---
        ("worktree", "list") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/worktrees",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("worktree", "create") => {
            let body = parse_json_flag(&cmd.args, &["--body", "--params"])?;
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/worktrees",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("worktree", "delete" | "remove") => {
            let id = flag_value(&cmd.args, &["--id"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| CliError::Validation("Missing worktree id".into()))?;
            let path = format!("/api/v1/fabushi/worktrees/{id}");
            http.request_json(Method::DELETE, &path, Some(token), None, &[])
                .await?
        }
        // --- Orchestration ---
        ("orchestration", "runs" | "list") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/orchestration/runs",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("orchestration", "mailbox") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/orchestration/mailbox",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        // --- Webhooks & Automations ---
        ("webhooks", "list") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/webhooks",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("automations", "list") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/automations",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        // --- Artifacts, Plugins & IDE ---
        ("artifacts", "list") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/artifacts",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("plugins", "list") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/plugins",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("ide", "usage") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/ide/usage",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("ide", "profile-state") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/ide/profile-state",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        // --- Decentralized Site-as-a-Bot Federation ---
        ("federation", "discover") => {
            let url = flag_value(&cmd.args, &["--url"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi federation discover <site-url>".into())
                })?;
            let body = json!({ "url": url });
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/federation/discover",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("federation", "connect" | "add") => {
            let url = flag_value(&cmd.args, &["--url"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi federation connect <site-url>".into())
                })?;
            let body = json!({ "url": url });
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/federation/sites",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("federation", "list" | "sites") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/federation/sites",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("federation", "get" | "show") => {
            let domain = flag_value(&cmd.args, &["--domain"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi federation get <domain>".into())
                })?;
            http.request_json(
                Method::GET,
                &format!("/api/v1/fabushi/federation/sites/{domain}"),
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("federation", "sync") => {
            let domain = flag_value(&cmd.args, &["--domain"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi federation sync <domain>".into())
                })?;
            let body = json!({});
            http.request_json(
                Method::POST,
                &format!("/api/v1/fabushi/federation/sites/{domain}/sync"),
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("federation", "remove" | "delete") => {
            let domain = flag_value(&cmd.args, &["--domain"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage("Usage: fabushi federation remove <domain>".into())
                })?;
            http.request_json(
                Method::DELETE,
                &format!("/api/v1/fabushi/federation/sites/{domain}"),
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("federation", "feed") => {
            let mut query_owned: Vec<(&str, String)> = Vec::new();
            if let Some(d) = flag_value(&cmd.args, &["--domain"]) {
                query_owned.push(("domain", d));
            }
            if let Some(k) = flag_value(&cmd.args, &["--kind"]) {
                query_owned.push(("kind", k));
            }
            if let Some(l) = flag_value(&cmd.args, &["--limit"]) {
                query_owned.push(("limit", l));
            }
            if let Some(q) = flag_value(&cmd.args, &["--query", "-q"]) {
                query_owned.push(("q", q));
            }
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/federation/feed",
                Some(token),
                None,
                &query_owned,
            )
            .await?
        }
        ("federation", "apps") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/federation/apps",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("federation", "invoke") => {
            let domain = flag_value(&cmd.args, &["--domain"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi federation invoke --domain <domain> --skill <slug> [--query <text>]"
                            .into(),
                    )
                })?;
            let slug = flag_value(&cmd.args, &["--skill", "--slug"]).ok_or_else(|| {
                CliError::Usage(
                    "Usage: fabushi federation invoke --domain <domain> --skill <slug> [--query <text>]"
                        .into(),
                )
            })?;
            let query = flag_value(&cmd.args, &["--query", "-q"]);
            let body = json!({ "query": query });
            http.request_json(
                Method::POST,
                &format!("/api/v1/fabushi/federation/sites/{domain}/skills/{slug}/invoke"),
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("guardrail" | "guardrails", "status") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/gateway/guardrails/status",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("guardrail" | "guardrails", "stop") => {
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/gateway/guardrails/stop",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("guardrail" | "guardrails", "disable") => {
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/gateway/guardrails/disable",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("lite", "tools") => {
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/computer/lite/tools",
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("lite", "start") => {
            let session_id = flag_value(&cmd.args, &["--session-id"]);
            let force = cmd.args.iter().any(|a| a == "--force");
            let body = json!({ "session_id": session_id, "force": force });
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/computer/lite/sessions/start",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("lite", "status") => {
            let mut query_owned: Vec<(&str, String)> = Vec::new();
            if let Some(sid) = flag_value(&cmd.args, &["--session-id"]) {
                query_owned.push(("session_id", sid));
            }
            if let Some(limit) = flag_value(&cmd.args, &["--limit"]) {
                query_owned.push(("limit", limit));
            }
            http.request_json(
                Method::GET,
                "/api/v1/fabushi/computer/lite/sessions/status",
                Some(token),
                None,
                &query_owned,
            )
            .await?
        }
        ("lite", "terminate") => {
            let status = flag_value(&cmd.args, &["--status"]);
            let body = json!({ "status": status });
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/computer/lite/sessions/terminate",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("lite", "send") => {
            let service = flag_value(&cmd.args, &["--service"]).ok_or_else(|| {
                CliError::Usage(
                    "Usage: fabushi lite send --service <computer|browser|terminal> --method <GET|POST|DELETE> --path <path> [--json <body>]"
                        .into(),
                )
            })?;
            let method = flag_value(&cmd.args, &["--method"]).unwrap_or_else(|| "GET".into());
            let path = flag_value(&cmd.args, &["--path"]).ok_or_else(|| {
                CliError::Usage("Missing required --path for `fabushi lite send`".into())
            })?;
            let parsed_body: Option<Value> = match flag_value(&cmd.args, &["--json"]) {
                Some(raw) => Some(
                    serde_json::from_str(&raw)
                        .map_err(|e| CliError::Usage(format!("Invalid --json body: {e}")))?,
                ),
                None => None,
            };
            let body = json!({
                "service": service,
                "method": method,
                "path": path,
                "body": parsed_body,
            });
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/computer/lite/send",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("tasks", "list") => {
            http.request_json(Method::GET, "/api/v1/fabushi/tasks", Some(token), None, &[])
                .await?
        }
        ("tasks", "start") => {
            let query = flag_value(&cmd.args, &["--query", "-q"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi tasks start --query <text> [--task-id <id>] [--mode sequential|parallel]"
                            .into(),
                    )
                })?;
            let task_id = flag_value(&cmd.args, &["--task-id"]);
            let mode = flag_value(&cmd.args, &["--mode"]).unwrap_or_else(|| "sequential".into());
            let fp = fabushi_harness::engine::compute_config_fingerprint(&json!({ "mode": mode }));
            let body = json!({
                "task_id": task_id,
                "query": query,
                "mode": mode,
                "config_fingerprint": fp,
            });
            http.request_json(
                Method::POST,
                "/api/v1/fabushi/tasks/start",
                Some(token),
                Some(&body),
                &[],
            )
            .await?
        }
        ("tasks", "get" | "status") => {
            let task_id = flag_value(&cmd.args, &["--task-id"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| CliError::Usage("Usage: fabushi tasks status <task-id>".into()))?;
            http.request_json(
                Method::GET,
                &format!("/api/v1/fabushi/tasks/{task_id}"),
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("tasks", "stop") => {
            let task_id = flag_value(&cmd.args, &["--task-id"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| CliError::Usage("Usage: fabushi tasks stop <task-id>".into()))?;
            http.request_json(
                Method::POST,
                &format!("/api/v1/fabushi/tasks/{task_id}/stop"),
                Some(token),
                None,
                &[],
            )
            .await?
        }
        ("tasks", "whiteboard") => {
            let task_id = flag_value(&cmd.args, &["--task-id"])
                .or_else(|| first_positional(&cmd.args))
                .ok_or_else(|| {
                    CliError::Usage(
                        "Usage: fabushi tasks whiteboard <task-id> [--role planner|executor|assessor]"
                            .into(),
                    )
                })?;
            let mut query_owned: Vec<(&str, String)> = Vec::new();
            if let Some(role) = flag_value(&cmd.args, &["--role"]) {
                query_owned.push(("role", role));
            }
            http.request_json(
                Method::GET,
                &format!("/api/v1/fabushi/tasks/{task_id}/whiteboard"),
                Some(token),
                None,
                &query_owned,
            )
            .await?
        }
        (ns, sub) => {
            return Err(CliError::UnknownCommand(format!(
                "Unknown Fabushi command '{ns} {sub}'. Run 'fabushi --help' for canonical commands."
            )));
        }
    };

    render(opts, val)
}
