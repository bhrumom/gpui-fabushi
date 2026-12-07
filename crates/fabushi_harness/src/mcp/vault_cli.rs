//! Real local CLI connectors (1Password `op`, Bitwarden `bw`, Proton Pass `pass-cli`)
//! and local STDIO MCP probing helpers.
//!
//! All vault tool calls return **metadata only** — raw passwords, TOTP seeds, notes, cards,
//! and secret field values are recursively stripped before leaving the harness boundary.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::http_client::parse_discovered_mcp_tools;
use super::stdio_pool::{
    BLOCKED_INHERITED_PREFIXES, StdioMcpError, StdioMcpPool, StdioMcpServerConfig,
    kill_process_group,
};
use crate::engine::p0::redact_sensitive_text;
use crate::marketplace::{McpDiscoveredTool, VaultCliProbeStatus};

const DEFAULT_CLI_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_CLI_OUTPUT_BYTES: usize = 512 * 1024;

/// Expands a leading `~/` or `~` against `$HOME` (or `USERPROFILE` on Windows).
pub fn expand_user_tilde(raw: &str) -> String {
    let trimmed = raw.trim();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    match (trimmed, home) {
        ("~", Some(h)) => h,
        (s, Some(h)) if s.starts_with("~/") => {
            format!("{}/{}", h.trim_end_matches('/'), &s[2..])
        }
        _ => trimmed.to_string(),
    }
}

