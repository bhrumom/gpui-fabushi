//! WindowSessionControllerLinkInfo: Chat/user deep link parser and routing descriptors
//! Upstream: Telegram/SourceFiles/window/window_session_controller_link_info.h
//! Subsystem: window | Feature ID: TCG-N02 | Disposition: gpui_ui_1to1

use gpui::*;
use serde::{Deserialize, Serialize};

/// Link resolution intent matching upstream Window::ResolveType
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolveType {
    Default,
    BotApp,
    BotStart,
    AddToGroup,
    AddToChannel,
    HashtagSearch,
    ShareGame,
    Mention,
    Boost,
    ChannelDirect,
    Profile,
}

impl Default for ResolveType {
    fn default() -> Self {
        Self::Default
    }
}

/// Comment or thread reply target extracted from a deep link
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepliesByLinkInfo {
    None,
    Comment(i64),
    Thread(i64),
}

impl Default for RepliesByLinkInfo {
    fn default() -> Self {
        Self::None
    }
}

/// Information record for links resolving to peers, chats, bots, or channel posts
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerByLinkInfo {
    pub username_or_id: Option<String>,
    pub channel_id: Option<u64>,
    pub phone: Option<String>,
    pub chat_link_slug: Option<String>,
    pub contact_token: Option<String>,
    pub message_id: Option<i64>,
    pub story_id: Option<i32>,
    pub video_timestamp: Option<i64>,
    pub text: Option<String>,
    pub replies_info: RepliesByLinkInfo,
    pub resolve_type: ResolveType,
    pub referral: Option<String>,
    pub start_token: Option<String>,
    pub start_auto_submit: bool,
    pub join_channel: bool,
    pub bot_app_name: Option<String>,
    pub voicechat_hash: Option<String>,
    pub history_in_new_window: bool,
}

impl PeerByLinkInfo {
    pub fn new() -> Self {
        Self {
            username_or_id: None,
            channel_id: None,
            phone: None,
            chat_link_slug: None,
            contact_token: None,
            message_id: None,
            story_id: None,
            video_timestamp: None,
            text: None,
            replies_info: RepliesByLinkInfo::None,
            resolve_type: ResolveType::Default,
            referral: None,
            start_token: None,
            start_auto_submit: false,
            join_channel: false,
            bot_app_name: None,
            voicechat_hash: None,
            history_in_new_window: false,
        }
    }

    pub fn for_username(username: impl Into<String>) -> Self {
        let mut info = Self::new();
        info.username_or_id = Some(username.into());
        info.resolve_type = ResolveType::Profile;
        info
    }

    pub fn for_chat_slug(slug: impl Into<String>) -> Self {
        let mut info = Self::new();
        info.chat_link_slug = Some(slug.into());
        info
    }

    pub fn for_channel_post(channel_id: u64, message_id: i64) -> Self {
        let mut info = Self::new();
        info.channel_id = Some(channel_id);
        info.message_id = Some(message_id);
        info.resolve_type = ResolveType::ChannelDirect;
        info
    }

    pub fn with_start_token(mut self, token: impl Into<String>) -> Self {
        self.start_token = Some(token.into());
        self.resolve_type = ResolveType::BotStart;
        self
    }

    pub fn with_bot_app(mut self, app_name: impl Into<String>) -> Self {
        self.bot_app_name = Some(app_name.into());
        self.resolve_type = ResolveType::BotApp;
        self
    }

    pub fn with_voicechat(mut self, hash: impl Into<String>) -> Self {
        self.voicechat_hash = Some(hash.into());
        self
    }
}

impl Default for PeerByLinkInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// Categorized deep link descriptor
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkInfoType {
    Peer(PeerByLinkInfo),
    Url(String),
    Internal(String),
    Unknown,
}

/// Controller parsing, validating, and routing Telegram deep links
#[derive(Debug, Clone)]
pub struct WindowSessionControllerLinkInfo {
    pub active_link: Option<LinkInfoType>,
    pub history: Vec<LinkInfoType>,
}

impl WindowSessionControllerLinkInfo {
    pub fn new() -> Self {
        Self {
            active_link: None,
            history: Vec::new(),
        }
    }

