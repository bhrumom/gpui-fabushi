//! Progressive tool catalog definitions and unified JSON executor for the 8
//! `fabushi_feed_*` agent tools.
//!
//! Security notes:
//! - Parameter names deliberately avoid TIR `PATH_KEYS` (`path`, `target`, `source`, `file`, `dir`).
//! - Every invocation runs `sanitize_tool_arguments` before parsing arguments.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::feed::FabushiFeedService;
use crate::feed::author::normalize_author_identity;
use crate::feed::cards::{FeedIconKind, FeedSeverity, FeedSignalKind};
use crate::feed::parser::parse_attachment_cards_value;
use crate::feed::types::{
    CreateFeedPostInput, FeedActionKind, FeedAuthorIdentity, FeedDriverError, FeedPreviewCard,
    FeedSourceLink, FeedTriggerKind, UpdateFeedPostPatch,
};
use crate::security::approval::sanitize_tool_arguments;
use crate::tools::catalog::{
    CatalogError, FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource,
};

/// Canonical names of all 8 personal editorial feed tools.
pub const FEED_TOOL_NAMES: &[&str] = &[
    "fabushi_feed_list",
    "fabushi_feed_get",
    "fabushi_feed_generate",
    "fabushi_feed_create",
    "fabushi_feed_update",
    "fabushi_feed_delete",
    "fabushi_feed_reorder",
    "fabushi_feed_brief",
];

/// Returns `true` if `name` is one of the 8 built-in `fabushi_feed_*` tools.
pub fn is_feed_tool(name: &str) -> bool {
    FEED_TOOL_NAMES.contains(&name.trim())
}

/// Canonical schema descriptor shared between `FabushiToolCatalog` and `gpui_telegram_agent`.
#[derive(Debug, Clone)]
pub struct FeedToolSpec {
    pub name: &'static str,
    pub short_summary: &'static str,
    pub description: &'static str,
    pub parameters_schema: Value,
    pub read_only: bool,
    pub concurrency_safe: bool,
    pub tags: Vec<String>,
}