/// Resolves a CLI executable by checking explicit paths, `$PATH`, and common desktop install dirs.
pub fn resolve_cli_binary(bin: &str) -> Option<PathBuf> {
    let expanded = expand_user_tilde(bin);
    if expanded.is_empty() || expanded.contains('\0') {
        return None;
    }
    let candidate = PathBuf::from(&expanded);
    if expanded.contains('/') || expanded.contains('\\') {
        return candidate.is_file().then_some(candidate);
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        search_dirs.extend(std::env::split_paths(&path_var));
    }
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/snap/bin"] {
        let p = PathBuf::from(sys);
        if !search_dirs.contains(&p) {
            search_dirs.push(p);
        }
    }
    if let Some(h) = home {
        for rel in [
            ".local/bin",
            ".cargo/bin",
            ".proton/bin",
            ".paper/bin",
            ".volta/bin",
            ".nvm/current/bin",
            ".fnm/current/bin",
            "bin",
        ] {
            let p = h.join(rel);
            if !search_dirs.contains(&p) {
                search_dirs.push(p);
            }
        }
    }

    for dir in search_dirs {
        let full = dir.join(&expanded);
        if full.is_file() {
            return Some(full);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{expanded}.{ext}"));
                if with_ext.is_file() {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

struct CliOutput {
    success: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run_cli_with_timeout(
    binary: &Path,
    args: &[&str],
    extra_env: &[(String, String)],
    timeout: Duration,
) -> Result<CliOutput, String> {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    // Strip internal Fabushi secrets while preserving desktop keyring/session environment.
    for (k, _) in std::env::vars() {
        if BLOCKED_INHERITED_PREFIXES
            .iter()
            .any(|p| k.to_ascii_uppercase().starts_with(p))
        {
            cmd.env_remove(&k);
        }
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn `{}`: {e}", binary.display()))?;
    let child_pid = child.id().unwrap_or(0);

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let read_out = async move {
        let mut buf = Vec::new();
        if let Some(s) = stdout_pipe {
            let _ = s.take(MAX_CLI_OUTPUT_BYTES as u64).read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    };
    let read_err = async move {
        let mut buf = Vec::new();
        if let Some(s) = stderr_pipe {
            let _ = s.take(MAX_CLI_OUTPUT_BYTES as u64).read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    };

    let joined = async {
        let (status, stdout, stderr) = tokio::join!(child.wait(), read_out, read_err);
        status.map(|st| CliOutput {
            success: st.success(),
            exit_code: st.code(),
            stdout,
            stderr,
        })
    };

    match tokio::time::timeout(timeout, joined).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(format!("CLI process wait error: {e}")),
        Err(_) => {
            kill_process_group(child_pid, true);
            let _ = child.kill().await;
            Err(format!(
                "`{}` timed out after {}s",
                binary.display(),
                timeout.as_secs()
            ))
        }
    }
}

fn vault_cli_binary_name(connector_id: &str) -> Result<(&'static str, &'static str), String> {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "onepassword" | "1password" => Ok(("onepassword", "op")),
        "bitwarden" => Ok(("bitwarden", "bw")),
        "protonpass" | "proton-pass" => Ok(("protonpass", "pass-cli")),
        other => Err(format!("Unsupported local vault CLI connector `{other}`")),
    }
}

fn first_non_empty_line(s: &str) -> Option<String> {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| redact_sensitive_text(l))
}

/// Probes whether the local vault CLI (`op`, `bw`, `pass-cli`) is installed and actively signed in.
pub async fn probe_local_vault_cli(
    connector_id: &str,
    token_opt: Option<&str>,
) -> VaultCliProbeStatus {
    let (cid, cli_name) = match vault_cli_binary_name(connector_id) {
        Ok(pair) => pair,
        Err(msg) => {
            return VaultCliProbeStatus {
                connector_id: connector_id.to_string(),
                binary: String::new(),
                installed: false,
                version: None,
                authenticated: false,
                account_summary: None,
                detail: Some(msg),
            };
        }
    };

    let Some(bin) = resolve_cli_binary(cli_name) else {
        let detail = match cid {
            "onepassword" => "1Password CLI (`op`) is not installed. Install via `brew install 1password-cli` and enable CLI integration in 1Password Desktop.",
            "bitwarden" => "Bitwarden CLI (`bw`) is not installed. Install via `brew install bitwarden-cli` or `npm i -g @bitwarden/cli`, then run `bw login` and `bw unlock --raw`.",
            _ => "Proton Pass CLI (`pass-cli`) is not installed. Install it from proton.me/pass, then run `pass-cli login`.",
        };
        return VaultCliProbeStatus {
            connector_id: cid.to_string(),
            binary: cli_name.to_string(),
            installed: false,
            version: None,
            authenticated: false,
            account_summary: None,
            detail: Some(detail.to_string()),
        };
    };

    let version = run_cli_with_timeout(&bin, &["--version"], &[], Duration::from_secs(5))
        .await
        .ok()
        .and_then(|o| first_non_empty_line(&o.stdout));
    let clean_token = token_opt.map(str::trim).filter(|s| !s.is_empty());

    match cid {
        "onepassword" => {
            let mut env = Vec::new();
            if let Some(tok) = clean_token {
                env.push(("OP_SERVICE_ACCOUNT_TOKEN".to_string(), tok.to_string()));
            }
            match run_cli_with_timeout(&bin, &["whoami", "--format=json"], &env, DEFAULT_CLI_TIMEOUT)
                .await
            {
                Ok(out) if out.success => {
                    let parsed: Value = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
                    let label = parsed
                        .get("email")
                        .or_else(|| parsed.get("url"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            clean_token.map(|_| "1Password Service Account".to_string())
                        });
                    VaultCliProbeStatus {
                        connector_id: cid.to_string(),
                        binary: cli_name.to_string(),
                        installed: true,
                        version,
                        authenticated: true,
                        account_summary: label.clone(),
                        detail: Some(format!(
                            "1Password CLI authenticated ({}).",
                            label.as_deref().unwrap_or("active session")
                        )),
                    }
                }
                Ok(out) => {
                    let detail = first_non_empty_line(&out.stderr)
                        .or_else(|| first_non_empty_line(&out.stdout))
                        .unwrap_or_else(|| {
                            "Not signed in — enable 1Password Desktop CLI integration, run `op signin`, or paste OP_SERVICE_ACCOUNT_TOKEN."
                                .to_string()
                        });
                    VaultCliProbeStatus {
                        connector_id: cid.to_string(),
                        binary: cli_name.to_string(),
                        installed: true,
                        version,
                        authenticated: false,
                        account_summary: None,
                        detail: Some(detail),
                    }
                }
                Err(err) => VaultCliProbeStatus {
                    connector_id: cid.to_string(),
                    binary: cli_name.to_string(),
                    installed: true,
                    version,
                    authenticated: false,
                    account_summary: None,
                    detail: Some(redact_sensitive_text(&err)),
                },
            }
        }
        "bitwarden" => {
            let mut env = Vec::new();
            if let Some(tok) = clean_token {
                env.push(("BW_SESSION".to_string(), tok.to_string()));
            }
            match run_cli_with_timeout(&bin, &["status"], &env, DEFAULT_CLI_TIMEOUT).await {
                Ok(out) => {
                    let parsed: Value = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
                    let st = parsed
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let email = parsed
                        .get("userEmail")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let authenticated = st == "unlocked";
                    let detail = match st {
                        "unlocked" => format!(
                            "Bitwarden vault unlocked ({}).",
                            email.as_deref().unwrap_or("active session")
                        ),
                        "locked" => "Bitwarden vault is locked — run `bw unlock --raw` and paste the BW_SESSION key.".to_string(),
                        "unauthenticated" => "Bitwarden CLI is not logged in — run `bw login` then `bw unlock --raw`.".to_string(),
                        _ => first_non_empty_line(&out.stderr)
                            .unwrap_or_else(|| format!("Bitwarden status: {st}")),
                    };
                    VaultCliProbeStatus {
                        connector_id: cid.to_string(),
                        binary: cli_name.to_string(),
                        installed: true,
                        version,
                        authenticated,
                        account_summary: email,
                        detail: Some(detail),
                    }
                }
                Err(err) => VaultCliProbeStatus {
                    connector_id: cid.to_string(),
                    binary: cli_name.to_string(),
                    installed: true,
                    version,
                    authenticated: false,
                    account_summary: None,
                    detail: Some(redact_sensitive_text(&err)),
                },
            }
        }
        _ => {
            // protonpass (`pass-cli`)
            match run_cli_with_timeout(&bin, &["info"], &[], DEFAULT_CLI_TIMEOUT).await {
                Ok(out) if out.success => {
                    let label = first_non_empty_line(&out.stdout)
                        .unwrap_or_else(|| "Proton Pass CLI".to_string());
                    VaultCliProbeStatus {
                        connector_id: cid.to_string(),
                        binary: cli_name.to_string(),
                        installed: true,
                        version,
                        authenticated: true,
                        account_summary: Some(label.clone()),
                        detail: Some(format!("Proton Pass CLI authenticated ({label}).")),
                    }
                }
                Ok(out) => {
                    let detail = first_non_empty_line(&out.stderr)
                        .or_else(|| first_non_empty_line(&out.stdout))
                        .unwrap_or_else(|| {
                            "Proton Pass CLI is not signed in — click Browser Login (`pass-cli login`), then Re-check."
                                .to_string()
                        });
                    VaultCliProbeStatus {
                        connector_id: cid.to_string(),
                        binary: cli_name.to_string(),
                        installed: true,
                        version,
                        authenticated: false,
                        account_summary: None,
                        detail: Some(detail),
                    }
                }
                Err(err) => VaultCliProbeStatus {
                    connector_id: cid.to_string(),
                    binary: cli_name.to_string(),
                    installed: true,
                    version,
                    authenticated: false,
                    account_summary: None,
                    detail: Some(redact_sensitive_text(&err)),
                },
            }
        }
    }
}

/// Launches local `pass-cli login` so Proton Pass CLI completes interactive browser sign-in.
pub fn spawn_proton_pass_login() -> Result<String, String> {
    let bin = resolve_cli_binary("pass-cli").ok_or_else(|| {
        "Proton Pass CLI (`pass-cli`) is not installed. Install it first from proton.me/pass, then retry."
            .to_string()
    })?;
    std::process::Command::new(&bin)
        .arg("login")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to start `pass-cli login`: {e}"))?;
    Ok("Launched `pass-cli login` — finish sign-in in your browser, then click Re-check.".to_string())
}

/// Returns read-only, secret-redacted tool definitions for a verified local vault CLI.
pub fn vault_cli_tool_schemas(connector_id: &str) -> Vec<McpDiscoveredTool> {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "onepassword" | "1password" => vec![
            McpDiscoveredTool {
                name: "onepassword_list_vaults".to_string(),
                description: "List available 1Password vaults (metadata only).".to_string(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "onepassword_list_items".to_string(),
                description: "List item titles and IDs in 1Password (secrets redacted).".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "vault": { "type": "string", "description": "Optional vault name or ID" }
                    }
                }),
            },
        ],
        "bitwarden" => vec![
            McpDiscoveredTool {
                name: "bitwarden_status".to_string(),
                description: "Inspect Bitwarden CLI lock state and active user email.".to_string(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "bitwarden_search_items".to_string(),
                description: "Search Bitwarden item titles/usernames/URLs (passwords & TOTP redacted).".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search keyword" }
                    },
                    "required": ["query"]
                }),
            },
        ],
        "protonpass" | "proton-pass" => vec![
            McpDiscoveredTool {
                name: "protonpass_list_vaults".to_string(),
                description: "List Proton Pass vaults (metadata only).".to_string(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "protonpass_list_items".to_string(),
                description: "List Proton Pass item titles (secrets redacted).".to_string(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
        ],
        _ => Vec::new(),
    }
}

/// Recursively removes sensitive secret fields from vault JSON before returning to any LLM tool.
pub fn redact_vault_json(val: &mut Value) {
    const SENSITIVE_KEYS: &[&str] = &[
        "password",
        "totp",
        "notes",
        "passkey",
        "card",
        "identity",
        "fields",
        "secret",
        "token",
        "private_key",
        "privatekey",
        "recovery",
        "seed",
        "pin",
        "cvv",
        "code",
        "passwordhistory",
    ];
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                let lower = k.to_ascii_lowercase();
                if SENSITIVE_KEYS.iter().any(|s| lower.contains(s)) {
                    *v = Value::String("[REDACTED]".to_string());
                } else {
                    redact_vault_json(v);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                redact_vault_json(item);
            }
        }
        _ => {}
    }
}

