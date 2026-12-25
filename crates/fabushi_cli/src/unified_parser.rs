use crate::cli_parser::{
    GlobalConsumeResult, GlobalOptions, parse_bool_str, split_flag_eq, try_consume_global,
};
use crate::error::CliError;
use crate::mcp_config::McpClientTarget;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetSelector {
    Id(String),
    Match(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum UnifiedCommand {
    // System & Daemon
    Status,
    Echo {
        message: String,
    },
    Daemon {
        op: DaemonOp,
    },
    App {
        op: AppOp,
    },

    // Auth & Account
    Auth {
        op: AuthOp,
    },
    User {
        op: UserOp,
    },
    VaultStatus,

    // Remote Devices
    Device {
        op: DeviceOp,
    },

    // Cloud PC
    CloudPc {
        op: CloudPcOp,
    },

    // Remote Assist
    Assist {
        op: AssistOp,
    },

    // Remote & Local Persistent Terminals
    Term {
        op: TermOp,
    },
    Lterm {
        op: LtermOp,
    },

    // Screen, Input, Clipboard, Files
    PointAndChat {
        bot_id: Option<i64>,
    },
    ScreenCapture {
        target: TargetSelector,
        out_path: Option<String>,
        display_index: Option<u32>,
    },
    Input {
        op: InputOp,
    },
    Clipboard {
        op: ClipboardOp,
    },
    File {
        op: FileOp,
    },

    // Full-App IM / Search / Call / Bots / MiniApps / Tasks
    Chat {
        op: ChatOp,
    },
    Msg {
        op: MsgOp,
    },
    Search {
        query: String,
        chat_id: Option<i64>,
        limit: u32,
    },
    CallStatus {
        call_id: Option<String>,
    },
    Bot {
        op: BotOp,
    },
    MiniApp {
        op: MiniAppOp,
    },
    Task {
        op: TaskOp,
    },

    // Official MCP
    Mcp {
        op: McpOp,
    },

    // Unified Fabushi Browser v2 (TaskSpaces, Snapshot v2, browser_run, Skills & MV3 bridge)
    Browser(crate::browser_cmd::BrowserCliCommand),

    // Unified Fabushi Harness, Bot OS, Orchestration, Webhooks/Automations, Worktrees & Agent IDE
    Harness(crate::fabushi_harness_cmd::FabushiHarnessCliCommand),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonOp {
    Status,
    Start { foreground: bool },
    Stop,
    InstallService,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppOp {
    Open,
    Permissions,
    Fapp(crate::app_commands::FappCliOp),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOp {
    Login {
        username: Option<String>,
        password: Option<String>,
        device_name: Option<String>,
    },
    Logout,
    Whoami,
    Sessions,
    Revoke {
        session_id: Option<String>,
        others: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserOp {
    Info { user_id: Option<u64> },
    Wallet,
    Search { query: String, limit: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceOp {
    List {
        online_only: bool,
    },
    Info {
        target: TargetSelector,
    },
    Connect {
        target: TargetSelector,
        mode: String,
    },
    Disconnect {
        target: Option<TargetSelector>,
        session_id: Option<String>,
    },
    Status,
    Power {
        action: String,
        target: Option<TargetSelector>,
        mac_address: Option<String>,
        broadcast_ip: Option<String>,
        delay_minutes: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudPcOp {
    List,
    Launch { target: TargetSelector },
    Shutdown { target: TargetSelector },
    Connect { target: TargetSelector },
    Disconnect { target: Option<TargetSelector> },
    Status { target: Option<TargetSelector> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistOp {
    Id,
    ResetCode,
    SetCode {
        code: String,
    },
    Allow {
        enabled: bool,
    },
    Start {
        assist_id: String,
        code: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermOp {
    List {
        target: Option<TargetSelector>,
    },
    Open {
        target: TargetSelector,
        session_name: Option<String>,
        shell: Option<String>,
    },
    Exit {
        target: TargetSelector,
        session_name: Option<String>,
    },
    Exec {
        target: TargetSelector,
        session_name: Option<String>,
        timeout_ms: Option<u64>,
        command: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LtermOp {
    Ls,
    New {
        name: Option<String>,
        shell: Option<String>,
        cols: Option<u16>,
        rows: Option<u16>,
        detach: bool,
    },
    Attach {
        name: Option<String>,
    },
    Has {
        name: String,
    },
    Kill {
        name: String,
    },
    Rename {
        old_name: String,
        new_name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputOp {
    Click {
        target: TargetSelector,
        x: Option<i32>,
        y: Option<i32>,
        button: String,
        clicks: u8,
    },
    Move {
        target: TargetSelector,
        x: Option<i32>,
        y: Option<i32>,
        dx: Option<i32>,
        dy: Option<i32>,
        relative: bool,
    },
    Drag {
        target: TargetSelector,
        x: Option<i32>,
        y: Option<i32>,
        dx: Option<i32>,
        dy: Option<i32>,
        button: String,
    },
    Scroll {
        target: TargetSelector,
        x: Option<i32>,
        y: Option<i32>,
        scroll_x: i32,
        scroll_y: i32,
    },
    Type {
        target: TargetSelector,
        text: String,
    },
    Hotkey {
        target: TargetSelector,
        key: String,
        modifiers: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardOp {
    Get {
        target: TargetSelector,
    },
    Set {
        target: TargetSelector,
        text: Option<String>,
        image_b64: Option<String>,
        mime_type: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOp {
    Ls {
        target: TargetSelector,
        path: String,
    },
    Read {
        target: TargetSelector,
        path: String,
        max_bytes: Option<usize>,
    },
    Write {
        target: TargetSelector,
        path: String,
        content: Option<String>,
        from_local: Option<String>,
        create_dirs: bool,
    },
    Push {
        target: TargetSelector,
        local_path: String,
        remote_path: String,
    },
    Pull {
        target: TargetSelector,
        remote_path: String,
        local_path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatOp {
    List {
        limit: u32,
    },
    Info {
        chat_id: i64,
    },
    Create {
        title: String,
        chat_type: String,
        member_ids: Vec<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MsgOp {
    Send {
        chat_id: i64,
        text: String,
        reply_to_id: Option<i64>,
    },
    History {
        chat_id: i64,
        limit: u32,
        offset_id: Option<i64>,
    },
    Search {
        query: String,
        chat_id: Option<i64>,
        limit: u32,
    },
    Delete {
        chat_id: i64,
        message_ids: Vec<i64>,
        for_everyone: bool,
    },
    React {
        chat_id: i64,
        message_id: i64,
        emoji: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotOp {
    List,
    BindComputer { bot_id: u64, target: TargetSelector },
}

#[derive(Debug, Clone, PartialEq)]
pub enum MiniAppOp {
    List,
    WebMcpCall {
        bot_username: String,
        short_name: String,
        tool_name: String,
        args: Value,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOp {
    List,
    Create {
        title: String,
        target_node_id: Option<String>,
    },
    Approve {
        task_id: String,
        decision: String,
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpOp {
    Status {
        url: Option<String>,
    },
    Grants,
    Revoke {
        family_id: String,
    },
    Config {
        client: McpClientTarget,
        url: Option<String>,
    },
    ServeStdio {
        url: Option<String>,
    },
}

pub enum UnifiedParseOutcome {
    Command(UnifiedCommand),
    Help(String),
    Version,
}

fn consume_global_or_help(
    args: &[String],
    idx: &mut usize,
    opts: &mut GlobalOptions,
    help_requested: &mut bool,
    version_requested: &mut bool,
) -> Result<bool, CliError> {
    match try_consume_global(args, idx, opts)? {
        GlobalConsumeResult::Consumed => {
            *idx += 1;
            Ok(true)
        }
        GlobalConsumeResult::HelpFlag => {
            *help_requested = true;
            *idx += 1;
            Ok(true)
        }
        GlobalConsumeResult::VersionFlag => {
            *version_requested = true;
            *idx += 1;
            Ok(true)
        }
        GlobalConsumeResult::NotGlobal => Ok(false),
    }
}

fn parse_num<T: std::str::FromStr>(flag: &str, raw: &str, kind: &str) -> Result<T, CliError> {
    raw.trim().parse::<T>().map_err(|_| {
        CliError::Validation(format!(
            "Invalid {kind} '{raw}' for '{flag}' (expected a valid {kind})."
        ))
    })
}

fn unknown_flag(cmd: &str, raw: &str) -> CliError {
    CliError::Usage(format!(
        "Unknown flag '{raw}' for '{cmd}'. Run 'fabushi {cmd} --help' for supported flags."
    ))
}

fn unknown_sub(cmd: &str, sub: &str, expected: &str) -> CliError {
    CliError::UnknownCommand(format!(
        "Unknown {cmd} subcommand '{sub}' (expected: {expected}). Run 'fabushi {cmd} --help' for usage."
    ))
}

fn missing_sub(cmd: &str, expected: &str) -> CliError {
    CliError::Usage(format!(
        "Subcommand '{cmd}' requires <{expected}>. Run 'fabushi {cmd} --help' for usage."
    ))
}

fn set_target_id(target: &mut Option<TargetSelector>, id: String) -> Result<(), CliError> {
    if target.is_some() {
        return Err(CliError::Usage(
            "Multiple target selectors specified; pass a single <ID> or --m <pattern>".into(),
        ));
    }
    *target = Some(TargetSelector::Id(id));
    Ok(())
}

fn set_target_match(target: &mut Option<TargetSelector>, pattern: String) -> Result<(), CliError> {
    if target.is_some() {
        return Err(CliError::Usage(
            "Pass either a target ID or --m <pattern>, not both".into(),
        ));
    }
    *target = Some(TargetSelector::Match(pattern));
    Ok(())
}

fn require_target(target: Option<TargetSelector>, cmd: &str) -> Result<TargetSelector, CliError> {
    target.ok_or_else(|| {
        CliError::Usage(format!(
            "Command '{cmd}' requires a target device <ID> or --m <pattern> (run 'fabushi device list' to see devices)"
        ))
    })
}

fn try_parse_match_flag(
    args: &[String],
    idx: &mut usize,
    target: &mut Option<TargetSelector>,
) -> Result<bool, CliError> {
    let (flag, eq_val) = split_flag_eq(&args[*idx]);
    if matches!(flag, "--m" | "-m" | "--match") {
        let pat = crate::cli_parser::take_flag_val(args, idx, flag, eq_val)?;
        set_target_match(target, pat)?;
        *idx += 1;
        return Ok(true);
    }
    Ok(false)
}

fn matches_sub_or_flag(
    args: &[String],
    idx: usize,
    help_requested: bool,
    allowed: &[&str],
) -> bool {
    match args.get(idx).map(String::as_str) {
        None => true,
        Some(s) => help_requested || s.starts_with('-') || allowed.contains(&s),
    }
}

pub fn parse_unified_command(
    head: &str,
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<Option<UnifiedParseOutcome>, CliError> {
    let mut version_requested = false;

    let outcome = match head {
        "status" => {
            while idx < args.len() {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut version_requested)? {
                    return Err(CliError::Usage(format!(
                        "Unexpected argument '{}' for 'status'",
                        args[idx]
                    )));
                }
            }
            if help_requested {
                return Ok(Some(UnifiedParseOutcome::Help("status".into())));
            }
            UnifiedParseOutcome::Command(UnifiedCommand::Status)
        }
        "echo" => {
            let mut parts = Vec::new();
            while idx < args.len() {
                if args[idx].starts_with('-') {
                    if consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut version_requested)? {
                        continue;
                    }
                    return Err(unknown_flag("echo", &args[idx]));
                }
                parts.push(args[idx].clone());
                idx += 1;
            }
            if help_requested {
                return Ok(Some(UnifiedParseOutcome::Help("echo".into())));
            }
            UnifiedParseOutcome::Command(UnifiedCommand::Echo {
                message: if parts.is_empty() {
                    "ok".to_string()
                } else {
                    parts.join(" ")
                },
            })
        }
        "daemon" => parse_daemon(args, idx, opts, help_requested)?,
        "app" => crate::app_commands::parse_app_command(args, idx, opts, help_requested)?,
        "auth" => parse_auth(args, idx, opts, help_requested)?,
        "user" => {
            if !matches_sub_or_flag(args, idx, help_requested, &["info", "wallet", "search"]) {
                return Ok(None);
            }
            parse_user(args, idx, opts, help_requested)?
        }
        "vault" => {
            if !matches_sub_or_flag(args, idx, help_requested, &["status"]) {
                return Ok(None);
            }
            parse_simple_sub(
                "vault",
                "status",
                args,
                idx,
                opts,
                help_requested,
                |sub, pos| match sub {
                    "status" if pos.is_empty() => Ok(UnifiedCommand::VaultStatus),
                    "status" => Err(CliError::Usage(format!(
                        "Unexpected argument '{}' for 'vault'",
                        pos[0]
                    ))),
                    other => Err(unknown_sub("vault", other, "status")),
                },
            )?
        }
        "device" => {
            if !matches_sub_or_flag(
                args,
                idx,
                help_requested,
                &["list", "info", "connect", "disconnect", "status", "power"],
            ) {
                return Ok(None);
            }
            parse_device(args, idx, opts, help_requested)?
        }
        "cloudpc" => parse_cloudpc(args, idx, opts, help_requested)?,
        "assist" => {
            if !matches_sub_or_flag(
                args,
                idx,
                help_requested,
                &["id", "reset-code", "set-code", "allow", "start"],
            ) {
                return Ok(None);
            }
            parse_simple_sub(
                "assist",
                "id|reset-code|set-code|allow|start",
                args,
                idx,
                opts,
                help_requested,
                |sub, pos| {
                    let op = match sub {
                        "id" => AssistOp::Id,
                        "reset-code" => AssistOp::ResetCode,
                        "set-code" => AssistOp::SetCode {
                            code: pos
                                .first()
                                .cloned()
                                .ok_or_else(|| CliError::Usage("'assist set-code' requires <CODE>".into()))?,
                        },
                        "allow" => {
                            let val = pos
                                .first()
                                .map(|s| s.to_ascii_lowercase())
                                .ok_or_else(|| CliError::Usage("'assist allow' requires <on|off>".into()))?;
                            let enabled = match val.as_str() {
                                "on" | "true" | "1" | "yes" => true,
                                "off" | "false" | "0" | "no" => false,
                                _ => {
                                    return Err(CliError::Validation(format!(
                                        "Invalid value '{val}' for 'assist allow' (expected on|off)"
                                    )));
                                }
                            };
                            AssistOp::Allow { enabled }
                        }
                        "start" => AssistOp::Start {
                            assist_id: pos
                                .first()
                                .cloned()
                                .ok_or_else(|| CliError::Usage("'assist start' requires <ID> [CODE]".into()))?,
                            code: pos.get(1).cloned(),
                        },
                        other => return Err(unknown_sub("assist", other, "id|reset-code|set-code|allow|start")),
                    };
                    Ok(UnifiedCommand::Assist { op })
                },
            )?
        }
        "term" => parse_term(args, idx, opts, help_requested)?,
        "lterm" => parse_lterm(args, idx, opts, help_requested)?,
        "screen" => parse_screen(args, idx, opts, help_requested)?,
        "input" => parse_input(args, idx, opts, help_requested)?,
        "clipboard" => parse_clipboard(args, idx, opts, help_requested)?,
        "file" => parse_file(args, idx, opts, help_requested)?,
        "chat" => {
            if !matches_sub_or_flag(args, idx, help_requested, &["list", "info", "create"]) {
                return Ok(None);
            }
            parse_chat(args, idx, opts, help_requested)?
        }
        "msg" => parse_msg(args, idx, opts, help_requested)?,
        "search" => {
            if matches!(
                args.get(idx).map(String::as_str),
                Some("search-messages" | "search_messages")
            ) {
                return Ok(None);
            }
            parse_search(args, idx, opts, help_requested)?
        }
        "call" => {
            if !matches_sub_or_flag(args, idx, help_requested, &["status"]) {
                return Ok(None);
            }
            parse_simple_sub(
                "call",
                "status",
                args,
                idx,
                opts,
                help_requested,
                |sub, pos| match sub {
                    "status" if pos.len() <= 1 => Ok(UnifiedCommand::CallStatus {
                        call_id: pos.first().cloned(),
                    }),
                    "status" => Err(CliError::Usage(format!(
                        "Unexpected argument '{}' for 'call'",
                        pos[1]
                    ))),
                    other => Err(unknown_sub("call", other, "status")),
                },
            )?
        }
        "bot" => {
            let sub = crate::fabushi_harness_cmd::peek_subcommand(args, idx);
            if sub == Some("bind-computer") || sub.is_none() || help_requested {
                parse_bot(args, idx, opts, help_requested)?
            } else if matches!(
                sub,
                Some("list-bots" | "list_bots" | "bind-bot-computer" | "bind_bot_computer")
            ) {
                return Ok(None);
            } else {
                crate::fabushi_harness_cmd::parse_harness_command(
                    "bot",
                    args,
                    idx,
                    opts,
                    help_requested,
                )?
            }
        }
        "miniapp" => {
            if !matches_sub_or_flag(args, idx, help_requested, &["list", "webmcp-call"]) {
                return Ok(None);
            }
            parse_miniapp(args, idx, opts, help_requested)?
        }
        "task" => {
            if !matches_sub_or_flag(args, idx, help_requested, &["list", "create", "approve"]) {
                return Ok(None);
            }
            parse_task(args, idx, opts, help_requested)?
        }
        "mcp" => {
            if !matches_sub_or_flag(
                args,
                idx,
                help_requested,
                &["status", "grants", "revoke", "config", "serve-stdio"],
            ) {
                return Ok(None);
            }
            parse_mcp(args, idx, opts, help_requested)?
        }
        "point-and-chat" | "point_and_chat" => {
            parse_point_and_chat(args, idx, opts, help_requested)?
        }
        "browser" => crate::browser_cmd::parse_browser_command(args, idx, opts, help_requested)?,
        "harness" | "rpc" | "orca" | "hermes" | "orchestration" | "workspace" | "workspaces"
        | "webhooks" | "webhook" | "automations" | "automation" | "worktree" | "worktrees"
        | "ide" | "computer" | "artifacts" | "artifact" | "plugin" | "plugins"
        | "serve" | "profile" | "proactive" | "moments" | "moment" | "federation"
        | "site" | "sites" | "guardrail" | "guardrails" | "lite" | "tasks" => {
            crate::fabushi_harness_cmd::parse_harness_command(
                head,
                args,
                idx,
                opts,
                help_requested,
            )?
        }
        _ => return Ok(None),
    };

    if version_requested {
        return Ok(Some(UnifiedParseOutcome::Version));
    }

    Ok(Some(outcome))
}

fn parse_simple_sub(
    cmd: &str,
    expected: &str,
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
    build: impl FnOnce(&str, &[String]) -> Result<UnifiedCommand, CliError>,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut ver = false;
    while idx < args.len() {
        let raw = &args[idx];
        if raw.starts_with('-') {
            if consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                continue;
            }
            return Err(unknown_flag(cmd, raw));
        }
        if sub.is_none() {
            sub = Some(raw.clone());
        } else {
            pos.push(raw.clone());
        }
        idx += 1;
    }
    if help_requested {
        return Ok(UnifiedParseOutcome::Help(cmd.into()));
    }
    let sub_name = sub.as_deref().ok_or_else(|| missing_sub(cmd, expected))?;
    Ok(UnifiedParseOutcome::Command(build(sub_name, &pos)?))
}

fn parse_daemon(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut foreground = false;
    let mut ver = false;
    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        if flag == "--foreground" {
            foreground = true;
            idx += 1;
            continue;
        }
        if raw.starts_with('-') {
            if consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                continue;
            }
            return Err(unknown_flag("daemon", raw));
        }
        if let Some(v) = eq_val {
            return Err(CliError::Usage(format!("Unexpected argument '{v}'")));
        }
        if sub.is_none() {
            sub = Some(raw.clone());
            idx += 1;
        } else {
            return Err(CliError::Usage(format!("Unexpected argument '{raw}' for 'daemon'")));
        }
    }
    if help_requested {
        return Ok(UnifiedParseOutcome::Help("daemon".into()));
    }
    let op = match sub.as_deref() {
        Some("status") => DaemonOp::Status,
        Some("start") => DaemonOp::Start { foreground },
        Some("stop") => DaemonOp::Stop,
        Some("install-service") => DaemonOp::InstallService,
        Some(other) => return Err(unknown_sub("daemon", other, "status|start|stop|install-service")),
        None => return Err(missing_sub("daemon", "status|start|stop|install-service")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Daemon { op }))
}

fn parse_auth(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let (mut sub, mut username, mut password, mut device_name, mut session_id) =
        (None, None, None, None, None);
    let (mut others, mut ver) = (false, false);

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--username" | "-u" => {
                username = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--password" | "-p" => {
                password = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--device-name" => {
                device_name = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--others" => {
                others = true;
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("auth", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else if session_id.is_none() {
                    session_id = Some(raw.clone());
                } else {
                    return Err(CliError::Usage(format!(
                        "Unexpected extra argument '{raw}' for 'auth'"
                    )));
                }
                idx += 1;
            }
        }
    }
    if help_requested {
        return Ok(UnifiedParseOutcome::Help("auth".into()));
    }
    let op = match sub.as_deref() {
        Some("login") => AuthOp::Login {
            username,
            password,
            device_name,
        },
        Some("logout") => AuthOp::Logout,
        Some("whoami") => AuthOp::Whoami,
        Some("sessions") => AuthOp::Sessions,
        Some("revoke") if session_id.as_deref() == Some("others") => AuthOp::Revoke {
            session_id: None,
            others: true,
        },
        Some("revoke") => AuthOp::Revoke { session_id, others },
        Some(other) => return Err(unknown_sub("auth", other, "login|logout|whoami|sessions|revoke")),
        None => return Err(missing_sub("auth", "login|logout|whoami|sessions|revoke")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Auth { op }))
}

fn parse_user(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut limit: u32 = 20;
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        if flag == "--limit" {
            let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
            limit = parse_num(flag, &val, "u32")?;
            idx += 1;
            continue;
        }
        if raw.starts_with('-') {
            if consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                continue;
            }
            return Err(unknown_flag("user", raw));
        }
        if sub.is_none() {
            sub = Some(raw.clone());
        } else {
            pos.push(raw.clone());
        }
        idx += 1;
    }
    if help_requested {
        return Ok(UnifiedParseOutcome::Help("user".into()));
    }
    let op = match sub.as_deref() {
        Some("info") => UserOp::Info {
            user_id: pos.first().map(|v| parse_num("user_id", v, "u64")).transpose()?,
        },
        Some("wallet") => UserOp::Wallet,
        Some("search") => {
            if pos.is_empty() {
                return Err(CliError::Usage("'user search' requires a <query>".into()));
            }
            UserOp::Search {
                query: pos.join(" "),
                limit,
            }
        }
        Some(other) => return Err(unknown_sub("user", other, "info|wallet|search")),
        None => return Err(missing_sub("user", "info|wallet|search")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::User { op }))
}

fn parse_device(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut online_only = false;
    let mut target: Option<TargetSelector> = None;
    let mut mode = "desktop".to_string();
    let (mut session_id, mut power_action, mut mac_address, mut broadcast_ip) =
        (None, None, None, None);
    let mut delay_minutes: Option<u32> = None;
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        match flag {
            "--online" => {
                online_only = true;
                idx += 1;
            }
            "--mode" => {
                mode = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                idx += 1;
            }
            "--session" => {
                session_id = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--mac" => {
                mac_address = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--broadcast" => {
                broadcast_ip = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--delay" => {
                let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                delay_minutes = Some(parse_num(flag, &val, "u32")?);
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("device", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else if sub.as_deref() == Some("power") && power_action.is_none() {
                    power_action = Some(raw.clone());
                } else {
                    set_target_id(&mut target, raw.clone())?;
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("device".into()));
    }

    let op = match sub.as_deref() {
        Some("list") => DeviceOp::List { online_only },
        Some("info") => DeviceOp::Info {
            target: require_target(target, "device info")?,
        },
        Some("connect") => DeviceOp::Connect {
            target: require_target(target, "device connect")?,
            mode,
        },
        Some("disconnect") => DeviceOp::Disconnect { target, session_id },
        Some("status") => DeviceOp::Status,
        Some("power") => {
            let action = power_action.ok_or_else(|| {
                CliError::Usage(
                    "Subcommand 'device power' requires <lock|sleep|reboot|shutdown|wol>".into(),
                )
            })?;
            let normalized = action.to_ascii_lowercase();
            if !matches!(normalized.as_str(), "lock" | "sleep" | "reboot" | "shutdown" | "wol") {
                return Err(CliError::Validation(format!(
                    "Unsupported power action '{action}' (expected lock|sleep|reboot|shutdown|wol)"
                )));
            }
            if normalized != "wol" && target.is_none() {
                return Err(CliError::Usage(format!(
                    "'device power {normalized}' requires a target <ID> or --m <pattern>"
                )));
            }
            if normalized == "wol" && target.is_none() && mac_address.is_none() {
                return Err(CliError::Usage(
                    "'device power wol' requires <ID|--m <pattern>> or --mac <MAC>".into(),
                ));
            }
            DeviceOp::Power {
                action: normalized,
                target,
                mac_address,
                broadcast_ip,
                delay_minutes,
            }
        }
        Some(other) => {
            return Err(unknown_sub("device", other, "list|info|connect|disconnect|status|power"));
        }
        None => return Err(missing_sub("device", "list|info|connect|disconnect|status|power")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Device { op }))
}

fn parse_cloudpc(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut target: Option<TargetSelector> = None;
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        if raw.starts_with('-') {
            if consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                continue;
            }
            return Err(unknown_flag("cloudpc", raw));
        }
        if sub.is_none() {
            sub = Some(raw.clone());
        } else {
            set_target_id(&mut target, raw.clone())?;
        }
        idx += 1;
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("cloudpc".into()));
    }

    let op = match sub.as_deref() {
        Some("list") => CloudPcOp::List,
        Some("launch") => CloudPcOp::Launch {
            target: require_target(target, "cloudpc launch")?,
        },
        Some("shutdown") => CloudPcOp::Shutdown {
            target: require_target(target, "cloudpc shutdown")?,
        },
        Some("connect") => CloudPcOp::Connect {
            target: require_target(target, "cloudpc connect")?,
        },
        Some("disconnect") => CloudPcOp::Disconnect { target },
        Some("status") => CloudPcOp::Status { target },
        Some(other) => {
            return Err(unknown_sub("cloudpc", other, "list|launch|shutdown|connect|disconnect|status"));
        }
        None => return Err(missing_sub("cloudpc", "list|launch|shutdown|connect|disconnect|status")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::CloudPc { op }))
}

fn parse_term(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let (mut sub, mut target, mut session_name, mut shell, mut timeout_ms) =
        (None, None, None, None, None);
    let mut cmd_parts: Vec<String> = Vec::new();
    let (mut after_double_dash, mut ver) = (false, false);

    while idx < args.len() {
        let raw = &args[idx];
        if after_double_dash {
            cmd_parts.push(raw.clone());
            idx += 1;
            continue;
        }
        if raw == "--" {
            after_double_dash = true;
            idx += 1;
            continue;
        }
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--session" | "-n" => {
                session_name = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--shell" => {
                shell = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--timeout" => {
                let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                timeout_ms = Some(parse_num(flag, &val, "u64")?);
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("term", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    if matches!(raw.as_str(), "open" | "exit" | "exec" | "ls") {
                        sub = Some(raw.clone());
                    } else {
                        sub = Some("open".to_string());
                        set_target_id(&mut target, raw.clone())?;
                    }
                } else if target.is_none() {
                    set_target_id(&mut target, raw.clone())?;
                } else if sub.as_deref() == Some("exec") {
                    cmd_parts.push(raw.clone());
                } else {
                    return Err(CliError::Usage(format!(
                        "Unexpected argument '{raw}' for 'term'"
                    )));
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("term".into()));
    }

    let op = match sub.as_deref() {
        Some("ls") => TermOp::List { target },
        Some("open") | None => {
            if sub.is_none() && target.is_none() {
                return Err(CliError::Usage(
                    "Subcommand 'term' requires [open|exit|exec] <ID|--m <pattern>>".into(),
                ));
            }
            TermOp::Open {
                target: require_target(target, "term open")?,
                session_name,
                shell,
            }
        }
        Some("exit") => TermOp::Exit {
            target: require_target(target, "term exit")?,
            session_name,
        },
        Some("exec") => {
            let target = require_target(target, "term exec")?;
            let command = cmd_parts.join(" ");
            if command.trim().is_empty() {
                return Err(CliError::Usage(
                    "'term exec' requires a command after '--' (e.g. fabushi term exec <ID> -- uname -a)".into(),
                ));
            }
            TermOp::Exec {
                target,
                session_name,
                timeout_ms,
                command,
            }
        }
        Some(other) => return Err(unknown_sub("term", other, "ls|open|exit|exec")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Term { op }))
}

fn parse_lterm(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let (mut shell, mut cols, mut rows) = (None, None, None);
    let (mut detach, mut ver) = (false, false);

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--shell" => {
                shell = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--cols" => {
                let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                cols = Some(parse_num(flag, &val, "u16")?);
                idx += 1;
            }
            "--rows" => {
                let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                rows = Some(parse_num(flag, &val, "u16")?);
                idx += 1;
            }
            "--detach" | "-d" => {
                detach = true;
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("lterm", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("lterm".into()));
    }

    let op = match sub.as_deref() {
        Some("ls") => LtermOp::Ls,
        Some("new") => LtermOp::New {
            name: pos.first().cloned(),
            shell,
            cols,
            rows,
            detach,
        },
        Some("attach") => LtermOp::Attach {
            name: pos.first().cloned(),
        },
        Some("has") => LtermOp::Has {
            name: pos
                .first()
                .cloned()
                .ok_or_else(|| CliError::Usage("'lterm has' requires <NAME>".into()))?,
        },
        Some("kill") => LtermOp::Kill {
            name: pos
                .first()
                .cloned()
                .ok_or_else(|| CliError::Usage("'lterm kill' requires <NAME>".into()))?,
        },
        Some("rename") => {
            if pos.len() < 2 {
                return Err(CliError::Usage("'lterm rename' requires <OLD> <NEW>".into()));
            }
            LtermOp::Rename {
                old_name: pos[0].clone(),
                new_name: pos[1].clone(),
            }
        }
        Some(other) => return Err(unknown_sub("lterm", other, "ls|new|attach|has|kill|rename")),
        None => return Err(missing_sub("lterm", "ls|new|attach|has|kill|rename")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Lterm { op }))
}

fn parse_screen(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let (mut sub, mut target, mut out_path, mut display_index) = (None, None, None, None);
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--out" | "-o" => {
                out_path = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--display" => {
                let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                display_index = Some(parse_num(flag, &val, "u32")?);
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("screen", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else {
                    set_target_id(&mut target, raw.clone())?;
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("screen".into()));
    }

    match sub.as_deref() {
        Some("capture") => Ok(UnifiedParseOutcome::Command(UnifiedCommand::ScreenCapture {
            target: require_target(target, "screen capture")?,
            out_path,
            display_index,
        })),
        Some(other) => Err(unknown_sub("screen", other, "capture")),
        None => Err(CliError::Usage(
            "Subcommand 'screen' requires 'capture <ID|--m <pattern>> [--out PATH]'".into(),
        )),
    }
}

fn parse_input(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let (mut sub, mut target) = (None, None);
    let (mut x, mut y, mut dx, mut dy, mut scroll_x, mut scroll_y) =
        (None, None, None, None, None, None);
    let mut button = "left".to_string();
    let mut clicks: u8 = 1;
    let mut relative = false;
    let (mut text, mut key) = (None, None);
    let (mut modifiers, mut pos) = (Vec::new(), Vec::new());
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--x" | "--y" | "--dx" | "--dy" | "--scroll-x" | "--scroll-y" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                let parsed = parse_num(flag, &v, "i32")?;
                match flag {
                    "--x" => x = Some(parsed),
                    "--y" => y = Some(parsed),
                    "--dx" => dx = Some(parsed),
                    "--dy" => dy = Some(parsed),
                    "--scroll-x" => scroll_x = Some(parsed),
                    _ => scroll_y = Some(parsed),
                }
                idx += 1;
            }
            "--button" => {
                button = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                idx += 1;
            }
            "--clicks" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                clicks = parse_num(flag, &v, "u8")?;
                idx += 1;
            }
            "--relative" => {
                relative = true;
                idx += 1;
            }
            "--text" => {
                text = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--key" => {
                key = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--modifiers" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                modifiers.extend(v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    if raw[1..].parse::<i32>().is_ok() && sub.is_some() {
                        pos.push(raw.clone());
                        idx += 1;
                    } else {
                        return Err(unknown_flag("input", raw));
                    }
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else if target.is_none() {
                    set_target_id(&mut target, raw.clone())?;
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("input".into()));
    }

    let op = match sub.as_deref() {
        Some("click") => {
            let target = require_target(target, "input click")?;
            if x.is_none() && pos.len() >= 2 {
                x = Some(parse_num("x", &pos[0], "i32")?);
                y = Some(parse_num("y", &pos[1], "i32")?);
            }
            InputOp::Click { target, x, y, button, clicks }
        }
        Some("move") => {
            let target = require_target(target, "input move")?;
            if x.is_none() && pos.len() >= 2 {
                x = Some(parse_num("x", &pos[0], "i32")?);
                y = Some(parse_num("y", &pos[1], "i32")?);
            }
            InputOp::Move { target, x, y, dx, dy, relative }
        }
        Some("drag") => {
            let target = require_target(target, "input drag")?;
            if x.is_none() && pos.len() >= 4 {
                x = Some(parse_num("x", &pos[0], "i32")?);
                y = Some(parse_num("y", &pos[1], "i32")?);
                dx = Some(parse_num("dx", &pos[2], "i32")?);
                dy = Some(parse_num("dy", &pos[3], "i32")?);
            }
            InputOp::Drag { target, x, y, dx, dy, button }
        }
        Some("scroll") => {
            let target = require_target(target, "input scroll")?;
            if scroll_y.is_none() && pos.len() == 1 {
                scroll_y = Some(parse_num("scroll_y", &pos[0], "i32")?);
            } else if scroll_x.is_none() && scroll_y.is_none() && pos.len() >= 2 {
                scroll_x = Some(parse_num("scroll_x", &pos[0], "i32")?);
                scroll_y = Some(parse_num("scroll_y", &pos[1], "i32")?);
            }
            InputOp::Scroll {
                target,
                x,
                y,
                scroll_x: scroll_x.unwrap_or(0),
                scroll_y: scroll_y.unwrap_or(0),
            }
        }
        Some("type") => {
            let target = require_target(target, "input type")?;
            let final_text = text.unwrap_or_else(|| pos.join(" "));
            if final_text.is_empty() {
                return Err(CliError::Usage("'input type' requires text to type".into()));
            }
            InputOp::Type { target, text: final_text }
        }
        Some("hotkey") => {
            let target = require_target(target, "input hotkey")?;
            let (final_key, final_mods) = if let Some(k) = key {
                (k, modifiers)
            } else {
                if pos.is_empty() {
                    return Err(CliError::Usage("'input hotkey' requires a key combo (e.g. Cmd+C)".into()));
                }
                let joined = pos.join("+");
                let mut parts: Vec<String> = joined
                    .split('+')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                let main_key = parts.pop().unwrap_or_default();
                let mut all_mods = modifiers;
                all_mods.extend(parts);
                (main_key, all_mods)
            };
            InputOp::Hotkey {
                target,
                key: final_key,
                modifiers: final_mods,
            }
        }
        Some(other) => return Err(unknown_sub("input", other, "click|move|drag|scroll|type|hotkey")),
        None => return Err(missing_sub("input", "click|move|drag|scroll|type|hotkey")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Input { op }))
}

fn parse_clipboard(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let (mut sub, mut target, mut text, mut image_b64, mut mime_type) =
        (None, None, None, None, None);
    let mut pos: Vec<String> = Vec::new();
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--text" => {
                text = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--image-b64" => {
                image_b64 = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--mime" => {
                mime_type = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("clipboard", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else if target.is_none() {
                    set_target_id(&mut target, raw.clone())?;
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("clipboard".into()));
    }

    let op = match sub.as_deref() {
        Some("get") => ClipboardOp::Get {
            target: require_target(target, "clipboard get")?,
        },
        Some("set") => {
            let target = require_target(target, "clipboard set")?;
            let final_text = text.or_else(|| (!pos.is_empty()).then(|| pos.join(" ")));
            if final_text.is_none() && image_b64.is_none() {
                return Err(CliError::Usage(
                    "'clipboard set' requires <TEXT> or --text / --image-b64".into(),
                ));
            }
            ClipboardOp::Set {
                target,
                text: final_text,
                image_b64,
                mime_type,
            }
        }
        Some(other) => return Err(unknown_sub("clipboard", other, "get|set")),
        None => return Err(missing_sub("clipboard", "get|set")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Clipboard { op }))
}

fn parse_file(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let (mut sub, mut target, mut max_bytes, mut from_local) = (None, None, None, None);
    let (mut create_dirs, mut ver) = (false, false);
    let mut pos: Vec<String> = Vec::new();

    while idx < args.len() {
        let raw = &args[idx];
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--max-bytes" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                max_bytes = Some(parse_num::<u64>(flag, &v, "u64")? as usize);
                idx += 1;
            }
            "--from" => {
                from_local = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--create-dirs" => {
                create_dirs = true;
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("file", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else if target.is_none() {
                    set_target_id(&mut target, raw.clone())?;
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("file".into()));
    }

    let op = match sub.as_deref() {
        Some("ls") => FileOp::Ls {
            target: require_target(target, "file ls")?,
            path: pos.first().cloned().unwrap_or_else(|| ".".to_string()),
        },
        Some("read") => FileOp::Read {
            target: require_target(target, "file read")?,
            path: pos
                .first()
                .cloned()
                .ok_or_else(|| CliError::Usage("'file read' requires <PATH>".into()))?,
            max_bytes,
        },
        Some("write") => {
            let target = require_target(target, "file write")?;
            let path = pos
                .first()
                .cloned()
                .ok_or_else(|| CliError::Usage("'file write' requires <PATH>".into()))?;
            let content = (pos.len() > 1).then(|| pos[1..].join(" "));
            if content.is_none() && from_local.is_none() {
                return Err(CliError::Usage(
                    "'file write' requires inline <CONTENT> or --from <LOCAL_FILE>".into(),
                ));
            }
            FileOp::Write {
                target,
                path,
                content,
                from_local,
                create_dirs,
            }
        }
        Some("push") => {
            let target = require_target(target, "file push")?;
            if pos.len() < 2 {
                return Err(CliError::Usage(
                    "'file push' requires <LOCAL_PATH> <REMOTE_PATH>".into(),
                ));
            }
            FileOp::Push {
                target,
                local_path: pos[0].clone(),
                remote_path: pos[1].clone(),
            }
        }
        Some("pull") => {
            let target = require_target(target, "file pull")?;
            if pos.len() < 2 {
                return Err(CliError::Usage(
                    "'file pull' requires <REMOTE_PATH> <LOCAL_PATH>".into(),
                ));
            }
            FileOp::Pull {
                target,
                remote_path: pos[0].clone(),
                local_path: pos[1].clone(),
            }
        }
        Some(other) => return Err(unknown_sub("file", other, "ls|read|write|push|pull")),
        None => return Err(missing_sub("file", "ls|read|write|push|pull")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::File { op }))
}

fn parse_chat(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut limit: u32 = 20;
    let mut chat_type = "group".to_string();
    let mut member_ids: Vec<u64> = Vec::new();
    let mut pos: Vec<String> = Vec::new();
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--limit" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                limit = parse_num(flag, &v, "u32")?;
                idx += 1;
            }
            "--type" => {
                chat_type = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                idx += 1;
            }
            "--members" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                for part in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    member_ids.push(parse_num("--members", part, "u64")?);
                }
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    if raw[1..].parse::<i64>().is_ok() && sub.is_some() {
                        pos.push(raw.clone());
                        idx += 1;
                    } else {
                        return Err(unknown_flag("chat", raw));
                    }
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("chat".into()));
    }

    let op = match sub.as_deref() {
        Some("list") => ChatOp::List { limit },
        Some("info") => {
            let cid = pos
                .first()
                .ok_or_else(|| CliError::Usage("'chat info' requires <chat_id>".into()))?;
            ChatOp::Info {
                chat_id: parse_num("chat_id", cid, "i64")?,
            }
        }
        Some("create") => {
            if pos.is_empty() {
                return Err(CliError::Usage("'chat create' requires <title>".into()));
            }
            ChatOp::Create {
                title: pos.join(" "),
                chat_type,
                member_ids,
            }
        }
        Some(other) => return Err(unknown_sub("chat", other, "list|info|create")),
        None => return Err(missing_sub("chat", "list|info|create")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Chat { op }))
}

fn parse_msg(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut limit: u32 = 20;
    let (mut offset_id, mut reply_to_id, mut chat_id_flag) = (None, None, None);
    let (mut for_everyone, mut ver) = (false, false);
    let mut pos: Vec<String> = Vec::new();

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--limit" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                limit = parse_num(flag, &v, "u32")?;
                idx += 1;
            }
            "--offset-id" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                offset_id = Some(parse_num(flag, &v, "i64")?);
                idx += 1;
            }
            "--reply-to" | "--reply-to-id" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                reply_to_id = Some(parse_num(flag, &v, "i64")?);
                idx += 1;
            }
            "--chat-id" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                chat_id_flag = Some(parse_num(flag, &v, "i64")?);
                idx += 1;
            }
            "--for-everyone" | "--revoke" => {
                for_everyone = match eq_val {
                    Some(v) => parse_bool_str(flag, v)?,
                    None => true,
                };
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    if raw[1..].parse::<i64>().is_ok() && sub.is_some() {
                        pos.push(raw.clone());
                        idx += 1;
                    } else {
                        return Err(unknown_flag("msg", raw));
                    }
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("msg".into()));
    }

    let op = match sub.as_deref() {
        Some("send") => {
            if pos.len() < 2 {
                return Err(CliError::Usage("'msg send' requires <chat_id> <text>".into()));
            }
            MsgOp::Send {
                chat_id: parse_num("chat_id", &pos[0], "i64")?,
                text: pos[1..].join(" "),
                reply_to_id,
            }
        }
        Some("history") => {
            let cid = pos
                .first()
                .ok_or_else(|| CliError::Usage("'msg history' requires <chat_id>".into()))?;
            MsgOp::History {
                chat_id: parse_num("chat_id", cid, "i64")?,
                limit,
                offset_id,
            }
        }
        Some("search") => {
            if pos.is_empty() {
                return Err(CliError::Usage("'msg search' requires <query>".into()));
            }
            MsgOp::Search {
                query: pos.join(" "),
                chat_id: chat_id_flag,
                limit,
            }
        }
        Some("delete") => {
            if pos.len() < 2 {
                return Err(CliError::Usage(
                    "'msg delete' requires <chat_id> <message_ids...>".into(),
                ));
            }
            let chat_id = parse_num("chat_id", &pos[0], "i64")?;
            let mut ids = Vec::new();
            for raw_id in &pos[1..] {
                for part in raw_id.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    ids.push(parse_num("message_id", part, "i64")?);
                }
            }
            MsgOp::Delete {
                chat_id,
                message_ids: ids,
                for_everyone,
            }
        }
        Some("react") => {
            if pos.len() < 3 {
                return Err(CliError::Usage(
                    "'msg react' requires <chat_id> <message_id> <emoji>".into(),
                ));
            }
            MsgOp::React {
                chat_id: parse_num("chat_id", &pos[0], "i64")?,
                message_id: parse_num("message_id", &pos[1], "i64")?,
                emoji: pos[2].clone(),
            }
        }
        Some(other) => return Err(unknown_sub("msg", other, "send|history|search|delete|react")),
        None => return Err(missing_sub("msg", "send|history|search|delete|react")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Msg { op }))
}

fn parse_search(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut chat_id: Option<i64> = None;
    let mut limit: u32 = 20;
    let mut pos: Vec<String> = Vec::new();
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--chat-id" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                chat_id = Some(parse_num(flag, &v, "i64")?);
                idx += 1;
            }
            "--limit" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                limit = parse_num(flag, &v, "u32")?;
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("search", raw));
                }
            }
            _ => {
                pos.push(raw.clone());
                idx += 1;
            }
        }
    }
    if help_requested {
        return Ok(UnifiedParseOutcome::Help("search".into()));
    }
    if pos.is_empty() {
        return Err(CliError::Usage("Subcommand 'search' requires <query>".into()));
    }
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Search {
        query: pos.join(" "),
        chat_id,
        limit,
    }))
}

fn parse_bot(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let (mut sub, mut bot_id, mut target) = (None, None, None);
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        if try_parse_match_flag(args, &mut idx, &mut target)? {
            continue;
        }
        if raw.starts_with('-') {
            if consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                continue;
            }
            return Err(unknown_flag("bot", raw));
        }
        if sub.is_none() {
            sub = Some(raw.clone());
        } else if bot_id.is_none() {
            bot_id = Some(parse_num("bot_id", raw, "u64")?);
        } else {
            set_target_id(&mut target, raw.clone())?;
        }
        idx += 1;
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("bot".into()));
    }

    let op = match sub.as_deref() {
        Some("list") => BotOp::List,
        Some("bind-computer") => BotOp::BindComputer {
            bot_id: bot_id.ok_or_else(|| {
                CliError::Usage("'bot bind-computer' requires <bot_id> <ID|--m <pattern>>".into())
            })?,
            target: require_target(target, "bot bind-computer")?,
        },
        Some(other) => return Err(unknown_sub("bot", other, "list|bind-computer")),
        None => return Err(missing_sub("bot", "list|bind-computer")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Bot { op }))
}

