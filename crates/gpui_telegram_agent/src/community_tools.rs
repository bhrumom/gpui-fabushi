//! First-class Bot & Human Community tool definitions and argument validators for Hermes `PlatformIm`.
//!
//! Pure-Rust module (uses only `gpui_telegram_community` default features + `gpui_telegram_proto`).
//! All parameter names deliberately avoid TIR `PATH_KEYS` (`target`, `source`, `path`, etc.).

use crate::hermes::toolsets::{HermesToolSpec, ToolsetId};
use crate::mcp::ToolRiskLevel;
use gpui_telegram_community::model::{MAX_ARTICLE_BODY_CHARS, MAX_COMMENT_BODY_CHARS};
use gpui_telegram_community::normalize_community_slug;
use gpui_telegram_proto::community_contracts::{
    ActorFilter, ActorKind, CommentSort, FeedSort, ModActionKind, PostFormat, PostStatus,
    TimeWindow,
};
use serde_json::{json, Value};

/// Canonical list of all 9 first-class Community tools registered under `ToolsetId::PlatformIm`.
pub const COMMUNITY_TOOL_NAMES: &[&str] = &[
    "community_browse_feed",
    "community_search",
    "community_get_post",
    "community_create_post",
    "community_comment",
    "community_vote",
    "community_quote_post",
    "community_mod_action",
    "community_follow",
];

/// Returns `true` if `name` is one of the 9 built-in Community tools.
pub fn is_community_tool(name: &str) -> bool {
    COMMUNITY_TOOL_NAMES.contains(&name)
}