/// Executes a read-only, secret-redacted local vault CLI tool.
pub async fn execute_local_vault_cli_tool(
    connector_id: &str,
    token_opt: Option<&str>,
    tool_name: &str,
    args: &Value,
) -> Result<Value, String> {
    let (cid, cli_name) = vault_cli_binary_name(connector_id)?;
    let bin = resolve_cli_binary(cli_name)
        .ok_or_else(|| format!("Local CLI `{cli_name}` is not installed."))?;
    let clean_token = token_opt.map(str::trim).filter(|s| !s.is_empty());

    let mut env = Vec::new();
    let owned_args: Vec<String> = match (cid, tool_name) {
        ("onepassword", "onepassword_list_vaults") => {
            if let Some(t) = clean_token {
                env.push(("OP_SERVICE_ACCOUNT_TOKEN".to_string(), t.to_string()));
            }
            vec!["vault".into(), "list".into(), "--format=json".into()]
        }
        ("onepassword", "onepassword_list_items") => {
            if let Some(t) = clean_token {
                env.push(("OP_SERVICE_ACCOUNT_TOKEN".to_string(), t.to_string()));
            }
            let mut a = vec!["item".into(), "list".into(), "--format=json".into()];
            if let Some(v) = args
                .get("vault")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
            {
                a.push("--vault".into());
                a.push(v.to_string());
            }
            a
        }
        ("bitwarden", "bitwarden_status") => {
            if let Some(t) = clean_token {
                env.push(("BW_SESSION".to_string(), t.to_string()));
            }
            vec!["status".into()]
        }
        ("bitwarden", "bitwarden_search_items") => {
            if let Some(t) = clean_token {
                env.push(("BW_SESSION".to_string(), t.to_string()));
            }
            let q = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| "Missing required `query` parameter.".to_string())?;
            vec![
                "list".into(),
                "items".into(),
                "--search".into(),
                q.to_string(),
            ]
        }
        ("protonpass", "protonpass_list_vaults") => {
            vec!["vault".into(), "list".into(), "--output".into(), "json".into()]
        }
        ("protonpass", "protonpass_list_items") => {
            vec!["item".into(), "list".into(), "--output".into(), "json".into()]
        }
        _ => return Err(format!("Unsupported vault tool `{tool_name}` for `{cid}`.")),
    };

    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let out = run_cli_with_timeout(&bin, &arg_refs, &env, DEFAULT_CLI_TIMEOUT).await?;
    if !out.success {
        let msg = first_non_empty_line(&out.stderr)
            .or_else(|| first_non_empty_line(&out.stdout))
            .unwrap_or_else(|| format!("`{cli_name}` exited with {:?}", out.exit_code));
        return Err(msg);
    }

    let mut parsed: Value = serde_json::from_str(&out.stdout).unwrap_or_else(|_| {
        json!({ "output": redact_sensitive_text(out.stdout.trim()) })
    });
    redact_vault_json(&mut parsed);
    Ok(parsed)
}

