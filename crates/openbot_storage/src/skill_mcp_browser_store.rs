//! MCP Server persistence store (`McpServerStore`).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::database::OpenBotDatabase;
use crate::error::{StorageError, StorageResult};
use crate::workflow_store::{ms_to_iso, now_millis};
use openbot_contracts::limits::{INPUT_LIMITS, utf16_len};

// ---------------------------------------------------------------------------
// McpServerStore (`projection_mcp_servers`)
// ---------------------------------------------------------------------------

pub const RESERVED_MCP_SERVER_NAMES: [&str; 2] = ["openbot", "openbot_browser"];
pub const COMPUTER_USE_MCP_SERVER_NAME: &str = "computer_use";
pub const COMPUTER_USE_MCP_SERVER_ID: &str = "openbot-computer-use";
pub const GITHUB_CONNECTOR_MCP_SERVER_ID: &str = "openbot-github";
pub const GITHUB_CONNECTOR_MCP_SERVER_NAME: &str = "github";
pub const GITHUB_CONNECTOR_MCP_SERVER_URL: &str = "https://api.githubcopilot.com/mcp/";

const MCP_REMOTE_BRIDGES: [(&str, &str, &str); 6] = [
    ("canva", "https://mcp.canva.com/mcp", "https://mcp.canva.com/mcp"),
    ("linear", "https://mcp.linear.app/sse", "https://mcp.linear.app/mcp"),
    ("notion", "https://mcp.notion.com/mcp", "https://mcp.notion.com/mcp"),
    ("figma", "https://mcp.figma.com/mcp", "https://mcp.figma.com/mcp"),
    ("sentry", "https://mcp.sentry.dev/mcp", "https://mcp.sentry.dev/mcp"),
    ("stripe", "https://mcp.stripe.com", "https://mcp.stripe.com"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    Stdio,
    Http,
}

impl McpTransport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "stdio" => Some(Self::Stdio),
            "http" => Some(Self::Http),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpKeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<McpKeyValue>,
    pub env_passthrough: Vec<String>,
    pub working_directory: String,
    pub url: String,
    pub headers: Vec<McpKeyValue>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpConfigErrors {
    pub name: Option<String>,
    pub command: Option<String>,
    pub url: Option<String>,
    pub headers: Option<String>,
}

impl McpConfigErrors {
    pub fn first_error(&self) -> Option<&str> {
        self.name
            .as_deref()
            .or(self.command.as_deref())
            .or(self.url.as_deref())
            .or(self.headers.as_deref())
    }
}

pub fn create_mcp_server_id() -> String {
    format!("mcp-{}", Uuid::new_v4())
}

pub fn is_reserved_mcp_server_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    RESERVED_MCP_SERVER_NAMES.contains(&lower.as_str())
}

pub fn is_mcp_header_name(key: &str) -> bool {
    let trimmed = key.trim();
    trimmed.is_empty()
        || trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^'
                        | b'_' | b'`' | b'|' | b'~'
                )
        })
}

pub fn normalize_mcp_config(config: &McpServerConfig) -> McpServerConfig {
    let stdio = config.transport == McpTransport::Stdio;
    let norm_pairs = |pairs: &[McpKeyValue]| -> Vec<McpKeyValue> {
        pairs
            .iter()
            .map(|p| McpKeyValue {
                key: p.key.trim().to_string(),
                value: p.value.clone(),
            })
            .filter(|p| !p.key.is_empty())
            .collect()
    };
    McpServerConfig {
        id: config.id.clone(),
        name: config.name.trim().to_string(),
        transport: config.transport,
        enabled: config.enabled,
        command: if stdio {
            config.command.trim().to_string()
        } else {
            String::new()
        },
        args: if stdio {
            config
                .args
                .iter()
                .filter(|a| !a.trim().is_empty())
                .cloned()
                .collect()
        } else {
            Vec::new()
        },
        env: if stdio { norm_pairs(&config.env) } else { Vec::new() },
        env_passthrough: if stdio {
            config
                .env_passthrough
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            Vec::new()
        },
        working_directory: if stdio {
            config.working_directory.trim().to_string()
        } else {
            String::new()
        },
        url: if stdio {
            String::new()
        } else {
            config.url.trim().to_string()
        },
        headers: if stdio {
            Vec::new()
        } else {
            norm_pairs(&config.headers)
        },
    }
}

