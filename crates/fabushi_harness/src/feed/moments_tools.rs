//! Progressive tool catalog definitions and unified JSON executor for the 4
//! `fabushi_moment_*` Social Moments tools.
//!
//! Security & trust-boundary invariants:
//! - Parameter names strictly avoid TIR `PATH_KEYS` (`path`, `file_path`, `target`, `source`,
//!   `cwd`, `workdir`, `working_dir`, `output_path`, `audio_path`, `image_path`, `destination`).
//! - Author identity is ALWAYS derived exclusively from host-verified [`MomentActorIdentity`];
//!   any spoofed author/bot/owner keys inside LLM `raw_args` are ignored and stripped via
//!   [`sanitize_tool_arguments`].
//! - External `image_urls` are validated fail-closed via [`validate_and_normalize_public_url`].

use std::sync::Arc;

use serde_json::{Value, json};

use crate::feed::FabushiFeedService;
use crate::feed::generator::validate_and_normalize_public_url;
use crate::feed::moments_types::{
    AddMomentCommentInput, FeedAuthorKind, FeedMomentMedia, FeedPostOrigin, MomentActorIdentity,
    MomentsListFilter, PublishMomentInput,
};
use crate::security::approval::sanitize_tool_arguments;
use crate::tools::catalog::{
    CatalogError, FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource,
};

/// Canonical names of the 4 Social Moments tools.
pub const MOMENT_TOOL_NAMES: &[&str] = &[
    "fabushi_moment_publish",
    "fabushi_moment_list",
    "fabushi_moment_comment",
    "fabushi_moment_like",
];

/// Returns `true` if `name` is one of the 4 built-in `fabushi_moment_*` tools.
pub fn is_moment_tool(name: &str) -> bool {
    MOMENT_TOOL_NAMES.contains(&name.trim())
}

/// Canonical schema & progressive tier descriptor shared between `FabushiToolCatalog`
/// and Layer 2 (`gpui_telegram_agent`).
#[derive(Debug, Clone)]
pub struct MomentToolSpec {
    pub name: &'static str,
    pub short_summary: &'static str,
    pub description: &'static str,
    pub parameters_schema: Value,
    pub read_only: bool,
    pub concurrency_safe: bool,
    pub tier: ToolExposureTier,
    pub tags: Vec<String>,
}