fn parse_miniapp(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut json_args: Value = Value::Object(Default::default());
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        if matches!(flag, "--args" | "--json") {
            let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
            json_args = serde_json::from_str(&val)
                .map_err(|e| CliError::Validation(format!("Invalid JSON for '{flag}': {e}")))?;
            idx += 1;
            continue;
        }
        if raw.starts_with('-') {
            if consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                continue;
            }
            return Err(unknown_flag("miniapp", raw));
        }
        if sub.is_none() {
            sub = Some(raw.clone());
        } else {
            pos.push(raw.clone());
        }
        idx += 1;
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("miniapp".into()));
    }

    let op = match sub.as_deref() {
        Some("list") => MiniAppOp::List,
        Some("webmcp-call") => {
            if pos.len() < 3 {
                return Err(CliError::Usage(
                    "'miniapp webmcp-call' requires <bot_username> <short_name> <tool_name>".into(),
                ));
            }
            MiniAppOp::WebMcpCall {
                bot_username: pos[0].clone(),
                short_name: pos[1].clone(),
                tool_name: pos[2].clone(),
                args: json_args,
            }
        }
        Some(other) => return Err(unknown_sub("miniapp", other, "list|webmcp-call")),
        None => return Err(missing_sub("miniapp", "list|webmcp-call")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::MiniApp { op }))
}

