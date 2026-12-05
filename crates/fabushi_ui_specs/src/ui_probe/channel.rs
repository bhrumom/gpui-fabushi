//! Pure-Rust channel conversation & recovery probe evaluator (zero GPUI dependency).

use openbot_contracts::avatar::AvatarHue;
use openbot_contracts::channels::{ChannelIcon, ChannelIconName, ChannelMember};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::avatar::clusters::{ChannelAvatarLayout, resolve_channel_cluster_sized};

use super::{LiveFusionSnapshot, UiProbeError};

pub const ICON_CATALOG_COUNT: usize = 20;
pub const MEMBER_DRAG_REORDER_SUPPORTED: bool = false;
pub const CHANNEL_ACTIVITY_OVERLAP_PX: f32 = -8.0;
pub const DEFAULT_CHANNEL_ICON_AVATAR_HUE: AvatarHue = AvatarHue::Blue;
pub const STOPPED_TASK_RECOVERY_ACTION_LABELS: [&str; 3] = ["Continue", "Reassign", "Cancel"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelRoutingEvent {
    pub action: String,
    pub agent_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedRoutingRow {
    pub action: String,
    pub agent_ids: Vec<String>,
}

pub fn resolve_channel_icon(name: &str, hue: Option<u16>) -> Option<(ChannelIconName, AvatarHue)> {
    let icon_name = ChannelIconName::parse(&name.trim().to_ascii_lowercase())?;
    let resolved_hue = hue
        .and_then(AvatarHue::from_degrees)
        .unwrap_or(DEFAULT_CHANNEL_ICON_AVATAR_HUE);
    Some((icon_name, resolved_hue))
}

pub fn channel_icon_from_resolved(name: ChannelIconName, hue: AvatarHue) -> ChannelIcon {
    ChannelIcon {
        name: name.as_str().to_string(),
        hue: hue.degrees(),
    }
}

pub fn merge_consecutive_routing_events(events: &[ChannelRoutingEvent]) -> Vec<MergedRoutingRow> {
    let mut merged: Vec<MergedRoutingRow> = Vec::new();
    for event in events {
        if let Some(last) = merged.last_mut()
            && last.action == event.action
        {
            if !last.agent_ids.iter().any(|id| id == &event.agent_id) {
                last.agent_ids.push(event.agent_id.clone());
            }
            continue;
        }
        merged.push(MergedRoutingRow {
            action: event.action.clone(),
            agent_ids: vec![event.agent_id.clone()],
        });
    }
    merged
}

pub fn reassign_candidates(members: &[String], owner_agent_id: &str) -> Vec<String> {
    members
        .iter()
        .filter(|id| id.as_str() != owner_agent_id)
        .cloned()
        .collect()
}

pub fn eval_channel_conversation_recovery(
    params: &Value,
    live_fusion: Option<&LiveFusionSnapshot>,
) -> Result<Value, UiProbeError> {
    let channel_id = params
        .get("channel_id")
        .and_then(Value::as_str)
        .unwrap_or("chan-probe");
    let explicit_members_count = params
        .get("members_count")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let live_members = live_fusion
        .and_then(|lf| lf.channel_members_by_id.get(channel_id))
        .cloned();
    let members: Vec<String> = match live_members {
        Some(m) if !m.is_empty() => m,
        _ => {
            let cnt = explicit_members_count.unwrap_or(0);
            (1..=cnt).map(|idx| format!("m{idx}")).collect()
        }
    };

    let lead_agent_id = params
        .get("lead_agent_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| members.first().cloned());

    let simulate_broken_image = params
        .get("simulate_broken_image")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let archived = params
        .get("archived")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let resolved_pair = params
        .get("icon")
        .and_then(Value::as_object)
        .and_then(|obj| {
            let name = obj.get("name").and_then(Value::as_str)?;
            let hue = obj.get("hue").and_then(Value::as_u64).map(|h| h as u16);
            resolve_channel_icon(name, hue)
        });
    let resolved_icon_json = resolved_pair.map(|(name, hue)| {
        json!({
            "name": name.as_str(),
            "hue": hue.degrees(),
        })
    });
    let icon = resolved_pair.map(|(name, hue)| channel_icon_from_resolved(name, hue));
    let image_url = params
        .get("image_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| simulate_broken_image.then(|| "file:///broken-channel-image.webp".to_string()));
    let channel_members: Vec<ChannelMember> = members
        .iter()
        .map(|id| ChannelMember {
            agent_id: id.clone(),
        })
        .collect();

    let header_eval = resolve_channel_cluster_sized(
        &channel_members,
        ChannelAvatarLayout::Row,
        icon.as_ref(),
        image_url.as_deref(),
        simulate_broken_image,
        32.0,
    );
    let cluster_eval = resolve_channel_cluster_sized(
        &channel_members,
        ChannelAvatarLayout::Cluster,
        icon.as_ref(),
        image_url.as_deref(),
        simulate_broken_image,
        40.0,
    );
    let header_row_faces = if header_eval.shown_faces > 0 {
        header_eval.shown_faces
    } else {
        members.len().min(3)
    };

    let mut routing_events = Vec::new();
    if let Some(arr) = params.get("routing_events").and_then(Value::as_array) {
        for item in arr {
            let action = item
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let agent_id = item
                .get("agent_id")
                .or_else(|| item.get("agentId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !action.is_empty() && !agent_id.is_empty() {
                routing_events.push(ChannelRoutingEvent { action, agent_id });
            }
        }
    }
    let merged_routing_rows = merge_consecutive_routing_events(&routing_events);

    let working_ids: Vec<String> = params
        .get("working_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let leaving_ids: Vec<String> = params
        .get("leaving_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let awaiting_replies_shown = !archived && (!working_ids.is_empty() || !leaving_ids.is_empty());

    let stopped_tasks_arr = params
        .get("stopped_tasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let first_stopped_owner = stopped_tasks_arr.first().and_then(|t| {
        t.get("owner_agent_id")
            .or_else(|| t.get("ownerAgentId"))
            .and_then(Value::as_str)
    });
    let candidates = match first_stopped_owner {
        Some(owner) => reassign_candidates(&members, owner),
        None => members.clone(),
    };

    Ok(json!({
        "channel_ui": {
            "channel_id": channel_id,
            "icon_catalog_count": ICON_CATALOG_COUNT,
            "lead_crown_agent_id": lead_agent_id,
            "resolved_icon": resolved_icon_json,
            "image_fallback_active": simulate_broken_image,
            "header_row_faces": header_row_faces,
            "cluster_faces": cluster_eval.shown_faces,
            "cluster_plus_pill": cluster_eval.plus_pill,
            "merged_routing_rows": merged_routing_rows,
            "activity_indicator": {
                "overlap_px": CHANNEL_ACTIVITY_OVERLAP_PX as i32,
                "active_faces": working_ids.len(),
                "leaving_faces": leaving_ids.len(),
            },
            "awaiting_replies_shown": awaiting_replies_shown,
            "stopped_tasks_banner": {
                "shown": !stopped_tasks_arr.is_empty(),
                "actions": STOPPED_TASK_RECOVERY_ACTION_LABELS,
                "reassign_candidates": candidates,
            },
            "member_drag_reorder_supported": MEMBER_DRAG_REORDER_SUPPORTED,
            "read_only": archived,
            "reactions_enabled": false,
            "pins_enabled": false,
        }
    }))
}
