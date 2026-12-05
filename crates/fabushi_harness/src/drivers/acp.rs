//! Agent Client Protocol (ACP) stdio JSON-RPC 2.0 coding driver.

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::BufReader;

use super::process::{
    CodingDriver, MAX_NDJSON_LINE_BYTES, build_driver_command, read_ndjson_line_bounded,
    resolve_driver_program, spawn_bounded_stderr_drain, terminate_child_gracefully,
    write_json_line,
};
use super::types::{
    CodingDriverKind, DriverApprovalDecision, DriverContext, DriverEvent, DriverTurnOutput,
    DriverTurnRequest,
};

pub struct AcpDriver {
    kind: CodingDriverKind,
}

impl AcpDriver {
    pub fn new(kind: CodingDriverKind) -> Self {
        Self { kind }
    }

    fn default_acp_args(&self) -> &'static [&'static str] {
        match self.kind {
            CodingDriverKind::OpenCode => &["acp"],
            CodingDriverKind::CursorCli => &["acp"],
            CodingDriverKind::Antigravity => &["acp"],
            CodingDriverKind::AcpCustom => &[],
            _ => &[],
        }
    }
}

#[async_trait]
impl CodingDriver for AcpDriver {
    fn kind(&self) -> CodingDriverKind {
        self.kind
    }

    async fn run_turn(
        &self,
        req: &DriverTurnRequest,
        ctx: &mut DriverContext,
    ) -> Result<DriverTurnOutput, String> {
        let program = resolve_driver_program(self.kind, req.executable_override.as_deref())?;
        let mut cmd = build_driver_command(&program, &req.cwd);
        if req.extra_args.is_empty() {
            cmd.args(self.default_acp_args());
        } else {
            cmd.args(&req.extra_args);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn ACP CLI `{}`: {e}", program.display()))?;
        let mut stdin = child.stdin.take().ok_or("ACP stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("ACP stdout unavailable")?;
        let stderr_task = child.stderr.take().map(spawn_bounded_stderr_drain);
        let mut reader = BufReader::new(stdout);

        // 1. ACP `initialize` handshake.
        write_json_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                    "clientInfo": { "name": "Fabushi", "version": env!("CARGO_PKG_VERSION") }
                }
            }),
        )
        .await?;
        let _init_resp = wait_rpc_response(&mut reader, 1, ctx.timeouts.rpc_handshake).await?;

        // 2. Create or resume ACP session.
        let session_id = if let Some(existing) = req
            .provider_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            existing.to_string()
        } else {
            write_json_line(
                &mut stdin,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "session/new",
                    "params": { "cwd": req.cwd.display().to_string(), "mcpServers": [] }
                }),
            )
            .await?;
            let new_resp = wait_rpc_response(&mut reader, 2, ctx.timeouts.rpc_handshake).await?;
            new_resp
                .pointer("/result/sessionId")
                .and_then(Value::as_str)
                .unwrap_or("acp_session_1")
                .to_string()
        };

        ctx.emit_event(DriverEvent::TurnStarted {
            turn_id: req.turn_id.clone(),
            provider_session_id: Some(session_id.clone()),
            workspace_path: req.workspace_path_for_event.clone(),
            worktree_path: req.worktree_path_for_event.clone(),
            git_branch: req.git_branch_for_event.clone(),
            turn_idx: req.turn_idx,
        });

        // 3. Dispatch `session/prompt`.
        let prompt_id = 3u64;
        write_json_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": prompt_id,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": req.prompt }]
                }
            }),
        )
        .await?;

        let mut out = DriverTurnOutput {
            provider_session_id: Some(session_id.clone()),
            ..Default::default()
        };
        let deadline = tokio::time::Instant::now() + ctx.timeouts.turn_total;

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                terminate_child_gracefully(&mut child).await;
                out.error = Some("ACP turn timed out".to_string());
                return Ok(out);
            }
            let wait_for = remaining.min(ctx.timeouts.turn_idle);
            let line_opt = tokio::select! {
                _ = ctx.wait_cancelled() => {
                    let _ = write_json_line(&mut stdin, &json!({
                        "jsonrpc": "2.0",
                        "method": "session/cancel",
                        "params": { "sessionId": session_id }
                    })).await;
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
                            out.error = Some(format!("ACP stream read error: {e}"));
                            return Ok(out);
                        }
                        Err(_) => {
                            terminate_child_gracefully(&mut child).await;
                            out.error = Some("ACP turn idle timeout".to_string());
                            return Ok(out);
                        }
                    }
                }
            };
            let Some(line) = line_opt else {
                break;
            };
            let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) == Some(prompt_id) {
                if let Some(err) = msg.get("error") {
                    out.error = Some(
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("ACP prompt failed")
                            .to_string(),
                    );
                } else {
                    out.ok = true;
                }
                break;
            }
            match msg.get("method").and_then(Value::as_str) {
                Some("session/update") => {
                    handle_acp_update(&msg, &req.turn_id, ctx, &mut out);
                }
                Some("session/request_permission") => {
                    let rpc_id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let title = msg
                        .pointer("/params/toolCall/title")
                        .and_then(Value::as_str)
                        .unwrap_or("Tool permission requested");
                    let kind = msg
                        .pointer("/params/toolCall/kind")
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let req_id = format!("acp_perm_{}", uuid::Uuid::new_v4().simple());
                    let decision = ctx
                        .request_approval(
                            req_id,
                            kind,
                            title,
                            title,
                            &format!("acp:{kind}:{title}"),
                        )
                        .await;
                    let outcome = match decision {
                        DriverApprovalDecision::AllowOnce => "allow_once",
                        DriverApprovalDecision::AllowSession => "allow_always",
                        DriverApprovalDecision::Deny => "reject_once",
                    };
                    let _ = write_json_line(
                        &mut stdin,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": rpc_id,
                            "result": { "outcome": { "outcome": "selected", "optionId": outcome } }
                        }),
                    )
                    .await;
                }
                _ => {}
            }
        }

        drop(stdin);
        terminate_child_gracefully(&mut child).await;
        if let Some(h) = stderr_task {
            let tail = h.await.unwrap_or_default();
            if !out.ok && out.error.is_none() && !tail.is_empty() {
                out.error = Some(format!("ACP CLI failed: {}", tail.join(" | ")));
            }
        }
        Ok(out)
    }
}