/// Probes a local STDIO MCP server via [`StdioMcpPool`] (`initialize` + `tools/list`).
pub async fn probe_stdio_mcp_tools(
    pool: &StdioMcpPool,
    logical_id: &str,
    config: &StdioMcpServerConfig,
) -> Result<Vec<McpDiscoveredTool>, StdioMcpError> {
    let val = pool
        .call_jsonrpc(logical_id, config, "tools/list", json!({}))
        .await?;
    Ok(parse_discovered_mcp_tools(&val))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sensitive_vault_fields_recursively() {
        let mut payload = json!({
            "id": "item-1",
            "name": "GitHub",
            "login": {
                "username": "alice",
                "password": "super-secret-password",
                "totp": "otpauth://totp/x"
            },
            "notes": "recovery codes",
            "fields": [{ "name": "api_key", "value": "sk-123" }]
        });
        redact_vault_json(&mut payload);
        assert_eq!(payload["name"], "GitHub");
        assert_eq!(payload["login"]["username"], "alice");
        assert_eq!(payload["login"]["password"], "[REDACTED]");
        assert_eq!(payload["login"]["totp"], "[REDACTED]");
        assert_eq!(payload["notes"], "[REDACTED]");
        assert_eq!(payload["fields"], "[REDACTED]");
    }

    #[test]
    fn expands_tilde_paths() {
        if let Ok(home) = std::env::var("HOME") {
            assert_eq!(
                expand_user_tilde("~/.paper/bin/paper"),
                format!("{}/.paper/bin/paper", home.trim_end_matches('/'))
            );
        }
        assert_eq!(expand_user_tilde("/usr/local/bin/op"), "/usr/local/bin/op");
    }

    #[test]
    fn vault_tool_schemas_are_defined_for_all_three_vaults() {
        assert!(!vault_cli_tool_schemas("onepassword").is_empty());
        assert!(!vault_cli_tool_schemas("bitwarden").is_empty());
        assert!(!vault_cli_tool_schemas("protonpass").is_empty());
    }
}
