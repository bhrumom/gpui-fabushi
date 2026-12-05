//! OpenAI Codex CLI (`codex exec --json`) driver.

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::BufReader;

use super::process::{
    CodingDriver, MAX_NDJSON_LINE_BYTES, POST_EOF_EXIT_TIMEOUT, build_driver_command,
    read_ndjson_line_bounded, resolve_driver_program, spawn_bounded_stderr_drain,
    terminate_child_gracefully, wait_child_exit_bounded,
};
use super::types::{
    CodingDriverKind, DriverContext, DriverEvent, DriverPermissionMode, DriverTokenUsage,
    DriverTurnOutput, DriverTurnRequest,
};

pub struct CodexDriver;

#[async_trait]
impl CodingDriver for CodexDriver {
    fn kind(&self) -> CodingDriverKind {
        CodingDriverKind::Codex
    }

    async fn run_turn(
        &self,
        req: &DriverTurnRequest,
        ctx: &mut DriverContext,
    ) -> Result<DriverTurnOutput, String> {
        req.validate()?;
        ctx.timeouts.validate()?;
        let program =
            resolve_driver_program(CodingDriverKind::Codex, req.executable_override.as_deref())?;
        let mut cmd = build_driver_command(&program, &req.cwd);
        cmd.arg("exec");
        if let Some(ref sid) = req.provider_session_id {
            if !sid.trim().is_empty() {
                cmd.args(["resume", sid.trim()]);
            }
        }
        cmd.arg("--json");
        match req.permission_mode {
            DriverPermissionMode::Ask => {}
            DriverPermissionMode::AutoEdit => {
                cmd.arg("--full-auto");
            }
            DriverPermissionMode::FullAccess => {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            }
        }
        if let Some(ref model) = req.model {
            if !model.trim().is_empty() {
                cmd.args(["--model", model.trim()]);
            }
        }
        if !req.extra_args.is_empty() {
            cmd.args(&req.extra_args);
        }
        cmd.arg(&req.prompt);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Codex CLI `{}`: {e}", program.display()))?;
        drop(child.stdin.take());
        let stdout = child.stdout.take().ok_or("Codex CLI stdout unavailable")?;
        let stderr_task = child.stderr.take().map(spawn_bounded_stderr_drain);

        ctx.emit_event(DriverEvent::TurnStarted {
            turn_id: req.turn_id.clone(),
            provider_session_id: req.provider_session_id.clone(),
            workspace_path: req.workspace_path_for_event.clone(),
            worktree_path: req.worktree_path_for_event.clone(),
            git_branch: req.git_branch_for_event.clone(),
            turn_idx: req.turn_idx,
        });

        let mut reader = BufReader::new(stdout);
        let mut out = DriverTurnOutput {
            provider_session_id: req.provider_session_id.clone(),
            ..Default::default()
        };
        let deadline = tokio::time::Instant::now() + ctx.timeouts.turn_total;
        let mut skipped_non_json: u64 = 0;

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                terminate_child_gracefully(&mut child).await;
                out.error = Some("Codex CLI turn timed out".to_string());
                return Ok(out);
            }
            let wait_for = remaining.min(ctx.timeouts.turn_idle);
            let line_opt = tokio::select! {
                _ = ctx.wait_cancelled() => {
                    terminate_child_gracefully(&mut child).await;
                    out.cancelled = true;
                    out.error = Some("Turn cancelled".to_string());
                    return Ok(out);
                }
                res = tokio::time::timeout(wait_for, read_ndjson_line_bounded(&mut reader, MAX_NDJSON_LINE_BYTES)) => {
                    match res {
                        Ok(Ok(line)) => line,
                        Ok(Err(e)) => {
                            terminate_child_gracefully(&mut child).await;
                            out.error = Some(format!("Codex CLI stream read error: {e}"));
                            return Ok(out);
                        }
                        Err(_) => {
                            terminate_child_gracefully(&mut child).await;
                            out.error = Some("Codex CLI turn idle timeout".to_string());
                            return Ok(out);
                        }
                    }
                }
            };
            let Some(line) = line_opt else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                skipped_non_json += 1;
                if skipped_non_json <= 3 {
                    tracing::debug!(
                        turn_id = %req.turn_id,
                        provider = "codex",
                        phase = "driver_ndjson_parse",
                        skipped_non_json,
                        snippet = %crate::engine::p0::bounded_diag_snippet(trimmed, 120),
                        "Skipped non-JSON line from Codex CLI stdout"
                    );
                }
                continue;
            };
            handle_codex_event(&val, &req.turn_id, ctx, &mut out);
        }

        let status = wait_child_exit_bounded(&mut child, POST_EOF_EXIT_TIMEOUT).await;
        let stderr_lines = match stderr_task {
            Some(h) => h.await.unwrap_or_default(),
            None => Vec::new(),
        };
        if out.error.is_none() && status.is_some_and(|s| s.success()) {
            out.ok = true;
        } else if out.error.is_none() {
            let tail = stderr_lines.join(" | ");
            out.error = Some(if tail.is_empty() {
                format!(
                    "Codex CLI exited with status {:?}",
                    status.and_then(|s| s.code())
                )
            } else {
                format!("Codex CLI failed: {tail}")
            });
        }
        Ok(out)
    }
}