/// Returns the 8 canonical `fabushi_feed_*` tool specifications.
pub fn fabushi_feed_tool_specs() -> Vec<FeedToolSpec> {
    vec![
        FeedToolSpec {
            name: "fabushi_feed_list",
            short_summary: "List ranked proactive intelligence feed posts, brief, and schedule status",
            description: "List posts in the user's personal proactive feed (\"动态\") with smart 72h usefulness/severity/deadline ranking, unread counts, current brief, and autonomous scheduler status.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 30 },
                    "include_read": { "type": "boolean", "default": true },
                    "only_actionable": { "type": "boolean", "default": false },
                    "only_liked": { "type": "boolean", "default": false },
                    "only_bookmarked": { "type": "boolean", "default": false },
                    "bot_id": { "type": "integer", "description": "Optional author bot_user_id filter" }
                }
            }),
            read_only: true,
            concurrency_safe: true,
            tags: vec!["feed".into(), "editorial".into(), "动态".into(), "list".into()],
        },
        FeedToolSpec {
            name: "fabushi_feed_get",
            short_summary: "Read complete content, attachment cards, grounded links, and rationale of one feed post",
            description: "Retrieve a full personal feed post by `post_id`, including complete body, structured attachment cards, grounded links, preview cards, action prompt, and relevance rationale.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "post_id": { "type": "string", "description": "Exact post identifier (e.g. fpost_...)" },
                    "mark_read": { "type": "boolean", "default": false }
                },
                "required": ["post_id"]
            }),
            read_only: true,
            concurrency_safe: true,
            tags: vec!["feed".into(), "editorial".into(), "动态".into(), "read".into()],
        },
        FeedToolSpec {
            name: "fabushi_feed_generate",
            short_summary: "Generate a fresh grounded proactive card immediately from live workspace signals",
            description: "Run the local proactive intelligence generator right now (optionally focused on `topic_instruction`) using live workspace signals, brief, clean taste summary, 3-tier memory, active workflows/tasks, and grounded search/MCP sources.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "topic_instruction": { "type": "string", "description": "Optional specific topic or angle requested by the user" }
                }
            }),
            read_only: false,
            concurrency_safe: false,
            tags: vec!["feed".into(), "editorial".into(), "动态".into(), "generate".into()],
        },
        FeedToolSpec {
            name: "fabushi_feed_create",
            short_summary: "Create and publish a new structured proactive feed post directly",
            description: "Directly author and publish a structured proactive card into the user's personal feed (\"动态\") with validated public HTTP(S) or allowlisted `fabushi://` links, structured attachment cards, severity, and optional deadline.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Concise factual headline naming entity and event" },
                    "body": { "type": "string", "description": "Clear, scannable body text (2-4 sentences)" },
                    "signal_kind": { "type": "string", "enum": ["deadline", "policy_change", "action_required", "workflow_alert", "thread_followup", "connector_health", "digest_briefing"] },
                    "severity": { "type": "string", "enum": ["urgent", "high", "normal", "info"] },
                    "icon_kind": { "type": "string", "enum": ["cloud_server", "shield_policy", "billing_card", "calendar_deadline", "workflow_alert", "git_deploy", "mail_notice", "bot_thread", "market_news", "checklist_task", "security_key", "sparkle_insight"] },
                    "icon": { "type": "string", "description": "Optional fallback emoji" },
                    "category": { "type": "string", "description": "Short topic label" },
                    "why_shown": { "type": "string", "description": "Brief rationale explaining relevance" },
                    "origin_label": { "type": "string", "description": "Concise signal origin (e.g. Workflows, GitHub MCP)" },
                    "dedup_key": { "type": "string", "description": "Optional stable deduplication key" },
                    "chat_hint": { "type": "string", "description": "Optional target bot or thread slug" },
                    "links": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": { "type": "string" },
                                "url": { "type": "string" }
                            },
                            "required": ["url"]
                        }
                    },
                    "preview_cards": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": { "type": "string" },
                                "excerpt": { "type": "string" },
                                "url": { "type": "string" },
                                "site_name": { "type": "string" },
                                "image_url": { "type": "string" }
                            },
                            "required": ["url"]
                        }
                    },
                    "attachment_cards": {
                        "type": "array",
                        "description": "Structured deadline, status, or checklist attachment cards",
                        "items": { "type": "object" }
                    },
                    "action_kind": { "type": "string", "enum": ["discuss", "start_now"] },
                    "action_prompt": { "type": "string" },
                    "deadline_at_ms": { "type": "integer" }
                },
                "required": ["title", "body"]
            }),
            read_only: false,
            concurrency_safe: false,
            tags: vec!["feed".into(), "editorial".into(), "动态".into(), "create".into()],
        },
        FeedToolSpec {
            name: "fabushi_feed_update",
            short_summary: "Edit an existing feed post's text, cards, links, status, engagement, dismissal, or deadline",
            description: "Update fields on an existing personal feed post by `post_id` (title, body, signal_kind, severity, icon_kind, attachment_cards, links, action_kind, action_prompt, deadline_at_ms, is_read, is_liked, is_bookmarked, is_reposted, dismissed).",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "post_id": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "signal_kind": { "type": "string" },
                    "severity": { "type": "string" },
                    "icon_kind": { "type": "string" },
                    "icon": { "type": "string" },
                    "category": { "type": "string" },
                    "why_shown": { "type": "string" },
                    "origin_label": { "type": ["string", "null"] },
                    "dedup_key": { "type": ["string", "null"] },
                    "chat_hint": { "type": ["string", "null"] },
                    "links": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": { "type": "string" },
                                "url": { "type": "string" }
                            },
                            "required": ["url"]
                        }
                    },
                    "attachment_cards": { "type": "array", "items": { "type": "object" } },
                    "action_kind": { "type": "string", "enum": ["discuss", "start_now"] },
                    "action_prompt": { "type": ["string", "null"] },
                    "deadline_at_ms": { "type": ["integer", "null"] },
                    "is_read": { "type": "boolean" },
                    "is_liked": { "type": "boolean" },
                    "is_bookmarked": { "type": "boolean" },
                    "is_reposted": { "type": "boolean" },
                    "dismissed": { "type": "boolean" }
                },
                "required": ["post_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tags: vec!["feed".into(), "editorial".into(), "动态".into(), "edit".into()],
        },
        FeedToolSpec {
            name: "fabushi_feed_delete",
            short_summary: "Delete or dismiss a feed post and record negative preference feedback",
            description: "Soft-delete (or dismiss when `dismiss_only: true`) a post from the user's personal feed by `post_id` and record an avoid signal in the distilled taste profile.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "post_id": { "type": "string" },
                    "reason": { "type": "string", "description": "Optional brief reason for dismissing this post" },
                    "dismiss_only": { "type": "boolean", "default": false }
                },
                "required": ["post_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tags: vec!["feed".into(), "editorial".into(), "动态".into(), "delete".into()],
        },
        FeedToolSpec {
            name: "fabushi_feed_reorder",
            short_summary: "Reorder posts in the recent proactive feed explicitly",
            description: "Explicitly pin/reorder posts in the personal feed by passing `ordered_post_ids` from top to bottom.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "ordered_post_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1
                    }
                },
                "required": ["ordered_post_ids"]
            }),
            read_only: false,
            concurrency_safe: false,
            tags: vec!["feed".into(), "editorial".into(), "动态".into(), "reorder".into()],
        },
        FeedToolSpec {
            name: "fabushi_feed_brief",
            short_summary: "Read or update the feed brief and inspect the taste profile & schedule",
            description: "Inspect the user's feed brief, distilled taste profile (\"口味总结\"), and local schedule state — or update `brief_text` (a real change immediately triggers generating a new top post).",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["get", "update"], "default": "get" },
                    "brief_text": { "type": "string", "description": "New editorial feed brief text when action is update" }
                }
            }),
            read_only: false,
            concurrency_safe: false,
            tags: vec!["feed".into(), "brief".into(), "taste".into(), "口味".into(), "动态".into()],
        },
    ]
}

