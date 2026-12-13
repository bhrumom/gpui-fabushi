use crate::registry::{
    DEFAULT_SERVER_URL, resolve_action, resolve_category, resolve_category_action,
};
use gpui_telegram_core::action_bus::{ActionCategory, CliSchemaExport, CliSubcommandSpec};
use serde_json::Value;
use std::fmt::Write as _;

pub fn format_top_level_help(schema: &CliSchemaExport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {} — Unified Fabushi Desktop, Remote Control, IM & MCP CLI",
        schema.program_name, schema.version
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "USAGE:");
    let _ = writeln!(
        out,
        "  {} [GLOBAL OPTIONS] <COMMAND> [SUBCOMMAND] [ARGS...]",
        schema.program_name
    );
    let _ = writeln!(
        out,
        "  {} [GLOBAL OPTIONS] <ACTION> [ARGS...]",
        schema.program_name
    );
    let _ = writeln!(
        out,
        "  {} [GLOBAL OPTIONS] <CATEGORY> <ACTION> [ARGS...]",
        schema.program_name
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "GLOBAL OPTIONS:");
    let _ = writeln!(
        out,
        "  -s, --server, --server-url <URL>  Server base URL [env: FABUSHI_SERVER_URL; legacy: GPUI_TELEGRAM_SERVER_URL, OPENBOT_SERVER_URL, ORCA_SERVER_URL] (default: {DEFAULT_SERVER_URL})"
    );
    let _ = writeln!(
        out,
        "  -t, --token <TOKEN>               Bearer auth token [env: FABUSHI_TOKEN; legacy: GPUI_TELEGRAM_TOKEN, GPUI_TG_TOKEN, OPENBOT_TOKEN, ORCA_TOKEN]"
    );
    let _ = writeln!(
        out,
        "      --socket, --socket-path <PATH> Local IPC socket/pipe override (fails loudly if offline; no silent HTTP fallback) [env: FABUSHI_IPC_SOCKET; legacy: GPUI_TELEGRAM_IPC_SOCKET, ORCA_IPC_SOCKET]"
    );
    let _ = writeln!(
        out,
        "                                    Config home: ~/.fabushi [env: FABUSHI_HOME, FABUSHI_DATA_DIR; legacy: OPENBOT_DATA_DIR, ORCA_DATA_DIR]"
    );
    let _ = writeln!(
        out,
        "      --local                       Execute Action Bus locally in-memory instead of remote server"
    );
    let _ = writeln!(
        out,
        "      --remote                      Prefer remote HTTP server over local Desktop/Daemon IPC"
    );
    let _ = writeln!(
        out,
        "      --user-id <U64>               Caller user_id for --local ActionContext"
    );
    let _ = writeln!(
        out,
        "  -y, --yes, --approve              Approve High/CriticalDestructive action gates automatically"
    );
    let _ = writeln!(
        out,
        "      --approval-token <TOKEN>      Pre-authorized X-Approval-Token for High-risk remote actions"
    );
    let _ = writeln!(
        out,
        "      --non-interactive             Never prompt on stdin; fail closed when approval is required"
    );
    let _ = writeln!(
        out,
        "      --output <json|text>          Output format (default: json for unified commands, text for list)"
    );
    let _ = writeln!(
        out,
        "      --json-output                 Alias for --output json"
    );
    let _ = writeln!(
        out,
        "      --compact                     Print compact single-line JSON"
    );
    let _ = writeln!(
        out,
        "  -h, --help                        Show help information"
    );
    let _ = writeln!(
        out,
        "  -V, --version                     Show version information"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "SYSTEM & DAEMON:");
    let _ = writeln!(
        out,
        "  version                           Print Fabushi CLI version (JSON envelope)"
    );
    let _ = writeln!(
        out,
        "  status                            Inspect local IPC daemon, desktop, and session status"
    );
    let _ = writeln!(
        out,
        "  echo [msg]                        Echo test payload through local IPC"
    );
    let _ = writeln!(out, "  daemon status|start|stop|install-service");
    let _ = writeln!(
        out,
        "  app open|permissions|init|pack|sign|verify|install|list|info|rollback|uninstall|pack-flagship|inspect-url|preflight|publish|submissions|unpublish|republish|domain-challenge|domain-verify|domains|review-queue|review-decision|shortcuts|pull|push|history|diff|revert|bump|channel|fork|github-init|key-sync"
    );
    let _ = writeln!(
        out,
        "  moderation models|report|reports|audits|visibility"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "AUTH & ACCOUNT:");
    let _ = writeln!(out, "  auth login|logout|whoami|sessions|revoke");
    let _ = writeln!(out, "  user info|wallet|search");
    let _ = writeln!(
        out,
        "  vault status                      Inspect encrypted User Vault status"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "REMOTE DEVICES, CLOUD PC & ASSIST (supports <ID> or --m <pattern>):"
    );
    let _ = writeln!(
        out,
        "  device list|info|connect|disconnect|status|power <lock|sleep|reboot|shutdown|wol>"
    );
    let _ = writeln!(
        out,
        "  cloudpc list|launch|shutdown|connect|disconnect|status"
    );
    let _ = writeln!(
        out,
        "  assist id|reset-code|set-code <CODE>|allow <on|off>|start <ID> [CODE]"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "PERSISTENT TERMINALS:");
    let _ = writeln!(
        out,
        "  term [open] <ID|--m>|exit <ID|--m>|exec <ID|--m> -- <CMD>"
    );
    let _ = writeln!(
        out,
        "  lterm ls|new [NAME] [--shell]|attach [NAME]|has <NAME>|kill <NAME>|rename <OLD> <NEW>"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "SCREEN, INPUT, CLIPBOARD & FILES:");
    let _ = writeln!(
        out,
        "  point-and-chat [--bot <ID>]       Trigger Fabushi Point and Chat overlay via local Desktop IPC (Wayland/external shortcuts)"
    );
    let _ = writeln!(
        out,
        "  screen capture <ID|--m> [--out PATH] [--display INDEX]"
    );
    let _ = writeln!(
        out,
        "  input click|move|drag|scroll|type|hotkey <ID|--m> ..."
    );
    let _ = writeln!(out, "  clipboard get|set <ID|--m> ...");
    let _ = writeln!(out, "  file ls|read|write|push|pull <ID|--m> ...");
    let _ = writeln!(out);
    let _ = writeln!(out, "FABUSHI AGENTS, WORKSPACES, WORKFLOWS & AUTOMATION:");
    let _ = writeln!(
        out,
        "  agent create|list|get|update|delete|duplicate|generate-profile|export|import|bind-computer|..."
    );
    let _ = writeln!(
        out,
        "  browser skill|help|install-skill|status|spaces|tabs|snapshot|run|profiles|emergency-stop  Fabushi Browser v3, Fingerprint Profiles & Chrome MV3 bridge"
    );
    let _ = writeln!(
        out,
        "  workspace [list|create|open|status|...|worktree <op>|ide <op>]"
    );
    let _ = writeln!(
        out,
        "  worktree list|create|open|close|status|...    Git worktree & isolation management"
    );
    let _ = writeln!(
        out,
        "  orchestration run-create|...                  Multi-agent orchestration pipelines"
    );
    let _ = writeln!(
        out,
        "  workflow list|show|create|validate|run|pause|resume|delete|runs|schedule-preview|package|kv  Manage, package & run internal Fabushi workflows"
    );
    let _ = writeln!(
        out,
        "  proactive status|agenda|schedule|snooze|cancel|trigger|dreaming|budget|policy  Manage Fabushi Proactive Butler commitments, policies & budgets"
    );
    let _ = writeln!(
        out,
        "  moments list|generate                         Browse living Fabushi Moments and trigger on-demand generation"
    );
    let _ = writeln!(
        out,
        "  webhook list|create|...                       Signed webhook triggers (alias: webhooks)"
    );
    let _ = writeln!(
        out,
        "  automation list|create|...                    Scheduled & event automations (alias: automations)"
    );
    let _ = writeln!(
        out,
        "  mcp status|grants|revoke <family_id>|config [--client antigravity|claude|cursor|vscode]|serve-stdio"
    );
    let _ = writeln!(
        out,
        "  serve [--data-dir DIR --bind ADDR] | [ide serve args]  Start Fabushi local/API servers"
    );
    let _ = writeln!(
        out,
        "  avatar-eval | theme-eval | ui-probe           Headless Fabushi avatar, theme & UI specs"
    );
    let _ = writeln!(
        out,
        "  (Legacy compat aliases: openbot ..., runtime ..., bot ..., --format hermes)"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "IM, MINIAPPS & TASKS:");
    let _ = writeln!(out, "  chat list|info|create");
    let _ = writeln!(out, "  msg send|history|search|delete|react");
    let _ = writeln!(out, "  search <query> [--chat-id ID] [--limit N]");
    let _ = writeln!(out, "  call status [call_id]");
    let _ = writeln!(
        out,
        "  bot list|bind-computer <bot_id> <ID|--m>      Legacy alias for 'fabushi agent'"
    );
    let _ = writeln!(
        out,
        "  miniapp list|webmcp-call <bot> <short> <tool> [--args JSON]"
    );
    let _ = writeln!(out, "  task list|create|approve");
    let _ = writeln!(out);
    let _ = writeln!(out, "ACTION BUS META SUBCOMMANDS:");
    let _ = writeln!(
        out,
        "  list [--category <cat>] [--remote] [--local]  List available Platform Actions"
    );
    let _ = writeln!(
        out,
        "  export-schema [--format cli|openapi|mcp|fabushi] Export Action Bus schema (default: cli; tool schema primary: fabushi, alias: hermes)"
    );
    let _ = writeln!(
        out,
        "  schema <action> [--remote] [--local]          Inspect input/output JSON Schema for an action"
    );
    let _ = writeln!(
        out,
        "  approve <gate_id> [--decision approve_once|deny] [--reason <text>]  Decide a pending ApprovalGate"
    );
    let _ = writeln!(
        out,
        "  help [topic]                                  Show help for a command or category"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "ACTION SUBCOMMANDS (generated from Action Bus schema):"
    );
    for sub in &schema.subcommands {
        let approval_badge = if sub.requires_approval {
            " [approval required]"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  {:<24} [{:<9}] ({:?}){} - {}",
            sub.kebab_name, sub.category, sub.risk_level, approval_badge, sub.description
        );
    }
    let _ = writeln!(out);
    let categories: Vec<&str> = ActionCategory::ALL.iter().map(|c| c.as_str()).collect();
    let _ = writeln!(out, "CATEGORIES: {}", categories.join(", "));
    let _ = writeln!(
        out,
        "Run '{} <COMMAND> --help' or '{} <ACTION> --help' for detailed options.",
        schema.program_name, schema.program_name
    );
    out
}