fn is_http_or_https_url(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || utf16_len(t) > INPUT_LIMITS.mcp_url || t.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(rest) = t
        .strip_prefix("http://")
        .or_else(|| t.strip_prefix("https://"))
    else {
        return false;
    };
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host_port.is_empty()
}

pub fn mcp_config_errors(config: &McpServerConfig) -> McpConfigErrors {
    let mut errors = McpConfigErrors::default();
    let name = config.name.trim();
    if name.is_empty() {
        errors.name = Some("Enter a name for this MCP server.".to_string());
    } else if utf16_len(name) > INPUT_LIMITS.mcp_server_name {
        errors.name = Some(format!(
            "Use {} characters or fewer for the name.",
            INPUT_LIMITS.mcp_server_name
        ));
    } else if is_reserved_mcp_server_name(name)
        || name.eq_ignore_ascii_case(COMPUTER_USE_MCP_SERVER_NAME)
    {
        errors.name = Some(format!("Fabushi already uses the name {name}."));
    }
    if config.transport == McpTransport::Stdio {
        if config.command.trim().is_empty() {
            errors.command = Some("Enter the command that launches this server.".to_string());
        }
        return errors;
    }
    if !is_http_or_https_url(&config.url) {
        errors.url = Some("Enter an http or https address.".to_string());
    }
    if config.headers.iter().any(|h| !is_mcp_header_name(&h.key)) {
        errors.headers = Some("Invalid MCP HTTP header name.".to_string());
    }
    errors
}

pub fn is_mcp_server_config(config: &McpServerConfig) -> bool {
    utf16_len(&config.id) <= INPUT_LIMITS.identifier
        && utf16_len(&config.name) <= INPUT_LIMITS.mcp_server_name
        && utf16_len(&config.command) <= INPUT_LIMITS.mcp_command
        && config.args.len() <= INPUT_LIMITS.mcp_args
        && config
            .args
            .iter()
            .all(|a| utf16_len(a) <= INPUT_LIMITS.mcp_arg_value)
        && config.env.len() <= INPUT_LIMITS.mcp_env_variables
        && config.env.iter().all(|p| {
            utf16_len(&p.key) <= INPUT_LIMITS.mcp_env_name
                && utf16_len(&p.value) <= INPUT_LIMITS.mcp_env_value
        })
        && config.env_passthrough.len() <= INPUT_LIMITS.mcp_env_variables
        && config
            .env_passthrough
            .iter()
            .all(|k| utf16_len(k) <= INPUT_LIMITS.mcp_env_name)
        && utf16_len(&config.working_directory) <= INPUT_LIMITS.path
        && utf16_len(&config.url) <= INPUT_LIMITS.mcp_url
        && config.headers.len() <= INPUT_LIMITS.mcp_headers
        && config.headers.iter().all(|p| {
            utf16_len(&p.key) <= INPUT_LIMITS.mcp_env_name
                && utf16_len(&p.value) <= INPUT_LIMITS.mcp_header_value
        })
}

#[derive(Clone)]
pub struct McpServerStore {
    db: OpenBotDatabase,
}

impl McpServerStore {
    pub fn new(db: OpenBotDatabase) -> Self {
        Self { db }
    }

