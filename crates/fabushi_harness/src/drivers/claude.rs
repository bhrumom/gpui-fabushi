//! Claude Code CLI (`claude --output-format stream-json`) driver.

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

pub struct ClaudeDriver;

#[async_trait]
impl CodingDriver for ClaudeDriver {
    fn kind(&self) -> CodingDriverKind {
        CodingDriverKind::ClaudeCode
    }

    async fn run_turn(
        &self,
        req: &DriverTurnRequest,
        ctx: &mut DriverContext,
    ) -> Result<DriverTurnOutput, String> {
        req.validate()?;
        ctx.timeouts.validate()?;
        let program = resolve_driver_program(
            CodingDriverKind::ClaudeCode,
            req.executable_override.as_deref(),
        )?;
        let mut cmd = build_driver_command(&program, &req.cwd);
        cmd.args([
            "-p",
            &req.prompt,
            "--output-format",
            "stream-json",
            "--verbose",
        ]);
        match req.permission_mode {
            DriverPermissionMode::Ask => {
                cmd.args(["--permission-mode", "default"]);
            }
            DriverPermissionMode::AutoEdit => {
                cmd.args(["--permission-mode", "acceptEdits"]);
            }
            DriverPermissionMode::FullAccess => {
                cmd.arg("--dangerously-skip-permissions");
            }
        }
        if let Some(ref sid) = req.provider_session_id {
            if !sid.trim().is_empty() {
                cmd.args(["--resume", sid.trim()]);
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

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Claude CLI `{}`: {e}", program.display()))?;
        drop(child.stdin.take());
        let stdout = child.stdout.take().ok_or("Claude CLI stdout unavailable")?;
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
                out.error = Some("Claude CLI turn timed out".to_string());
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
                            out.error = Some(format!("Claude CLI stream read error: {e}"));
                            return Ok(out);
                        }
                        Err(_) => {
                            terminate_child_gracefully(&mut child).await;
                            out.error = Some("Claude CLI turn idle timeout".to_string());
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
                        provider = "claude_code",
                        phase = "driver_ndjson_parse",
                        skipped_non_json,
                        snippet = %crate::engine::p0::bounded_diag_snippet(trimmed, 120),
                        "Skipped non-JSON line from Claude CLI stdout"
                    );
                }
                continue;
            };
            handle_claude_event(&val, &req.turn_id, ctx, &mut out);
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
                    "Claude CLI exited with status {:?}",
                    status.and_then(|s| s.code())
                )
            } else {
                format!("Claude CLI failed: {tail}")
            });
        }
        Ok(out)
    }
}

fn handle_claude_event(
    val: &Value,
    turn_id: &str,
    ctx: &DriverContext,
    out: &mut DriverTurnOutput,
) {
    if let Some(sid) = val.get("session_id").and_then(Value::as_str) {
        if !sid.trim().is_empty() {
            out.provider_session_id = Some(sid.trim().to_string());
        }
    }
    match val.get("type").and_then(Value::as_str).unwrap_or("") {
        "assistant" => {
            if let Some(blocks) = val.pointer("/message/content").and_then(Value::as_array) {
                for blk in blocks {
                    match blk.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(text) = blk.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    out.final_text.push_str(text);
                                    ctx.emit_event(DriverEvent::TextDelta {
                                        turn_id: turn_id.to_string(),
                                        delta: text.to_string(),
                                    });
                                }
                            }
                        }
                        "thinking" => {
                            if let Some(t) = blk.get("thinking").and_then(Value::as_str) {
                                if !t.is_empty() {
                                    ctx.emit_event(DriverEvent::ThinkingDelta {
                                        turn_id: turn_id.to_string(),
                                        delta: t.to_string(),
                                    });
                                }
                            }
                        }
                        "tool_use" => {
                            let name = blk.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let call_id = blk.get("id").and_then(Value::as_str).unwrap_or("");
                            ctx.emit_event(DriverEvent::ToolStep {
                                turn_id: turn_id.to_string(),
                                call_id: call_id.to_string(),
                                tool_name: name.to_string(),
                                title: format!("Running {name}"),
                                status: "running".to_string(),
                                output_preview: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
        "result" => {
            if let Some(res_text) = val.get("result").and_then(Value::as_str) {
                if out.final_text.is_empty() && !res_text.is_empty() {
                    out.final_text = res_text.to_string();
                }
            }
            if val.get("is_error").and_then(Value::as_bool) == Some(true) {
                out.error = val
                    .get("result")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| Some("Claude CLI returned error result".to_string()));
            }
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
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cost_usd: val.get("total_cost_usd").and_then(Value::as_f64),
                });
            }
        }
        _ => {}
    }
}