pub fn format_action_help(program_name: &str, sub: &CliSubcommandSpec) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} {} ({})", program_name, sub.kebab_name, sub.name);
    let _ = writeln!(out, "  {}", sub.description);
    let _ = writeln!(
        out,
        "  Category: {} | Risk: {:?} | Requires Approval: {}",
        sub.category, sub.risk_level, sub.requires_approval
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "USAGE:");
    let _ = writeln!(out, "  {program_name} {} [OPTIONS]", sub.kebab_name);
    let _ = writeln!(
        out,
        "  {program_name} {} {} [OPTIONS]",
        sub.category, sub.kebab_name
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "ACTION FLAGS:");
    let _ = writeln!(
        out,
        "      --json <JSON|->               JSON object payload (or '-' for stdin), overlaid by typed flags"
    );
    for arg in &sub.arguments {
        let req_tag = if arg.required { "required" } else { "optional" };
        let default_tag = arg
            .default_value
            .as_ref()
            .map(|d| format!(", default: {d}"))
            .unwrap_or_default();
        let desc = if arg.description.is_empty() {
            String::new()
        } else {
            format!(" — {}", arg.description)
        };
        let _ = writeln!(
            out,
            "      {:<26} <{}> [{}{}]{}",
            arg.flag, arg.value_type, req_tag, default_tag, desc
        );
    }
    out
}