/// Registers all 8 `fabushi_feed_*` tools into a [`FabushiToolCatalog`] under scene `"feed"`.
pub fn register_feed_tools_into_catalog(
    catalog: &mut FabushiToolCatalog,
) -> Result<usize, CatalogError> {
    let mut added = 0usize;
    for spec in fabushi_feed_tool_specs() {
        if catalog.resolve_call_target(spec.name).is_some() {
            continue;
        }
        catalog.register(ToolDefinition {
            name: spec.name.to_string(),
            short_summary: spec.short_summary.to_string(),
            description: spec.description.to_string(),
            parameters_schema: spec.parameters_schema,
            tags: spec.tags,
            tier: ToolExposureTier::DirectScene {
                scene: "feed".to_string(),
            },
            source: ToolSource::Builtin,
            concurrency_safe: spec.concurrency_safe,
        })?;
        added += 1;
    }
    Ok(added)
}

/// Registers both the 8 `fabushi_feed_*` editorial tools and the 4 `fabushi_moment_*` social tools.
pub fn register_feed_and_moment_tools_into_catalog(
    catalog: &mut FabushiToolCatalog,
) -> Result<usize, CatalogError> {
    let feed_added = register_feed_tools_into_catalog(catalog)?;
    let moments_added = crate::feed::moments_tools::register_moment_tools_into_catalog(catalog)?;
    Ok(feed_added + moments_added)
}

/// Executes one of the 8 `fabushi_feed_*` tools against `service` after sanitizing untrusted args.
pub async fn execute_feed_tool(
    service: &Arc<FabushiFeedService>,
    tool_name: &str,
    raw_args: &Value,
) -> Result<Value, String> {
    execute_feed_tool_with_author(service, tool_name, raw_args, None).await
}

