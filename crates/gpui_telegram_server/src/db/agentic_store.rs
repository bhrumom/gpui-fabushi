use crate::db::{ServerDatabase, SqliteResultExt};
use chrono::{DateTime, TimeZone, Utc};
use gpui_telegram_agent::acp::{SubagentLifecycleStatus, SubagentNode};
use gpui_telegram_agent::hermes::security::PendingApproval;
use gpui_telegram_agent::hermes::tools_agentic::{
    DesktopPanelState, IntegrationConnection, KanbanBoard, KanbanCard, KanbanChecklist,
    KanbanChecklistItem, KanbanComment, LocalAgenticStore, LocalCronJob, LocalSkillEntry,
};
use gpui_telegram_agent::hermes::toolsets::{AgenticStateBackend, BoxFuture, HermesUiAction};
use gpui_telegram_agent::tasks::CronRoutine;
use gpui_telegram_core::error::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

fn dt_from_ms(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Utc::now)
}

fn mask_secret_value(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        "***".to_string()
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{prefix}***{suffix}")
    }
}

/// Iterative JSON value parser supporting arbitrary nesting depth (>128 levels)
/// without hitting `serde_json`'s default recursion limit.
fn parse_json_value_deep(raw: &str) -> std::result::Result<Value, String> {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        return Ok(v);
    }

    enum Frame {
        Array(Vec<Value>),
        Object(serde_json::Map<String, Value>, Option<String>),
    }

    fn attach(
        stack: &mut [Frame],
        val: Value,
        root: &mut Option<Value>,
    ) -> std::result::Result<(), String> {
        match stack.last_mut() {
            Some(Frame::Array(arr)) => {
                arr.push(val);
                Ok(())
            }
            Some(Frame::Object(map, pending_key)) => {
                let key = pending_key
                    .take()
                    .ok_or_else(|| "Unexpected value without key in JSON object".to_string())?;
                map.insert(key, val);
                Ok(())
            }
            None => {
                if root.is_some() {
                    return Err("Trailing JSON content".to_string());
                }
                *root = Some(val);
                Ok(())
            }
        }
    }

    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Value> = None;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b',' | b':' => {
                i += 1;
            }
            b'{' => {
                stack.push(Frame::Object(serde_json::Map::new(), None));
                i += 1;
            }
            b'[' => {
                stack.push(Frame::Array(Vec::new()));
                i += 1;
            }
            b'}' => {
                let Frame::Object(map, pending_key) = stack
                    .pop()
                    .ok_or_else(|| "Unmatched '}' in JSON".to_string())?
                else {
                    return Err("Mismatched '}' inside JSON array".to_string());
                };
                if pending_key.is_some() {
                    return Err("Dangling key before '}' in JSON object".to_string());
                }
                attach(&mut stack, Value::Object(map), &mut root)?;
                i += 1;
            }
            b']' => {
                let Frame::Array(arr) = stack
                    .pop()
                    .ok_or_else(|| "Unmatched ']' in JSON".to_string())?
                else {
                    return Err("Mismatched ']' inside JSON object".to_string());
                };
                attach(&mut stack, Value::Array(arr), &mut root)?;
                i += 1;
            }
            b'"' => {
                let start = i;
                i += 1;
                let mut escaped = false;
                while i < bytes.len() {
                    if escaped {
                        escaped = false;
                        i += 1;
                    } else if bytes[i] == b'\\' {
                        escaped = true;
                        i += 1;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                let s: String = serde_json::from_str(&raw[start..i]).map_err(|e| e.to_string())?;
                let is_object_key = matches!(stack.last(), Some(Frame::Object(_, None)));
                if is_object_key {
                    if let Some(Frame::Object(_, pending_key)) = stack.last_mut() {
                        *pending_key = Some(s);
                    }
                } else {
                    attach(&mut stack, Value::String(s), &mut root)?;
                }
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b',' | b'}' | b']' | b':')
                {
                    i += 1;
                }
                let v: Value = serde_json::from_str(&raw[start..i]).map_err(|e| e.to_string())?;
                attach(&mut stack, v, &mut root)?;
            }
        }
    }

    if !stack.is_empty() {
        return Err("Unclosed container in JSON".to_string());
    }
    root.ok_or_else(|| "Empty JSON input".to_string())
}

impl ServerDatabase {
    pub fn hermes_kv_set(&self, namespace: &str, key: &str, value: &str) -> Result<()> {
        let now_ms = Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO hermes_kv_state (namespace, key, value, updated_at)
                   VALUES (?1, ?2, ?3, ?4)
                   ON CONFLICT(namespace, key) DO UPDATE SET
                       value = excluded.value,
                       updated_at = excluded.updated_at"#,
                params![namespace, key, value, now_ms],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn hermes_kv_get(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT value FROM hermes_kv_state WHERE namespace = ?1 AND key = ?2",
                params![namespace, key],
                |r| r.get(0),
            )
            .optional()
            .map_db()
        })
    }
}

impl AgenticStateBackend for ServerDatabase {
    fn connections_op<'a>(
        &'a self,
        scope_key: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_ascii_lowercase();
            let now_ms = Utc::now().timestamp_millis();