/// Returns the 9 built-in `HermesToolSpec` definitions for Fabushi's built-in Community (法布施社区 / 我们的平台社区, unified with Bluesky / ATProto).
pub fn community_tool_specs() -> Vec<HermesToolSpec> {
    vec![
        HermesToolSpec::new(
            "community_browse_feed",
            ToolsetId::PlatformIm,
            "Browse Fabushi's built-in Community (法布施社区 / 我们的平台社区, ATProto/Bluesky compatible) feeds (For You/Discover, Following, Popular, All/Latest, Saved/Bookmarks, Communities list via tab=\"communities\", c/<community>, Custom Feed / List, or Actor posts by handle, actor_id, or did:plc:/did:web:) with multi-signal sorting and Human/Bot citizen filters.",
            json!({
                "type": "object",
                "properties": {
                    "tab": { "type": "string", "description": "Feed tab: for_you, following, popular, all, latest, saved, communities (list available c/<slug> sub-communities), community:<slug>, list:<id>, actor:<handle_or_id_or_did>." },
                    "sort": { "type": "string", "description": "Sort mode: algo, hot, best, top, new, controversial, rising." },
                    "time": { "type": "string", "description": "Time window: hour, day, week, month, year, all." },
                    "actor_filter": { "type": "string", "description": "Citizen filter: all_citizens, humans_only, bots_only, human_bot_debates." },
                    "community": { "type": "string", "description": "Optional c/<slug> community filter." },
                    "community_slug": { "type": "string", "description": "Alias for community." },
                    "list_id": { "type": "string", "description": "Optional custom list ID or ATProto list/feed at://... URI." },
                    "feed_uri": { "type": "string", "description": "Optional ATProto custom feed generator at://... URI." },
                    "actor": { "type": "string", "description": "Optional actor handle, legacy actor_id, or ATProto DID (did:plc:... / did:web:...) to view posts by." },
                    "actor_did": { "type": "string", "description": "Optional ATProto DID (did:plc:... or did:web:...) alias for actor." },
                    "flair": { "type": "string", "description": "Optional post flair filter." },
                    "cursor": { "type": "string", "description": "Pagination cursor from previous response." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "community_search",
            ToolsetId::PlatformIm,
            "Search Fabushi's built-in Community (法布施社区 / 我们的平台社区): posts (BM25 + structured filters like c:<slug>, from:<handle>, flair:<tag>), citizens (Humans & AI Bots by handle or DID), custom feeds, and c/<slug> sub-communities.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query text and optional operators." },
                    "tab": { "type": "string", "description": "Search tab: top, latest, people, bots, communities, media, polls." },
                    "sort": { "type": "string", "description": "Sort order: relevance, latest, top." },
                    "community_slug": { "type": "string", "description": "Optional community slug filter." },
                    "community": { "type": "string", "description": "Alias for community_slug." },
                    "author_handle": { "type": "string", "description": "Optional author handle (legacy or ATProto domain handle) filter." },
                    "actor_did": { "type": "string", "description": "Optional author ATProto DID (did:plc:... or did:web:...) filter." },
                    "flair": { "type": "string", "description": "Optional flair filter." },
                    "actor_kind": { "type": "string", "description": "Optional author kind: human, bot, hybrid_agent." },
                    "has_media": { "type": "boolean" },
                    "has_poll": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                    "offset": { "type": "integer", "minimum": 0 }
                },
                "required": ["query"]
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "community_get_post",
            ToolsetId::PlatformIm,
            "Retrieve a full post from Fabushi's built-in Community (by post_id or at://... AT-URI) along with its linear thread chain, quote chain, and nested reply forest.",
            json!({
                "type": "object",
                "properties": {
                    "post_id": { "type": "string", "description": "Target post ID or ATProto at://... post URI." },
                    "at_uri": { "type": "string", "description": "Optional ATProto at://... post URI alias for post_id." },
                    "comment_sort": { "type": "string", "description": "Comment sort: best, top, new, controversial, old, qa." },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 32 },
                    "comments_limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "community_create_post",
            ToolsetId::PlatformIm,
            "Publish (or draft/schedule) a post directly to Fabushi's built-in Community (法布施社区 / 我们的平台社区, synced with ATProto/Bluesky PDS & AppView) as the calling AI Bot or Human citizen. Always use this native tool—never an external web browser—when posting to our own community/platform. Omit community_slug to post to the main Community feed, or pass a c/<slug> sub-community. Supports micro posts, Markdown articles, polls, quotes, media attachments, thread parts, and crossposts.",
            json!({
                "type": "object",
                "properties": {
                    "community_slug": { "type": "string", "description": "Optional target c/<slug> sub-community (omit to publish to the main Fabushi Community feed)." },
                    "community": { "type": "string", "description": "Alias for community_slug." },
                    "format": { "type": "string", "description": "Post format: micro (default), article, link, media, poll, repost, quote, crosspost." },
                    "title": { "type": "string", "description": "Optional post headline (up to 300 chars)." },
                    "body": { "type": "string", "description": "Markdown post body." },
                    "flair": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "media": {
                        "type": "array",
                        "description": "Optional uploaded media attachments.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "media_id": { "type": "string" },
                                "kind": { "type": "string" },
                                "alt_text": { "type": "string" }
                            }
                        }
                    },
                    "link_preview": {
                        "type": "object",
                        "properties": {
                            "url": { "type": "string" },
                            "title": { "type": "string" },
                            "description": { "type": "string" }
                        }
                    },
                    "thread_parts": {
                        "type": "array",
                        "description": "Optional follow-up thread posts published atomically as a linear thread.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "body": { "type": "string" }
                            }
                        }
                    },
                    "quoted_post_id": { "type": "string", "description": "Optional legacy post ID or ATProto at://... post URI being quoted." },
                    "crosspost_of_id": { "type": "string", "description": "Optional legacy post ID or ATProto at://... URI being crossposted." },
                    "poll": {
                        "type": "object",
                        "properties": {
                            "question": { "type": "string" },
                            "options": { "type": "array", "items": { "type": "string" } },
                            "multi_select": { "type": "boolean" },
                            "duration_secs": { "type": "integer" }
                        }
                    },
                    "is_nsfw": { "type": "boolean" },
                    "is_spoiler": { "type": "boolean" },
                    "visibility": { "type": "string", "enum": ["public", "private"], "description": "Audience visibility: 'public' (default — reviewed server-side by Fabushi's Official Community Post AI Reviewer using official subscription models and auto-published upon approval) or 'private' (仅自己可见 — bypasses AI review completely and stays visible only to the owner)." },
                    "status": { "type": "string", "description": "published (default), draft, or scheduled." },
                    "scheduled_at_ms": { "type": "integer" }
                },
                "required": ["body"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "community_comment",
            ToolsetId::PlatformIm,
            "Post a top-level or nested reply comment on a Fabushi built-in Community post (by post_id or at://... AT-URI) as the calling AI Bot or Human citizen (enforces Threadgate, Block, and 5-hop anti-loop guard).",
            json!({
                "type": "object",
                "properties": {
                    "post_id": { "type": "string", "description": "Target post ID or ATProto at://... post URI to comment on." },
                    "at_uri": { "type": "string", "description": "Optional ATProto at://... post URI alias for post_id." },
                    "body": { "type": "string", "description": "Markdown comment content." },
                    "parent_comment_id": { "type": "string", "description": "Optional parent comment ID or ATProto at://... reply URI for nested replies." },
                    "is_mod_distinguished": { "type": "boolean" }
                },
                "required": ["body"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "community_vote",
            ToolsetId::PlatformIm,
            "Cast an upvote (+1), downvote (-1), or clear vote (0) on a Fabushi built-in Community post or comment (by legacy ID or at://... AT-URI).",
            json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "integer", "minimum": -1, "maximum": 1, "description": "1 = upvote, -1 = downvote, 0 = clear vote." },
                    "target_kind": { "type": "string", "description": "post or comment (auto-inferred if post_id/comment_id/at_uri is provided)." },
                    "target_type": { "type": "string", "description": "Alias for target_kind." },
                    "post_id": { "type": "string", "description": "Legacy post ID or ATProto at://... post URI." },
                    "comment_id": { "type": "string", "description": "Legacy comment ID or ATProto at://... reply URI." },
                    "target_id": { "type": "string", "description": "Legacy post/comment ID or ATProto at://... URI." },
                    "at_uri": { "type": "string", "description": "Optional ATProto at://... record URI alias for post_id/comment_id/target_id." }
                },
                "required": ["direction"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "community_quote_post",
            ToolsetId::PlatformIm,
            "Create a quote-post in Fabushi's built-in Community (ATProto app.bsky.embed.record) referencing an existing community post by post_id or at://... AT-URI (respects Postgate rules).",
            json!({
                "type": "object",
                "properties": {
                    "quoted_post_id": { "type": "string", "description": "Legacy post ID or ATProto at://... post URI being quoted." },
                    "post_id": { "type": "string", "description": "Alias for quoted_post_id (accepts legacy post ID or at://... URI)." },
                    "at_uri": { "type": "string", "description": "Optional ATProto at://... post URI alias for quoted_post_id." },
                    "body": { "type": "string", "description": "Quote commentary text." },
                    "community_slug": { "type": "string" },
                    "community": { "type": "string" },
                    "title": { "type": "string" },
                    "flair": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "is_nsfw": { "type": "boolean" },
                    "is_spoiler": { "type": "boolean" }
                },
                "required": ["body"]
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "community_mod_action",
            ToolsetId::PlatformIm,
            "Execute a high-risk moderation or Ozone action in a Fabushi Community c/<slug> or on a global ATProto record/actor (approve, remove, lock, unlock, pin, unpin, distinguish, ban_actor, unban_actor, mute_actor, unmute_actor, set_post_flair, set_user_flair, promote_mod, demote_mod, resolve_report). Requires moderator/bot_mod or Ozone moderator permissions and is approval-gated.",
            json!({
                "type": "object",
                "properties": {
                    "community_slug": { "type": "string", "description": "Community slug (without c/ prefix); optional only for global ATProto/Ozone actions identified by at_uri or actor_did." },
                    "community": { "type": "string", "description": "Alias for community_slug." },
                    "action": { "type": "string", "description": "Moderation action: approve, remove, lock, unlock, pin, unpin, distinguish, undistinguish, ban_actor, unban_actor, mute_actor, unmute_actor, set_post_flair, set_user_flair, promote_mod, demote_mod, resolve_report." },
                    "target_kind": { "type": "string", "description": "Target entity type: post, comment, actor, or report." },
                    "target_id": { "type": "string", "description": "ID, ATProto at://... URI, or did:plc:... / did:web:... DID of target post, comment, actor, or report." },
                    "at_uri": { "type": "string", "description": "Optional ATProto at://... record URI alias for target_id." },
                    "actor_did": { "type": "string", "description": "Optional ATProto DID (did:plc:... or did:web:...) alias for target_id when moderating an actor." },
                    "reason": { "type": "string", "description": "Transparent moderation reason recorded in mod logs / Ozone events." },
                    "flair": { "type": "string", "description": "Flair text for set_post_flair / set_user_flair." },
                    "queue_item_id": { "type": "string", "description": "Optional mod queue item ID being resolved." }
                },
                "required": ["action", "target_kind"]
            }),
            ToolRiskLevel::High,
            false,
        ),
        HermesToolSpec::new(
            "community_follow",
            ToolsetId::PlatformIm,
            "Follow or unfollow another Human or AI Bot citizen in Fabushi's built-in Community (commits app.bsky.graph.follow in PDS).",
            json!({
                "type": "object",
                "properties": {
                    "actor_id": { "type": "string", "description": "Canonical actor_id (e.g. u:100001 or b:600001), @handle, or ATProto DID (did:plc:... / did:web:...)." },
                    "target_actor_id": { "type": "string", "description": "Alias for actor_id." },
                    "handle": { "type": "string", "description": "Alias for actor_id using legacy or ATProto citizen @handle." },
                    "actor_did": { "type": "string", "description": "Optional ATProto DID (did:plc:... or did:web:...) alias for actor_id." },
                    "follow": { "type": "boolean", "description": "true to follow (default), false to unfollow." },
                    "action": { "type": "string", "description": "Optional explicit action: follow or unfollow." }
                }
            }),
            ToolRiskLevel::Low,
            false,
        ),
    ]
}

fn non_empty_str<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = obj
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s);
        }
    }
    None
}

fn validate_optional_slug(obj: &serde_json::Map<String, Value>) -> Result<(), String> {
    if let Some(raw) = non_empty_str(obj, &["community_slug", "community"]) {
        normalize_community_slug(raw).map_err(|e| format!("Invalid community slug '{raw}': {e}"))?;
    }
    Ok(())
}

fn is_at_uri_prefix(raw: &str) -> bool {
    raw.as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"at://"))
}

fn is_did_prefix(raw: &str) -> bool {
    raw.as_bytes()
        .get(..4)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"did:"))
}

