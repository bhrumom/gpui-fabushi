//! Tiny pure constants and helper functions shared between `fabushi_server_db`
//! and `fabushi_server` without creating a circular dependency.

use fabushi_proto::message::MessageContent;

pub const DEFAULT_PUBLIC_BASE_URL: &str = "https://connect.ombhrum.com";
pub const ADMIN_RIGHTS_INVITE_USERS: u32 = 1 << 5;
pub const GITHUB_CONNECTOR_MCP_SERVER_URL: &str = "https://api.githubcopilot.com/mcp/";

pub fn parse_bot_id_str_u64(raw: &str) -> Option<u64> {
    raw.trim()
        .trim_start_matches("bot_")
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
}

/// Returns the authentic official API / MCP / CLI endpoint for each native OpenBot connector.
pub fn native_connector_real_endpoint(connector_id: &str) -> &'static str {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "slack" => "https://slack.com/api",
        "discord" => "https://discord.com/api/v10",
        "telegram" => DEFAULT_PUBLIC_BASE_URL,
        "whatsapp" => "https://graph.facebook.com/v21.0",
        "github" => GITHUB_CONNECTOR_MCP_SERVER_URL,
        "x" => "https://api.x.com/2",
        "onepassword" => "cli://op",
        "bitwarden" => "cli://bw",
        "protonpass" => "cli://pass-cli",
        _ => "https://api.github.com",
    }
}

pub fn extract_message_content_text(content: &MessageContent) -> String {
    match content {
        MessageContent::Text { text, .. } => text.clone(),
        MessageContent::Photo { caption, .. } => {
            caption.clone().unwrap_or_else(|| "[Photo]".to_string())
        }
        MessageContent::Video { caption, .. } => {
            caption.clone().unwrap_or_else(|| "[Video]".to_string())
        }
        MessageContent::Audio { title, caption, .. } => {
            let label = title.clone().unwrap_or_else(|| "[Audio]".to_string());
            match caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(cap) => format!("[Audio: {label}]\n{cap}"),
                None => label,
            }
        }
        MessageContent::Document {
            file_name, caption, ..
        } => match caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(cap) => format!("[File: {file_name}]\n{cap}"),
            None => format!("[File: {file_name}]"),
        },
        MessageContent::Voice(v) => match v
            .transcript
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(t) => format!("[Voice message ({}s)]\n{t}", v.duration_seconds.max(1)),
            None => "[Voice message]".to_string(),
        },
        MessageContent::VideoNote(_) => "[Video message]".to_string(),
        MessageContent::Media(m) => m.caption.clone().unwrap_or_else(|| "[Media]".to_string()),
        MessageContent::Poll(p) => format!("[Poll: {}]", p.question),
        MessageContent::Todo(t) => format!("[Todo: {}]", t.title),
        MessageContent::Invoice(i) => format!("[Invoice: {}]", i.title),
        MessageContent::GenerativeCard(g) => {
            let mut parts: Vec<String> = Vec::new();
            let title_t = g.title.trim();
            if !title_t.is_empty() {
                parts.push(title_t.to_string());
            }
            if let Some(sub) = g
                .subtitle
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(sub.to_string());
            }
            for comp in &g.components {
                if let fabushi_proto::cards::GenerativeComponent::Text { text, .. } = comp {
                    let t = text.trim();
                    if !t.is_empty() {
                        parts.push(t.to_string());
                    }
                }
            }
            if parts.len() <= 1 {
                format!("[Card: {}]", g.title)
            } else {
                parts.join("\n")
            }
        }
        MessageContent::Encrypted(_) => "[Encrypted message]".to_string(),
        MessageContent::Sticker(s) => match s.emoji.as_deref() {
            Some(e) if !e.is_empty() => format!("[Sticker {}]", e),
            _ => "[Sticker]".to_string(),
        },
        MessageContent::Animation(a) => a
            .caption
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| "[GIF]".to_string()),
        MessageContent::Contact(c) => match c.last_name.as_deref() {
            Some(last) if !last.trim().is_empty() => {
                format!("[Contact: {} {}]", c.first_name, last)
            }
            _ => format!("[Contact: {}]", c.first_name),
        },
        MessageContent::Location(l) => format!("[Location: {:.5}, {:.5}]", l.latitude, l.longitude),
        MessageContent::LiveLocation(l) => {
            format!("[Live Location: {:.5}, {:.5}]", l.latitude, l.longitude)
        }
        MessageContent::Venue(v) => format!("[Venue: {}]", v.title),
        MessageContent::WebPage(w) => w
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| w.url.clone()),
        MessageContent::Dice(d) => format!("{} ({})", d.emoji, d.value),
        MessageContent::Call(c) => {
            if c.is_video {
                "[Video call]".to_string()
            } else {
                "[Voice call]".to_string()
            }
        }
        MessageContent::ServiceAction(s) => {
            if !s.text.trim().is_empty() {
                s.text.clone()
            } else {
                format!("[Action: {}]", s.action)
            }
        }
        MessageContent::HtmlWidget(w) => w
            .fallback_text
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("[Widget: {}]", w.title)),
    }
}

/// Extracts bounded UTF-8 text snippets of code/markup assets (`html`, `js`, `mjs`, `css`, `svg`,
/// `json`) from a `.fapp` archive so official MiniApp/Game AI reviewers audit actual executable
/// content rather than manifest metadata alone.
pub fn extract_fapp_archive_code_artifacts(
    package_bytes: &[u8],
) -> Vec<fabushi_harness::moderation::ModerationArtifactField> {
    if package_bytes.is_empty() {
        return Vec::new();
    }
    let policy = fabushi_harness::apps::FappVerificationPolicy::default()
        .allow_self_signed_community(true)
        .allow_local_dev(true);
    let Ok(verified) = fabushi_harness::apps::inspect_and_verify_fapp(package_bytes, &policy)
    else {
        return Vec::new();
    };
    const MAX_FILES: usize = 6;
    const MAX_PER_FILE_CHARS: usize = 6_000;
    const MAX_TOTAL_CHARS: usize = 24_000;
    let mut out = Vec::new();
    let mut total_chars = 0usize;
    for (path, bytes) in &verified.files {
        if out.len() >= MAX_FILES || total_chars >= MAX_TOTAL_CHARS {
            break;
        }
        let lower = path.to_ascii_lowercase();
        let is_code_asset = lower.ends_with(".html")
            || lower.ends_with(".htm")
            || lower.ends_with(".js")
            || lower.ends_with(".mjs")
            || lower.ends_with(".css")
            || lower.ends_with(".svg")
            || (lower.ends_with(".json") && lower != "manifest.json" && lower != "integrity.json");
        if !is_code_asset {
            continue;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            continue;
        };
        let remaining = MAX_TOTAL_CHARS.saturating_sub(total_chars);
        let budget = MAX_PER_FILE_CHARS.min(remaining);
        if budget == 0 {
            break;
        }
        let snippet: String = text.chars().take(budget).collect();
        if snippet.trim().is_empty() {
            continue;
        }
        total_chars = total_chars.saturating_add(snippet.chars().count());
        out.push(fabushi_harness::moderation::ModerationArtifactField {
            name: path.clone(),
            content: snippet,
        });
    }
    out
}