async fn wait_rpc_response<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_id: u64,
    timeout: std::time::Duration,
) -> Result<Value, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            return Err(format!("Timed out waiting for ACP RPC id={expected_id}"));
        }
        let line =
            tokio::time::timeout(rem, read_ndjson_line_bounded(reader, MAX_NDJSON_LINE_BYTES))
                .await
                .map_err(|_| format!("Timed out waiting for ACP RPC id={expected_id}"))?
                .map_err(|e| format!("ACP handshake read error: {e}"))?
                .ok_or_else(|| format!("ACP process closed before answering id={expected_id}"))?;
        let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
            if let Some(err) = val.get("error") {
                return Err(format!("ACP RPC error: {err}"));
            }
            return Ok(val);
        }
    }
}

fn handle_acp_update(msg: &Value, turn_id: &str, ctx: &DriverContext, out: &mut DriverTurnOutput) {
    let Some(update) = msg.pointer("/params/update") else {
        return;
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    match kind {
        "agent_message_chunk" => {
            if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                if !text.is_empty() {
                    out.final_text.push_str(text);
                    ctx.emit_event(DriverEvent::TextDelta {
                        turn_id: turn_id.to_string(),
                        delta: text.to_string(),
                    });
                }
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                if !text.is_empty() {
                    ctx.emit_event(DriverEvent::ThinkingDelta {
                        turn_id: turn_id.to_string(),
                        delta: text.to_string(),
                    });
                }
            }
        }
        "tool_call" | "tool_call_update" => {
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let title = update
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let status = update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("running");
            ctx.emit_event(DriverEvent::ToolStep {
                turn_id: turn_id.to_string(),
                call_id: call_id.to_string(),
                tool_name: title.to_string(),
                title: title.to_string(),
                status: status.to_string(),
                output_preview: None,
            });
        }
        _ => {}
    }
}