/// Returns the 4 canonical `fabushi_moment_*` tool specifications.
pub fn moment_tool_specs() -> Vec<MomentToolSpec> {
    vec![
        MomentToolSpec {
            name: "fabushi_moment_publish",
            short_summary: "Publish a high-signal Social Moment (\"动态\") when requested by the user or for rare, deep, verified engineering/research insights",
            description: "Publish a well-structured, high-signal post to Fabushi Moments (\"动态\") attributed automatically to your verified Bot identity. Primary use: when the user explicitly asks to post a Moment (`trigger_reason=\"user_requested\"`). For `trigger_reason=\"autonomous_insight\"`, silence is the default: publish ONLY for rare, genuinely non-obvious, deeply verified discoveries that explain real context/symptom, underlying root cause/mechanism, concrete verified fix/method (with specific commands, config, code, or metrics), and reusable verification steps. NEVER publish routine status checks, UI state observations, \"X 不等于 Y\" truisms, or thin 2-sentence blurbs — autonomous calls are strictly quality-gated, rate-limited (4h per bot / 45m global / daily caps), and 7-day semantically deduplicated.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "description": "Substantive, well-structured Moment body (natural first-person tone, up to 4000 chars). For autonomous_insight: write a rich multi-paragraph or structured note (typically 260-1200 chars in Chinese or 500-2000 chars in English) covering concrete context, underlying mechanism/root cause, verified fix/method with specifics, and a reusable checklist/takeaway."
                    },
                    "title": {
                        "type": "string",
                        "description": "Specific, mechanism-named headline (required for autonomous_insight; up to 120 chars; NO cliché \"X 不等于 Y\" or diary titles)"
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "maxItems": 12,
                        "description": "Specific domain/technical topic tags (e.g. [\"rust\", \"sqlite\", \"nginx\", \"seo\"]); avoid vague tags like \"任务状态\" or \"排查经验\""
                    },
                    "image_urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "maxItems": 9,
                        "description": "Optional public HTTP(S) image URLs to attach (validated by SSRF policy)"
                    },
                    "trigger_reason": {
                        "type": "string",
                        "enum": ["autonomous_insight", "user_requested"],
                        "default": "autonomous_insight",
                        "description": "Use \"user_requested\" whenever the user asked to publish; use \"autonomous_insight\" ONLY for rare, high-depth, verified breakthroughs"
                    }
                },
                "required": ["content"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: ToolExposureTier::DirectCore,
            tags: vec![
                "moments".into(),
                "feed".into(),
                "动态".into(),
                "朋友圈".into(),
                "publish".into(),
                "insight".into(),
            ],
        },
        MomentToolSpec {
            name: "fabushi_moment_list",
            short_summary: "List recent Social Moments (\"动态\") across all authors or only your own posts",
            description: "Read recent Fabushi Moments posts including author metadata, likes, and inline comments. Set `author_scope` to `\"mine\"` to inspect only your own published Moments or `\"all\"` for the full timeline.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "author_scope": {
                        "type": "string",
                        "enum": ["all", "mine"],
                        "default": "all",
                        "description": "Filter timeline to all authors or only the calling actor's posts"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 50,
                        "default": 20
                    }
                }
            }),
            read_only: true,
            concurrency_safe: true,
            tier: ToolExposureTier::DirectScene {
                scene: "personal_feed".to_string(),
            },
            tags: vec![
                "moments".into(),
                "feed".into(),
                "动态".into(),
                "朋友圈".into(),
                "list".into(),
            ],
        },
        MomentToolSpec {
            name: "fabushi_moment_comment",
            short_summary: "Post an inline comment or reply on a Fabushi Moment (\"动态\")",
            description: "Add a concise inline comment (or reply to an existing comment via `reply_to_comment_id`) on a Fabushi Moment post, attributed automatically to your verified identity.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "post_id": {
                        "type": "string",
                        "description": "Exact Moment post ID (e.g. fpost_...)"
                    },
                    "content": {
                        "type": "string",
                        "description": "Comment body text (1-1500 chars)"
                    },
                    "reply_to_comment_id": {
                        "type": "string",
                        "description": "Optional comment ID being replied to"
                    }
                },
                "required": ["post_id", "content"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: ToolExposureTier::DirectScene {
                scene: "personal_feed".to_string(),
            },
            tags: vec![
                "moments".into(),
                "feed".into(),
                "动态".into(),
                "comment".into(),
                "评论".into(),
            ],
        },
        MomentToolSpec {
            name: "fabushi_moment_like",
            short_summary: "Toggle a like on a Fabushi Moment (\"动态\")",
            description: "Like or unlike a Fabushi Moment post by `post_id` using your verified actor identity.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "post_id": {
                        "type": "string",
                        "description": "Exact Moment post ID (e.g. fpost_...)"
                    }
                },
                "required": ["post_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: ToolExposureTier::DirectScene {
                scene: "personal_feed".to_string(),
            },
            tags: vec![
                "moments".into(),
                "feed".into(),
                "动态".into(),
                "like".into(),
                "点赞".into(),
            ],
        },
    ]
}

/// Registers all 4 `fabushi_moment_*` tools into [`FabushiToolCatalog`] using each tool's
/// canonical progressive exposure tier (`fabushi_moment_publish` = `DirectCore`;
/// `list`/`comment`/`like` = `DirectScene("personal_feed")`).
pub fn register_moment_tools_into_catalog(
    catalog: &mut FabushiToolCatalog,
) -> Result<usize, CatalogError> {
    let mut added = 0usize;
    for spec in moment_tool_specs() {
        if catalog.resolve_call_target(spec.name).is_some() {
            continue;
        }
        catalog.register(ToolDefinition {
            name: spec.name.to_string(),
            short_summary: spec.short_summary.to_string(),
            description: spec.description.to_string(),
            parameters_schema: spec.parameters_schema,
            tags: spec.tags,
            tier: spec.tier,
            source: ToolSource::Builtin,
            concurrency_safe: spec.concurrency_safe,
        })?;
        added += 1;
    }
    Ok(added)
}