    pub fn list(&self) -> StorageResult<Vec<McpServerConfig>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT mcp_server_id, name, transport, enabled, command, args_json, env_json, \
                        env_passthrough_json, working_directory, url, headers_json \
                 FROM projection_mcp_servers ORDER BY position, mcp_server_id",
            )?;
            let rows = stmt.query_map([], read_raw_mcp_row)?;
            let mut out = Vec::new();
            for r in rows {
                if let Some(stored) = decode_stored_mcp_server(r?) {
                    out.push(stored.config);
                }
            }
            Ok(out)
        })
    }

    pub fn list_enabled(&self) -> StorageResult<Vec<McpServerConfig>> {
        Ok(self.list()?.into_iter().filter(|c| c.enabled).collect())
    }

    pub fn get(&self, mcp_server_id: &str) -> StorageResult<Option<McpServerConfig>> {
        self.db
            .with_conn(|conn| Ok(read_stored_mcp_on_conn(conn, mcp_server_id)?.map(|s| s.config)))
    }

    pub fn save(
        &self,
        config: &McpServerConfig,
        now_iso: Option<&str>,
    ) -> StorageResult<McpServerConfig> {
        let normalized = normalize_mcp_config(config);
        let errs = mcp_config_errors(&normalized);
        if let Some(first_err) = errs.first_error() {
            return Err(StorageError::Validation(first_err.to_string()));
        }
        if !is_mcp_server_config(&normalized) {
            return Err(StorageError::Validation(
                "MCP server configuration exceeds field limits".to_string(),
            ));
        }
        let now = now_iso
            .map(str::to_string)
            .unwrap_or_else(|| ms_to_iso(now_millis()));

        self.db.with_tx(|conn| {
            let existing = if normalized.id.is_empty() {
                None
            } else {
                let Some(found) = read_stored_mcp_on_conn(conn, &normalized.id)? else {
                    return Err(StorageError::NotFound(format!(
                        "MCP server {} gone",
                        normalized.id
                    )));
                };
                Some(found.config)
            };
            if existing.is_none() {
                let cnt: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM projection_mcp_servers",
                    [],
                    |r| r.get(0),
                )?;
                if (cnt as usize) >= INPUT_LIMITS.mcp_servers {
                    return Err(StorageError::LimitExceeded(format!(
                        "MCP server limit ({}) reached",
                        INPUT_LIMITS.mcp_servers
                    )));
                }
            }
            let except_id = existing.as_ref().map(|e| e.id.as_str());
            if mcp_name_taken_on_conn(conn, &normalized.name, except_id)? {
                return Err(StorageError::Conflict(format!(
                    "MCP server name '{}' is already taken",
                    normalized.name
                )));
            }
            let id = existing
                .as_ref()
                .map_or_else(create_mcp_server_id, |e| e.id.clone());
            let position = if existing.is_some() {
                conn.query_row(
                    "SELECT position FROM projection_mcp_servers WHERE mcp_server_id = ?1",
                    params![id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0)
            } else {
                conn.query_row(
                    "SELECT COALESCE(MAX(position) + 1, 0) FROM projection_mcp_servers",
                    [],
                    |r| r.get::<_, i64>(0),
                )?
            };
            let stored = McpServerConfig {
                id,
                ..normalized
            };
            let args_json = serde_json::to_string(&stored.args)?;
            let env_json = serde_json::to_string(&stored.env)?;
            let passthrough_json = serde_json::to_string(&stored.env_passthrough)?;
            let headers_json = serde_json::to_string(&stored.headers)?;
            conn.execute(
                "INSERT INTO projection_mcp_servers \
                   (mcp_server_id, name, transport, enabled, command, args_json, env_json, \
                    env_passthrough_json, working_directory, url, headers_json, position, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14) \
                 ON CONFLICT(mcp_server_id) DO UPDATE SET \
                   name = excluded.name, transport = excluded.transport, enabled = excluded.enabled, \
                   command = excluded.command, args_json = excluded.args_json, env_json = excluded.env_json, \
                   env_passthrough_json = excluded.env_passthrough_json, \
                   working_directory = excluded.working_directory, url = excluded.url, \
                   headers_json = excluded.headers_json, updated_at = excluded.updated_at",
                params![
                    stored.id,
                    stored.name,
                    stored.transport.as_str(),
                    i64::from(stored.enabled),
                    stored.command,
                    args_json,
                    env_json,
                    passthrough_json,
                    stored.working_directory,
                    stored.url,
                    headers_json,
                    position,
                    now,
                    now,
                ],
            )?;
            Ok(stored)
        })
    }

    pub fn remove(&self, mcp_server_id: &str) -> StorageResult<bool> {
        self.db.with_conn(|conn| {
            let changes = conn.execute(
                "DELETE FROM projection_mcp_servers WHERE mcp_server_id = ?1",
                params![mcp_server_id],
            )?;
            Ok(changes > 0)
        })
    }

    pub fn set_enabled(
        &self,
        mcp_server_id: &str,
        enabled: bool,
        now_iso: Option<&str>,
    ) -> StorageResult<McpServerConfig> {
        let now = now_iso
            .map(str::to_string)
            .unwrap_or_else(|| ms_to_iso(now_millis()));
        let stored = self
            .db
            .with_conn(|conn| read_stored_mcp_on_conn(conn, mcp_server_id))?
            .ok_or_else(|| StorageError::NotFound(format!("MCP server {mcp_server_id} gone")))?;
        let mut updated = stored.config;
        updated.enabled = enabled;
        if enabled && !stored.unreadable.is_empty() {
            return self.save(&updated, Some(&now));
        }
        self.db.with_conn(|conn| {
            conn.execute(
                "UPDATE projection_mcp_servers SET enabled = ?1, updated_at = ?2 WHERE mcp_server_id = ?3",
                params![i64::from(enabled), now, mcp_server_id],
            )?;
            Ok(updated)
        })
    }

    pub fn migrate_catalog_rows(&self, now_iso: Option<&str>) -> StorageResult<usize> {
        let now = now_iso
            .map(str::to_string)
            .unwrap_or_else(|| ms_to_iso(now_millis()));
        self.db.with_tx(|conn| {
            let rows: Vec<(String, String, String, String, String)> = {
                let mut stmt = conn.prepare(
                    "SELECT mcp_server_id, name, transport, command, args_json \
                     FROM projection_mcp_servers",
                )?;
                stmt.query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut converted = 0usize;
            for (id, name, transport, command, args_json) in rows {
                if transport != "stdio" || command != "npx" {
                    continue;
                }
                let Ok(args) = serde_json::from_str::<Vec<String>>(&args_json) else {
                    continue;
                };
                if name == "apple-apps" && args == ["-y", "mcp-icloud@2.1.3"] {
                    let next_args = serde_json::to_string(&["-y", "mcp-icloud@2.1.4"])?;
                    conn.execute(
                        "UPDATE projection_mcp_servers SET args_json = ?1, updated_at = ?2 \
                         WHERE mcp_server_id = ?3",
                        params![next_args, now, id],
                    )?;
                    converted += 1;
                    continue;
                }
                if let Some(&(_, _, target_url)) = MCP_REMOTE_BRIDGES.iter().find(|&&(b_name, rem, _)| {
                    b_name == name && args == ["-y", "mcp-remote@latest", rem]
                }) {
                    conn.execute(
                        "UPDATE projection_mcp_servers \
                         SET transport = 'http', command = '', args_json = '[]', url = ?1, updated_at = ?2 \
                         WHERE mcp_server_id = ?3",
                        params![target_url, now, id],
                    )?;
                    converted += 1;
                }
            }
            Ok(converted)
        })
    }
}