    /// Parses deep link URLs like `tg://resolve?domain=username&start=token`, `tg://join?invite=code`, or self-hosted `https://connect.ombhrum.com/...`
    pub fn parse_deep_link(url: &str) -> LinkInfoType {
        let trimmed = url.trim();

        // 1. tg://resolve?domain=...
        if let Some(rest) = trimmed.strip_prefix("tg://resolve?") {
            let mut info = PeerByLinkInfo::new();
            for part in rest.split('&') {
                if let Some((k, v)) = part.split_once('=') {
                    match k {
                        "domain" if !v.is_empty() => {
                            info.username_or_id = Some(v.to_string());
                            info.resolve_type = ResolveType::Profile;
                        }
                        "start" if !v.is_empty() => {
                            info.start_token = Some(v.to_string());
                            info.resolve_type = ResolveType::BotStart;
                        }
                        "appname" if !v.is_empty() => {
                            info.bot_app_name = Some(v.to_string());
                            info.resolve_type = ResolveType::BotApp;
                        }
                        "post" => {
                            info.message_id = v.parse::<i64>().ok();
                        }
                        "comment" => {
                            if let Ok(cid) = v.parse::<i64>() {
                                info.replies_info = RepliesByLinkInfo::Comment(cid);
                            }
                        }
                        "topic" => {
                            if let Ok(tid) = v.parse::<i64>() {
                                info.replies_info = RepliesByLinkInfo::Thread(tid);
                            }
                        }
                        "voicechat" if !v.is_empty() => {
                            info.voicechat_hash = Some(v.to_string());
                        }
                        _ => {}
                    }
                }
            }
            if info.username_or_id.is_some() {
                return LinkInfoType::Peer(info);
            }
        }

        // 1b. tg://chat?id=...
        if let Some(rest) = trimmed.strip_prefix("tg://chat?") {
            let mut info = PeerByLinkInfo::new();
            for part in rest.split('&') {
                if let Some((k, v)) = part.split_once('=') {
                    if k == "id" && !v.is_empty() {
                        info.username_or_id = Some(v.to_string());
                        if let Ok(cid) = v.parse::<u64>() {
                            info.channel_id = Some(cid);
                        }
                        info.resolve_type = ResolveType::Profile;
                    }
                }
            }
            if info.username_or_id.is_some() {
                return LinkInfoType::Peer(info);
            }
        }

        // 1c. tg://openmessage?chat_id=...&id=...
        if let Some(rest) = trimmed.strip_prefix("tg://openmessage?") {
            let mut info = PeerByLinkInfo::new();
            for part in rest.split('&') {
                if let Some((k, v)) = part.split_once('=') {
                    match k {
                        "chat_id" if !v.is_empty() => {
                            info.username_or_id = Some(v.to_string());
                            if let Ok(cid) = v.parse::<u64>() {
                                info.channel_id = Some(cid);
                            }
                        }
                        "id" if !v.is_empty() => {
                            info.message_id = v.parse::<i64>().ok();
                        }
                        _ => {}
                    }
                }
            }
            if info.username_or_id.is_some() {
                return LinkInfoType::Peer(info);
            }
        }

        // 2. tg://join?invite=...
        if let Some(rest) = trimmed.strip_prefix("tg://join?") {
            for part in rest.split('&') {
                if let Some((k, v)) = part.split_once('=') {
                    if k == "invite" && !v.is_empty() {
                        let mut info = PeerByLinkInfo::new();
                        info.chat_link_slug = Some(v.to_string());
                        info.join_channel = true;
                        return LinkInfoType::Peer(info);
                    }
                }
            }
        }

        // 3. Self-hosted links (e.g. https://connect.ombhrum.com/<username>, custom server /join/<code>,
        // /joinchat/<code>, /+<code>) and inbound legacy short-host links.
        if let Some(after_scheme) = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
        {
            if let Some((host_port, rest)) = after_scheme.split_once('/') {
                let host = host_port
                    .split(':')
                    .next()
                    .unwrap_or(host_port)
                    .to_ascii_lowercase();
                let (clean_path, query_opt) = match rest.split_once('?') {
                    Some((p, q)) => (p, Some(q)),
                    None => (rest, None),
                };
                let mut segments = clean_path.split('/').filter(|s| !s.is_empty());
                let is_known_short_host =
                    host == "connect.ombhrum.com" || host == "t.me" || host == "telegram.me";
                if let Some(first) = segments.next() {
                    if let Some(code) = first.strip_prefix('+').filter(|c| !c.is_empty()) {
                        let mut info = PeerByLinkInfo::new();
                        info.chat_link_slug = Some(code.to_string());
                        info.join_channel = true;
                        return LinkInfoType::Peer(info);
                    }
                    if first.eq_ignore_ascii_case("joinchat") || first.eq_ignore_ascii_case("join")
                    {
                        if let Some(code) = segments.next().filter(|c| !c.is_empty()) {
                            let mut info = PeerByLinkInfo::new();
                            info.chat_link_slug = Some(code.to_string());
                            info.join_channel = true;
                            return LinkInfoType::Peer(info);
                        }
                    }
                    if is_known_short_host {
                        if first == "u" {
                            if let Some(uid_or_uname) = segments.next() {
                                return LinkInfoType::Peer(PeerByLinkInfo::for_username(
                                    uid_or_uname,
                                ));
                            }
                        }
                        let mut info = PeerByLinkInfo::for_username(first);
                        if let Some(second) = segments.next() {
                            if let Ok(mid) = second.parse::<i64>() {
                                info.message_id = Some(mid);
                            }
                        }
                        if let Some(query) = query_opt {
                            for part in query.split('&') {
                                if let Some((k, v)) = part.split_once('=') {
                                    match k {
                                        "topic" | "thread" => {
                                            if let Ok(tid) = v.parse::<i64>() {
                                                info.replies_info = RepliesByLinkInfo::Thread(tid);
                                            }
                                        }
                                        "comment" => {
                                            if let Ok(cid) = v.parse::<i64>() {
                                                info.replies_info = RepliesByLinkInfo::Comment(cid);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        return LinkInfoType::Peer(info);
                    }
                }
            }
            return LinkInfoType::Url(trimmed.to_string());
        }

        if let Some(uname) = trimmed
            .strip_prefix('@')
            .filter(|u| !u.is_empty() && !u.contains(' '))
        {
            return LinkInfoType::Peer(PeerByLinkInfo::for_username(uname));
        }

        LinkInfoType::Unknown
    }

    pub fn open_link(&mut self, url: &str) -> LinkInfoType {
        let parsed = Self::parse_deep_link(url);
        self.active_link = Some(parsed.clone());
        self.history.push(parsed.clone());
        parsed
    }

    pub fn open_peer_info(&mut self, info: PeerByLinkInfo) {
        let link = LinkInfoType::Peer(info);
        self.active_link = Some(link.clone());
        self.history.push(link);
    }

    pub fn current_link(&self) -> Option<&LinkInfoType> {
        self.active_link.as_ref()
    }

    pub fn clear(&mut self) {
        self.active_link = None;
        self.history.clear();
    }
}

impl Default for WindowSessionControllerLinkInfo {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for WindowSessionControllerLinkInfo {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let status = match &self.active_link {
            Some(LinkInfoType::Peer(p)) => {
                format!("Resolved Peer: {:?}", p.username_or_id)
            }
            Some(LinkInfoType::Url(u)) => format!("External URL: {}", u),
            Some(LinkInfoType::Internal(i)) => format!("Internal Route: {}", i),
            Some(LinkInfoType::Unknown) => "Unknown Link".to_string(),
            None => "No Active Link".to_string(),
        };

        div()
            .flex()
            .flex_col()
            .p(px(8.0))
            .bg(rgb(0x17212B))
            .rounded(px(6.0))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_sm()
                    .text_color(rgb(0xFFFFFF))
                    .child("Deep Link Resolver"),
            )
            .child(div().text_xs().text_color(rgb(0x82868A)).child(format!(
                "Status: {}, History: {}",
                status,
                self.history.len()
            )))
    }
}