pub fn format_category_help(schema: &CliSchemaExport, category: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} {} — Category '{}'",
        schema.program_name, schema.version, category
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "USAGE:");
    let _ = writeln!(
        out,
        "  {} {} <ACTION> [OPTIONS]",
        schema.program_name, category
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "ACTIONS IN CATEGORY '{category}':");
    let mut count = 0usize;
    for sub in schema.subcommands.iter().filter(|s| s.category == category) {
        count += 1;
        let approval_badge = if sub.requires_approval {
            " [approval required]"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  {:<24} ({:?}){} - {}",
            sub.kebab_name, sub.risk_level, approval_badge, sub.description
        );
    }
    if count == 0 {
        let _ = writeln!(out, "  (no actions registered in this category)");
    }
    out
}

pub fn format_topic_help(schema: &CliSchemaExport, topic: Option<&str>) -> Option<String> {
    let Some(topic) = topic else {
        return Some(format_top_level_help(schema));
    };

    if let Some((cat, act)) = topic.split_once(' ') {
        if cat == "browser" {
            return crate::browser_cmd::format_browser_api_help(Some(act));
        }
        return resolve_category_action(schema, cat, act)
            .map(|sub| format_action_help(&schema.program_name, sub));
    }

    if let Some(sub) = resolve_action(schema, topic) {
        return Some(format_action_help(&schema.program_name, sub));
    }

    let p = &schema.program_name;
    let unified_help = match topic {
        "browser" => Some(crate::browser_cmd::format_browser_cli_overview(p)),
        "status" => Some(format!(
            "Usage: {p} status [--output json|text]\nInspect local Fabushi IPC daemon, desktop, and session status.\n"
        )),
        "point-and-chat" | "point_and_chat" => Some(format!(
            "Usage: {p} point-and-chat [--bot <BOT_ID>] [--socket <PATH>] [--output json|text]\n\
Trigger Fabushi Point and Chat (指向提问) on a running local Fabushi Desktop instance via local IPC (`ui.point_and_chat`).\n\
\n\
Tip for Linux Wayland users:\n\
  Bind `{p} point-and-chat` to any compositor shortcut (GNOME, KDE, Sway, Hyprland) to launch Point and Chat from any app.\n"
        )),
        "echo" => Some(format!(
            "Usage: {p} echo [message...]\nEcho a message via local Fabushi IPC.\n"
        )),
        "daemon" => Some(format!(
            "Usage: {p} daemon <status|start [--foreground]|stop|install-service>\nManage the Fabushi remote background daemon/LaunchAgent.\n"
        )),
        "app" => Some(format!(
            "Usage: {p} app <SUBCOMMAND> [OPTIONS]\n\
Launch Fabushi Desktop, inspect OS permissions, manage local standard `.zip`/`.tar.gz` plugins\n\
(Codex/Claude Agent Plugins, Web MiniApps, Skill Packs, and legacy `.fapp`), or publish BOTH\n\
third-party HTTPS websites (`hostedUrl`) and plugin archives to the Official Fabushi App Store.\n\
\n\
DUAL-TRACK APP STORE PUBLISHING (Website URL & Plugin Archive `.zip` / `.tar.gz`):\n\
  inspect-url <URL> [--json]\n\
      Normalize & safely inspect a public HTTPS website (metadata, icon, embeddability, attribution).\n\
  preflight <URL|DIR|PKG.zip|PKG.tar.gz> [--allow-local-dev] [--allow-community] [--json]\n\
      Run deterministic Stage-1 preflight & SAST (0 AI tokens); exits non-zero if blockers exist.\n\
  publish <URL|DIR|PKG.zip|PKG.tar.gz> [--visibility public|private] [--name NAME] [--description DESC] [--category CAT]\n\
          [--tags a,b] [--tagline TEXT] [--privacy-disclosure TEXT] [--release-notes TEXT]\n\
          [--confirm-review-quota] [--provider ID] [--model MODEL] [--api-base-url URL]\n\
          [--api-key KEY] [--data-dir DIR] [--server-url URL] [--token TOKEN] [--json]\n\
      Run Stage-1 preflight & signed packaging -> submit to Official Fabushi App Store.\n\
      Public submissions (`--visibility public`, default) are reviewed server-side by Fabushi's\n\
      Official AI Reviewer using official subscription models (local/BYOK/free models are never\n\
      authoritative) and auto-publish upon approval; private submissions (`--visibility private`)\n\
      bypass AI review completely and stay visible only to the owner.\n\
      Supports verified HTTPS websites (e.g. sarvakosa.com), plain `.zip`/`.tar.gz` plugin archives, and legacy `.fapp`.\n\
  submissions [--server-url URL] [--token TOKEN] [--json]\n\
      List your App Store submissions with status, visibility, distribution kind, review score, and installs.\n\
  unpublish <APP_ID> [--reason TEXT] [--server-url URL] [--token TOKEN] [--json]\n\
      Unpublish one of your App Store MiniApps.\n\
  republish <APP_ID> [--server-url URL] [--token TOKEN] [--json]\n\
      Republish a previously unpublished App Store MiniApp.\n\
\n\
DOMAIN OWNERSHIP VERIFICATION, MODERATION & PERSONAL WEB SHORTCUTS:\n\
  domain-challenge <HOST_OR_URL> [--server-url URL] [--token TOKEN] [--json]\n\
      Create a cryptographic domain ownership challenge (.well-known, DNS TXT, HTML <meta>).\n\
  domain-verify <CHALLENGE_ID> [--method well_known_file|well_known_json|dns_txt|html_meta] [--json]\n\
      Run live SSRF-hardened ownership verification for a domain challenge.\n\
  domains [--server-url URL] [--token TOKEN] [--json]\n\
      List your verified domains and re-verification deadlines.\n\
  review-queue [--status STATUS] [--server-url URL] [--token TOKEN] [--json]\n\
      (Admin/Audit) Inspect historical App Store moderation queue records.\n\
  review-decision <APP_ID> --decision approve|request_changes|reject|suspend|revoke [--notes TEXT] [--reason CODE,...] [--json]\n\
      (Admin/Audit) Record an audited administrative status decision for an app.\n\
  shortcuts [list | add <URL> [--title TITLE] [--id ID] [--pinned] | remove <SHORTCUT_ID>] [--json]\n\
      Manage your private Personal Web Shortcuts (never published to the public store).\n\
\n\
MINIAPP REPOSITORY, VERSIONING, CHANNELS, GITHUB & REMIX:\n\
  pull <APP_ID> [--dir DIR] [--rev REV_ID]\n\
      Pull a cloud revision tree (or latest store `.zip` package) into a local Git workspace.\n\
  push <DIR> [-m MESSAGE] [--app-id APP_ID]\n\
      Commit local MiniApp directory to cloud repo and record a local Git checkpoint.\n\
  history <APP_ID> [--local DIR] [--limit N]\n\
      List cloud revision history or local Git checkpoints (offline with --local).\n\
  diff <APP_ID> [--from REV] [--to REV]\n\
      Show file diffs, permission diff, and suggested release notes between revisions.\n\
  revert <APP_ID> <REV_ID> [-m MESSAGE] [--local DIR]\n\
      Non-destructively revert a cloud repository (or local Git workspace) to a prior revision.\n\
  bump <DIR> --patch|--minor|--major [--version SEMVER] [--notes TEXT] [--tag]\n\
      Bump SemVer & release notes in manifest.json and create a local Git checkpoint.\n\
  channel <APP_ID> --channel stable|beta --version VER [--reason TEXT]\n\
      Promote a published version or perform instant zero-re-review rollback on stable/beta.\n\
  fork <APP_ID> --slug NEW_SLUG [--name NAME] [--pull-dir DIR]\n\
      Fork/remix an allowRemix MiniApp and optionally pull it into a local Git workspace.\n\
  github-init <DIR> [--repo HTTPS_URL] [--allow-remix] [--push]\n\
      Write .github/workflows/fabushi-publish.yml, link GitHub/remix metadata, and optionally push.\n\
  key-sync [--direction push|pull] [--vault-key HEX|FILE] [--data-dir DIR]\n\
      End-to-end encrypted sync of your developer Ed25519 signing key via UserVault.\n\
\n\
DESKTOP & LOCAL PLUGIN ARCHIVE (`.zip` / `.tar.gz` / legacy `.fapp`) LIFECYCLE:\n\
  open | permissions\n\
  init <DIR> [--id ID] [--slug SLUG] [--name NAME] [--version VER] [--trust-tier TIER]\n\
  pack <DIR> [--out PATH] [--key HEX|FILE] [--key-id ID]\n\
  sign <PKG.zip> [--out PATH] [--key HEX|FILE | --generate-key [--save-key PATH]] [--key-id ID]\n\
  verify <PKG.zip|PKG.tar.gz> [--public-key HEX] [--key-id ID] [--allow-local-dev] [--allow-community]\n\
  install <PKG.zip|PKG.tar.gz> [--apps-dir DIR] [--public-key HEX] [--key-id ID] [--allow-local-dev] [--approve-diff|-y] [--pin]\n\
  list [--apps-dir DIR]\n\
  info <APP_ID> [--apps-dir DIR]\n\
  rollback <APP_ID> [--apps-dir DIR]\n\
  uninstall <APP_ID> [--apps-dir DIR] [--purge-data]\n\
  pack-flagship [--out PATH] [--key HEX|FILE] [--key-id ID] [--unsigned]\n"
        )),
        "auth" => Some(format!(
            "Usage: {p} auth <login [--username U] [--password P]|logout|whoami|sessions|revoke <id|others>>\nAuthenticate and manage ~/.fabushi/cli_session.json.\n"
        )),
        "user" => Some(format!(
            "Usage: {p} user <info [user_id]|wallet|search <query>>\nInspect user profile, wallet balance, or search contacts.\n"
        )),
        "vault" => Some(format!(
            "Usage: {p} vault status\nInspect encrypted User Vault status.\n"
        )),
        "device" => Some(format!(
            "Usage: {p} device <list [--online]|info <ID|--m>|connect <ID|--m>|disconnect [ID|--m]|status|power <lock|sleep|reboot|shutdown|wol> <ID|--m>>\nManage and control registered devices.\n"
        )),
        "cloudpc" => Some(format!(
            "Usage: {p} cloudpc <list|launch <ID|--m>|shutdown <ID|--m>|connect <ID|--m>|disconnect [ID|--m]|status [ID|--m]>\nManage cloud servers and sandboxes.\n"
        )),
        "assist" => Some(format!(
            "Usage: {p} assist <id|reset-code|set-code <CODE>|allow <on|off>|start <ID> [CODE]>\nManage 9-digit Remote Assist ID and verification codes.\n"
        )),
        "term" => Some(format!(
            "Usage: {p} term <[open] <ID|--m>|exit <ID|--m>|exec <ID|--m> -- <CMD>|ls>\nOpen or execute commands in persistent remote PTY sessions.\n"
        )),
        "lterm" => Some(format!(
            "Usage: {p} lterm <ls|new [NAME] [--shell SHELL]|attach [NAME]|has <NAME>|kill <NAME>|rename <OLD> <NEW>>\nManage local persistent PTY multiplexer sessions (refuses nested mux when FABUSHI_IN_MUX=1).\n"
        )),
        "screen" => Some(format!(
            "Usage: {p} screen capture <ID|--m> [--out PATH] [--display INDEX]\nCapture remote or local display frame.\n"
        )),
        "input" => Some(format!(
            "Usage: {p} input <click|move|drag|scroll|type|hotkey> <ID|--m> ...\nSend native mouse/keyboard HID input.\n"
        )),
        "clipboard" => Some(format!(
            "Usage: {p} clipboard <get|set <TEXT>> <ID|--m>\nRead or set clipboard contents.\n"
        )),
        "file" => Some(format!(
            "Usage: {p} file <ls|read|write|push|pull> <ID|--m> ...\nBrowse, read, write, push, and pull remote files.\n"
        )),
        "chat" => Some(format!(
            "Usage: {p} chat <list|info <chat_id>|create <title> [--members ...]>\nList, inspect, or create IM chats.\n"
        )),
        "msg" => Some(format!(
            "Usage: {p} msg <send|history|search|delete|react> ...\nSend, read, search, delete, or react to IM messages.\n"
        )),
        "search" => Some(format!(
            "Usage: {p} search <query> [--chat-id ID] [--limit N]\nSearch messages across chats.\n"
        )),
        "call" => Some(format!(
            "Usage: {p} call status [call_id]\nInspect active voice/video call state.\n"
        )),
        "bot" => Some(format!(
            "Usage: {p} bot <list|bind-computer <bot_id> <ID|--m>|...>\nLegacy alias for '{p} agent'. Manage Fabushi agents and bind them to computer nodes.\n"
        )),
        "agent" => Some(format!(
            "Usage: {p} agent <create|list|get|update|delete|duplicate|generate-profile|export|import|bind-computer|...>\nUnified Fabushi Agent lifecycle, binding, and Bot OS management (compat aliases: '{p} bot', '{p} openbot agent', '{p} runtime agent').\n"
        )),
        "workspace" | "workspaces" => Some(format!(
            "Usage: {p} workspace <list|create|open|status|...|worktree <op>|ide <op>>\nUnified Fabushi workspace, git worktree, and Agent IDE operations (compat aliases: '{p} worktree', '{p} ide').\n"
        )),
        "worktree" | "worktrees" => Some(format!(
            "Usage: {p} worktree <list|create|open|close|status|remove|...>\nManage isolated Fabushi git worktrees.\n"
        )),
        "orchestration" => Some(format!(
            "Usage: {p} orchestration <run-create|...>\nManage Fabushi multi-agent orchestration runs and handoffs.\n"
        )),
        "workflow" | "workflows" => Some(format!(
            "Usage: {p} workflow <COMMAND> [OPTIONS]\n\
Manage, validate, schedule, package, and run internal Fabushi zero-token script, computer/software, browser, WASM & AI workflows on ~/.fabushi/fabushi_state.db.\n\
\n\
COMMANDS:\n\
  list [--enabled-only] [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  show <id> [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  create --name <name> [--script-file <path> | --inline <code> | --computer-app <app.json> | --computer-steps <json> | --prompt <text>]\n\
         [--interpreter python3|node|sh|bash] [--target-app <app>] [--file <workflow.json>]\n\
         [--cron \"<expr>\" | --delay-secs <N> | --run-at-ms <MS>] [--tz \"<iana>\"] [--misfire run_once_on_wake|skip]\n\
         [--target-chat-id <ID>] [--deliver-to-chat | --no-deliver-to-chat] [--disabled] [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  validate <workflow.json> [--mode script|browser_script|computer_script|workflow|hybrid|ai_prompt] [--cron \"<expr>\" | --delay-secs <N>] [--tz \"<iana>\"] [--json]\n\
  run <id> [--dry-run] [--inputs JSON] [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  pause <id> [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  resume <id> [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  delete <id> [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  runs <id> [--limit N] [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  package <id> --out <file.zip> [--skill-file <SKILL.md>] [--ui-html <index.html>] [--ui-schema <schema.json>] [--data-dir DIR | --desktop-account SLUG] [--json]\n\
  kv get <id> <key> [--data-dir DIR | --desktop-account SLUG] [--json|--output text]\n\
  kv set <id> <key> <value> [--string] [--data-dir DIR | --desktop-account SLUG] [--json|--output text]\n\
  kv list <id> [--data-dir DIR | --desktop-account SLUG] [--json|--output text]\n\
  schedule-preview \"<cron>\" [--tz Asia/Shanghai] [--count 5] [--json] | schedule-preview --delay-secs <N> [--json]\n\
\n\
STANDARD ZERO-TOKEN SCRIPT PROTOCOL (fabushi.automation/v1):\n\
  Env:  FABUSHI_INPUT (JSON input), FABUSHI_OUTPUT (JSON output), FABUSHI_STATE_FILE (persisted state)\n\
  Exit: 0 = completed, 10 = clean no-op skipped (no notification spam), 20 = human takeover checkpoint\n\
\n\
DATA DIRECTORY DISCOVERY:\n\
  1. --data-dir <DIR>\n\
  2. --desktop-account <SLUG> (~/.config/gpui_telegram/accounts/<SLUG>)\n\
  3. FABUSHI_DATA_DIR environment variable\n\
  4. ~/.fabushi/ (if fabushi_state.db exists) or ~/.fabushi/last_desktop_data_dir.txt (active Desktop store)\n"
        )),
        "proactive" => Some(format!(
            "Usage: {p} proactive <SUBCOMMAND> [OPTIONS]\n\
Manage Fabushi Proactive Butler commitments, quiet hours, budgets, and offline consolidation.\n\
Uses remote server APIs (`/api/v1/fabushi/proactive/*`) when `--server`/`--token` or\n\
`FABUSHI_SERVER_URL`/`FABUSHI_TOKEN` is configured, or falls back to local `~/.fabushi/fabushi_state.db`\n\
when `--local` / `--data-dir` is passed or no remote session is active.\n\
\n\
SUBCOMMANDS:\n\
  {p} proactive status [--bot <ID>] [--data-dir <DIR>] [--json]\n\
      Show proactive butler policy, daily budget snapshot, active commitments, and recent check runs.\n\
  {p} proactive agenda [--bot <ID>] [--all] [--limit <N>] [--data-dir <DIR>] [--json]\n\
      List scheduled/active proactive commitments (pass `--all` to include resolved/cancelled items).\n\
  {p} proactive schedule --title <TITLE> --goal <GOAL> [--bot <ID>]\n\
                         [--kind watch_job|follow_up|reminder|routine|ambient_goal]\n\
                         [--occurrence once|recurring] [--priority 1..5] [--in-secs <N>]\n\
                         [--expires-in-secs <N>] [--probe-kind none|file_path|http_endpoint|workflow_run|activity_topic]\n\
                         [--probe-target <TARGET>] [--probe-pattern <PAT>] [--probe-interval <SECS>]\n\
                         [--coalesce-key <KEY>] [--max-checks <N>] [--data-dir <DIR>] [--json]\n\
      Schedule a durable prospective commitment with optional deterministic Tier-0 watcher probe.\n\
  {p} proactive snooze <ID> [--secs <N>] [--reason <TEXT>] [--data-dir <DIR>] [--json]\n\
      Snooze an active commitment (default: 3600s).\n\
  {p} proactive cancel <ID> [--data-dir <DIR>] [--json]\n\
      Cancel an active commitment.\n\
  {p} proactive trigger <ID> [--data-dir <DIR>] [--json]\n\
      Evaluate a commitment immediately through the Tier-0 -> Tier-1 -> Tier-2 pipeline.\n\
  {p} proactive dreaming [--bot <ID>] [--data-dir <DIR>] [--json]\n\
      Run one zero-token offline sleep-time consolidation pass (prunes expired items and reflects milestones).\n\
  {p} proactive budget [--bot <ID>] [--data-dir <DIR>] [--json]\n\
      Inspect today's proactive token, chat-nudge, Moment, and Tier-0 check budget usage.\n\
  {p} proactive policy [--bot <ID>] [--enable|--disable] [--quiet-start <0-23>] [--quiet-end <0-23>]\n\
                       [--quiet-tz <IANA_TZ>] [--token-cap <N>] [--chat-cap <N>] [--moment-cap <N>]\n\
                       [--cooldown-secs <N>] [--data-dir <DIR>] [--json]\n\
      Inspect or update per-bot proactive butler policy and quiet hours.\n"
        )),
        "moments" | "moment" => Some(format!(
            "Usage: {p} moments <SUBCOMMAND> [OPTIONS]\n\
Browse Fabushi Living Moments and trigger on-demand editorial generation.\n\
\n\
SUBCOMMANDS:\n\
  {p} moments list [--limit <N>] [--archetype <ARCHETYPE>] [--commitment-id <ID>]\n\
                   [--sort recommended|latest] [--bot <ID>] [--data-dir <DIR>] [--json]\n\
      List Moments from `/api/v1/fabushi/moments` (or local `~/.fabushi/fabushi_state.db` in `--local` mode).\n\
      Archetypes: milestone_artifact, quiet_observation, sleep_reflection, soft_proposal, intervention_notice.\n\
  {p} moments generate [--bot <ID>] [--topic <TEXT>] [--json]\n\
      Trigger on-demand Moment generation via `POST /api/v1/fabushi/feed/generate`.\n"
        )),
        "webhook" | "webhooks" => Some(format!(
            "Usage: {p} webhook <list|create|...>\nManage signed Fabushi webhook triggers (zero-leak output).\n"
        )),
        "moderation" => Some(format!(
            "Usage: {p} moderation <SUBCOMMAND> [OPTIONS]\n\
Inspect Fabushi Official AI Moderation models/policies, submit reporter-quota content reports,\n\
inspect your reports & audits, or toggle item visibility (public Official AI Review vs private bypass).\n\
\n\
SUBCOMMANDS:\n\
  {p} moderation models [--server-url URL] [--json]\n\
      List server-authoritative official subscription designated moderation models and per-domain rubrics.\n\
  {p} moderation report --domain <DOMAIN> --target-id <ID> --reason <CATEGORY>\n\
                        [--detail <TEXT>] [--evidence-url <URL>...] [--server-url URL] [--token TOKEN] [--json]\n\
      Submit a reporter-quota community report for server-side Official AI investigation (auto-takedown on confirmed violation).\n\
      Domains: music, mini_app, game, book, product, moment, community_post, code_scene, marketplace_app, automation_app.\n\
      Reasons: illegal_or_harmful, nsfw_or_violence, scam_or_fraud, copyright_or_impersonation,\n\
               malware_or_privacy, harassment_or_hate, spam_or_low_quality, other.\n\
  {p} moderation reports [--limit N] [--server-url URL] [--token TOKEN] [--json]\n\
      List content reports filed by your account.\n\
  {p} moderation audits [--limit N] [--server-url URL] [--token TOKEN] [--json]\n\
      List official AI moderation audit records for your account.\n\
  {p} moderation visibility --domain <moment|product|code_scene> --target-id <ID> --visibility <public|private>\n\
                            [--server-url URL] [--token TOKEN] [--json]\n\
      Toggle visibility between private (only me, bypasses AI review) and public (triggers Official AI Review).\n"
        )),
        "automation" | "automations" => Some(format!(
            "Usage: {p} automation <list|create|...>\nManage Fabushi scheduled and event-driven automations.\n"
        )),
        "ide" => Some(format!(
            "Usage: {p} ide <diff-annotate|usage|profile-state|plugin-list|artifact-list|...>\nManage Fabushi Agent IDE tools and workspace surfaces.\n"
        )),
        "computer" => Some(crate::computer_cmd::format_computer_cli_overview(p)),
        "serve" => Some(format!(
            "Usage: {p} serve [--data-dir <dir>] [--bind 127.0.0.1:<port>] [--team-token <tok>] [--automation-port <port>]\nStart Fabushi local /v1/* Team API HTTP/SSE & automation servers (or remote IDE bridge server).\n"
        )),
        "avatar-eval" => Some(format!(
            "Usage: {p} avatar-eval [flags] [--data-dir <dir>] [--json]\nEvaluate Fabushi Bloub/Plush avatar profiles, geometry, motion, clusters & images.\n"
        )),
        "theme-eval" => Some(format!(
            "Usage: {p} theme-eval [flags] [--data-dir <dir>] [--json]\nEvaluate Fabushi dark/light/custom palettes, OKLab chat colors & backdrops.\n"
        )),
        "ui-probe" => Some(format!(
            "Usage: {p} ui-probe --scenario <name_or_json> [--data-dir <dir>] [--json]\nRun any of the 15 headless Fabushi UI & dual-surface probes.\n"
        )),
        "miniapp" => Some(format!(
            "Usage: {p} miniapp <list|webmcp-call <bot_username> <short_name> <tool> [--args JSON]>\nList mini-apps and invoke WebMCP tools.\n"
        )),
        "task" => Some(format!(
            "Usage: {p} task <list|create <title>|approve <task_id>>\nList, create, and approve automation tasks.\n"
        )),
        "mcp" => Some(format!(
            "Usage: {p} mcp <status|grants|revoke <family_id>|config [--client antigravity|claude|cursor|vscode] [--url URL]|serve-stdio>\nInspect official OAuth 2.1 MCP server, grants, and generate client configs.\n"
        )),
        "list" => Some(format!(
            "Usage: {p} list [--category <cat>] [--remote] [--local] [--output json|text]\nList available Platform Actions.\n"
        )),
        "export-schema" => Some(format!(
            "Usage: {p} export-schema [--format cli|openapi|mcp|fabushi]\nExport Fabushi Action Bus schema (default: cli; tool-schema primary: fabushi, legacy alias: hermes).\n"
        )),
        "schema" => Some(format!(
            "Usage: {p} schema <action> [--remote] [--local]\nPrint input and output JSON schemas for an action.\n"
        )),
        "approve" => Some(format!(
            "Usage: {p} approve <gate_id> [--decision approve_once|deny] [--reason <text>] --token <TOKEN>\nApprove or deny a pending server ApprovalGate.\n"
        )),
        "help" => Some(format_top_level_help(schema)),
        _ => None,
    };

    if unified_help.is_some() {
        return unified_help;
    }

    if let Some(cat) = resolve_category(topic) {
        return Some(format_category_help(schema, cat.as_str()));
    }

    None
}

pub fn format_actions_table(actions: &[Value]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<24} {:<12} {:<20} {:<10} DESCRIPTION",
        "ACTION", "CATEGORY", "RISK", "APPROVAL"
    );
    let _ = writeln!(out, "{}", "-".repeat(94));
    for item in actions {
        let name = item
            .get("kebab_name")
            .or_else(|| item.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        let category = item.get("category").and_then(|v| v.as_str()).unwrap_or("-");
        let risk = item
            .get("risk_level")
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        let requires_approval = item
            .get("requires_approval")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let desc = item
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let _ = writeln!(
            out,
            "{:<24} {:<12} {:<20} {:<10} {}",
            name,
            category,
            risk,
            if requires_approval { "required" } else { "no" },
            desc
        );
    }
    out
}