fn parse_task(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let (mut target_node_id, mut reason) = (None, None);
    let mut decision = "approve".to_string();
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--node" | "--node-id" => {
                target_node_id = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            "--decision" => {
                decision = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                idx += 1;
            }
            "--reason" => {
                reason = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("task", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("task".into()));
    }

    let op = match sub.as_deref() {
        Some("list") => TaskOp::List,
        Some("create") => {
            if pos.is_empty() {
                return Err(CliError::Usage("'task create' requires <title>".into()));
            }
            TaskOp::Create {
                title: pos.join(" "),
                target_node_id,
            }
        }
        Some("approve") => TaskOp::Approve {
            task_id: pos
                .first()
                .cloned()
                .ok_or_else(|| CliError::Usage("'task approve' requires <task_id>".into()))?,
            decision,
            reason,
        },
        Some(other) => return Err(unknown_sub("task", other, "list|create|approve")),
        None => return Err(missing_sub("task", "list|create|approve")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Task { op }))
}

fn parse_mcp(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut sub: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut client = McpClientTarget::All;
    let mut url: Option<String> = None;
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--client" | "-c" => {
                let v = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                client = McpClientTarget::parse(&v)?;
                idx += 1;
            }
            "--url" => {
                url = Some(crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?);
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("mcp", raw));
                }
            }
            _ => {
                if sub.is_none() {
                    sub = Some(raw.clone());
                } else {
                    pos.push(raw.clone());
                }
                idx += 1;
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("mcp".into()));
    }

    let op = match sub.as_deref() {
        Some("status") => McpOp::Status { url },
        Some("grants") => McpOp::Grants,
        Some("revoke") => McpOp::Revoke {
            family_id: pos
                .first()
                .cloned()
                .ok_or_else(|| CliError::Usage("'mcp revoke' requires <family_id>".into()))?,
        },
        Some("config") => McpOp::Config { client, url },
        Some("serve-stdio") => McpOp::ServeStdio { url },
        Some(other) => return Err(unknown_sub("mcp", other, "status|grants|revoke|config|serve-stdio")),
        None => return Err(missing_sub("mcp", "status|grants|revoke|config|serve-stdio")),
    };
    Ok(UnifiedParseOutcome::Command(UnifiedCommand::Mcp { op }))
}