struct RawMcpRow {
    id: String,
    name: String,
    transport: String,
    enabled: i64,
    command: String,
    args_json: String,
    env_json: String,
    env_passthrough_json: String,
    working_directory: String,
    url: String,
    headers_json: String,
}

struct StoredMcpServer {
    config: McpServerConfig,
    unreadable: Vec<&'static str>,
}

fn read_raw_mcp_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawMcpRow> {
    Ok(RawMcpRow {
        id: row.get(0)?,
        name: row.get(1)?,
        transport: row.get(2)?,
        enabled: row.get(3)?,
        command: row.get(4)?,
        args_json: row.get(5)?,
        env_json: row.get(6)?,
        env_passthrough_json: row.get(7)?,
        working_directory: row.get(8)?,
        url: row.get(9)?,
        headers_json: row.get(10)?,
    })
}

fn read_stored_mcp_on_conn(
    conn: &Connection,
    mcp_server_id: &str,
) -> StorageResult<Option<StoredMcpServer>> {
    let raw = conn
        .query_row(
            "SELECT mcp_server_id, name, transport, enabled, command, args_json, env_json, \
                    env_passthrough_json, working_directory, url, headers_json \
             FROM projection_mcp_servers WHERE mcp_server_id = ?1",
            params![mcp_server_id],
            read_raw_mcp_row,
        )
        .optional()?;
    Ok(raw.and_then(decode_stored_mcp_server))
}