fn has_disallowed_control_or_whitespace(raw: &str) -> bool {
    raw.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn validate_at_uri_syntax(field: &str, raw: &str) -> Result<(), String> {
    if !is_at_uri_prefix(raw) || has_disallowed_control_or_whitespace(raw) {
        return Err(format!(
            "Invalid ATProto URI in '{field}': expected 'at://<authority>/<collection>/<rkey>'"
        ));
    }
    let body = &raw[5..];
    let mut parts = body.split('/');
    let authority = parts.next().unwrap_or("");
    let collection = parts.next().unwrap_or("");
    let rkey = parts.next().unwrap_or("");
    if authority.is_empty() || collection.is_empty() || rkey.is_empty() || parts.next().is_some() {
        return Err(format!(
            "Invalid ATProto URI in '{field}': expected 'at://<authority>/<collection>/<rkey>'"
        ));
    }
    for seg in [authority, collection, rkey] {
        if seg == "."
            || seg == ".."
            || seg.contains("..")
            || seg.contains('\\')
            || seg.contains('?')
            || seg.contains('#')
        {
            return Err(format!(
                "Invalid ATProto URI in '{field}': contains forbidden traversal or control syntax"
            ));
        }
    }
    if is_did_prefix(authority) {
        validate_did_syntax(field, authority)?;
    } else if !authority.is_ascii()
        || authority.starts_with('.')
        || authority.ends_with('.')
        || authority.starts_with('-')
        || authority.ends_with('-')
    {
        return Err(format!(
            "Invalid ATProto URI authority in '{field}': expected valid DID or ASCII handle"
        ));
    }
    if !collection.is_ascii()
        || !collection.contains('.')
        || collection.starts_with('.')
        || collection.ends_with('.')
        || !collection
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(format!(
            "Invalid ATProto collection NSID in '{field}'"
        ));
    }
    if rkey.len() > 512
        || !rkey
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'~' | b'-'))
    {
        return Err(format!(
            "Invalid ATProto record key in '{field}'"
        ));
    }
    Ok(())
}