            match action.as_str() {
                "list" => self.pool.with_reader(|conn| {
                        let mut stmt = conn.prepare(
                                "SELECT name, provider, endpoint, masked_secret, connected, updated_at_ms, last_tested_at_ms FROM agentic_connections WHERE scope_key = ?1 ORDER BY name ASC",
                            ).map_db()?;
                        let mut rows = stmt.query(params![scope_key]).map_db()?;
                        let mut list = Vec::new();
                        while let Some(row) = rows.next().map_db()? {
                            list.push(IntegrationConnection {
                                name: row.get(0).map_db()?,
                                provider: row.get(1).map_db()?,
                                endpoint: row.get(2).map_db()?,
                                masked_secret: row.get(3).map_db()?,
                                connected: row.get::<_, i64>(4).map_db()? != 0,
                                updated_at: dt_from_ms(row.get(5).map_db()?),
                                last_tested_at: row.get::<_, Option<i64>>(6).map_db()?.map(dt_from_ms),
                            });
                        }
                        Ok(json!({ "connections": list }))
                    }).map_err(|e| e.to_string()),
                "connect" => {
                    let name = args.get("name").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let provider = args.get("provider").and_then(|v| v.as_str()).unwrap_or(name);
                    let endpoint = args.get("endpoint").and_then(|v| v.as_str());
                    let masked_secret = args.get("api_key").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty())
                        .map(mask_secret_value);
                    self.pool.with_conn(|conn| {
                            conn.execute(
                                r#"INSERT INTO agentic_connections (scope_key, name, provider, endpoint, masked_secret, connected, updated_at_ms, last_tested_at_ms)
                                   VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, NULL)
                                   ON CONFLICT(scope_key, name) DO UPDATE SET
                                       provider = excluded.provider,
                                       endpoint = excluded.endpoint,
                                       masked_secret = excluded.masked_secret,
                                       connected = 1,
                                       updated_at_ms = excluded.updated_at_ms"#,
                                params![scope_key, name, provider, endpoint, masked_secret, now_ms],
                            ).map_db()
                        }).map_err(|e| e.to_string())?;
                    let entry = IntegrationConnection {
                        name: name.to_string(),
                        provider: provider.to_string(),
                        endpoint: endpoint.map(ToString::to_string),
                        masked_secret,
                        connected: true,
                        updated_at: dt_from_ms(now_ms),
                        last_tested_at: None,
                    };
                    serde_json::to_value(&entry).map_err(|e| e.to_string())
                }
                "disconnect" => {
                    let name = args.get("name").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let updated = self.pool.with_conn(|conn| {
                            conn.execute(
                                "UPDATE agentic_connections SET connected = 0, masked_secret = NULL, updated_at_ms = ?1 WHERE scope_key = ?2 AND name = ?3",
                                params![now_ms, scope_key, name],
                            ).map_db()
                        }).map_err(|e| e.to_string())?;
                    if updated == 0 { return Err(format!("Connection '{name}' not found")); }
                    Ok(json!({ "name": name, "connected": false }))
                }
                "test" => {
                    let name = args.get("name").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let connected: Option<i64> = self.pool.with_conn(|conn| {
                            conn.execute(
                                "UPDATE agentic_connections SET last_tested_at_ms = ?1 WHERE scope_key = ?2 AND name = ?3",
                                params![now_ms, scope_key, name],
                            ).map_db()?;
                            conn.query_row(
                                "SELECT connected FROM agentic_connections WHERE scope_key = ?1 AND name = ?2",
                                params![scope_key, name],
                                |r| r.get(0),
                            ).optional().map_db()
                        }).map_err(|e| e.to_string())?;
                    let Some(c) = connected else { return Err(format!("Connection '{name}' not found")); };
                    Ok(json!({ "name": name, "healthy": c != 0 }))
                }
                "get" => {
                    let name = args.get("name").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let entry = self.pool.with_reader(|conn| {
                            conn.query_row(
                                "SELECT name, provider, endpoint, masked_secret, connected, updated_at_ms, last_tested_at_ms FROM agentic_connections WHERE scope_key = ?1 AND name = ?2",
                                params![scope_key, name],
                                |row| {
                                    Ok(IntegrationConnection {
                                        name: row.get(0)?,
                                        provider: row.get(1)?,
                                        endpoint: row.get(2)?,
                                        masked_secret: row.get(3)?,
                                        connected: row.get::<_, i64>(4)? != 0,
                                        updated_at: dt_from_ms(row.get(5)?),
                                        last_tested_at: row.get::<_, Option<i64>>(6)?.map(dt_from_ms),
                                    })
                                },
                            ).optional().map_db()
                        }).map_err(|e| e.to_string())?.ok_or_else(|| format!("Connection '{name}' not found"))?;
                    serde_json::to_value(entry).map_err(|e| e.to_string())
                }
                other => Err(format!("Unsupported action '{other}'")),
            }
        })
    }

    fn desktop_ui_inspect<'a>(
        &'a self,
        scope_key: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            self.pool.with_reader(|conn| {
                    let desktop_state = conn.query_row(
                            "SELECT active_destination, open_panels_json, last_action FROM agentic_desktop_state WHERE scope_key = ?1",
                            params![scope_key],
                            |r| {
                                let dest: String = r.get(0)?;
                                let panels_raw: String = r.get(1)?;
                                let last_action: Option<String> = r.get(2)?;
                                Ok(DesktopPanelState {
                                    active_destination: dest,
                                    open_panels: serde_json::from_str(&panels_raw).unwrap_or_default(),
                                    last_action,
                                })
                            },
                        ).optional().map_db()?.unwrap_or_default();

                    let mut stmt = conn.prepare(
                            "SELECT action_type, payload_json FROM agentic_ui_action_log WHERE scope_key = ?1 ORDER BY created_at_ms DESC LIMIT 10",
                        ).map_db()?;
                    let mut rows = stmt.query(params![scope_key]).map_db()?;
                    let mut recent_ui_actions = Vec::new();
                    while let Some(row) = rows.next().map_db()? {
                        let action_type: String = row.get(0).map_db()?;
                        let payload_raw: String = row.get(1).map_db()?;
                        recent_ui_actions.push(HermesUiAction {
                            action_type,
                            payload: parse_json_value_deep(&payload_raw).unwrap_or_else(|_| json!({})),
                        });
                    }
                    Ok(json!({ "desktop_state": desktop_state, "recent_ui_actions": recent_ui_actions, }))
                }).map_err(|e| e.to_string())
        })
    }

    fn desktop_ui_act<'a>(
        &'a self,
        scope_key: &'a str,
        action: HermesUiAction,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let now_ms = Utc::now().timestamp_millis();
            self.pool.with_transaction(|tx| {
                    let mut state = tx.query_row(
                            "SELECT active_destination, open_panels_json, last_action FROM agentic_desktop_state WHERE scope_key = ?1",
                            params![scope_key],
                            |r| {
                                let dest: String = r.get(0)?;
                                let panels_raw: String = r.get(1)?;
                                let last_action: Option<String> = r.get(2)?;
                                Ok(DesktopPanelState {
                                    active_destination: dest,
                                    open_panels: serde_json::from_str(&panels_raw).unwrap_or_default(),
                                    last_action,
                                })
                            },
                        ).optional().map_db()?.unwrap_or_default();

                    state.last_action = Some(action.action_type.clone());
                    if let Some(dest) = action.payload.get("destination").and_then(|v| v.as_str()) {
                        state.active_destination = dest.to_string();
                    }
                    if let Some(panel) = action.payload.get("panel").and_then(|v| v.as_str()) {
                        if !state.open_panels.iter().any(|p| p == panel) {
                            state.open_panels.push(panel.to_string());
                        }
                    }

                    let panels_json = serde_json::to_string(&state.open_panels).unwrap_or_else(|_| "[]".into());
                    tx.execute(
                        r#"INSERT INTO agentic_desktop_state (scope_key, active_destination, open_panels_json, last_action, updated_at_ms)
                           VALUES (?1, ?2, ?3, ?4, ?5)
                           ON CONFLICT(scope_key) DO UPDATE SET
                               active_destination = excluded.active_destination,
                               open_panels_json = excluded.open_panels_json,
                               last_action = excluded.last_action,
                               updated_at_ms = excluded.updated_at_ms"#,
                        params![scope_key, state.active_destination, panels_json, state.last_action, now_ms],
                    ).map_db()?;

                    let log_id = format!("ui_{}", Uuid::new_v4().simple());
                    let payload_json = serde_json::to_string(&action.payload).unwrap_or_else(|_| "{}".into());
                    tx.execute(
                        "INSERT INTO agentic_ui_action_log (id, scope_key, action_type, payload_json, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![log_id, scope_key, action.action_type, payload_json, now_ms],
                    ).map_db()?;

                    Ok(json!({ "ok": true, "action_type": action.action_type, "desktop_state": state }))
                }).map_err(|e| e.to_string())
        })
    }

    fn record_lineage<'a>(
        &'a self,
        scope_key: &'a str,
        task_id: &'a str,
        parent_session_id: Option<&'a str>,
        role: &'a str,
        status: &'a str,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            let now_ms = Utc::now().timestamp_millis();
            self.pool.with_conn(|conn| {
                    conn.execute(
                        r#"INSERT INTO agentic_subagent_lineage (task_id, scope_key, parent_session_id, role, status, node_json, created_at_ms, updated_at_ms)
                           VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?6)
                           ON CONFLICT(scope_key, task_id) DO UPDATE SET
                               status = excluded.status,
                               updated_at_ms = excluded.updated_at_ms"#,
                        params![task_id, scope_key, parent_session_id, role, status, now_ms],
                    ).map_db()?;
                    Ok(())
                }).map_err(|e| e.to_string())
        })
    }

    fn cron_op<'a>(
        &'a self,
        scope_key: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_ascii_lowercase();
            let now_ms = Utc::now().timestamp_millis();
            match action.as_str() {
                "list" => self.pool.with_reader(|conn| {
                        let mut stmt = conn.prepare(
                                "SELECT id, name, schedule, timezone, target_chat_id, prompt, model, enabled, next_run_at, last_run_at, created_at FROM hermes_cron_jobs WHERE scope_key = ?1 ORDER BY created_at DESC",
                            ).map_db()?;
                        let mut rows = stmt.query(params![scope_key]).map_db()?;
                        let mut jobs = Vec::new();
                        while let Some(r) = rows.next().map_db()? {
                            jobs.push(json!({
                                "id": r.get::<_, String>(0).map_db()?,
                                "name": r.get::<_, String>(1).map_db()?,
                                "schedule": r.get::<_, String>(2).map_db()?,
                                "timezone": r.get::<_, Option<String>>(3).map_db()?,
                                "target_chat_id": r.get::<_, Option<i64>>(4).map_db()?,
                                "prompt": r.get::<_, String>(5).map_db()?,
                                "model": r.get::<_, Option<String>>(6).map_db()?,
                                "enabled": r.get::<_, i64>(7).map_db()? != 0,
                                "next_run_at": r.get::<_, Option<i64>>(8).map_db()?,
                                "last_run_at": r.get::<_, Option<i64>>(9).map_db()?,
                                "created_at": r.get::<_, i64>(10).map_db()?,
                            }));
                        }
                        Ok(json!({ "jobs": jobs }))
                    }).map_err(|e| e.to_string()),
                "create" => {
                    let id = args.get("id").and_then(|v| v.as_str()).map(ToString::to_string)
                        .unwrap_or_else(|| format!("cron_{}", Uuid::new_v4().simple()));
                    let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("Hermes Scheduled Task");
                    let schedule = args.get("schedule").and_then(|v| v.as_str()).unwrap_or("@every 1h");
                    let tz = args.get("timezone").and_then(|v| v.as_str());
                    let mut routine = CronRoutine::new(id.clone(), schedule.to_string())
                        .with_time_zone(tz.map(ToString::to_string));
                    if !routine.validate_expression() {
                        return Err(format!("Invalid cron or @every schedule expression: '{schedule}'"));
                    }
                    let next_run_at = routine.compute_next_run(Utc::now()).map(|d| d.timestamp_millis());
                    let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                    let target_chat_id = args.get("target_chat_id").and_then(|v| v.as_i64());
                    let model = args.get("model").and_then(|v| v.as_str());
                    self.pool.with_conn(|conn| {
                            conn.execute(
                                r#"INSERT INTO hermes_cron_jobs (id, scope_key, name, schedule, timezone, target_chat_id, prompt, model, enabled, next_run_at, created_at)
                                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10)"#,
                                params![id, scope_key, name, schedule, tz, target_chat_id, prompt, model, next_run_at, now_ms],
                            ).map_db()?;
                            Ok(json!({
                                "id": id,
                                "name": name,
                                "schedule": schedule,
                                "timezone": tz,
                                "target_chat_id": target_chat_id,
                                "prompt": prompt,
                                "enabled": true,
                                "next_run_at": next_run_at,
                                "created_at": now_ms,
                            }))
                        }).map_err(|e| e.to_string())
                }
                "get" => {
                    let id = args.get("id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    self.pool.with_reader(|conn| {
                            conn.query_row(
                                "SELECT id, name, schedule, timezone, target_chat_id, prompt, model, enabled, next_run_at, last_run_at, created_at FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2",
                                params![id, scope_key],
                                |r| {
                                    Ok(json!({
                                        "id": r.get::<_, String>(0)?,
                                        "name": r.get::<_, String>(1)?,
                                        "schedule": r.get::<_, String>(2)?,
                                        "timezone": r.get::<_, Option<String>>(3)?,
                                        "target_chat_id": r.get::<_, Option<i64>>(4)?,
                                        "prompt": r.get::<_, String>(5)?,
                                        "model": r.get::<_, Option<String>>(6)?,
                                        "enabled": r.get::<_, i64>(7)? != 0,
                                        "next_run_at": r.get::<_, Option<i64>>(8)?,
                                        "last_run_at": r.get::<_, Option<i64>>(9)?,
                                        "created_at": r.get::<_, i64>(10)?,
                                    }))
                                },
                            ).optional().map_db()?
                            .ok_or_else(|| gpui_telegram_core::error::TelegramError::NotFound(format!("Cron job '{id}' not found")))
                        }).map_err(|e| e.to_string())
                }
                "preview" => {
                    let id = args.get("id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    let (schedule, tz): (String, Option<String>) = self.pool.with_reader(|conn| {
                            conn.query_row(
                                "SELECT schedule, timezone FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2",
                                params![id, scope_key],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            ).optional().map_db()?
                            .ok_or_else(|| gpui_telegram_core::error::TelegramError::NotFound(format!("Cron job '{id}' not found")))
                        }).map_err(|e| e.to_string())?;
                    let routine = CronRoutine::new(id.to_string(), schedule.clone()).with_time_zone(tz);
                    let summary = routine.preview_next_7_days(Utc::now());
                    Ok(json!({
                        "id": id,
                        "schedule": schedule,
                        "scheduled_fires_next_7_days": summary.scheduled_fires_next_7_days,
                        "fires_on_weekend": summary.fires_on_weekend,
                        "fires_overnight": summary.fires_overnight,
                    }))
                }
                "history" => {
                    let id = args.get("id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    self.pool.with_reader(|conn| {
                            let exists: bool = conn.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2)",
                                    params![id, scope_key],
                                    |r| r.get(0),
                                ).map_db()?;
                            if !exists {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Cron job '{id}' not found")));
                            }
                            let mut stmt = conn.prepare(
                                    "SELECT id, job_id, run_at, status, output_preview, error, duration_ms FROM hermes_cron_history WHERE job_id = ?1 AND scope_key = ?2 ORDER BY run_at DESC LIMIT 20",
                                ).map_db()?;
                            let mut rows = stmt.query(params![id, scope_key]).map_db()?;
                            let mut history = Vec::new();
                            while let Some(r) = rows.next().map_db()? {
                                history.push(json!({
                                    "id": r.get::<_, String>(0).map_db()?,
                                    "job_id": r.get::<_, String>(1).map_db()?,
                                    "run_at": r.get::<_, i64>(2).map_db()?,
                                    "status": r.get::<_, String>(3).map_db()?,
                                    "output_preview": r.get::<_, Option<String>>(4).map_db()?,
                                    "error": r.get::<_, Option<String>>(5).map_db()?,
                                    "duration_ms": r.get::<_, i64>(6).map_db()?,
                                }));
                            }
                            Ok(json!({ "id": id, "history": history }))
                        }).map_err(|e| e.to_string())
                }
                "run_now" => {
                    let id = args.get("id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    self.pool.with_transaction(|tx| {
                            let row: Option<(String, Option<String>)> = tx.query_row(
                                    "SELECT schedule, timezone FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2",
                                    params![id, scope_key],
                                    |r| Ok((r.get(0)?, r.get(1)?)),
                                ).optional().map_db()?;
                            let Some((schedule, tz)) = row else {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Cron job '{id}' not found")));
                            };
                            let mut routine = CronRoutine::new(id.to_string(), schedule).with_time_zone(tz);
                            let next_run_at = routine.compute_next_run(Utc::now()).map(|d| d.timestamp_millis());
                            let run_id = format!("crun_{}", Uuid::new_v4().simple());
                            let output_preview = "Triggered cron job";
                            tx.execute(
                                "INSERT INTO hermes_cron_history (id, scope_key, job_id, run_at, status, output_preview, error, duration_ms) VALUES (?1, ?2, ?3, ?4, 'completed', ?5, NULL, 0)",
                                params![run_id, scope_key, id, now_ms, output_preview],
                            ).map_db()?;
                            tx.execute(
                                "UPDATE hermes_cron_jobs SET last_run_at = ?1, next_run_at = COALESCE(?2, next_run_at) WHERE id = ?3 AND scope_key = ?4",
                                params![now_ms, next_run_at, id, scope_key],
                            ).map_db()?;
                            Ok(json!({
                                "id": run_id,
                                "job_id": id,
                                "run_at": now_ms,
                                "status": "completed",
                                "output_preview": output_preview,
                                "error": Value::Null,
                                "duration_ms": 0,
                            }))
                        }).map_err(|e| e.to_string())
                }
                "pause" | "resume" => {
                    let id = args.get("id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    let enabled = if action == "resume" { 1i64 } else { 0i64 };
                    self.pool.with_conn(|conn| {
                            let n = conn.execute(
                                    "UPDATE hermes_cron_jobs SET enabled = ?1 WHERE id = ?2 AND scope_key = ?3",
                                    params![enabled, id, scope_key],
                                ).map_db()?;
                            if n == 0 {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Cron job '{id}' not found")));
                            }
                            Ok(json!({ "id": id, "enabled": enabled != 0 }))
                        }).map_err(|e| e.to_string())
                }
                "delete" => {
                    let id = args.get("id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    let deleted = self.pool.with_transaction(|tx| {
                            tx.execute(
                                "DELETE FROM hermes_cron_history WHERE job_id = ?1 AND scope_key = ?2",
                                params![id, scope_key],
                            ).map_db()?;
                            tx.execute(
                                "DELETE FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2",
                                params![id, scope_key],
                            ).map_db()
                        }).map_err(|e| e.to_string())?;
                    Ok(json!({ "id": id, "deleted": deleted > 0 }))
                }
                _ => Err(format!("Unsupported cron action '{action}'")),
            }
        })
    }

    fn kanban_op<'a>(
        &'a self,
        scope_key: &'a str,
        action: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let now_ms = Utc::now().timestamp_millis();
            match action {
                "kanban_list_boards" => self.pool.with_reader(|conn| {
                        let mut stmt = conn
                            .prepare("SELECT id, name, description, columns_json, created_at, updated_at FROM hermes_kanban_boards WHERE scope_key = ?1 ORDER BY created_at DESC")
                            .map_db()?;
                        let mut rows = stmt.query(params![scope_key]).map_db()?;
                        let mut boards = Vec::new();
                        while let Some(r) = rows.next().map_db()? {
                            let cols_raw: String = r.get(3).map_db()?;
                            let cols: Vec<String> = serde_json::from_str(&cols_raw).unwrap_or_default();
                            boards.push(json!({
                                "id": r.get::<_, String>(0).map_db()?,
                                "name": r.get::<_, String>(1).map_db()?,
                                "description": r.get::<_, String>(2).map_db()?,
                                "columns": cols,
                                "created_at": r.get::<_, i64>(4).map_db()?,
                                "updated_at": r.get::<_, i64>(5).map_db()?,
                            }));
                        }
                        Ok(json!({ "boards": boards }))
                    }).map_err(|e| e.to_string()),
                "kanban_create_board" => {
                    let name = args.get("name").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let desc = args.get("description").and_then(|v| v.as_str()).unwrap_or("");
                    let cols: Vec<String> = args.get("columns").and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(ToString::to_string)).collect())
                        .filter(|v: &Vec<String>| !v.is_empty())
                        .unwrap_or_else(|| vec!["Backlog".into(), "In Progress".into(), "Review".into(), "Done".into()]);
                    let id = format!("board_{}", Uuid::new_v4().simple());
                    let cols_json = serde_json::to_string(&cols).unwrap_or_else(|_| "[]".into());
                    self.pool.with_conn(|conn| {
                            conn.execute(
                                "INSERT INTO hermes_kanban_boards (id, scope_key, name, description, columns_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                                params![id, scope_key, name, desc, cols_json, now_ms],
                            ).map_db()?;
                            Ok(json!({
                                "id": id,
                                "name": name,
                                "description": desc,
                                "columns": cols,
                                "created_at": now_ms,
                                "updated_at": now_ms,
                            }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_create_card" => {
                    let board_id = args.get("board_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'board_id'".to_string())?;
                    let title = args.get("title").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'title'".to_string())?;
                    let column = args.get("column").or_else(|| args.get("column_name")).and_then(|v| v.as_str())
                        .unwrap_or("Backlog");
                    let description = args.get("description").and_then(|v| v.as_str()).unwrap_or("");
                    let priority = args.get("priority").and_then(|v| v.as_str()).unwrap_or("medium");
                    let assignee = args.get("assignee").and_then(|v| v.as_str());
                    let id = format!("card_{}", Uuid::new_v4().simple());
                    self.pool.with_conn(|conn| {
                            let exists: bool = conn.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM hermes_kanban_boards WHERE id = ?1 AND scope_key = ?2)",
                                    params![board_id, scope_key],
                                    |r| r.get(0),
                                ).map_db()?;
                            if !exists {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Board '{board_id}' not found")));
                            }
                            conn.execute(
                                "INSERT INTO hermes_kanban_cards (id, scope_key, board_id, column_name, title, description, priority, assignee, labels_json, comments_json, checklist_json, position, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '[]', '[]', '[]', 0, ?9, ?9)",
                                params![id, scope_key, board_id, column, title, description, priority, assignee, now_ms],
                            ).map_db()?;
                            Ok(json!({
                                "id": id,
                                "board_id": board_id,
                                "column": column,
                                "title": title,
                                "description": description,
                                "priority": priority,
                                "assignee": assignee,
                                "created_at": now_ms,
                            }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_move_card" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let col = args.get("column").or_else(|| args.get("target_column")).and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'column'".to_string())?;
                    self.pool.with_conn(|conn| {
                            let n = conn.execute(
                                    "UPDATE hermes_kanban_cards SET column_name = ?1, updated_at = ?2 WHERE id = ?3 AND scope_key = ?4",
                                    params![col, now_ms, card_id, scope_key],
                                ).map_db()?;
                            if n == 0 {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")));
                            }
                            Ok(json!({ "id": card_id, "column": col, "updated_at": now_ms }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_get_board" => {
                    let board_id = args.get("board_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'board_id'".to_string())?;
                    self.pool.with_reader(|conn| {
                            let board = conn.query_row(
                                    "SELECT id, name, description, columns_json, created_at, updated_at FROM hermes_kanban_boards WHERE id = ?1 AND scope_key = ?2",
                                    params![board_id, scope_key],
                                    |r| {
                                        let cols_raw: String = r.get(3)?;
                                        let cols: Vec<String> = serde_json::from_str(&cols_raw).unwrap_or_default();
                                        Ok(json!({
                                            "id": r.get::<_, String>(0)?,
                                            "name": r.get::<_, String>(1)?,
                                            "description": r.get::<_, String>(2)?,
                                            "columns": cols,
                                            "created_at": r.get::<_, i64>(4)?,
                                            "updated_at": r.get::<_, i64>(5)?,
                                        }))
                                    },
                                ).optional().map_db()?
                                .ok_or_else(|| gpui_telegram_core::error::TelegramError::NotFound(format!("Board '{board_id}' not found")))?;
                            let mut stmt = conn
                                .prepare("SELECT id, board_id, column_name, title, description, priority, assignee, created_at, updated_at FROM hermes_kanban_cards WHERE board_id = ?1 AND scope_key = ?2 ORDER BY position ASC")
                                .map_db()?;
                            let mut rows = stmt.query(params![board_id, scope_key]).map_db()?;
                            let mut cards = Vec::new();
                            while let Some(r) = rows.next().map_db()? {
                                cards.push(json!({
                                    "id": r.get::<_, String>(0).map_db()?,
                                    "board_id": r.get::<_, String>(1).map_db()?,
                                    "column": r.get::<_, String>(2).map_db()?,
                                    "title": r.get::<_, String>(3).map_db()?,
                                    "description": r.get::<_, String>(4).map_db()?,
                                    "priority": r.get::<_, String>(5).map_db()?,
                                    "assignee": r.get::<_, Option<String>>(6).map_db()?,
                                    "created_at": r.get::<_, i64>(7).map_db()?,
                                    "updated_at": r.get::<_, i64>(8).map_db()?,
                                }));
                            }
                            Ok(json!({ "board": board, "cards": cards }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_get_card" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    self.pool.with_reader(|conn| {
                            conn.query_row(
                                "SELECT id, board_id, column_name, title, description, priority, assignee, labels_json, comments_json, checklist_json, position, created_at, updated_at FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                params![card_id, scope_key],
                                |r| {
                                    let labels: Vec<String> = serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default();
                                    let comments: Vec<KanbanComment> = serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default();
                                    let checklists: Vec<KanbanChecklist> = serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default();
                                    let col: String = r.get(2)?;
                                    Ok(json!({
                                        "id": r.get::<_, String>(0)?,
                                        "board_id": r.get::<_, String>(1)?,
                                        "column": col,
                                        "column_name": col,
                                        "title": r.get::<_, String>(3)?,
                                        "description": r.get::<_, String>(4)?,
                                        "priority": r.get::<_, String>(5)?,
                                        "assignee": r.get::<_, Option<String>>(6)?,
                                        "labels": labels,
                                        "comments": comments,
                                        "checklists": checklists,
                                        "position": r.get::<_, i64>(10)?,
                                        "created_at": r.get::<_, i64>(11)?,
                                        "updated_at": r.get::<_, i64>(12)?,
                                    }))
                                },
                            ).optional().map_db()?
                            .ok_or_else(|| gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")))
                        }).map_err(|e| e.to_string())
                }
                "kanban_update_card" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    self.pool.with_transaction(|tx| {
                            let row = tx.query_row(
                                    "SELECT board_id, column_name, title, description, priority, assignee, labels_json, comments_json, checklist_json, position, created_at FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                    params![card_id, scope_key],
                                    |r| {
                                        Ok((
                                            r.get::<_, String>(0)?,
                                            r.get::<_, String>(1)?,
                                            r.get::<_, String>(2)?,
                                            r.get::<_, String>(3)?,
                                            r.get::<_, String>(4)?,
                                            r.get::<_, Option<String>>(5)?,
                                            r.get::<_, String>(6)?,
                                            r.get::<_, String>(7)?,
                                            r.get::<_, String>(8)?,
                                            r.get::<_, i64>(9)?,
                                            r.get::<_, i64>(10)?,
                                        ))
                                    },
                                ).optional().map_db()?
                                .ok_or_else(|| gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")))?;

                            let (board_id, col, mut title, mut desc, mut priority, mut assignee, mut labels_json, comments_json, checklist_json, position, created_at) = row;
                            if let Some(t) = args.get("title").and_then(|v| v.as_str()) { title = t.to_string(); }
                            if let Some(d) = args.get("description").and_then(|v| v.as_str()) {
                                desc = d.to_string();
                            }
                            if let Some(p) = args.get("priority").and_then(|v| v.as_str()) {
                                priority = p.to_string();
                            }
                            if let Some(a) = args.get("assignee") { assignee = a.as_str().map(ToString::to_string); }
                            if let Some(lbls) = args.get("labels").and_then(|v| v.as_array()) {
                                let vec_lbls: Vec<String> = lbls.iter().filter_map(|x| x.as_str().map(ToString::to_string)).collect();
                                labels_json = serde_json::to_string(&vec_lbls).unwrap_or_else(|_| "[]".into());
                            }
                            tx.execute(
                                "UPDATE hermes_kanban_cards SET title = ?1, description = ?2, priority = ?3, assignee = ?4, labels_json = ?5, updated_at = ?6 WHERE id = ?7 AND scope_key = ?8",
                                params![title, desc, priority, assignee, labels_json, now_ms, card_id, scope_key],
                            ).map_db()?;
                            tx.execute(
                                "UPDATE hermes_kanban_boards SET updated_at = ?1 WHERE id = ?2 AND scope_key = ?3",
                                params![now_ms, board_id, scope_key],
                            ).map_db()?;
                            let labels: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
                            let comments: Vec<KanbanComment> = serde_json::from_str(&comments_json).unwrap_or_default();
                            let checklists: Vec<KanbanChecklist> = serde_json::from_str(&checklist_json).unwrap_or_default();
                            Ok(json!({
                                "id": card_id,
                                "board_id": board_id,
                                "column": col,
                                "column_name": col,
                                "title": title,
                                "description": desc,
                                "priority": priority,
                                "assignee": assignee,
                                "labels": labels,
                                "comments": comments,
                                "checklists": checklists,
                                "position": position,
                                "created_at": created_at,
                                "updated_at": now_ms,
                            }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_assign_card" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let assignee = args.get("assignee").and_then(|v| v.as_str()).map(ToString::to_string);
                    self.pool.with_transaction(|tx| {
                            let n = tx.execute(
                                    "UPDATE hermes_kanban_cards SET assignee = ?1, updated_at = ?2 WHERE id = ?3 AND scope_key = ?4",
                                    params![assignee, now_ms, card_id, scope_key],
                                ).map_db()?;
                            if n == 0 {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")));
                            }
                            tx.query_row(
                                "SELECT id, board_id, column_name, title, description, priority, assignee, created_at, updated_at FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                params![card_id, scope_key],
                                |r| {
                                    Ok(json!({
                                        "id": r.get::<_, String>(0)?,
                                        "board_id": r.get::<_, String>(1)?,
                                        "column": r.get::<_, String>(2)?,
                                        "title": r.get::<_, String>(3)?,
                                        "description": r.get::<_, String>(4)?,
                                        "priority": r.get::<_, String>(5)?,
                                        "assignee": r.get::<_, Option<String>>(6)?,
                                        "created_at": r.get::<_, i64>(7)?,
                                        "updated_at": r.get::<_, i64>(8)?,
                                    }))
                                },
                            ).map_db()
                        }).map_err(|e| e.to_string())
                }
                "kanban_add_comment" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let body = args.get("body").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'body'".to_string())?;
                    let author = args.get("author").and_then(|v| v.as_str()).unwrap_or("hermes");
                    self.pool.with_transaction(|tx| {
                            let comments_raw: Option<String> = tx.query_row(
                                    "SELECT comments_json FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                    params![card_id, scope_key],
                                    |r| r.get(0),
                                ).optional().map_db()?;
                            let Some(raw) = comments_raw else {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")));
                            };
                            let mut comments: Vec<KanbanComment> = serde_json::from_str(&raw).unwrap_or_default();
                            comments.push(KanbanComment {
                                id: format!("kcmt_{}", Uuid::new_v4().simple()),
                                author: author.to_string(),
                                body: body.to_string(),
                                created_at: dt_from_ms(now_ms),
                            });
                            let next_raw = serde_json::to_string(&comments).unwrap_or_else(|_| "[]".into());
                            tx.execute(
                                "UPDATE hermes_kanban_cards SET comments_json = ?1, updated_at = ?2 WHERE id = ?3 AND scope_key = ?4",
                                params![next_raw, now_ms, card_id, scope_key],
                            ).map_db()?;
                            Ok(json!({ "id": card_id, "card_id": card_id, "comments": comments, "updated_at": now_ms }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_list_comments" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    self.pool.with_reader(|conn| {
                            let raw: Option<String> = conn.query_row(
                                    "SELECT comments_json FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                    params![card_id, scope_key],
                                    |r| r.get(0),
                                ).optional().map_db()?;
                            let Some(comments_raw) = raw else {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")));
                            };
                            let comments: Vec<KanbanComment> = serde_json::from_str(&comments_raw).unwrap_or_default();
                            Ok(json!({ "card_id": card_id, "comments": comments }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_add_checklist" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("Checklist").to_string();
                    let items: Vec<KanbanChecklistItem> = args.get("items").and_then(|v| v.as_array()).map(|arr| {
                            arr.iter().filter_map(|x| x.as_str())
                                .map(|t| KanbanChecklistItem { text: t.to_string(), checked: false, }).collect()
                        }).unwrap_or_default();
                    self.pool.with_transaction(|tx| {
                            let raw: Option<String> = tx.query_row(
                                    "SELECT checklist_json FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                    params![card_id, scope_key],
                                    |r| r.get(0),
                                ).optional().map_db()?;
                            let Some(chk_raw) = raw else {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")));
                            };
                            let mut checklists: Vec<KanbanChecklist> = serde_json::from_str(&chk_raw).unwrap_or_default();
                            let checklist = KanbanChecklist {
                                id: format!("chk_{}", Uuid::new_v4().simple()),
                                title,
                                items,
                            };
                            checklists.push(checklist.clone());
                            let next_raw = serde_json::to_string(&checklists).unwrap_or_else(|_| "[]".into());
                            tx.execute(
                                "UPDATE hermes_kanban_cards SET checklist_json = ?1, updated_at = ?2 WHERE id = ?3 AND scope_key = ?4",
                                params![next_raw, now_ms, card_id, scope_key],
                            ).map_db()?;
                            Ok(json!({ "id": checklist.id, "card_id": card_id, "checklist": checklist, "checklists": checklists }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_toggle_checklist" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let checklist_id = args.get("checklist_id").and_then(|v| v.as_str());
                    let item_index = args.get("item_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let explicit_checked = args.get("checked").and_then(|v| v.as_bool());
                    self.pool.with_transaction(|tx| {
                            let raw: Option<String> = tx.query_row(
                                    "SELECT checklist_json FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                    params![card_id, scope_key],
                                    |r| r.get(0),
                                ).optional().map_db()?;
                            let Some(chk_raw) = raw else {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(format!("Card '{card_id}' not found")));
                            };
                            let mut checklists: Vec<KanbanChecklist> = serde_json::from_str(&chk_raw).unwrap_or_default();
                            let chk_opt = if let Some(cid) = checklist_id {
                                checklists.iter_mut().find(|c| c.id == cid)
                            } else {
                                checklists.first_mut()
                            };
                            let Some(chk) = chk_opt else {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound("Checklist not found on card".into()));
                            };
                            let Some(item) = chk.items.get_mut(item_index) else {
                                return Err(gpui_telegram_core::error::TelegramError::Validation(format!("Checklist item index {item_index} out of range")));
                            };
                            item.checked = explicit_checked.unwrap_or(!item.checked);
                            let updated_chk = chk.clone();
                            let next_raw = serde_json::to_string(&checklists).unwrap_or_else(|_| "[]".into());
                            tx.execute(
                                "UPDATE hermes_kanban_cards SET checklist_json = ?1, updated_at = ?2 WHERE id = ?3 AND scope_key = ?4",
                                params![next_raw, now_ms, card_id, scope_key],
                            ).map_db()?;
                            Ok(json!({ "card_id": card_id, "checklist": updated_chk, "checklists": checklists }))
                        }).map_err(|e| e.to_string())
                }
                "kanban_delete_card" => {
                    let card_id = args.get("card_id").and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let deleted = self.pool.with_conn(|conn| {
                            conn.execute(
                                "DELETE FROM hermes_kanban_cards WHERE id = ?1 AND scope_key = ?2",
                                params![card_id, scope_key],
                            ).map_db()
                        }).map_err(|e| e.to_string())?;
                    Ok(json!({ "card_id": card_id, "deleted": deleted > 0 }))
                }
                "kanban_search_cards" => {
                    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                    let board_id = args.get("board_id").and_then(|v| v.as_str());
                    self.pool.with_reader(|conn| {
                            let mut stmt = conn
                                .prepare("SELECT id, board_id, column_name, title, description, priority, assignee FROM hermes_kanban_cards WHERE scope_key = ?1")
                                .map_db()?;
                            let mut rows = stmt.query(params![scope_key]).map_db()?;
                            let mut cards = Vec::new();
                            while let Some(r) = rows.next().map_db()? {
                                let bid: String = r.get(1).map_db()?;
                                if let Some(filter_bid) = board_id { if bid != filter_bid { continue; } }
                                let title: String = r.get(3).map_db()?;
                                let desc: String = r.get(4).map_db()?;
                                if query.is_empty()
                                    || title.to_lowercase().contains(&query)
                                    || desc.to_lowercase().contains(&query)
                                {
                                    cards.push(json!({
                                        "id": r.get::<_, String>(0).map_db()?,
                                        "board_id": bid,
                                        "column": r.get::<_, String>(2).map_db()?,
                                        "title": title,
                                        "description": desc,
                                        "priority": r.get::<_, String>(5).map_db()?,
                                        "assignee": r.get::<_, Option<String>>(6).map_db()?,
                                    }));
                                }
                            }
                            Ok(json!({ "count": cards.len(), "cards": cards }))
                        }).map_err(|e| e.to_string())
                }
                _ => Err(format!("Unsupported kanban action '{action}'")),
            }
        })
    }

    fn kv_set<'a>(
        &'a self,
        namespace: &'a str,
        key: &'a str,
        value: &'a str,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            self.hermes_kv_set(namespace, key, value)
                .map_err(|e| e.to_string())
        })
    }

    fn kv_get<'a>(
        &'a self,
        namespace: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<String>, String>> {
        Box::pin(async move {
            self.hermes_kv_get(namespace, key)
                .map_err(|e| e.to_string())
        })
    }

    fn record_checkpoint<'a>(
        &'a self,
        session_id: &'a str,
        turn_index: u64,
        file_path: &'a str,
        original_content: Option<&'a [u8]>,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            let id = format!("chk_{}", Uuid::new_v4().simple());
            let now_ms = Utc::now().timestamp_millis();
            let content_str = original_content.map(|b| String::from_utf8_lossy(b).into_owned());
            self.pool.with_conn(|conn| {
                    conn.execute(
                        r#"INSERT INTO hermes_checkpoints (id, session_id, turn_index, file_path, original_content, created_at)
                           VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                           ON CONFLICT(session_id, turn_index, file_path) DO UPDATE SET
                               original_content = excluded.original_content"#,
                        params![id, session_id, turn_index as i64, file_path, content_str, now_ms],
                    ).map_db()?;
                    Ok(())
                }).map_err(|e| e.to_string())
        })
    }

    fn record_approval<'a>(
        &'a self,
        approval: PendingApproval,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            let now_ms = Utc::now().timestamp_millis();
            let pattern = approval.rule_id.unwrap_or(approval.tool_name);
            self.pool.with_conn(|conn| {
                    conn.execute(
                        r#"INSERT INTO hermes_approvals (id, session_id, command, risk_level, pattern_name, status, created_at)
                           VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)
                           ON CONFLICT(id) DO NOTHING"#,
                        params![approval.id, approval.session_id, approval.command, approval.risk_level, pattern, now_ms],
                    ).map_db()?;
                    Ok(())
                }).map_err(|e| e.to_string())
        })
    }
}