fn mcp_name_taken_on_conn(
    conn: &Connection,
    name: &str,
    except_id: Option<&str>,
) -> StorageResult<bool> {
    if is_reserved_mcp_server_name(name) {
        return Ok(true);
    }
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM projection_mcp_servers WHERE name = ?1 AND mcp_server_id IS NOT ?2",
            params![name, except_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn decode_stored_mcp_server(raw: RawMcpRow) -> Option<StoredMcpServer> {
    let transport = McpTransport::parse(&raw.transport)?;
    if utf16_len(&raw.id) > INPUT_LIMITS.identifier
        || utf16_len(&raw.name) > INPUT_LIMITS.mcp_server_name
    {
        return None;
    }
    let mut unreadable = Vec::new();
    let command = if utf16_len(&raw.command) <= INPUT_LIMITS.mcp_command {
        raw.command
    } else {
        unreadable.push("command");
        String::new()
    };
    let working_directory = if utf16_len(&raw.working_directory) <= INPUT_LIMITS.path {
        raw.working_directory
    } else {
        unreadable.push("working_directory");
        String::new()
    };
    let url = if utf16_len(&raw.url) <= INPUT_LIMITS.mcp_url {
        raw.url
    } else {
        unreadable.push("url");
        String::new()
    };
    let args = match serde_json::from_str::<Vec<String>>(&raw.args_json) {
        Ok(list)
            if list.len() <= INPUT_LIMITS.mcp_args
                && list.iter().all(|a| utf16_len(a) <= INPUT_LIMITS.mcp_arg_value) =>
        {
            list
        }
        _ => {
            unreadable.push("args_json");
            Vec::new()
        }
    };
    let env = match serde_json::from_str::<Vec<McpKeyValue>>(&raw.env_json) {
        Ok(list)
            if list.len() <= INPUT_LIMITS.mcp_env_variables
                && list.iter().all(|p| {
                    utf16_len(&p.key) <= INPUT_LIMITS.mcp_env_name
                        && utf16_len(&p.value) <= INPUT_LIMITS.mcp_env_value
                }) =>
        {
            list
        }
        _ => {
            unreadable.push("env_json");
            Vec::new()
        }
    };
    let env_passthrough = match serde_json::from_str::<Vec<String>>(&raw.env_passthrough_json) {
        Ok(list)
            if list.len() <= INPUT_LIMITS.mcp_env_variables
                && list.iter().all(|k| utf16_len(k) <= INPUT_LIMITS.mcp_env_name) =>
        {
            list
        }
        _ => {
            unreadable.push("env_passthrough_json");
            Vec::new()
        }
    };
    let headers = match serde_json::from_str::<Vec<McpKeyValue>>(&raw.headers_json) {
        Ok(list)
            if list.len() <= INPUT_LIMITS.mcp_headers
                && list.iter().all(|p| {
                    utf16_len(&p.key) <= INPUT_LIMITS.mcp_env_name
                        && utf16_len(&p.value) <= INPUT_LIMITS.mcp_header_value
                }) =>
        {
            list
        }
        _ => {
            unreadable.push("headers_json");
            Vec::new()
        }
    };
    let enabled = raw.enabled == 1 && unreadable.is_empty();
    Some(StoredMcpServer {
        config: McpServerConfig {
            id: raw.id,
            name: raw.name,
            transport,
            enabled,
            command,
            args,
            env,
            env_passthrough,
            working_directory,
            url,
            headers,
        },
        unreadable,
    })
}