/// Executes one of the 8 `fabushi_feed_*` tools with host-authoritative `caller_author` Bot
/// identity (never accepting LLM-supplied author spoofing arguments).
pub async fn execute_feed_tool_with_author(
    service: &Arc<FabushiFeedService>,
    tool_name: &str,
    raw_args: &Value,
    caller_author: Option<&FeedAuthorIdentity>,
) -> Result<Value, String> {
    let sanitized = sanitize_tool_arguments(raw_args);
    let args = sanitized.value;
    let name = tool_name.trim();

    match name {
        "fabushi_feed_list" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, 100))
                .unwrap_or(30);
            let include_read = args
                .get("include_read")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let only_actionable = args
                .get("only_actionable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let only_liked = args
                .get("only_liked")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let only_bookmarked = args
                .get("only_bookmarked")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let filter_bot_id = args.get("bot_id").and_then(Value::as_i64);

            let mut snap = service.snapshot(limit).map_err(|e| e.to_string())?;
            snap.items.retain(|item| {
                if !include_read && item.post.is_read {
                    return false;
                }
                if only_actionable
                    && item.post.action_kind != FeedActionKind::StartNow
                    && item.post.action_prompt.is_none()
                {
                    return false;
                }
                if only_liked && !item.post.is_liked {
                    return false;
                }
                if only_bookmarked && !item.post.is_bookmarked {
                    return false;
                }
                if let Some(bid) = filter_bot_id {
                    if item.post.author_bot_id != Some(bid) {
                        return false;
                    }
                }
                true
            });
            serde_json::to_value(snap).map_err(|e| e.to_string())
        }
        "fabushi_feed_get" => {
            let post_id = require_str(&args, "post_id")?;
            let mark_read = args
                .get("mark_read")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let post = if mark_read {
                service
                    .mark_read(post_id, true)
                    .map_err(|e| e.to_string())?
            } else {
                service
                    .get_post(post_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("Feed post `{post_id}` not found"))?
            };
            serde_json::to_value(post).map_err(|e| e.to_string())
        }
        "fabushi_feed_generate" => {
            let topic = opt_str(&args, "topic_instruction");
            match service.generate_now(topic, FeedTriggerKind::OnDemand).await {
                Ok(outcome) => serde_json::to_value(outcome).map_err(|e| e.to_string()),
                Err(FeedDriverError::Unavailable(msg)) => Ok(json!({
                    "outcome": "unavailable",
                    "error": msg,
                })),
                Err(FeedDriverError::Failed(msg)) => Err(msg),
            }
        }
        "fabushi_feed_create" => {
            let title = require_str(&args, "title")?.to_string();
            let body = require_str(&args, "body")?.to_string();
            let norm_author = caller_author.map(normalize_author_identity);
            let author_name = norm_author
                .as_ref()
                .map(|a| a.display_name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Fabushi")
                .to_string();
            let input = CreateFeedPostInput {
                title,
                body,
                icon: opt_str(&args, "icon"),
                category: opt_str(&args, "category"),
                why_shown: opt_str(&args, "why_shown"),
                source_links: parse_source_links(args.get("links")),
                preview_cards: parse_preview_cards(args.get("preview_cards")),
                action_kind: opt_str(&args, "action_kind")
                    .as_deref()
                    .map(FeedActionKind::parse)
                    .unwrap_or(FeedActionKind::Discuss),
                action_label: opt_str(&args, "action_label"),
                action_prompt: opt_str(&args, "action_prompt"),
                deadline_at_ms: args.get("deadline_at_ms").and_then(Value::as_i64),
                author_bot_id: norm_author.as_ref().and_then(|a| a.bot_id),
                author_agent_id: norm_author.as_ref().and_then(|a| a.agent_id.clone()),
                author_name: Some(author_name),
                author_handle: norm_author.as_ref().and_then(|a| a.handle.clone()),
                author_avatar_shape: norm_author.as_ref().and_then(|a| a.avatar_shape.clone()),
                author_avatar_color: norm_author.as_ref().and_then(|a| a.avatar_color.clone()),
                author_avatar_url: norm_author.as_ref().and_then(|a| a.avatar_url.clone()),
                trigger_kind: Some(FeedTriggerKind::AgentCreated),
                manual_rank: None,
                signal_kind: opt_str(&args, "signal_kind")
                    .as_deref()
                    .map(FeedSignalKind::from_str_lossy),
                severity: opt_str(&args, "severity")
                    .as_deref()
                    .map(FeedSeverity::from_str_lossy),
                icon_kind: opt_str(&args, "icon_kind")
                    .as_deref()
                    .map(FeedIconKind::from_str_lossy),
                attachment_cards: parse_attachment_cards_value(args.get("attachment_cards")),
                source_origin: opt_str(&args, "origin_label")
                    .or_else(|| opt_str(&args, "source_origin")),
                dedup_key: opt_str(&args, "dedup_key"),
                dismissed: false,
                target_chat_hint: opt_str(&args, "chat_hint")
                    .or_else(|| opt_str(&args, "target_chat_hint")),
            };
            let post = service.create_post(input).map_err(|e| e.to_string())?;
            serde_json::to_value(post).map_err(|e| e.to_string())
        }
        "fabushi_feed_update" => {
            let post_id = require_str(&args, "post_id")?;
            let patch = UpdateFeedPostPatch {
                title: opt_str(&args, "title"),
                body: opt_str(&args, "body"),
                icon: opt_str(&args, "icon"),
                category: opt_str(&args, "category"),
                why_shown: opt_str(&args, "why_shown"),
                source_links: args.get("links").map(|v| parse_source_links(Some(v))),
                preview_cards: args
                    .get("preview_cards")
                    .map(|v| parse_preview_cards(Some(v))),
                action_kind: opt_str(&args, "action_kind")
                    .as_deref()
                    .map(FeedActionKind::parse),
                action_label: opt_str(&args, "action_label"),
                action_prompt: args
                    .get("action_prompt")
                    .map(|v| v.as_str().map(str::to_string)),
                deadline_at_ms: args.get("deadline_at_ms").map(|v| v.as_i64()),
                is_read: args.get("is_read").and_then(Value::as_bool),
                is_liked: args.get("is_liked").and_then(Value::as_bool),
                is_bookmarked: args.get("is_bookmarked").and_then(Value::as_bool),
                is_reposted: args.get("is_reposted").and_then(Value::as_bool),
                manual_rank: None,
                signal_kind: opt_str(&args, "signal_kind")
                    .as_deref()
                    .map(FeedSignalKind::from_str_lossy),
                severity: opt_str(&args, "severity")
                    .as_deref()
                    .map(FeedSeverity::from_str_lossy),
                icon_kind: opt_str(&args, "icon_kind")
                    .as_deref()
                    .map(FeedIconKind::from_str_lossy),
                attachment_cards: args
                    .get("attachment_cards")
                    .map(|v| parse_attachment_cards_value(Some(v))),
                source_origin: args
                    .get("origin_label")
                    .or_else(|| args.get("source_origin"))
                    .map(|v| v.as_str().map(str::to_string)),
                dedup_key: args
                    .get("dedup_key")
                    .map(|v| v.as_str().map(str::to_string)),
                dismissed: args.get("dismissed").and_then(Value::as_bool),
                target_chat_hint: args
                    .get("chat_hint")
                    .or_else(|| args.get("target_chat_hint"))
                    .map(|v| v.as_str().map(str::to_string)),
            };
            let updated = service
                .update_post(post_id, patch)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(updated).map_err(|e| e.to_string())
        }
        "fabushi_feed_delete" => {
            let post_id = require_str(&args, "post_id")?;
            let dismiss_only = args
                .get("dismiss_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if dismiss_only {
                let dismissed = service.dismiss_post(post_id)?.is_some();
                Ok(json!({ "post_id": post_id, "dismissed": dismissed }))
            } else {
                let reason = opt_str(&args, "reason");
                let deleted = service
                    .delete_post(post_id, reason.as_deref())
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "post_id": post_id, "deleted": deleted }))
            }
        }
        "fabushi_feed_reorder" => {
            let ids: Vec<String> = args
                .get("ordered_post_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let ranked = service.reorder_posts(&ids).map_err(|e| e.to_string())?;
            Ok(json!({
                "reordered_count": ids.len(),
                "items": ranked,
            }))
        }
        "fabushi_feed_brief" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("get")
                .to_ascii_lowercase();
            let brief_update = if action == "update" || args.get("brief_text").is_some() {
                let text = require_str(&args, "brief_text")?;
                Some(
                    service
                        .update_brief(text, "agent")
                        .map_err(|e| e.to_string())?,
                )
            } else {
                None
            };
            let brief = match &brief_update {
                Some(res) => res.brief.clone(),
                None => service.get_brief().map_err(|e| e.to_string())?,
            };
            let taste = service.get_taste_profile().map_err(|e| e.to_string())?;
            let schedule = service.get_schedule_state().map_err(|e| e.to_string())?;
            Ok(json!({
                "brief": brief,
                "changed": brief_update.as_ref().map(|r| r.changed).unwrap_or(false),
                "triggered_generation": brief_update.as_ref().map(|r| r.triggered_generation).unwrap_or(false),
                "taste_profile": taste,
                "schedule": schedule,
            }))
        }
        other => Err(format!("Unknown Fabushi feed tool `{other}`")),
    }
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing required non-empty `{key}` parameter"))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_source_links(val: Option<&Value>) -> Vec<FeedSourceLink> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let url = item.get("url").and_then(Value::as_str)?.trim().to_string();
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            Some(FeedSourceLink {
                label,
                url,
                domain: String::new(),
            })
        })
        .collect()
}

fn parse_preview_cards(val: Option<&Value>) -> Vec<FeedPreviewCard> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let url = item.get("url").and_then(Value::as_str)?.trim().to_string();
            Some(FeedPreviewCard {
                title: item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                excerpt: item
                    .get("excerpt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                url,
                site_name: item
                    .get("site_name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                domain: String::new(),
                image_url: item
                    .get("image_url")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}