fn parse_point_and_chat(
    args: &[String],
    mut idx: usize,
    opts: &mut GlobalOptions,
    mut help_requested: bool,
) -> Result<UnifiedParseOutcome, CliError> {
    let mut bot_id: Option<i64> = None;
    let mut ver = false;

    while idx < args.len() {
        let raw = &args[idx];
        let (flag, eq_val) = split_flag_eq(raw);
        match flag {
            "--bot" | "--bot-id" => {
                let val = crate::cli_parser::take_flag_val(args, &mut idx, flag, eq_val)?;
                let parsed = val.trim().parse::<i64>().map_err(|_| {
                    CliError::Validation(format!(
                        "Invalid integer for '{flag}': '{val}' (expected positive bot user_id)"
                    ))
                })?;
                if parsed <= 0 {
                    return Err(CliError::Validation(format!(
                        "Invalid value for '{flag}': '{val}' (expected positive bot user_id)"
                    )));
                }
                bot_id = Some(parsed);
                idx += 1;
            }
            _ if raw.starts_with('-') => {
                if !consume_global_or_help(args, &mut idx, opts, &mut help_requested, &mut ver)? {
                    return Err(unknown_flag("point-and-chat", raw));
                }
            }
            _ => {
                return Err(CliError::Usage(format!(
                    "Unexpected argument '{raw}' for 'point-and-chat'. Run 'fabushi point-and-chat --help' for usage."
                )));
            }
        }
    }

    if help_requested {
        return Ok(UnifiedParseOutcome::Help("point-and-chat".into()));
    }
    if ver {
        return Ok(UnifiedParseOutcome::Version);
    }

    Ok(UnifiedParseOutcome::Command(UnifiedCommand::PointAndChat {
        bot_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_parser::{CliCommand, OutputFormat, parse_args};
    use crate::help::format_topic_help;
    use crate::registry::{build_default_registry, default_cli_schema};

    #[test]
    fn parses_point_and_chat_default_bot_and_help() {
        let registry = build_default_registry();
        let schema = default_cli_schema(&registry);

        let args = vec!["point-and-chat".to_string()];
        let parsed = parse_args(&args, &registry, &schema, None).expect("default parse");
        assert_eq!(
            parsed.command,
            CliCommand::Unified(UnifiedCommand::PointAndChat { bot_id: None })
        );

        let with_bot = vec![
            "point-and-chat".to_string(),
            "--bot".to_string(),
            "777000".to_string(),
            "--output".to_string(),
            "text".to_string(),
        ];
        let parsed_bot = parse_args(&with_bot, &registry, &schema, None).expect("bot parse");
        assert_eq!(parsed_bot.options.output_format, Some(OutputFormat::Text));
        assert_eq!(
            parsed_bot.command,
            CliCommand::Unified(UnifiedCommand::PointAndChat {
                bot_id: Some(777_000)
            })
        );

        let help_args = vec!["point-and-chat".to_string(), "--help".to_string()];
        let parsed_help = parse_args(&help_args, &registry, &schema, None).expect("help parse");
        assert_eq!(
            parsed_help.command,
            CliCommand::Help {
                topic: Some("point-and-chat".to_string())
            }
        );
        let help_text = format_topic_help(&schema, Some("point-and-chat")).expect("topic help");
        assert!(help_text.contains("ui.point_and_chat"));
        assert!(help_text.contains("Wayland"));

        let bad_bot = vec![
            "point-and-chat".to_string(),
            "--bot".to_string(),
            "0".to_string(),
        ];
        assert!(parse_args(&bad_bot, &registry, &schema, None).is_err());
    }

    #[test]
    fn parses_federation_site_bot_commands() {
        let registry = build_default_registry();
        let schema = default_cli_schema(&registry);

        let connect_args = vec![
            "federation".to_string(),
            "connect".to_string(),
            "https://sarvakosa.com".to_string(),
        ];
        let parsed = parse_args(&connect_args, &registry, &schema, None).expect("connect parse");
        match parsed.command {
            CliCommand::Unified(UnifiedCommand::Harness(cmd)) => {
                assert_eq!(cmd.namespace, "federation");
                assert_eq!(cmd.subcommand, "connect");
                assert_eq!(cmd.args, vec!["https://sarvakosa.com".to_string()]);
            }
            other => panic!("expected FabushiHarness command, got {other:?}"),
        }

        let alias_args = vec![
            "site".to_string(),
            "discover".to_string(),
            "sarvakosa.com".to_string(),
        ];
        let parsed_alias = parse_args(&alias_args, &registry, &schema, None).expect("alias parse");
        match parsed_alias.command {
            CliCommand::Unified(UnifiedCommand::Harness(cmd)) => {
                assert_eq!(cmd.namespace, "federation");
                assert_eq!(cmd.subcommand, "discover");
                assert_eq!(cmd.args, vec!["sarvakosa.com".to_string()]);
            }
            other => panic!("expected FabushiHarness command, got {other:?}"),
        }

        let invoke_args = vec![
            "federation".to_string(),
            "invoke".to_string(),
            "--domain".to_string(),
            "sarvakosa.com".to_string(),
            "--skill".to_string(),
            "sarvakosa-geo-search".to_string(),
            "--query".to_string(),
            "大悲咒".to_string(),
        ];
        let parsed_invoke =
            parse_args(&invoke_args, &registry, &schema, None).expect("invoke parse");
        match parsed_invoke.command {
            CliCommand::Unified(UnifiedCommand::Harness(cmd)) => {
                assert_eq!(cmd.namespace, "federation");
                assert_eq!(cmd.subcommand, "invoke");
                assert_eq!(cmd.args.len(), 6);
            }
            other => panic!("expected FabushiHarness command, got {other:?}"),
        }
    }

    #[test]
    fn parses_noca_guardrail_lite_and_tasks_commands() {
        let registry = build_default_registry();
        let schema = default_cli_schema(&registry);

        let gr_args = vec!["guardrail".to_string(), "status".to_string()];
        let parsed_gr = parse_args(&gr_args, &registry, &schema, None).expect("guardrail parse");
        match parsed_gr.command {
            CliCommand::Unified(UnifiedCommand::Harness(cmd)) => {
                assert_eq!(cmd.namespace, "guardrail");
                assert_eq!(cmd.subcommand, "status");
            }
            other => panic!("expected FabushiHarness guardrail command, got {other:?}"),
        }

        let lite_args = vec![
            "lite".to_string(),
            "send".to_string(),
            "session-1".to_string(),
            "GET".to_string(),
            "/api/v1/computer/state".to_string(),
        ];
        let parsed_lite = parse_args(&lite_args, &registry, &schema, None).expect("lite parse");
        match parsed_lite.command {
            CliCommand::Unified(UnifiedCommand::Harness(cmd)) => {
                assert_eq!(cmd.namespace, "lite");
                assert_eq!(cmd.subcommand, "send");
                assert_eq!(cmd.args.len(), 3);
            }
            other => panic!("expected FabushiHarness lite command, got {other:?}"),
        }

        let tasks_args = vec![
            "tasks".to_string(),
            "whiteboard".to_string(),
            "task-42".to_string(),
            "executor".to_string(),
        ];
        let parsed_tasks = parse_args(&tasks_args, &registry, &schema, None).expect("tasks parse");
        match parsed_tasks.command {
            CliCommand::Unified(UnifiedCommand::Harness(cmd)) => {
                assert_eq!(cmd.namespace, "tasks");
                assert_eq!(cmd.subcommand, "whiteboard");
                assert_eq!(cmd.args, vec!["task-42".to_string(), "executor".to_string()]);
            }
            other => panic!("expected FabushiHarness tasks command, got {other:?}"),
        }
    }
}
