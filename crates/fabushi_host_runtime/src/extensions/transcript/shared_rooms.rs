use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::agents::agent_profile::SandAgentProfile;
use crate::extensions::session::production::ProductionSessionWorkers;
use crate::extensions::transcript::inline_image_materialization::{
    InlineImage, materialize_inline_images,
};
use crate::extensions::transcript::transcript_entry_ids::{
    TranscriptEntryIdKind, next_entry_id,
};
use crate::groups::group_store::{
    GROUP_CONFIG_VERSION, RemoteGroupMember, SandGroupConfig, read_sand_group_config,
    write_sand_group_config,
};
use crate::groups::remote_room_store::{
    REMOTE_ROOM_CONFIG_VERSION, RemoteRoomMember, SandRemoteRoomConfig,
    read_sand_remote_room_config, write_sand_remote_room_config,
};


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomEntryKind {
    Message,
    SendMessage,
    Other,
}


pub fn normalize_group_message(text: &str, max_chars: usize) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "(pass)" {
        return None;
    }
    Some(trimmed.chars().take(max_chars).collect())
}

pub fn can_post_to_group(member_ids: &[String], from_agent_id: &str) -> bool {
    member_ids.iter().any(|id| id == from_agent_id)
}

/// Production owner for the frozen Grok shared-room/session boundary.
///
/// CrossUserSharing is deliberately not allowed to open Session databases
/// directly. It asks this Transcript-owned service to materialize room agents,
/// append room-local transcript state, and restamp entries after relay
/// settlement. This keeps Session/Transcript ownership in the Host and avoids a
/// second sharing runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAgentGroupPost {
    pub group_name: String,
    pub member_ids: Vec<String>,
}

pub struct SharedRooms {
    sessions: Arc<ProductionSessionWorkers>,
}

impl SharedRooms {
    pub fn new(sessions: Arc<ProductionSessionWorkers>) -> Self {
        Self { sessions }
    }

    pub fn sessions(&self) -> Arc<ProductionSessionWorkers> {
        Arc::clone(&self.sessions)
    }


    pub fn post_local_agent_message_with_session(
        &self,
        from_agent_id: &str,
        from_session_key: Option<&str>,
        group_id: &str,
        text: &str,
        timestamp_ms: f64,
    ) -> Result<LocalAgentGroupPost, String> {
        let group_dir = self.sessions.agents_root().join(group_id);
        let config = read_sand_group_config(&group_dir)
            .ok_or_else(|| format!("{group_id} is not a group chat."))?;
        if !can_post_to_group(&config.member_ids, from_agent_id) {
            return Err("You can only post to a group you're a member of.".into());
        }
        let group = self
            .sessions
            .summarize_agent_by_id(group_id, None)?
            .ok_or_else(|| format!("No group found with id {group_id}."))?;
        let sender = self
            .sessions
            .summarize_agent_by_id(from_agent_id, None)?
            .ok_or_else(|| format!("No agent found with id {from_agent_id}."))?;
        let source_entries = self.sessions.read_agent_transcript_entries(from_agent_id)?;
        let outbound_id = next_entry_id(&source_entries, TranscriptEntryIdKind::AssistantMessage);
        let mut outbound_entry = json!({
            "kind": "message",
            "id": outbound_id,
            "role": "assistant",
            "content": text,
            "isStreaming": false,
            "timestampMs": timestamp_ms,
            "toAgent": {"id": group_id, "name": group.name, "kind": "group"},
        });
        let sender_session_key = match from_session_key {
            Some(session_key) => Some(session_key.to_string()),
            None => self
                .sessions
                .read_session_work_admission(from_agent_id)?
                .map(|record| record.session_key),
        };
        if let Some(session_key) = sender_session_key.as_deref() {
            outbound_entry["sessionKey"] = Value::String(session_key.trim().to_string());
            self.sessions.append_agent_transcript_entries_if_session_admitted(
                from_agent_id,
                session_key,
                &[outbound_entry],
            )?;
        } else {
            self.sessions
                .append_agent_transcript_entries(from_agent_id, &[outbound_entry])?;
        }

        let room_entries = self.sessions.read_agent_transcript_entries(group_id)?;
        let room_entry_id = next_entry_id(&room_entries, TranscriptEntryIdKind::SendMessage);
        self.append_room_owned_entry(group_id, json!({
            "kind": "send-message",
            "id": room_entry_id,
            "message": {"type": "text", "content": text},
            "timestampMs": timestamp_ms,
            "author": {"id": from_agent_id, "name": sender.name},
        }))?;
        let _ = self.sessions.mark_agent_activity(group_id, timestamp_ms)?;
        Ok(LocalAgentGroupPost {
            group_name: group.name,
            member_ids: config.member_ids,
        })
    }