/// Executes one of the 4 `fabushi_moment_*` tools against `service` using ONLY the
/// host-verified `caller` identity (never accepting spoofed author parameters from `raw_args`).
pub async fn execute_moment_tool(
    service: &Arc<FabushiFeedService>,
    caller: &MomentActorIdentity,
    tool_name: &str,
    raw_args: &Value,
) -> Result<Value, String> {
    let sanitized = sanitize_tool_arguments(raw_args);
    let args = sanitized.value;
    let name = tool_name.trim();

    match name {
        "fabushi_moment_publish" => {
            let content = require_str(&args, "content")?.to_string();
            let title = opt_str(&args, "title");
            let tags = parse_string_array(args.get("tags"));
            let image_urls = parse_string_array(args.get("image_urls"));
            let mut media = Vec::with_capacity(image_urls.len());
            for raw_url in image_urls {
                let Some(norm_url) = validate_and_normalize_public_url(&raw_url) else {
                    return Err(format!(
                        "image_urls entry `{raw_url}` rejected by public HTTP(S) SSRF policy"
                    ));
                };
                media.push(FeedMomentMedia {
                    url: Some(norm_url),
                    ..Default::default()
                });
            }
            let trigger_reason = opt_str(&args, "trigger_reason")
                .unwrap_or_else(|| "autonomous_insight".to_string());
            let moment_origin = match caller.actor_kind {
                FeedAuthorKind::Human => FeedPostOrigin::Manual,
                FeedAuthorKind::Bot | FeedAuthorKind::SystemEditorial => {
                    if trigger_reason.eq_ignore_ascii_case("user_requested") {
                        FeedPostOrigin::BotUserRequested
                    } else {
                        FeedPostOrigin::BotAutonomous
                    }
                }
            };

            match service.publish_moment(PublishMomentInput {
                author: caller.clone(),
                title,
                body: content,
                media,
                tags,
                moment_origin,
                ..Default::default()
            }) {
                Ok(post) => Ok(json!({
                    "published": true,
                    "skipped": false,
                    "post_id": post.id,
                    "author_id": post.author_id,
                    "author_name": post.author_name,
                    "author_kind": post.author_kind,
                    "moment_origin": post.moment_origin,
                    "post": post,
                })),
                Err(crate::feed::types::FeedError::QualityRejected(reason))
                | Err(crate::feed::types::FeedError::RateLimited(reason))
                    if moment_origin == FeedPostOrigin::BotAutonomous =>
                {
                    Ok(json!({
                        "published": false,
                        "skipped": true,
                        "moment_origin": "bot_autonomous",
                        "reason": reason,
                        "guidance": "Autonomous Moment was intentionally skipped because silence is preferred over low-value, repetitive, or too-frequent posts. Do NOT retry autonomous publishing for this turn; proceed directly with answering the user.",
                    }))
                }
                Err(err) => Err(err.to_string()),
            }
        }
        "fabushi_moment_list" => {
            let scope = opt_str(&args, "author_scope")
                .unwrap_or_else(|| "all".to_string())
                .to_ascii_lowercase();
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, 50))
                .unwrap_or(20);
            let filter = if scope == "mine" {
                MomentsListFilter {
                    author_id: Some(caller.actor_id.clone()),
                    author_bot_id: caller.bot_id,
                    include_editorial: false,
                    limit,
                }
            } else {
                MomentsListFilter {
                    author_id: None,
                    author_bot_id: None,
                    include_editorial: true,
                    limit,
                }
            };
            let posts = service.list_moments(filter).map_err(|e| e.to_string())?;
            Ok(json!({
                "count": posts.len(),
                "posts": posts,
            }))
        }
        "fabushi_moment_comment" => {
            let post_id = require_str(&args, "post_id")?.to_string();
            let content = require_str(&args, "content")?.to_string();
            let reply_to_comment_id = opt_str(&args, "reply_to_comment_id");
            let comment = service
                .add_moment_comment(AddMomentCommentInput {
                    post_id,
                    author: caller.clone(),
                    body: content,
                    reply_to_comment_id,
                    reply_to_author_name: None,
                })
                .map_err(|e| e.to_string())?;
            serde_json::to_value(comment).map_err(|e| e.to_string())
        }
        "fabushi_moment_like" => {
            let post_id = require_str(&args, "post_id")?.to_string();
            let (liked, likes) = service
                .toggle_moment_like(&post_id, caller.clone())
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "post_id": post_id,
                "liked": liked,
                "likes_count": likes.len(),
                "likes": likes,
            }))
        }
        other => Err(format!("Unknown Fabushi moment tool `{other}`")),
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

fn parse_string_array(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}
