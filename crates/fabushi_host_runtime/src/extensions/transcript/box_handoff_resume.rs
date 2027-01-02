use serde_json::{Value, json};

use crate::extensions::session::agent_db_serde::AwaitingUserResponse;
use crate::extensions::session::production::ProductionSessionWorkers;
use crate::extensions::transcript::roster_emit::ProductionRosterEmit;

use super::box_request_entries::resolve_box_request_entry;

pub const BOX_HANDOFF_RESUME_PROMPT: &str =
    "[The user handed the box back to you. Please continue your task — start with the read-only Screenshot tool to see the current state of the box desktop.]";
pub const BOX_HANDOFF_DISMISSED_PROMPT: &str =
    "[The user dismissed your box help request without doing the step you asked for. Treat it as declined: do not assume the step happened, and do not immediately request the box again for the same step. Continue the task without it if you can — skip the step or find another way. If the task cannot proceed without it, send the user a brief message saying what is blocked, then stop and wait for their reply.]";
pub const BOX_HANDOFF_VIEWER_CLOSED_PROMPT: &str =
    "[The user closed the box desktop viewer without explicitly handing control back, so they may or may not have finished the step you asked for. Start with the read-only Screenshot tool to check the current state of the box desktop. If the step is clearly done, continue the task. If you can't tell, send the user a brief message asking whether they finished so you can keep going.]";

pub const MAX_RENDERED_MCP_ACCOUNT_LABEL_LENGTH: usize = 64;

fn format_mcp_account_label_for_prompt(raw_label: &str) -> String {
    let inert = raw_label
        .chars()
        .filter(|character| {
            let code = *character as u32;
            let hostile_ascii = matches!(
                *character,
                '"' | '\'' | '`' | '\\' | '[' | ']' | '{' | '}' | '(' | ')' | '<' | '>'
            );
            !(matches!(code, 0x00..=0x1f | 0x7f | 0x2028 | 0x2029) || hostile_ascii)
        })
        .collect::<String>();
    let collapsed = inert.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut rendered = String::new();
    let mut utf16_units = 0usize;
    for character in collapsed.chars() {
        let next = character.len_utf16();
        if utf16_units + next > MAX_RENDERED_MCP_ACCOUNT_LABEL_LENGTH {
            break;
        }
        rendered.push(character);
        utf16_units += next;
    }
    rendered
}





pub fn build_hidden_handoff_resume_send_args(
    agent_id: &str,
    session_key: &str,
    prompt: &str,
    nonce_kind: &str,
    now_ms: u64,
) -> Value {
    json!({
        "agentId": agent_id,
        "sessionKey": session_key,
        "prompt": prompt,
        "appendUserMessage": false,
        "awaitTurn": false,
        "directAddressedAcceptance": true,
        "requestSource": "handoff-resume",
        "hidden": true,
        "skipAckObligation": true,
        "clientNonce": format!("{nonce_kind}:{agent_id}:{now_ms}"),
    })
}

pub struct AwaitingStateSink<'a> {
    sessions: &'a ProductionSessionWorkers,
    roster: &'a ProductionRosterEmit,
}

impl<'a> AwaitingStateSink<'a> {
    pub fn new(
        sessions: &'a ProductionSessionWorkers,
        roster: &'a ProductionRosterEmit,
    ) -> Self {
        Self { sessions, roster }
    }

    fn agent_exists(&self, agent_id: &str) -> bool {
        self.sessions
            .summarize_agent_by_id(agent_id, None)
            .ok()
            .flatten()
            .is_some()
    }

    pub fn set(&self, agent_id: &str, state: &AwaitingUserResponse) -> bool {
        if !self.agent_exists(agent_id) {
            return false;
        }
        let Ok(applied) = self.sessions.set_agent_awaiting_user_response(agent_id, Some(state))
        else {
            return false;
        };
        if applied {
            let _ = self.roster.emit_agent_update(agent_id);
        }
        applied
    }

    pub fn clear(&self, agent_id: &str) -> bool {
        if !self.agent_exists(agent_id) {
            return false;
        }
        let Ok(applied) = self.sessions.set_agent_awaiting_user_response(agent_id, None) else {
            return false;
        };
        if applied {
            let _ = self.roster.emit_agent_update(agent_id);
        }
        applied
    }

    pub fn try_set_for_tab(
        &self,
        agent_id: &str,
        tab_id: &str,
        state: &AwaitingUserResponse,
    ) -> bool {
        if !self.agent_exists(agent_id) {
            return false;
        }
        let Ok(applied) = self.sessions.set_agent_awaiting_user_response_for_tab(
            agent_id,
            tab_id,
            Some(state),
            None,
        ) else {
            return false;
        };
        if applied {
            let _ = self.roster.emit_agent_update(agent_id);
        }
        applied
    }

    pub fn clear_for_tab(
        &self,
        agent_id: &str,
        tab_id: &str,
        if_since_before: Option<f64>,
    ) -> bool {
        if !self.agent_exists(agent_id) {
            return false;
        }
        let Ok(applied) = self.sessions.set_agent_awaiting_user_response_for_tab(
            agent_id,
            tab_id,
            None,
            if_since_before,
        ) else {
            return false;
        };
        if applied {
            let _ = self.roster.emit_agent_update(agent_id);
        }
        applied
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoxHandoffSettlement {
    pub awaiting_cleared: bool,
    pub resolved_entry: Option<Value>,
}

pub fn box_handoff_resume_prompt(trigger: &str) -> &'static str {
    match trigger {
        "dismissed" => BOX_HANDOFF_DISMISSED_PROMPT,
        "viewer-closed" => BOX_HANDOFF_VIEWER_CLOSED_PROMPT,
        _ => BOX_HANDOFF_RESUME_PROMPT,
    }
}



pub fn settle_box_handoff_state_with_sink(
    sessions: &ProductionSessionWorkers,
    roster: &ProductionRosterEmit,
    agent_id: &str,
    request_id: &str,
    resolution: &str,
) -> Result<BoxHandoffSettlement, String> {
    let awaiting_cleared = AwaitingStateSink::new(sessions, roster).clear(agent_id);
    let resolved_entry =
        resolve_box_request_entry(sessions, agent_id, request_id, resolution)?;
    Ok(BoxHandoffSettlement {
        awaiting_cleared,
        resolved_entry,
    })
}
