use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::connectors::channel_delivery::ChannelOutboundMessage;

pub const TIMELINE_EVENT_WAKE_CUE: &str = "[event]";
pub const CHANNEL_INBOUND_WAKE_CUE: &str = "[inbound]";
pub const CHANNEL_DELIVERY_FAILED_WAKE_CUE: &str = "[channel-delivery-failed]";

pub fn format_channel_address_value(address: &Value) -> Option<String> {
    if let Some(raw) = address.as_str() {
        let trimmed = raw.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    let platform = address.get("platform")?.as_str()?.trim();
    let chat = address.get("chat")?.as_str()?.trim();
    if platform.is_empty() || chat.is_empty() {
        return None;
    }
    Some(format!("{platform}:{chat}"))
}

fn channel_platform_display_name(address: &Value) -> String {
    let platform = if let Some(raw) = address.as_str() {
        channel_platform(raw).unwrap_or_default()
    } else {
        address
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    channel_platform_name(platform).to_string()
}




fn channel_platform(address_token: &str) -> Option<&str> {
    let trimmed = address_token.trim();
    let separator = trimmed.find(':')?;
    if separator == 0 {
        return None;
    }
    let platform = trimmed[..separator].trim();
    let chat = trimmed[separator + 1..].trim();
    if platform.is_empty() || chat.is_empty() {
        return None;
    }
    Some(platform)
}

fn channel_platform_name(platform: &str) -> &str {
    match platform {
        "slack" => "Slack",
        "discord" => "Discord",
        other => other,
    }
}




pub fn describe_timeline_event(event: &Value) -> String {
    let kind = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "name-changed" => format!(
            "Renamed to {}",
            event.get("to").and_then(Value::as_str).unwrap_or_default()
        ),
        "channel-connected" => format!(
            "Connected to {}",
            event
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
        "channel-disconnected" => format!(
            "Disconnected from {}",
            event
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
        "automation-changed" => {
            let action = match event
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default()
            {
                "created" => "Created",
                "updated" => "Updated",
                "enabled" => "Enabled",
                "disabled" => "Disabled",
                "deleted" => "Deleted",
                _ => "Changed",
            };
            format!(
                "{} automation \"{}\"",
                action,
                event
                    .get("automationName")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            )
        }
        _ => "Updated this conversation".to_string(),
    }
}


pub fn distinct_channel_addresses<I, S>(addresses: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for address in addresses {
        let address = address.into();
        if seen.insert(address.clone()) {
            out.push(address);
        }
    }
    out
}

#[derive(Debug, Default)]
pub struct BackgroundWakes<T> {
    pub pending_inbound: HashMap<String, Vec<T>>,
    pub reviving_inbound_agent_ids: HashSet<String>,
    pub pending_channel_failures: HashMap<String, Vec<T>>,
    pub reviving_channel_failure_agent_ids: HashSet<String>,
    pub pending_event_wakes: HashMap<String, Vec<T>>,
    pub reviving_event_agent_ids: HashSet<String>,
    pub dm_preempted_wake_agent_ids: HashSet<String>,
}

impl<T> BackgroundWakes<T> {
    pub fn enqueue(map: &mut HashMap<String, Vec<T>>, agent_id: impl Into<String>, item: T) {
        map.entry(agent_id.into()).or_default().push(item);
    }



    pub fn take_pending(map: &mut HashMap<String, Vec<T>>, agent_id: &str) -> Vec<T> {
        map.remove(agent_id).unwrap_or_default()
    }
}