fn handle_codex_event(val: &Value, turn_id: &str, ctx: &DriverContext, out: &mut DriverTurnOutput) {
    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    if let Some(tid) = val.get("thread_id").and_then(Value::as_str) {
        if !tid.trim().is_empty() {
            out.provider_session_id = Some(tid.trim().to_string());
        }
    }
    match ev_type {
        "item.completed" | "item.updated" => {
            if let Some(item) = val.get("item") {
                match item.get("type").and_then(Value::as_str).unwrap_or("") {
                    "agent_message" => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if ev_type == "item.completed" && !text.is_empty() {
                                if !out.final_text.is_empty() {
                                    out.final_text.push('\n');
                                }
                                out.final_text.push_str(text);
                                ctx.emit_event(DriverEvent::TextDelta {
                                    turn_id: turn_id.to_string(),
                                    delta: text.to_string(),
                                });
                            }
                        }
                    }
                    "reasoning" => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                ctx.emit_event(DriverEvent::ThinkingDelta {
                                    turn_id: turn_id.to_string(),
                                    delta: text.to_string(),
                                });
                            }
                        }
                    }
                    "command_execution" | "mcp_tool_call" | "file_change" => {
                        let call_id = item.get("id").and_then(Value::as_str).unwrap_or("");
                        let cmd_text = item
                            .get("command")
                            .or_else(|| item.get("tool"))
                            .and_then(Value::as_str)
                            .unwrap_or("tool");
                        let status = if ev_type == "item.completed" {
                            "completed"
                        } else {
                            "running"
                        };
                        ctx.emit_event(DriverEvent::ToolStep {
                            turn_id: turn_id.to_string(),
                            call_id: call_id.to_string(),
                            tool_name: cmd_text.to_string(),
                            title: cmd_text.to_string(),
                            status: status.to_string(),
                            output_preview: item
                                .get("aggregated_output")
                                .and_then(Value::as_str)
                                .map(|s| crate::atomic_io::truncate_utf8_bytes(s, 300).to_string()),
                        });
                    }
                    _ => {}
                }
            }
        }
        "turn.completed" => {
            if let Some(usage) = val.get("usage") {
                out.token_usage = Some(DriverTokenUsage {
                    input_tokens: usage
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    output_tokens: usage
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cached_tokens: usage
                        .get("cached_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cost_usd: None,
                });
            }
        }
        "turn.failed" | "error" => {
            let msg = val
                .pointer("/error/message")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Codex CLI turn failed");
            out.error = Some(msg.to_string());
        }
        _ => {}
    }
}