    pub fn get_shared_room_id_for_agent(&self, agent_id: &str) -> Option<String> {
        let dir = self.sessions.agents_root().join(agent_id);
        read_sand_group_config(&dir)
            .and_then(|config| config.shared_room_id)
            .or_else(|| read_sand_remote_room_config(&dir).map(|config| config.room_id))
    }

    pub fn list_bound_room_agents(&self, room_id: &str) -> Result<Vec<String>, String> {
        let mut bound = Vec::new();
        for agent_id in self.sessions.list_agent_record_ids()? {
            if self.get_shared_room_id_for_agent(&agent_id).as_deref() == Some(room_id) {
                bound.push(agent_id);
            }
        }
        Ok(bound)
    }

    pub fn resolve_canonical_room_agent(&self, room_id: &str) -> Result<Option<String>, String> {
        let bound = self.list_bound_room_agents(room_id)?;
        if bound.len() <= 1 {
            return Ok(bound.into_iter().next());
        }

        // Frozen Grok chooses the room agent with the most transcript content.
        // Do not auto-delete non-canonical duplicates here: deletion is a
        // lifecycle operation and remains owned by Transcript/agent lifecycle.
        let mut measured = Vec::with_capacity(bound.len());
        for agent_id in bound {
            let count = self
                .sessions
                .read_agent_transcript_entries(&agent_id)
                .map(|entries| entries.len())
                .unwrap_or_default();
            measured.push((agent_id, count));
        }
        measured.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| left.0.cmp(&right.0))
        });
        Ok(measured.into_iter().next().map(|(agent_id, _)| agent_id))
    }








    fn filter_local_member_ids(&self, requested: &[String]) -> Vec<String> {
        requested
            .iter()
            .filter_map(|id| {
                let id = id.trim();
                if id.is_empty() {
                    return None;
                }
                let summary = self.sessions.summarize_agent_by_id(id, None).ok().flatten()?;
                (!summary.is_group).then(|| summary.id)
            })
            .collect()
    }

    fn append_room_owned_entry(
        &self,
        agent_id: &str,
        mut entry: Value,
    ) -> Result<(), String> {
        let session_key = self
            .sessions
            .read_session_work_admission(agent_id)?
            .map(|record| record.session_key)
            .filter(|value| !value.trim().is_empty());
        if let Some(session_key) = session_key {
            entry["sessionKey"] = Value::String(session_key.clone());
            self.sessions.append_agent_transcript_entries_if_session_admitted(
                agent_id,
                &session_key,
                &[entry],
            )?;
        } else {
            self.sessions
                .append_agent_transcript_entries(agent_id, &[entry])?;
        }
        Ok(())
    }

    fn append_room_owned_entry_locked(
        &self,
        agent_id: &str,
        mut entry: Value,
    ) -> Result<(), String> {
        let session_key = self
            .sessions
            .read_session_work_admission_locked(agent_id)?
            .map(|record| record.session_key)
            .filter(|value| !value.trim().is_empty());
        if let Some(session_key) = session_key.as_deref() {
            entry["sessionKey"] = Value::String(session_key.to_string());
        }
        self.sessions.append_agent_transcript_entries_locked(
            agent_id,
            session_key.as_deref(),
            &[entry],
        )?;
        Ok(())
    }
}

fn merge_remote_member_avatars(
    previous: Option<&[RemoteGroupMember]>,
    next: &[RemoteGroupMember],
) -> Option<Vec<RemoteGroupMember>> {
    if next.is_empty() {
        return None;
    }
    let previous = previous.unwrap_or_default();
    Some(
        next.iter()
            .map(|member| {
                if member.avatar_data_url.is_some() {
                    return member.clone();
                }
                let mut merged = member.clone();
                merged.avatar_data_url = previous
                    .iter()
                    .find(|candidate| {
                        candidate.owner_auth_id == member.owner_auth_id
                            && candidate.agent_id == member.agent_id
                    })
                    .and_then(|candidate| candidate.avatar_data_url.clone());
                merged
            })
            .collect(),
    )
}

fn percent_encode_component(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}