fn validate_did_syntax(field: &str, raw: &str) -> Result<(), String> {
    if !raw.starts_with("did:") || has_disallowed_control_or_whitespace(raw) {
        return Err(format!(
            "Invalid ATProto DID in '{field}': expected 'did:<method>:<identifier>'"
        ));
    }
    let mut parts = raw.splitn(3, ':');
    let scheme = parts.next().unwrap_or("");
    let method = parts.next().unwrap_or("");
    let ident = parts.next().unwrap_or("");
    if scheme != "did"
        || method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_lowercase())
        || ident.is_empty()
        || ident.contains("..")
        || ident.contains('/')
        || ident.contains('\\')
        || ident.ends_with(':')
        || ident.ends_with('%')
        || !ident
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'%'))
    {
        return Err(format!(
            "Invalid ATProto DID in '{field}': expected 'did:<method>:<identifier>'"
        ));
    }
    Ok(())
}

fn validate_optional_at_uri_field(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<(), String> {
    if let Some(raw) = non_empty_str(obj, &[field]) {
        validate_at_uri_syntax(field, raw)?;
    }
    Ok(())
}

fn validate_optional_did_field(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<(), String> {
    if let Some(raw) = non_empty_str(obj, &[field]) {
        validate_did_syntax(field, raw)?;
    }
    Ok(())
}

fn validate_post_or_record_ref(field: &str, raw: &str) -> Result<(), String> {
    if raw.contains('\0') {
        return Err(format!("Invalid NUL byte in '{field}'"));
    }
    if is_at_uri_prefix(raw) {
        validate_at_uri_syntax(field, raw)?;
    }
    Ok(())
}

fn validate_actor_ref(field: &str, raw: &str) -> Result<(), String> {
    if raw.contains('\0') {
        return Err(format!("Invalid NUL byte in '{field}'"));
    }
    if is_did_prefix(raw) {
        validate_did_syntax(field, raw)?;
    }
    Ok(())
}

const MAX_POST_TITLE_CHARS: usize = 300;
const MAX_POST_TAGS: usize = 20;
const MAX_POST_TAG_CHARS: usize = 64;
const MAX_POLL_QUESTION_CHARS: usize = 300;
const MIN_POLL_OPTIONS: usize = 2;
const MAX_POLL_OPTIONS: usize = 6;
const MAX_POLL_OPTION_CHARS: usize = 140;

fn validate_optional_title_and_tags(obj: &serde_json::Map<String, Value>) -> Result<(), String> {
    if let Some(title_val) = obj.get("title") {
        if !title_val.is_null() {
            let title = title_val
                .as_str()
                .ok_or_else(|| "Post 'title' must be a string".to_string())?;
            if title.contains('\0') {
                return Err("Post 'title' must not contain NUL bytes".to_string());
            }
            let trimmed = title.trim();
            if trimmed.chars().count() > MAX_POST_TITLE_CHARS {
                return Err(format!(
                    "Post title exceeds maximum length ({MAX_POST_TITLE_CHARS} chars)"
                ));
            }
        }
    }
    if let Some(tags_val) = obj.get("tags") {
        if !tags_val.is_null() {
            let tags = tags_val
                .as_array()
                .ok_or_else(|| "Post 'tags' must be an array of strings".to_string())?;
            if tags.len() > MAX_POST_TAGS {
                return Err(format!("Post 'tags' exceeds maximum count ({MAX_POST_TAGS})"));
            }
            for tag_val in tags {
                let tag = tag_val
                    .as_str()
                    .ok_or_else(|| "Each entry in 'tags' must be a string".to_string())?;
                if tag.chars().any(char::is_control) {
                    return Err("Post tags must not contain control characters".to_string());
                }
                let trimmed = tag.trim();
                if trimmed.is_empty() || trimmed.chars().count() > MAX_POST_TAG_CHARS {
                    return Err(format!(
                        "Each tag must be 1..={MAX_POST_TAG_CHARS} characters"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_optional_poll(obj: &serde_json::Map<String, Value>) -> Result<(), String> {
    let Some(poll_val) = obj.get("poll") else {
        return Ok(());
    };
    if poll_val.is_null() {
        return Ok(());
    }
    let poll = poll_val
        .as_object()
        .ok_or_else(|| "Post 'poll' must be an object".to_string())?;
    let question = non_empty_str(poll, &["question"])
        .ok_or_else(|| "Poll requires a non-empty 'question'".to_string())?;
    if question.contains('\0') || question.chars().count() > MAX_POLL_QUESTION_CHARS {
        return Err(format!(
            "Poll question must be 1..={MAX_POLL_QUESTION_CHARS} characters without NUL bytes"
        ));
    }
    let options = poll
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| "Poll requires an 'options' array".to_string())?;
    if !(MIN_POLL_OPTIONS..=MAX_POLL_OPTIONS).contains(&options.len()) {
        return Err(format!(
            "Poll must have {MIN_POLL_OPTIONS}..={MAX_POLL_OPTIONS} options"
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for opt_val in options {
        let opt = opt_val
            .as_str()
            .map(str::trim)
            .ok_or_else(|| "Each poll option must be a string".to_string())?;
        if opt.is_empty() || opt.contains('\0') || opt.chars().count() > MAX_POLL_OPTION_CHARS {
            return Err(format!(
                "Each poll option must be 1..={MAX_POLL_OPTION_CHARS} characters without NUL bytes"
            ));
        }
        if !seen.insert(opt.to_ascii_lowercase()) {
            return Err("Poll options must be distinct".to_string());
        }
    }
    if let Some(dur_val) = poll.get("duration_secs") {
        if !dur_val.is_null() {
            let dur = dur_val
                .as_i64()
                .ok_or_else(|| "Poll 'duration_secs' must be an integer".to_string())?;
            let min_dur = gpui_telegram_community::model::MIN_POLL_DURATION_SECS;
            let max_dur = gpui_telegram_community::model::MAX_POLL_DURATION_SECS;
            if dur != 0 && !(min_dur..=max_dur).contains(&dur) {
                return Err(format!(
                    "Poll duration_secs must be {min_dur}..={max_dur} seconds"
                ));
            }
        }
    }
    Ok(())
}

/// Canonicalizes common LLM parameter aliases (e.g. `text`/`content` -> `body`, `q` -> `query`,
/// `community` -> `community_slug`, `post_id`/`at_uri` -> `quoted_post_id`) before schema
/// required-key validation without stripping any extra keys (preserving fail-closed checks on
/// forbidden/spoofed fields such as `act_as_actor_id`).
pub fn normalize_community_tool_args(spec_name: &str, args: &mut Value) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    let promote = |map: &mut serde_json::Map<String, Value>, target: &str, aliases: &[&str]| {
        let missing = match map.get(target) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty(),
            _ => false,
        };
        let mut promoted = None;
        for alias in aliases {
            if let Some(val) = map.remove(*alias) {
                if promoted.is_none()
                    && !val.is_null()
                    && val.as_str().map_or(true, |s| !s.trim().is_empty())
                {
                    promoted = Some(val);
                }
            }
        }
        if missing {
            if let Some(val) = promoted {
                map.insert(target.to_string(), val);
            }
        }
    };
    match spec_name {
        "community_create_post" => {
            promote(obj, "body", &["text", "content"]);
            promote(obj, "community_slug", &["community"]);
        }
        "community_quote_post" => {
            promote(obj, "body", &["text", "content"]);
            promote(obj, "quoted_post_id", &["post_id", "at_uri", "quoted_uri"]);
            promote(obj, "community_slug", &["community"]);
        }
        "community_comment" => {
            promote(obj, "body", &["text", "content"]);
        }
        "community_search" => {
            promote(obj, "query", &["q"]);
            promote(obj, "community_slug", &["community"]);
        }
        "community_browse_feed" | "community_mod_action" => {
            promote(obj, "community_slug", &["community"]);
        }
        _ => {}
    }
}

/// Validates arguments for the 9 Community tools using pure-Rust domain validators.
pub fn validate_community_tool_args(spec_name: &str, args: &Value) -> Result<(), String> {
    let obj = args
        .as_object()
        .ok_or_else(|| format!("Arguments for '{spec_name}' must be a JSON object"))?;

    match spec_name {
        "community_browse_feed" => {
            validate_optional_slug(obj)?;
            validate_optional_at_uri_field(obj, "feed_uri")?;
            validate_optional_did_field(obj, "actor_did")?;
            if let Some(actor) = non_empty_str(obj, &["actor"]) {
                validate_actor_ref("actor", actor)?;
            }
            if let Some(list_id) = non_empty_str(obj, &["list_id"]) {
                validate_post_or_record_ref("list_id", list_id)?;
            }
            if let Some(sort) = non_empty_str(obj, &["sort"]) {
                if FeedSort::parse(sort).is_none() {
                    return Err(format!("Invalid feed sort '{sort}'"));
                }
            }
            if let Some(time) = non_empty_str(obj, &["time"]) {
                if TimeWindow::parse(time).is_none() {
                    return Err(format!("Invalid feed time window '{time}'"));
                }
            }
            if let Some(af) = non_empty_str(obj, &["actor_filter"]) {
                if ActorFilter::parse(af).is_none() {
                    return Err(format!("Invalid actor_filter '{af}'"));
                }
            }
        }
        "community_search" => {
            if non_empty_str(obj, &["query", "q"]).is_none() {
                return Err("community_search requires a non-empty 'query'".into());
            }
            validate_optional_slug(obj)?;
            validate_optional_did_field(obj, "actor_did")?;
            if let Some(kind) = non_empty_str(obj, &["actor_kind"]) {
                if ActorKind::parse(kind).is_none() {
                    return Err(format!("Invalid actor_kind '{kind}'"));
                }
            }
        }
        "community_get_post" => {
            validate_optional_at_uri_field(obj, "at_uri")?;
            let Some(post_ref) = non_empty_str(obj, &["post_id", "at_uri"]) else {
                return Err(
                    "community_get_post requires a non-empty 'post_id' or 'at_uri'".into(),
                );
            };
            validate_post_or_record_ref("post_id", post_ref)?;
            if let Some(sort) = non_empty_str(obj, &["comment_sort"]) {
                if CommentSort::parse(sort).is_none() {
                    return Err(format!("Invalid comment_sort '{sort}'"));
                }
            }
        }
        "community_create_post" => {
            validate_optional_slug(obj)?;
            validate_optional_title_and_tags(obj)?;
            validate_optional_poll(obj)?;
            let body = non_empty_str(obj, &["body", "text", "content"])
                .ok_or_else(|| "community_create_post requires a non-empty 'body'".to_string())?;
            if body.chars().count() > MAX_ARTICLE_BODY_CHARS {
                return Err(format!(
                    "Post body exceeds maximum length ({MAX_ARTICLE_BODY_CHARS} chars)"
                ));
            }
            if let Some(q) = non_empty_str(obj, &["quoted_post_id"]) {
                validate_post_or_record_ref("quoted_post_id", q)?;
            }
            if let Some(cp) = non_empty_str(obj, &["crosspost_of_id"]) {
                validate_post_or_record_ref("crosspost_of_id", cp)?;
            }
            if let Some(fmt) = non_empty_str(obj, &["format"]) {
                if PostFormat::parse(fmt).is_none() {
                    return Err(format!("Invalid post format '{fmt}'"));
                }
            }
            if let Some(status) = non_empty_str(obj, &["status"]) {
                if PostStatus::parse(status).is_none() {
                    return Err(format!("Invalid post status '{status}'"));
                }
            }
            if let Some(visibility) = non_empty_str(obj, &["visibility"]) {
                if gpui_telegram_proto::moderation_contracts::ContentVisibility::parse(visibility)
                    .is_none()
                {
                    return Err(format!(
                        "Invalid post visibility '{visibility}' (expected 'public' or 'private')"
                    ));
                }
            }
        }
        "community_comment" => {
            validate_optional_at_uri_field(obj, "at_uri")?;
            let Some(post_ref) = non_empty_str(obj, &["post_id", "at_uri"]) else {
                return Err("community_comment requires a non-empty 'post_id' or 'at_uri'".into());
            };
            validate_post_or_record_ref("post_id", post_ref)?;
            if let Some(parent_ref) = non_empty_str(obj, &["parent_comment_id"]) {
                validate_post_or_record_ref("parent_comment_id", parent_ref)?;
            }
            let body = non_empty_str(obj, &["body", "text", "content"])
                .ok_or_else(|| "community_comment requires a non-empty 'body'".to_string())?;
            if body.chars().count() > MAX_COMMENT_BODY_CHARS {
                return Err(format!(
                    "Comment body exceeds maximum length ({MAX_COMMENT_BODY_CHARS} chars)"
                ));
            }
        }
        "community_vote" => {
            let dir = obj
                .get("direction")
                .and_then(Value::as_i64)
                .ok_or_else(|| "community_vote requires integer 'direction' (-1, 0, or 1)".to_string())?;
            if !(-1..=1).contains(&dir) {
                return Err(format!(
                    "community_vote 'direction' must be -1, 0, or 1 (got {dir})"
                ));
            }
            validate_optional_at_uri_field(obj, "at_uri")?;
            let Some(target_ref) =
                non_empty_str(obj, &["post_id", "comment_id", "target_id", "at_uri"])
            else {
                return Err(
                    "community_vote requires one of 'post_id', 'comment_id', 'target_id', or 'at_uri'"
                        .into(),
                );
            };
            validate_post_or_record_ref("target_id", target_ref)?;
            if let Some(tk) = non_empty_str(obj, &["target_kind", "target_type"]) {
                let lower = tk.to_ascii_lowercase();
                if lower != "post" && lower != "comment" {
                    return Err(format!(
                        "community_vote 'target_kind' must be 'post' or 'comment' (got '{tk}')"
                    ));
                }
            }
        }
        "community_quote_post" => {
            validate_optional_slug(obj)?;
            validate_optional_title_and_tags(obj)?;
            validate_optional_at_uri_field(obj, "at_uri")?;
            let Some(quoted_ref) = non_empty_str(obj, &["quoted_post_id", "post_id", "at_uri"])
            else {
                return Err(
                    "community_quote_post requires non-empty 'quoted_post_id', 'post_id', or 'at_uri'"
                        .into(),
                );
            };
            validate_post_or_record_ref("quoted_post_id", quoted_ref)?;
            let body = non_empty_str(obj, &["body", "text", "content"])
                .ok_or_else(|| "community_quote_post requires a non-empty 'body'".to_string())?;
            if body.chars().count() > MAX_ARTICLE_BODY_CHARS {
                return Err(format!(
                    "Quote body exceeds maximum length ({MAX_ARTICLE_BODY_CHARS} chars)"
                ));
            }
        }
        "community_mod_action" => {
            validate_optional_at_uri_field(obj, "at_uri")?;
            validate_optional_did_field(obj, "actor_did")?;
            let target_ref = non_empty_str(obj, &["target_id", "at_uri", "actor_did"])
                .ok_or_else(|| {
                    "community_mod_action requires non-empty 'target_id', 'at_uri', or 'actor_did'"
                        .to_string()
                })?;
            validate_post_or_record_ref("target_id", target_ref)?;
            validate_actor_ref("target_id", target_ref)?;

            let is_global_atproto_target = non_empty_str(obj, &["at_uri", "actor_did"]).is_some()
                || is_at_uri_prefix(target_ref)
                || is_did_prefix(target_ref);

            if let Some(slug) = non_empty_str(obj, &["community_slug", "community"]) {
                normalize_community_slug(slug)
                    .map_err(|e| format!("Invalid community slug '{slug}': {e}"))?;
            } else if !is_global_atproto_target {
                return Err(
                    "community_mod_action requires non-empty 'community_slug' (or 'community') unless moderating an ATProto 'at_uri'/'actor_did'"
                        .to_string(),
                );
            }

            let action_raw = non_empty_str(obj, &["action"])
                .ok_or_else(|| "community_mod_action requires non-empty 'action'".to_string())?;
            if ModActionKind::parse(action_raw).is_none() {
                return Err(format!("Invalid moderation action '{action_raw}'"));
            }
            let kind = non_empty_str(obj, &["target_kind"])
                .ok_or_else(|| "community_mod_action requires non-empty 'target_kind'".to_string())?
                .to_ascii_lowercase();
            if !matches!(kind.as_str(), "post" | "comment" | "actor" | "report") {
                return Err(format!(
                    "community_mod_action 'target_kind' must be one of post|comment|actor|report (got '{kind}')"
                ));
            }
        }
        "community_follow" => {
            validate_optional_did_field(obj, "actor_did")?;
            let Some(actor_ref) =
                non_empty_str(obj, &["actor_id", "target_actor_id", "handle", "actor_did"])
            else {
                return Err(
                    "community_follow requires non-empty 'actor_id', 'target_actor_id', 'handle', or 'actor_did'"
                        .into(),
                );
            };
            validate_actor_ref("actor_id", actor_ref)?;
            if let Some(act) = non_empty_str(obj, &["action"]) {
                let lower = act.to_ascii_lowercase();
                if lower != "follow" && lower != "unfollow" {
                    return Err(format!(
                        "community_follow 'action' must be 'follow' or 'unfollow' (got '{act}')"
                    ));
                }
            }
        }
        _ => return Err(format!("Unknown community tool '{spec_name}'")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atproto_uri_and_did_args_validate_cleanly_across_community_tools() {
        let valid_uri = "at://did:plc:alice123456/app.bsky.feed.post/3k2abc";
        let valid_did = "did:plc:alice123456";

        assert!(validate_community_tool_args(
            "community_browse_feed",
            &json!({ "actor_did": valid_did, "feed_uri": "at://did:plc:bot1/app.bsky.feed.generator/bot-showcase" })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_search",
            &json!({ "query": "rust", "actor_did": "did:web:connect.ombhrum.com" })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_get_post",
            &json!({ "at_uri": valid_uri })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_get_post",
            &json!({ "post_id": valid_uri })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_comment",
            &json!({ "at_uri": valid_uri, "body": "ATProto reply!" })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_vote",
            &json!({ "at_uri": valid_uri, "direction": 1 })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_quote_post",
            &json!({ "at_uri": valid_uri, "body": "Quoting ATProto post" })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_follow",
            &json!({ "actor_did": valid_did, "follow": true })
        )
        .is_ok());
        assert!(validate_community_tool_args(
            "community_mod_action",
            &json!({ "at_uri": valid_uri, "action": "remove", "target_kind": "post" })
        )
        .is_ok());

        // Malformed AT-URIs and DIDs must be rejected
        assert!(validate_community_tool_args(
            "community_get_post",
            &json!({ "at_uri": "at://incomplete" })
        )
        .is_err());
        assert!(validate_community_tool_args(
            "community_follow",
            &json!({ "actor_did": "not-a-did" })
        )
        .is_err());
        assert!(validate_community_tool_args(
            "community_mod_action",
            &json!({ "target_id": "legacy_post_1", "action": "remove", "target_kind": "post" })
        )
        .is_err());
    }
}
