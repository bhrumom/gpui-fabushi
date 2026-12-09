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
            let wf_svc = self.workflow_service();

            match action.as_str() {
                "list" => {
                    let mut jobs = self.pool.with_reader(|conn| {
                        let mut stmt = conn.prepare(
                            "SELECT id, name, schedule, timezone, target_chat_id, prompt, model, enabled, next_run_at, last_run_at, created_at, execution_mode, script_program, script_args_json, script_cwd, inline_script, interpreter, workflow_json FROM hermes_cron_jobs WHERE scope_key = ?1 ORDER BY created_at DESC",
                        ).map_db()?;
                        let mut rows = stmt.query(params![scope_key]).map_db()?;
                        let mut out = Vec::new();
                        while let Some(r) = rows.next().map_db()? {
                            let mode: Option<String> = r.get(11).map_db()?;
                            let args_raw: Option<String> = r.get(13).map_db()?;
                            let script_args: Option<Vec<String>> = args_raw
                                .as_deref()
                                .and_then(|s| serde_json::from_str(s).ok());
                            out.push(json!({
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
                                "execution_mode": mode.unwrap_or_else(|| "ai_prompt".to_string()),
                                "script_program": r.get::<_, Option<String>>(12).map_db()?,
                                "script_args": script_args,
                                "script_cwd": r.get::<_, Option<String>>(14).map_db()?,
                                "inline_script": r.get::<_, Option<String>>(15).map_db()?,
                                "interpreter": r.get::<_, Option<String>>(16).map_db()?,
                                "workflow_json": r.get::<_, Option<String>>(17).map_db()?,
                            }));
                        }
                        Ok(out)
                    }).map_err(|e| e.to_string())?;

                    if let Some(ref svc) = wf_svc {
                        let mut seen: std::collections::HashSet<String> = jobs
                            .iter()
                            .filter_map(|j| j.get("id").and_then(Value::as_str).map(ToString::to_string))
                            .collect();
                        if let Ok(workflows) = svc.list_workflows(None, None, false) {
                            for rec in workflows {
                                if workflow_matches_scope(&rec, scope_key)
                                    && seen.insert(rec.workflow_id.clone())
                                {
                                    let mut dto =
                                        crate::routes::fabushi_workflows::workflow_record_to_cron_dto(
                                            svc, &rec,
                                        );
                                    if let Some(obj) = dto.as_object_mut() {
                                        let next_ms = obj.get("next_run_ms").cloned().unwrap_or(Value::Null);
                                        let last_ms = obj.get("last_run_ms").cloned().unwrap_or(Value::Null);
                                        obj.insert("next_run_at".to_string(), next_ms);
                                        obj.insert("last_run_at".to_string(), last_ms);
                                        obj.insert("created_at".to_string(), json!(rec.created_at_ms));
                                    }
                                    jobs.push(dto);
                                }
                            }
                        }
                    }

                    Ok(json!({ "jobs": jobs, "total": jobs.len() }))
                }
                "create" => {
                    if let Some(ref svc) = wf_svc {
                        let has_prompt = args
                            .get("prompt")
                            .or_else(|| args.get("prompt_template"))
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty());
                        if crate::routes::fabushi_workflows::payload_is_workflow_backed(args)
                            || (svc.has_ai_driver() && has_prompt)
                        {
                            let owner_user = extract_owner_user_from_scope(scope_key);
                            let rec = crate::routes::fabushi_workflows::create_workflow_from_json(
                                svc,
                                args,
                                Some(scope_key.to_string()),
                                owner_user,
                            )
                            .map_err(|e| e.to_string())?;
                            let mut dto =
                                crate::routes::fabushi_workflows::workflow_record_to_cron_dto(
                                    svc, &rec,
                                );
                            if let Some(obj) = dto.as_object_mut() {
                                let next_ms = obj.get("next_run_ms").cloned().unwrap_or(Value::Null);
                                obj.insert("next_run_at".to_string(), next_ms);
                                obj.insert("created_at".to_string(), json!(rec.created_at_ms));
                            }
                            return Ok(dto);
                        }
                    }

                    let id = args
                        .get("id")
                        .or_else(|| args.get("job_id"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("cron_{}", Uuid::new_v4().simple()));
                    let name = args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Fabushi Scheduled Task");
                    let schedule = args
                        .get("schedule")
                        .or_else(|| args.get("schedule_cron"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("@every 1h");
                    let tz = args
                        .get("timezone")
                        .or_else(|| args.get("tz"))
                        .and_then(|v| v.as_str());
                    let mut routine = CronRoutine::new(id.clone(), schedule.to_string())
                        .with_time_zone(tz.map(ToString::to_string));
                    if !routine.validate_expression() {
                        return Err(format!(
                            "Invalid cron or @every schedule expression: '{schedule}'"
                        ));
                    }
                    let next_run_at = routine
                        .compute_next_run(Utc::now())
                        .map(|d| d.timestamp_millis());
                    let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                    let target_chat_id = args.get("target_chat_id").and_then(|v| v.as_i64());
                    let model = args.get("model").and_then(|v| v.as_str());
                    let execution_mode = args
                        .get("execution_mode")
                        .or_else(|| args.get("mode"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("ai_prompt");
                    let script_program = args
                        .get("script_program")
                        .or_else(|| args.get("program"))
                        .and_then(|v| v.as_str());
                    let script_args_json = args
                        .get("script_args")
                        .or_else(|| args.get("args"))
                        .and_then(|v| serde_json::to_string(v).ok());
                    let script_cwd = args
                        .get("script_cwd")
                        .or_else(|| args.get("cwd"))
                        .and_then(|v| v.as_str());
                    let inline_script = args.get("inline_script").and_then(|v| v.as_str());
                    let interpreter = args.get("interpreter").and_then(|v| v.as_str());
                    let workflow_json = args.get("workflow_json").or_else(|| args.get("workflow")).map(|v| {
                        if let Some(s) = v.as_str() {
                            s.to_string()
                        } else {
                            v.to_string()
                        }
                    });

                    for candidate in [script_program, inline_script, interpreter]
                        .into_iter()
                        .flatten()
                    {
                        if let Some(found) =
                            fabushi_harness::detect_external_scheduler_command(candidate)
                        {
                            return Err(format!(
                                "External OS scheduler reference ({found}) is forbidden inside Fabushi workflow scripts; use Fabushi's built-in internal scheduler instead."
                            ));
                        }
                    }

                    self.pool.with_conn(|conn| {
                        conn.execute(
                            r#"INSERT INTO hermes_cron_jobs (
                                id, scope_key, name, schedule, timezone, target_chat_id, prompt, model,
                                enabled, next_run_at, created_at, execution_mode, script_program,
                                script_args_json, script_cwd, inline_script, interpreter, workflow_json
                            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)"#,
                            params![
                                id,
                                scope_key,
                                name,
                                schedule,
                                tz,
                                target_chat_id,
                                prompt,
                                model,
                                next_run_at,
                                now_ms,
                                execution_mode,
                                script_program,
                                script_args_json,
                                script_cwd,
                                inline_script,
                                interpreter,
                                workflow_json,
                            ],
                        )
                        .map_db()?;
                        Ok(json!({
                            "id": id,
                            "name": name,
                            "schedule": schedule,
                            "timezone": tz,
                            "target_chat_id": target_chat_id,
                            "prompt": prompt,
                            "execution_mode": execution_mode,
                            "script_program": script_program,
                            "script_cwd": script_cwd,
                            "interpreter": interpreter,
                            "enabled": true,
                            "next_run_at": next_run_at,
                            "created_at": now_ms,
                        }))
                    })
                    .map_err(|e| e.to_string())
                }
                "get" => {
                    let id = args
                        .get("id")
                        .or_else(|| args.get("workflow_id"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    if let Some(ref svc) = wf_svc {
                        if let Some(rec) = svc.get_workflow(id).map_err(|e| e.to_string())? {
                            if workflow_matches_scope(&rec, scope_key) {
                                let mut dto =
                                    crate::routes::fabushi_workflows::workflow_record_to_cron_dto(
                                        svc, &rec,
                                    );
                                if let Some(obj) = dto.as_object_mut() {
                                    let next_ms = obj.get("next_run_ms").cloned().unwrap_or(Value::Null);
                                    let last_ms = obj.get("last_run_ms").cloned().unwrap_or(Value::Null);
                                    obj.insert("next_run_at".to_string(), next_ms);
                                    obj.insert("last_run_at".to_string(), last_ms);
                                    obj.insert("created_at".to_string(), json!(rec.created_at_ms));
                                }
                                return Ok(dto);
                            }
                        }
                    }
                    self.pool.with_reader(|conn| {
                        conn.query_row(
                            "SELECT id, name, schedule, timezone, target_chat_id, prompt, model, enabled, next_run_at, last_run_at, created_at, execution_mode, script_program, script_args_json, script_cwd, inline_script, interpreter, workflow_json FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2",
                            params![id, scope_key],
                            |r| {
                                let mode: Option<String> = r.get(11)?;
                                let args_raw: Option<String> = r.get(13)?;
                                let script_args: Option<Vec<String>> = args_raw
                                    .as_deref()
                                    .and_then(|s| serde_json::from_str(s).ok());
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
                                    "execution_mode": mode.unwrap_or_else(|| "ai_prompt".to_string()),
                                    "script_program": r.get::<_, Option<String>>(12)?,
                                    "script_args": script_args,
                                    "script_cwd": r.get::<_, Option<String>>(14)?,
                                    "inline_script": r.get::<_, Option<String>>(15)?,
                                    "interpreter": r.get::<_, Option<String>>(16)?,
                                    "workflow_json": r.get::<_, Option<String>>(17)?,
                                }))
                            },
                        )
                        .optional()
                        .map_db()?
                        .ok_or_else(|| {
                            gpui_telegram_core::error::TelegramError::NotFound(format!(
                                "Cron job '{id}' not found"
                            ))
                        })
                    })
                    .map_err(|e| e.to_string())
                }
                "preview" => {
                    let id = args
                        .get("id")
                        .or_else(|| args.get("workflow_id"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    if let Some(ref svc) = wf_svc {
                        if let Some(rec) = svc.get_workflow(id).map_err(|e| e.to_string())? {
                            if workflow_matches_scope(&rec, scope_key) {
                                let count = args
                                    .get("count")
                                    .and_then(Value::as_u64)
                                    .map(|n| n as usize)
                                    .unwrap_or(5)
                                    .clamp(1, 50);
                                let runs = rec
                                    .schedule
                                    .as_ref()
                                    .map(|spec| svc.preview_schedule(spec, count))
                                    .transpose()
                                    .map_err(|e| e.to_string())?
                                    .unwrap_or_default();
                                let (sched_str, tz) =
                                    crate::routes::fabushi_workflows::schedule_expression_and_tz(
                                        rec.schedule.as_ref(),
                                    );
                                return Ok(json!({
                                    "id": id,
                                    "workflow_id": id,
                                    "schedule": sched_str,
                                    "timezone": tz,
                                    "runs": runs,
                                    "count": runs.len(),
                                }));
                            }
                        }
                    }
                    let (schedule, tz): (String, Option<String>) = self
                        .pool
                        .with_reader(|conn| {
                            conn.query_row(
                                "SELECT schedule, timezone FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2",
                                params![id, scope_key],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()
                            .map_db()?
                            .ok_or_else(|| {
                                gpui_telegram_core::error::TelegramError::NotFound(format!(
                                    "Cron job '{id}' not found"
                                ))
                            })
                        })
                        .map_err(|e| e.to_string())?;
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
                "history" | "runs" => {
                    let id = args
                        .get("id")
                        .or_else(|| args.get("workflow_id"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    let limit = args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(20)
                        .clamp(1, 200);
                    if let Some(ref svc) = wf_svc {
                        if let Some(rec) = svc.get_workflow(id).map_err(|e| e.to_string())? {
                            if workflow_matches_scope(&rec, scope_key) {
                                let runs = svc
                                    .list_runs(Some(id), limit)
                                    .map_err(|e| e.to_string())?;
                                let history: Vec<Value> = runs
                                    .iter()
                                    .map(crate::routes::fabushi_workflows::workflow_run_state_to_history_dto)
                                    .collect();
                                return Ok(json!({
                                    "id": id,
                                    "workflow_id": id,
                                    "history": history,
                                    "runs": history,
                                    "total": history.len(),
                                }));
                            }
                        }
                    }
                    self.pool.with_reader(|conn| {
                        let exists: bool = conn
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2)",
                                params![id, scope_key],
                                |r| r.get(0),
                            )
                            .map_db()?;
                        if !exists {
                            return Err(gpui_telegram_core::error::TelegramError::NotFound(
                                format!("Cron job '{id}' not found"),
                            ));
                        }
                        let mut stmt = conn
                            .prepare(
                                "SELECT id, job_id, run_at, status, output_preview, error, duration_ms FROM hermes_cron_history WHERE job_id = ?1 AND scope_key = ?2 ORDER BY run_at DESC LIMIT ?3",
                            )
                            .map_db()?;
                        let mut rows = stmt.query(params![id, scope_key, limit as i64]).map_db()?;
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
                        Ok(json!({ "id": id, "history": history, "total": history.len() }))
                    })
                    .map_err(|e| e.to_string())
                }
                "run_now" => {
                    let id = args
                        .get("id")
                        .or_else(|| args.get("workflow_id"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    let dry_run = args
                        .get("dry_run")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let inputs = args.get("inputs").cloned().unwrap_or(Value::Null);

                    if let Some(ref svc) = wf_svc {
                        if let Some(rec) = svc.get_workflow(id).map_err(|e| e.to_string())? {
                            if !workflow_matches_scope(&rec, scope_key) {
                                return Err(format!(
                                    "Forbidden: workflow '{id}' does not belong to scope '{scope_key}'"
                                ));
                            }
                            let report = svc
                                .run_workflow_now(id, dry_run, inputs)
                                .await
                                .map_err(|e| e.to_string())?;
                            let summary =
                                crate::routes::fabushi_workflows::summarize_run_report(&report);
                            return Ok(json!({
                                "id": report.run_id,
                                "run_id": report.run_id,
                                "job_id": id,
                                "workflow_id": report.workflow_id,
                                "runtime": report.runtime,
                                "run_at": report.started_at_ms,
                                "status": report.status.as_str(),
                                "dry_run": report.dry_run,
                                "llm_tokens_used": report.llm_tokens_used,
                                "output_preview": summary,
                                "response_text": summary,
                                "output": summary,
                                "traces": report.traces,
                                "step_outputs": report.step_outputs,
                                "pending_takeover": report.pending_takeover,
                                "pending_approval_reason": report.pending_approval_reason,
                                "next_run_at_ms": report.next_run_at_ms,
                                "error": report.error,
                                "duration_ms": report.duration_ms,
                            }));
                        }
                    }

                    // Fail-closed: NEVER insert a fake 'completed' row with "Triggered cron job"!
                    let exists: bool = self
                        .pool
                        .with_reader(|conn| {
                            conn.query_row(
                                "SELECT EXISTS(SELECT 1 FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2)",
                                params![id, scope_key],
                                |r| r.get(0),
                            )
                            .map_db()
                        })
                        .map_err(|e| e.to_string())?;
                    if !exists {
                        return Err(format!("Cron job '{id}' not found"));
                    }
                    Err(format!(
                        "Cron job '{id}' cannot execute inside ServerDatabase without an attached FabushiWorkflowService or runtime executor (fail-closed: fake stub disabled). Register pure-script/browser workflows in FabushiWorkflowService or invoke via HermesEngine::run_cron_job_now."
                    ))
                }
                "pause" | "resume" => {
                    let id = args
                        .get("id")
                        .or_else(|| args.get("workflow_id"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    if let Some(ref svc) = wf_svc {
                        if let Some(rec) = svc.get_workflow(id).map_err(|e| e.to_string())? {
                            if !workflow_matches_scope(&rec, scope_key) {
                                return Err(format!(
                                    "Forbidden: workflow '{id}' does not belong to scope '{scope_key}'"
                                ));
                            }
                            let updated = if action == "resume" {
                                svc.resume_workflow(id)
                            } else {
                                svc.pause_workflow(id)
                            }
                            .map_err(|e| e.to_string())?;
                            return Ok(json!({
                                "id": updated.workflow_id,
                                "workflow_id": updated.workflow_id,
                                "enabled": updated.enabled,
                                "runtime": fabushi_harness::FABUSHI_INTERNAL_RUNTIME,
                            }));
                        }
                    }
                    let enabled = if action == "resume" { 1i64 } else { 0i64 };
                    self.pool
                        .with_conn(|conn| {
                            let n = conn
                                .execute(
                                    "UPDATE hermes_cron_jobs SET enabled = ?1 WHERE id = ?2 AND scope_key = ?3",
                                    params![enabled, id, scope_key],
                                )
                                .map_db()?;
                            if n == 0 {
                                return Err(gpui_telegram_core::error::TelegramError::NotFound(
                                    format!("Cron job '{id}' not found"),
                                ));
                            }
                            Ok(json!({ "id": id, "enabled": enabled != 0 }))
                        })
                        .map_err(|e| e.to_string())
                }
                "update" => {
                    let id = args
                        .get("id")
                        .or_else(|| args.get("workflow_id"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    if let Some(ref svc) = wf_svc {
                        if let Some(rec) = svc.get_workflow(id).map_err(|e| e.to_string())? {
                            if !workflow_matches_scope(&rec, scope_key) {
                                return Err(format!(
                                    "Forbidden: workflow '{id}' does not belong to scope '{scope_key}'"
                                ));
                            }
                            let patch =
                                crate::routes::fabushi_workflows::build_update_input_from_json(args)
                                    .map_err(|e| e.to_string())?;
                            let updated = svc
                                .update_workflow(id, patch)
                                .map_err(|e| e.to_string())?;
                            let mut dto =
                                crate::routes::fabushi_workflows::workflow_record_to_cron_dto(
                                    svc, &updated,
                                );
                            if let Some(obj) = dto.as_object_mut() {
                                let next_ms = obj.get("next_run_ms").cloned().unwrap_or(Value::Null);
                                obj.insert("next_run_at".to_string(), next_ms);
                            }
                            return Ok(dto);
                        }
                    }
                    Err(format!("Workflow/cron job '{id}' not found"))
                }
                "delete" => {
                    let id = args
                        .get("id")
                        .or_else(|| args.get("workflow_id"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    let mut wf_deleted = false;
                    if let Some(ref svc) = wf_svc {
                        if let Some(rec) = svc.get_workflow(id).map_err(|e| e.to_string())? {
                            if !workflow_matches_scope(&rec, scope_key) {
                                return Err(format!(
                                    "Forbidden: workflow '{id}' does not belong to scope '{scope_key}'"
                                ));
                            }
                            wf_deleted = svc.delete_workflow(id).map_err(|e| e.to_string())?;
                        }
                    }
                    let db_deleted = self
                        .pool
                        .with_transaction(|tx| {
                            tx.execute(
                                "DELETE FROM hermes_cron_history WHERE job_id = ?1 AND scope_key = ?2",
                                params![id, scope_key],
                            )
                            .map_db()?;
                            tx.execute(
                                "DELETE FROM hermes_cron_jobs WHERE id = ?1 AND scope_key = ?2",
                                params![id, scope_key],
                            )
                            .map_db()
                        })
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "id": id, "deleted": wf_deleted || db_deleted > 0 }))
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

fn extract_owner_user_from_scope(scope_key: &str) -> Option<String> {
    if let Some(pos) = scope_key.find(":user_") {
        let rest = &scope_key[pos + 6..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return Some(digits);
        }
    }
    if let Some(rest) = scope_key.strip_prefix("user_") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return Some(digits);
        }
    }
    None
}

fn workflow_matches_scope(rec: &fabushi_harness::WorkflowRecord, scope_key: &str) -> bool {
    if scope_key == "host" || scope_key.trim().is_empty() {
        return true;
    }
    let caller_uid = extract_owner_user_from_scope(scope_key);
    if let (Some(caller), Some(rec_uid)) = (&caller_uid, &rec.owner_user_id) {
        if caller != rec_uid {
            return false;
        }
    }
    if rec.owner_bot_id.as_deref() == Some(scope_key) {
        return true;
    }
    if let Some(base) = scope_key.split(':').next() {
        if rec.owner_bot_id.as_deref() == Some(base) {
            return true;
        }
    }
    if let Some(uid) = caller_uid {
        if rec.owner_user_id.as_deref() == Some(uid.as_str()) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Arc;

    struct TestAgenticAiDriver;

    #[async_trait]
    impl fabushi_harness::WorkflowAiDriver for TestAgenticAiDriver {
        async fn run_ai_step(
            &self,
            prompt: &str,
            _model: Option<&str>,
            _max_tokens: Option<u32>,
        ) -> std::result::Result<fabushi_harness::AiStepOutcome, String> {
            Ok(fabushi_harness::AiStepOutcome {
                output: json!({ "response_text": format!("AI_OK:{prompt}") }),
                tokens_used: 37,
            })
        }

        async fn run_ai_step_with_request(
            &self,
            req: &fabushi_harness::AiStepRequest,
        ) -> std::result::Result<fabushi_harness::AiStepOutcome, String> {
            if req.dry_run {
                return Ok(fabushi_harness::AiStepOutcome {
                    output: json!({
                        "dry_run": true,
                        "response_text": format!("AI_DRY_OK:{}", req.prompt),
                    }),
                    tokens_used: 0,
                });
            }
            Ok(fabushi_harness::AiStepOutcome {
                output: json!({
                    "response_text": format!(
                        "AI_LIVE_OK:{}:user={:?}:chat={:?}",
                        req.prompt, req.owner_user_id, req.target_chat_id
                    )
                }),
                tokens_used: 42,
            })
        }

        async fn propose_self_heal_patch(
            &self,
            _workflow: &fabushi_harness::DurableWorkflow,
            _failed_node: &fabushi_harness::FlowNode,
            _error_summary: &str,
        ) -> std::result::Result<fabushi_harness::SelfHealPatchProposal, String> {
            Err("not used in test".to_string())
        }
    }

    struct TestAgenticComputerBackend;

    #[async_trait]
    impl fabushi_harness::WorkflowComputerBackend for TestAgenticComputerBackend {
        async fn run_computer_script(
            &self,
            req: &fabushi_harness::ComputerRunRequest,
        ) -> std::result::Result<fabushi_harness::ComputerRunOutcome, String> {
            Ok(fabushi_harness::ComputerRunOutcome::completed(
                json!({
                    "summary": format!(
                        "COMPUTER_0_TOKEN_OK:app={}:steps={}:dry={}",
                        req.app.name,
                        req.app.steps.len(),
                        req.dry_run
                    )
                }),
                vec![json!({ "step": 0, "ok": true })],
                None,
            ))
        }
    }

    #[tokio::test]
    async fn agentic_store_cron_op_run_now_fails_closed_without_fake_stub() {
        let db = ServerDatabase::open_in_memory().expect("in-memory ServerDatabase");
        let created = db
            .cron_op(
                "user_42_core",
                &json!({
                    "action": "create",
                    "name": "Isolated Prompt Job",
                    "schedule": "0 9 1 * *",
                    "timezone": "Asia/Shanghai",
                    "prompt": "Check filing",
                    "execution_mode": "ai_prompt"
                }),
            )
            .await
            .expect("create cron job");
        let job_id = created["id"].as_str().expect("job id").to_string();

        // Must fail-closed when no FabushiWorkflowService/executor is attached.
        let run_res = db
            .cron_op("user_42_core", &json!({ "action": "run_now", "id": job_id }))
            .await;
        assert!(
            run_res.is_err(),
            "expected fail-closed error without fake stub, got: {run_res:?}"
        );
        let err_msg = run_res.unwrap_err();
        assert!(
            err_msg.contains("fail-closed"),
            "unexpected error message: {err_msg}"
        );

        // Confirm zero fake 'completed' history rows were inserted.
        let history = db
            .cron_op("user_42_core", &json!({ "action": "history", "id": job_id }))
            .await
            .expect("history query");
        assert_eq!(history["history"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn agentic_store_cron_op_routes_zero_token_script_through_workflow_service() {
        let td = tempfile::Builder::new()
            .prefix("agentic_wf_cron_")
            .tempdir()
            .expect("tempdir");
        let state_db = Arc::new(
            fabushi_harness::FabushiStateDb::open(&td.path().join("fabushi_state.db"))
                .expect("state db"),
        );
        let wf_svc = Arc::new(fabushi_harness::FabushiWorkflowService::new(
            state_db,
            td.path().join("workflows"),
        ));

        let db = ServerDatabase::open_in_memory().expect("in-memory ServerDatabase");
        db.set_workflow_service(Arc::clone(&wf_svc));

        let created = db
            .cron_op(
                "user_77_core:chat_900",
                &json!({
                    "action": "create",
                    "name": "Monthly Tax Script",
                    "schedule": "0 9 1 * *",
                    "timezone": "Asia/Shanghai",
                    "execution_mode": "zero_token_script",
                    "interpreter": "sh",
                    "inline_script": "echo AGENTIC_STORE_REAL_EXEC_OK"
                }),
            )
            .await
            .expect("create workflow-backed cron job");
        let wf_id = created["id"].as_str().expect("id").to_string();
        assert_eq!(created["execution_mode"], "zero_token_script");
        assert_eq!(created["runtime"], fabushi_harness::FABUSHI_INTERNAL_RUNTIME);

        let listed = db
            .cron_op("user_77_core:chat_900", &json!({ "action": "list" }))
            .await
            .expect("list");
        assert!(
            listed["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|j| j["id"] == wf_id)
        );

        let ran = db
            .cron_op(
                "user_77_core:chat_900",
                &json!({ "action": "run_now", "id": wf_id }),
            )
            .await
            .expect("run_now real script");
        assert_eq!(ran["status"], "completed");
        assert_eq!(ran["llm_tokens_used"], 0);
        assert_eq!(ran["runtime"], fabushi_harness::FABUSHI_INTERNAL_RUNTIME);
        assert!(
            ran["output_preview"]
                .as_str()
                .unwrap_or("")
                .contains("AGENTIC_STORE_REAL_EXEC_OK")
        );

        let hist = db
            .cron_op(
                "user_77_core:chat_900",
                &json!({ "action": "history", "id": wf_id }),
            )
            .await
            .expect("history");
        assert_eq!(hist["total"], 1);
    }

    #[tokio::test]
    async fn agentic_store_cron_op_supports_computer_script_ai_prompt_delay_secs_and_tenant_isolation() {
        let td = tempfile::Builder::new()
            .prefix("agentic_wf_v234_")
            .tempdir()
            .expect("tempdir");
        let state_db = Arc::new(
            fabushi_harness::FabushiStateDb::open(&td.path().join("fabushi_state.db"))
                .expect("state db"),
        );
        let wf_svc = Arc::new(fabushi_harness::FabushiWorkflowService::new(
            state_db,
            td.path().join("workflows"),
        ));
        wf_svc.set_ai_driver(Arc::new(TestAgenticAiDriver));
        wf_svc.set_computer_backend(Arc::new(TestAgenticComputerBackend));

        let db = ServerDatabase::open_in_memory().expect("in-memory ServerDatabase");
        db.set_workflow_service(Arc::clone(&wf_svc));

        // 1. Create & run 0-token computer_script with delay_secs -> OnceAt schedule
        let comp = db
            .cron_op(
                "user_77_core:chat_900",
                &json!({
                    "action": "create",
                    "name": "Zero Token Excel Export",
                    "execution_mode": "computer_script",
                    "target_app": "Numbers",
                    "target_chat_id": 900,
                    "deliver_to_chat": true,
                    "delay_secs": 120,
                    "computer_steps": [
                        { "kind": "launch_app", "app_name": "Numbers" },
                        { "kind": "hotkey", "keys": ["cmd", "s"] }
                    ]
                }),
            )
            .await
            .expect("create computer_script cron job");
        let comp_id = comp["id"].as_str().expect("comp id").to_string();
        assert_eq!(comp["execution_mode"], "zero_token_workflow");
        assert_eq!(comp["has_computer_script"], true);
        assert_eq!(comp["target_chat_id"], 900);
        assert_eq!(comp["deliver_to_chat"], true);
        assert_eq!(comp["schedule_spec"]["kind"], "once_at");

        let comp_run = db
            .cron_op(
                "user_77_core:chat_900",
                &json!({ "action": "run_now", "id": comp_id }),
            )
            .await
            .expect("run computer_script");
        assert_eq!(comp_run["status"], "completed");
        assert_eq!(comp_run["llm_tokens_used"], 0);
        assert!(
            comp_run["output_preview"]
                .as_str()
                .unwrap_or("")
                .contains("COMPUTER_0_TOKEN_OK")
        );

        // 2. Create & run ai_prompt routed into FabushiWorkflowService via live WorkflowAiDriver
        let ai_job = db
            .cron_op(
                "user_77_core:chat_900",
                &json!({
                    "action": "create",
                    "name": "Morning AI Summary",
                    "prompt": "Summarize today's tasks",
                    "target_chat_id": 900,
                    "delay_secs": 45
                }),
            )
            .await
            .expect("create ai_prompt workflow");
        let ai_id = ai_job["id"].as_str().expect("ai id").to_string();
        assert_eq!(ai_job["execution_mode"], "ai_prompt");
        assert_eq!(ai_job["has_ai_step"], true);
        assert_eq!(ai_job["prompt"], "Summarize today's tasks");
        assert_eq!(ai_job["schedule_spec"]["kind"], "once_at");

        let ai_run = db
            .cron_op(
                "user_77_core:chat_900",
                &json!({ "action": "run_now", "id": ai_id }),
            )
            .await
            .expect("run ai_prompt");
        assert_eq!(ai_run["status"], "completed");
        assert_eq!(ai_run["llm_tokens_used"], 42);
        let preview = ai_run["output_preview"].as_str().unwrap_or("");
        assert!(
            preview.contains("AI_LIVE_OK:Summarize today's tasks")
                && preview.contains("Some(\"77\")")
                && preview.contains("Some(900)"),
            "expected live AI driver metadata in preview, got: {preview}"
        );

        // 3. Cross-tenant isolation: user_88 MUST NOT see, run, update, pause, or delete user_77's workflows
        let other_list = db
            .cron_op("user_88_core:chat_901", &json!({ "action": "list" }))
            .await
            .expect("list other user");
        assert_eq!(other_list["total"], 0);

        assert!(
            db.cron_op(
                "user_88_core:chat_901",
                &json!({ "action": "run_now", "id": comp_id }),
            )
            .await
            .is_err()
        );
        assert!(
            db.cron_op(
                "user_88_core:chat_901",
                &json!({ "action": "update", "id": comp_id, "name": "Hijacked" }),
            )
            .await
            .is_err()
        );
        assert!(
            db.cron_op(
                "user_88_core:chat_901",
                &json!({ "action": "delete", "id": ai_id }),
            )
            .await
            .is_err()
        );
    }
}

