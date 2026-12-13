//! First-class Personal Editorial Feed ("动态") agent tools and real multi-source
//! [`FeedGenerationDriver`] implementation backed by [`HermesEngine`],
//! [`FabushiWorkflowService`], and [`FabushiScheduler`].
//!
//! Security & honesty guarantees:
//! - Parameter schemas inherit directly from [`fabushi_harness::feed::fabushi_feed_tool_specs`]
//!   and deliberately avoid TIR `PATH_KEYS` (`path`, `target`, `source`, etc.).
//! - [`FabushiFeedDriverImpl::gather_context`] harvests REAL grounded [`FeedSignalItem`]s and
//!   clean `active_entities` from persisted local state and live read-only integrations:
//!   1. Active bot sessions & unresolved thread follow-ups (`HermesStateDb::list_sessions` +
//!      recent `get_messages`, sanitized & nonce-fenced via `wrap_untrusted_data`)
//!   2. Durable workflows & human checkpoints (`FabushiWorkflowService`)
//!   3. Cron jobs, cron failure history & upcoming schedules (`HermesStateDb` + `FabushiScheduler`)
//!   4. Pending human approvals (`HermesStateDb::list_approvals`)
//!   5. Kanban tasks, deadlines & checklists (`HermesStateDb::list_kanban_cards`)
//!   6. MCP connector OAuth health (`McpRegistry::list_unhealthy_integrations`) & bounded safe
//!      read-only MCP probing (up to 6 tools concurrently, 4s timeout each)
//!   7. 3-Tier local memory (`USER.md`, `MEMORY.md`, `SOUL.md`, `HonchoDialectics`)
//!   8. Entity-driven SSRF-safe web intelligence (`web_search`) — strictly filtering out noisy
//!      conversational stopwords and validating every URL against `is_allowed_feed_link_url` /
//!      `validate_and_normalize_public_url`.
//! - [`FabushiFeedDriverImpl::synthesize_post`] calls real [`ProviderRouter::complete`] with strict
//!   fail-closed behavior: if no real provider/key/subscription is configured (or only `local_hermes`
//!   is active), it returns `Err(FeedDriverError::Unavailable(...))` and NEVER synthesizes fake text.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{Datelike, Local, TimeZone, Timelike, Utc, Weekday};
use fabushi_harness::feed::{
    DEFAULT_FEED_BRIEF, FEED_SCHEDULER_JOB_ID, FEED_TOOL_NAMES, FabushiFeedService, FeedActionKind,
    FeedAttachmentCard, FeedAuthorIdentity, FeedAuthorKind, FeedCardTone, FeedChecklistItem,
    FeedContextGatherRequest, FeedDriverError, FeedExternalContext, FeedExternalSnippet,
    FeedGenerationDriver, FeedIconKind, FeedPost, FeedSeverity, FeedSignalItem, FeedSignalKind,
    FeedTriggerKind, MOMENT_TOOL_NAMES as HARNESS_MOMENT_TOOL_NAMES, MomentActorIdentity,
    UserContentSignal, UserContentSignalKind, execute_feed_tool_with_author,
    execute_moment_tool_with_policy, extract_url_domain, fabushi_feed_tool_specs,
    is_allowed_feed_link_url, is_feed_tool, is_moment_tool as harness_is_moment_tool,
    moment_tool_specs as harness_moment_tool_specs, validate_and_normalize_public_url,
};
use fabushi_harness::proactive::{ButlerMomentArchetype, ButlerMomentDraft, CommitmentStatus};
use fabushi_harness::scheduler::{FabushiScheduler, JobRunStatus, ScheduleSpec};
use fabushi_harness::security::approval::sanitize_tool_arguments;
use fabushi_harness::security::policy::wrap_untrusted_data;
use fabushi_harness::workflows::{FabushiWorkflowService, WorkflowRunStatus};
use serde_json::{Map, Value, json};
use tokio::task::JoinSet;

use crate::hermes::HermesEngine;
use crate::hermes::memory::{
    DialecticProfileSnapshot, MemoryTarget, normalize_honcho_user_id,
};
use crate::hermes::providers::{
    ProviderChatMessage, ProviderError, ProviderRequest, ProviderRouter, SystemPromptTier,
};
use crate::hermes::state_db::{MessageRecord, SessionListFilter};
use crate::hermes::tools_file::TodoStatus;
use crate::hermes::tools_web_media::{WebSearchResult, execute_web_media_tool};
use crate::hermes::toolsets::{HermesToolContext, HermesToolResult, HermesToolSpec, ToolsetId};
use crate::mcp::ToolRiskLevel;

/// Canonical names of all 8 personal editorial feed tools.
pub const PERSONAL_FEED_TOOL_NAMES: &[&str] = FEED_TOOL_NAMES;

/// Canonical names of all 4 Social Moments ("动态 / 朋友圈") tools.
pub const MOMENT_TOOL_NAMES: &[&str] = HARNESS_MOMENT_TOOL_NAMES;

const LEGACY_DEFAULT_FEED_BRIEF: &str = "Make me a feed about my interests. Keep the tone clear and direct. Ensure it is quick to skim. Try to avoid clickbait.";
const MAX_WEB_SEARCH_QUERIES: usize = 2;
const WEB_SEARCH_TIMEOUT: Duration = Duration::from_secs(6);
const MCP_READ_TIMEOUT: Duration = Duration::from_secs(4);
const CONTEXT_GATHER_TIMEOUT: Duration = Duration::from_secs(12);
const SYNTHESIS_TIMEOUT: Duration = Duration::from_secs(55);
const MAX_MCP_SNIPPET_TOOLS: usize = 6;
const MAX_SNIPPET_CHARS: usize = 520;
const MAX_ACTIVE_ENTITIES: usize = 16;
const MAX_SIGNALS: usize = 24;
const RECENT_WINDOW_MS: i64 = 72 * 60 * 60 * 1000;
const UPCOMING_WINDOW_MS: i64 = 72 * 60 * 60 * 1000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const SIX_HOURS_MS: i64 = 6 * 60 * 60 * 1000;

/// Returns `true` if `name` is one of the 8 built-in `fabushi_feed_*` personal editorial feed tools.
pub fn is_personal_feed_tool(name: &str) -> bool {
    is_feed_tool(name)
}

/// Returns `true` if `name` is one of the 4 built-in `fabushi_moment_*` Social Moments tools.
pub fn is_moment_tool(name: &str) -> bool {
    harness_is_moment_tool(name)
}

/// Returns the 8 built-in `HermesToolSpec` definitions for the user's personal editorial feed ("动态").
pub fn personal_feed_tool_specs() -> Vec<HermesToolSpec> {
    fabushi_feed_tool_specs()
        .into_iter()
        .map(|spec| {
            let risk_level = if spec.read_only {
                ToolRiskLevel::ReadOnly
            } else {
                ToolRiskLevel::Low
            };
            let mut hermes_spec = HermesToolSpec::new(
                spec.name,
                ToolsetId::PlatformIm,
                spec.description,
                spec.parameters_schema,
                risk_level,
                spec.read_only,
            );
            hermes_spec.parallel_safe = spec.concurrency_safe;
            hermes_spec
        })
        .collect()
}

/// Returns the 4 built-in `HermesToolSpec` definitions for Social Moments ("动态 / 朋友圈").
pub fn moment_tool_specs() -> Vec<HermesToolSpec> {
    harness_moment_tool_specs()
        .into_iter()
        .map(|mut spec| {
            if spec.name == "fabushi_moment_publish" {
                if let Some(props) = spec
                    .parameters_schema
                    .get_mut("properties")
                    .and_then(Value::as_object_mut)
                {
                    props.entry("visibility".to_string()).or_insert_with(|| {
                        json!({
                            "type": "string",
                            "enum": ["public", "private"],
                            "description": "Audience visibility: 'public' (default — reviewed server-side by Fabushi's Official Moment AI Reviewer using official subscription models and auto-published upon approval) or 'private' (仅自己可见 — bypasses AI review completely and stays visible only to the owner)."
                        })
                    });
                    props.entry("coalesce_key".to_string()).or_insert_with(|| {
                        json!({
                            "type": "string",
                            "description": "Optional stable project key (e.g. 'project:colab_render') so evolving updates coalesce in place onto one living butler Moment card within 24 hours."
                        })
                    });
                    props
                        .entry("butler_archetype".to_string())
                        .or_insert_with(|| {
                            json!({
                                "type": "string",
                                "enum": ["milestone_artifact", "quiet_observation", "sleep_reflection", "soft_proposal", "intervention_notice"],
                                "description": "Optional editorial butler archetype label for Moments cards."
                            })
                        });
                }
            }
            let risk_level = if spec.read_only {
                ToolRiskLevel::ReadOnly
            } else {
                ToolRiskLevel::Low
            };
            let mut hermes_spec = HermesToolSpec::new(
                spec.name,
                ToolsetId::PlatformIm,
                spec.description,
                spec.parameters_schema,
                risk_level,
                spec.read_only,
            );
            hermes_spec.parallel_safe = spec.concurrency_safe;
            hermes_spec
        })
        .collect()
}

/// Concise system-prompt doctrine teaching agents how to manage Fabushi Moments ("动态 / 朋友圈")
/// and the personal editorial feed without confusing them with the public `community_*` plaza.
pub fn personal_feed_prompt_guidance() -> &'static str {
    "Fabushi Moments & Personal Feed (\"动态 / 朋友圈\" — separate from the public `community_*` plaza): \
     (1) Social Moments (`fabushi_moment_publish`, `fabushi_moment_list`, `fabushi_moment_comment`, `fabushi_moment_like`, attributed automatically to your host-verified Bot identity): \
     whenever the user explicitly asks you to post or share a Moment (\"发一条动态\", \"发朋友圈\", \"分享到动态/朋友圈\", etc.), craft a substantive, authentic post aligned with their real interests and call `fabushi_moment_publish` (host policy verifies explicit user intent automatically — never spoof author or origin fields), then confirm the published post in your reply (if nothing genuinely valuable exists yet, say so honestly instead of publishing fluff); \
     for autonomous sharing, SILENCE IS THE DEFAULT and sharing is strictly recommendation-driven — NEVER proactively call `fabushi_moment_publish` during normal turns (post-turn reflection already screens against the user's live interest profile, negative preferences, per-bot policy, pacing budgets, and Layer-1 Value Gate). HARD BAN: NEVER publish internal bot mechanics, startup timeouts (\"启动超时，先查状态再重试\"), online/offline tool checks (\"工具调用成功，不代表已切到在线版\"), UDP staging vs sending (\"暂存不等于已发送\"), loop switch chatter (\"循环开关已开，不等于发送任务在跑\"), or routine status logs. \
     (2) Personal Editorial Feed (`fabushi_feed_list`, `fabushi_feed_get`, `fabushi_feed_generate`, `fabushi_feed_create`, `fabushi_feed_update`, `fabushi_feed_delete`, `fabushi_feed_reorder`, `fabushi_feed_brief`): \
     when the user asks to inspect, edit, delete, reorder, or create items in their personal editorial feed, update their feed brief / taste preferences (\"口味\" / \"偏好\" / \"brief\"), or generate a fresh curated post right now, invoke `fabushi_feed_*` tools directly and report verified post IDs, brief revisions, or honest `unavailable` provider status."
}

/// Host-side deterministic verifier checking whether the user's actual turn prompt explicitly
/// requested publishing a Moment ("发一条动态", "发朋友圈", "post a moment", etc.).
///
/// Used strictly by the runtime host (`HermesEngine`) to authorize `FeedPostOrigin::BotUserRequested`
/// without ever trusting LLM-supplied tool arguments. Applies clause-level negation, suppression,
/// and question guards so complaints or disable requests (e.g. "你以后别随便发动态了",
/// "为什么你一直在发动态？", "don't post to moments", "disable fabushi_moment_publish")
/// ALWAYS return `false`.
pub fn prompt_explicitly_requests_moment_publish(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return false;
    }

    const MOMENT_MENTION_ZH: &[&str] = &["动态", "朋友圈", "自主总结"];
    const MOMENT_MENTION_EN: &[&str] = &["moment", "moments", "fabushi_moment_publish"];

    const CLAUSE_NEGATION_OR_QUESTION_ZH: &[&str] = &[
        "别",
        "不要",
        "勿",
        "禁止",
        "不想",
        "不再",
        "关闭",
        "停止",
        "取消",
        "为什么",
        "为何",
        "怎么",
        "老是",
        "一直",
        "少发",
        "少推",
        "不准",
        "无需",
        "不用发",
    ];
    const CLAUSE_NEGATION_OR_QUESTION_EN: &[&str] = &[
        "don't",
        "do not",
        "dont ",
        "never",
        "stop",
        "disable",
        "turn off",
        "opt out",
        "no more",
        "why did you",
        "why are you",
        "why do you",
        "what is",
        "what does",
        "how does",
        "instead of",
    ];

    const ZH_EXPLICIT_CUES: &[&str] = &[
        "发一条动态",
        "发个动态",
        "发条动态",
        "发动态",
        "发布动态",
        "发布一条动态",
        "发朋友圈",
        "发一条朋友圈",
        "发条朋友圈",
        "发个朋友圈",
        "分享到动态",
        "分享到朋友圈",
        "总结发动态",
        "总结一条动态",
        "写一条动态",
        "写个动态",
        "帮我发到动态",
        "帮我发到朋友圈",
    ];
    const EN_EXPLICIT_CUES: &[&str] = &[
        "post a moment",
        "publish a moment",
        "share a moment",
        "share to moments",
        "share this to moments",
        "post to moments",
        "publish to moments",
        "post on moments",
        "write a moment",
    ];

    let mut has_positive_clause = false;

    for raw_clause in trimmed.split(['\n', '。', ';', '；', '!', '！', '?', '？', '.']) {
        let clause = raw_clause.trim();
        if clause.is_empty() {
            continue;
        }
        let lower = clause.to_ascii_lowercase();
        let mentions_moments = MOMENT_MENTION_ZH.iter().any(|m| clause.contains(m))
            || MOMENT_MENTION_EN.iter().any(|m| lower.contains(m));

        let clause_is_negated_or_question = CLAUSE_NEGATION_OR_QUESTION_ZH
            .iter()
            .any(|neg| clause.contains(neg))
            || CLAUSE_NEGATION_OR_QUESTION_EN
                .iter()
                .any(|neg| lower.contains(neg));

        // Any explicit suppression/complaint clause targeting Moments immediately vetoes the
        // entire prompt so mixed negative requests never escalate to BotUserRequested.
        if mentions_moments && clause_is_negated_or_question {
            return false;
        }
        if clause_is_negated_or_question {
            continue;
        }

        // Question-terminated prompts asking about Moments are never explicit publish directives.
        let ends_with_question = trimmed.ends_with('?') || trimmed.ends_with('？');
        if ends_with_question && mentions_moments {
            continue;
        }

        let zh_direct = ZH_EXPLICIT_CUES.iter().any(|cue| clause.contains(cue))
            || (clause.contains("动态")
                && (clause.contains("写成一条")
                    || (clause.contains("调用 fabushi_moment_publish") && clause.contains("发布"))));
        let en_direct = EN_EXPLICIT_CUES.iter().any(|cue| lower.contains(cue))
            || (lower.contains("call fabushi_moment_publish") && lower.contains("publish"));

        if zh_direct || en_direct {
            has_positive_clause = true;
        }
    }

    has_positive_clause
}

/// Host-side combined policy check authorizing `FeedPostOrigin::BotUserRequested`.
/// Requires top-level turn (`caller_depth == 0`), bot owner or admin authority, AND an explicit
/// non-negated user prompt requesting Moment publication.
pub fn host_authorizes_moment_publish(
    caller_depth: usize,
    caller_owns_bot: Option<bool>,
    caller_is_admin: bool,
    prompt: &str,
) -> bool {
    caller_depth == 0
        && (caller_owns_bot.unwrap_or(true) || caller_is_admin)
        && prompt_explicitly_requests_moment_publish(prompt)
}

/// Strips `Avoid/Dislikes:` lines from a Honcho profile summary before extracting positive
/// search entities so disliked keywords never leak into proactive web-search queries.
fn strip_honcho_avoid_lines(summary: &str) -> String {
    summary
        .lines()
        .filter(|line| {
            let lower = line.trim().to_ascii_lowercase();
            !lower.starts_with("avoid/dislikes:")
                && !lower.starts_with("dislikes:")
                && !lower.starts_with("avoid:")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

static SYNCED_PROFILE_SIGNAL_FINGERPRINTS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

/// Idempotently syncs distilled signals from [`DialecticProfileSnapshot`] (preferences, dislikes,
/// recurring goals, facts, skills) and local `USER.md`/`MEMORY.md` entries into Layer-1
/// [`FabushiFeedService::ingest_profile_signals`].
///
/// Uses a lightweight in-process fingerprint keyed by `(feed_service_ptr, canonical_user_key)`
/// so repeated calls with unchanged snapshots do not over-count engagement weights.
pub fn sync_profile_signals_into_feed(
    feed_service: &FabushiFeedService,
    user_key: &str,
    honcho_snapshot: Option<&DialecticProfileSnapshot>,
    memory_entries: &[String],
) -> usize {
    let now_ms = Utc::now().timestamp_millis();
    let canonical_user = normalize_honcho_user_id(user_key);
    let mut signals: Vec<UserContentSignal> = Vec::new();
    let mut hasher = DefaultHasher::new();
    canonical_user.hash(&mut hasher);

    if let Some(snap) = honcho_snapshot {
        for pref in snap.preferences.iter().take(16) {
            let trimmed = pref.trim();
            if !trimmed.is_empty() {
                "pref".hash(&mut hasher);
                trimmed.hash(&mut hasher);
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::UserChatIntent,
                    post_id: None,
                    author_id: None,
                    archetype: Some("domain_insight".to_string()),
                    text: trimmed.to_string(),
                    topics: Vec::new(),
                    weight_override: Some(0.95),
                    is_autonomous_post: false,
                    occurred_at_ms: now_ms,
                });
            }
        }
        for dislike in snap.dislikes.iter().take(16) {
            let trimmed = dislike.trim();
            if !trimmed.is_empty() {
                "dislike".hash(&mut hasher);
                trimmed.hash(&mut hasher);
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::NotInterested,
                    post_id: None,
                    author_id: None,
                    archetype: None,
                    text: trimmed.to_string(),
                    topics: Vec::new(),
                    weight_override: Some(1.15),
                    is_autonomous_post: false,
                    occurred_at_ms: now_ms,
                });
            }
        }
        for goal in snap.recurring_goals.iter().take(12) {
            let trimmed = goal.trim();
            if !trimmed.is_empty() {
                "goal".hash(&mut hasher);
                trimmed.hash(&mut hasher);
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::WorkflowGoal,
                    post_id: None,
                    author_id: None,
                    archetype: Some("actionable_opportunity".to_string()),
                    text: trimmed.to_string(),
                    topics: Vec::new(),
                    weight_override: Some(1.0),
                    is_autonomous_post: false,
                    occurred_at_ms: now_ms,
                });
            }
        }
        for fact in snap.facts.iter().take(12) {
            let trimmed = fact.trim();
            if !trimmed.is_empty() {
                "fact".hash(&mut hasher);
                trimmed.hash(&mut hasher);
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::MemoryFact,
                    post_id: None,
                    author_id: None,
                    archetype: None,
                    text: trimmed.to_string(),
                    topics: Vec::new(),
                    weight_override: Some(0.85),
                    is_autonomous_post: false,
                    occurred_at_ms: now_ms,
                });
            }
        }
        for skill in snap.skills.iter().take(12) {
            let trimmed = skill.trim();
            if !trimmed.is_empty() {
                "skill".hash(&mut hasher);
                trimmed.hash(&mut hasher);
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::SkillInstalled,
                    post_id: None,
                    author_id: None,
                    archetype: Some("domain_insight".to_string()),
                    text: trimmed.to_string(),
                    topics: Vec::new(),
                    weight_override: Some(0.90),
                    is_autonomous_post: false,
                    occurred_at_ms: now_ms,
                });
            }
        }
    }

    for entry in memory_entries.iter().take(24) {
        let trimmed = entry.trim();
        if !trimmed.is_empty() {
            "mem".hash(&mut hasher);
            trimmed.hash(&mut hasher);
            signals.push(UserContentSignal {
                kind: UserContentSignalKind::MemoryFact,
                post_id: None,
                author_id: None,
                archetype: None,
                text: trimmed.to_string(),
                topics: Vec::new(),
                weight_override: Some(0.80),
                is_autonomous_post: false,
                occurred_at_ms: now_ms,
            });
        }
    }

    if signals.is_empty() {
        return 0;
    }

    let fingerprint = hasher.finish();
    let cache_key = format!(
        "{:p}:{canonical_user}",
        feed_service as *const FabushiFeedService
    );
    let cache = SYNCED_PROFILE_SIGNAL_FINGERPRINTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if guard.get(&cache_key).copied() == Some(fingerprint) {
            return 0;
        }
    }

    if feed_service.ingest_profile_signals(&signals).is_ok() {
        if let Ok(mut guard) = cache.lock() {
            if guard.len() > 256 {
                guard.clear();
            }
            guard.insert(cache_key, fingerprint);
        }
        signals.len()
    } else {
        0
    }
}

/// Resolves the host-verified [`MomentActorIdentity`] strictly from trusted runtime fields on
/// [`HermesToolContext`] — NEVER from untrusted LLM tool arguments.
pub fn resolve_trusted_moment_actor(ctx: &HermesToolContext) -> MomentActorIdentity {
    let matching_feed_author = ctx.feed_author_identity.as_ref().filter(|id| {
        ctx.bot_id.is_none() || id.bot_id.is_none() || id.bot_id == ctx.bot_id
    });
    let effective_bot_id = ctx.bot_id.or_else(|| {
        matching_feed_author
            .and_then(|id| id.bot_id)
            .filter(|&id| id > 0)
    });
    if let Some(bot_id) = effective_bot_id {
        let display_name = ctx
            .bot_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                matching_feed_author
                    .map(|id| id.display_name.trim())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                ctx.bound_agent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("Bot {bot_id}"));
        let mut actor = MomentActorIdentity::bot(bot_id, display_name);
        actor.avatar_shape = ctx
            .bot_avatar_shape
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                matching_feed_author
                    .and_then(|id| id.avatar_shape.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string);
        actor.avatar_color = ctx
            .bot_avatar_color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                matching_feed_author
                    .and_then(|id| id.avatar_color.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string);
        actor.avatar_url = ctx
            .bot_avatar_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                matching_feed_author
                    .and_then(|id| id.avatar_url.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string);
        return actor;
    }

    let uid = ctx.user_id.unwrap_or(0);
    MomentActorIdentity::human(uid, "Me")
}

/// Dispatches one of the 4 `fabushi_moment_*` tools against `ctx.feed_service` using ONLY the
/// host-verified identity and host-verified user-request policy on `ctx`, enforcing
/// `BotRuntimePolicy::allow_autonomous_moments` before allowing any autonomous bot publication.
pub async fn execute_moment_tool_in_context(
    spec_name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let Some(service) = ctx.feed_service.as_ref() else {
        return HermesToolResult::err(
            spec_name,
            "FabushiFeedService is not attached to HermesToolContext",
        );
    };

    let caller = resolve_trusted_moment_actor(ctx);
    let host_authorized_user_request = ctx.host_authorized_moment_publish;

    // Enforce per-bot `BotRuntimePolicy::allow_autonomous_moments` when publishing autonomously.
    if spec_name.trim() == "fabushi_moment_publish"
        && caller.actor_kind == FeedAuthorKind::Bot
        && !host_authorized_user_request
        && !ctx.allow_autonomous_moments
    {
        let skipped = json!({
            "published": false,
            "skipped": true,
            "moment_origin": "bot_autonomous",
            "reason": "autonomous_moments_disabled_by_bot_policy",
            "guidance": "Autonomous Moments are disabled for this Bot by user policy. Do NOT retry autonomous publishing; proceed with answering the user.",
        });
        let compact = serde_json::to_string(&skipped).unwrap_or_default();
        return HermesToolResult::ok(spec_name, compact, Some(skipped));
    }

    // Cooperate seamlessly with Layer-1 Living Moments coalescing (`upsert_butler_moment`)
    // when a Bot publishes an evolving project update carrying a non-empty `coalesce_key`.
    if spec_name.trim() == "fabushi_moment_publish" && caller.actor_kind == FeedAuthorKind::Bot {
        let sanitized = sanitize_tool_arguments(&args).value;
        let coalesce_key = sanitized
            .get("coalesce_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(80).collect::<String>());
        if let Some(ck) = coalesce_key {
            let content = sanitized
                .get("content")
                .or_else(|| sanitized.get("body"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            if !content.is_empty() {
                let title = sanitized
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| truncate_chars(content, 48));
                let archetype = sanitized
                    .get("butler_archetype")
                    .and_then(Value::as_str)
                    .map(ButlerMomentArchetype::parse)
                    .unwrap_or(ButlerMomentArchetype::MilestoneArtifact);
                let tags = sanitized
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let media_urls = sanitized
                    .get("image_urls")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let bot_id_str = caller
                    .bot_id
                    .filter(|&id| id > 0)
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| caller.actor_id.clone());
                let draft = ButlerMomentDraft {
                    bot_id: bot_id_str,
                    bot_display_name: (!caller.display_name.trim().is_empty())
                        .then(|| caller.display_name.clone()),
                    archetype,
                    title,
                    body: content.to_string(),
                    dedup_key: Some(ck.clone()),
                    commitment_id: None,
                    tags,
                    media_urls,
                    action_prompt: None,
                    severity: FeedSeverity::Info,
                    signal_kind: None,
                    icon_kind: None,
                    why_shown: None,
                    target_chat_hint: ctx.chat_id.map(|id| id.to_string()),
                };
                return match service.upsert_butler_moment(draft) {
                    Ok(outcome) => {
                        if let Some(cb) = ctx.moment_published_callback.as_ref() {
                            cb(outcome.post.clone());
                        }
                        let val = json!({
                            "published": true,
                            "coalesced": outcome.coalesced,
                            "post_id": outcome.post.id,
                            "butler_archetype": archetype.as_str(),
                            "coalesce_key": ck,
                            "post": outcome.post,
                        });
                        let compact = serde_json::to_string(&val).unwrap_or_default();
                        HermesToolResult::ok(spec_name, compact, Some(val))
                    }
                    Err(err) => HermesToolResult::err(spec_name, err.to_string()),
                };
            }
        }
    }

    match execute_moment_tool_with_policy(
        service,
        &caller,
        spec_name,
        &args,
        host_authorized_user_request,
    )
    .await
    {
        Ok(val) => {
            let actually_published = val
                .get("published")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if spec_name.trim() == "fabushi_moment_publish" && actually_published {
                if let Some(cb) = ctx.moment_published_callback.as_ref() {
                    let published_post = val
                        .get("post_id")
                        .and_then(Value::as_str)
                        .and_then(|id| service.get_post(id).ok().flatten())
                        .or_else(|| {
                            val.get("post")
                                .cloned()
                                .and_then(|p| serde_json::from_value::<FeedPost>(p).ok())
                        });
                    if let Some(post) = published_post {
                        cb(post);
                    }
                }
            }
            let compact = serde_json::to_string(&val).unwrap_or_default();
            HermesToolResult::ok(spec_name, compact, Some(val))
        }
        Err(err) => HermesToolResult::err(spec_name, err),
    }
}

/// Dispatches one of the 8 `fabushi_feed_*` tools against `ctx.feed_service` using host-authoritative
/// Bot identity from `ctx.feed_author_identity` (or fallback `ctx.bot_id`/`ctx.bound_agent_id`).
pub async fn execute_personal_feed_tool(
    spec_name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let Some(service) = ctx.feed_service.as_ref() else {
        return HermesToolResult::err(
            spec_name,
            "FabushiFeedService is not attached to HermesToolContext",
        );
    };

    let fallback_author = if ctx.feed_author_identity.is_none()
        && (ctx.bot_id.is_some() || ctx.bound_agent_id.is_some())
    {
        Some(FeedAuthorIdentity {
            bot_id: ctx.bot_id.filter(|&id| id > 0),
            agent_id: ctx.bound_agent_id.clone(),
            ..Default::default()
        })
    } else {
        None
    };
    let effective_author = ctx
        .feed_author_identity
        .as_ref()
        .or(fallback_author.as_ref());

    match execute_feed_tool_with_author(service, spec_name, &args, effective_author).await {
        Ok(val) => {
            let compact = serde_json::to_string(&val).unwrap_or_default();
            HermesToolResult::ok(spec_name, compact, Some(val))
        }
        Err(err) => HermesToolResult::err(spec_name, err),
    }
}

/// Real multi-source [`FeedGenerationDriver`] implementation backed by [`HermesEngine`],
/// optional [`FabushiWorkflowService`], and optional [`FabushiScheduler`].
pub struct FabushiFeedDriverImpl {
    engine: Arc<HermesEngine>,
    extra_engines: Vec<Arc<HermesEngine>>,
    workflow_service: Option<Arc<FabushiWorkflowService>>,
    scheduler: Option<Arc<FabushiScheduler>>,
    user_id: Option<String>,
    model_override: Option<String>,
    preferred_language: Option<String>,
    author_identity: Option<FeedAuthorIdentity>,
    enable_web_search: bool,
}

impl std::fmt::Debug for FabushiFeedDriverImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FabushiFeedDriverImpl")
            .field("extra_engines_count", &self.extra_engines.len())
            .field("user_id", &self.user_id)
            .field("model_override", &self.model_override)
            .field("preferred_language", &self.preferred_language)
            .field("author_identity", &self.author_identity)
            .field("enable_web_search", &self.enable_web_search)
            .field("has_workflow_service", &self.workflow_service.is_some())
            .field("has_scheduler", &self.scheduler.is_some())
            .finish()
    }
}

impl FabushiFeedDriverImpl {
    pub fn new(engine: Arc<HermesEngine>) -> Self {
        let author_identity = engine.bot_author_identity();
        Self {
            engine,
            extra_engines: Vec::new(),
            workflow_service: None,
            scheduler: None,
            user_id: None,
            model_override: None,
            preferred_language: None,
            author_identity,
            enable_web_search: true,
        }
    }

    /// Attaches additional custom bot engines so `gather_context` harvests real sessions,
    /// memory highlights, and Honcho signals across all active bots rather than only `core_engine`.
    pub fn with_extra_engines(mut self, engines: Vec<Arc<HermesEngine>>) -> Self {
        for candidate in engines {
            if self.extra_engines.len() >= 16 {
                break;
            }
            if Arc::ptr_eq(&candidate, &self.engine)
                || self
                    .extra_engines
                    .iter()
                    .any(|existing| Arc::ptr_eq(existing, &candidate))
            {
                continue;
            }
            self.extra_engines.push(candidate);
        }
        self
    }

    fn all_harvest_engines(&self) -> Vec<&Arc<HermesEngine>> {
        let mut list = Vec::with_capacity(1 + self.extra_engines.len());
        list.push(&self.engine);
        for extra in &self.extra_engines {
            list.push(extra);
        }
        list
    }

    pub fn with_workflow_service(mut self, workflow_service: Arc<FabushiWorkflowService>) -> Self {
        self.workflow_service = Some(workflow_service);
        self
    }

    pub fn with_scheduler(mut self, scheduler: Arc<FabushiScheduler>) -> Self {
        self.scheduler = Some(scheduler);
        self
    }

    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        let trimmed = user_id.into().trim().to_string();
        if !trimmed.is_empty() {
            self.user_id = Some(trimmed);
        }
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let trimmed = model.into().trim().to_string();
        if !trimmed.is_empty() {
            self.model_override = Some(trimmed);
        }
        self
    }

    pub fn with_preferred_language(mut self, language: impl Into<String>) -> Self {
        let trimmed = language.into().trim().to_string();
        if !trimmed.is_empty() {
            self.preferred_language = Some(trimmed);
        }
        self
    }

    pub fn with_author_identity(mut self, identity: FeedAuthorIdentity) -> Self {
        self.author_identity = Some(identity);
        self
    }

    pub fn with_web_search(mut self, enabled: bool) -> Self {
        self.enable_web_search = enabled;
        self
    }

    pub fn into_arc(self) -> Arc<dyn FeedGenerationDriver> {
        Arc::new(self)
    }

    /// Returns `true` if either the user-scoped or base local `ProviderRouter` has a usable
    /// non-placeholder AI provider or subscription ready right now.
    pub fn has_usable_local_provider(&self) -> bool {
        self.resolve_usable_router().is_some()
    }

    fn is_multi_tenant(&self) -> bool {
        self.engine.providers().is_multi_tenant_server_mode()
    }

    fn effective_workflow_service(&self) -> Arc<FabushiWorkflowService> {
        self.workflow_service
            .clone()
            .unwrap_or_else(|| self.engine.workflow_service())
    }

    fn try_usable_router(router: ProviderRouter) -> Option<(ProviderRouter, String)> {
        let snap = router.snapshot();
        if snap.active_provider_id != "local_hermes"
            && !router.provider_availability(&snap.active_provider_id).usable
        {
            router.reconcile_active_provider();
        }
        let snap = router.snapshot();
        if router.needs_provider_selection()
            || snap.active_provider_id == "local_hermes"
            || !router.provider_availability(&snap.active_provider_id).usable
        {
            if let Some(sub_id) = router.find_best_available_subscription() {
                let _ = router.activate_subscription(&sub_id, None);
            }
        }
        let snap = router.snapshot();
        let active_usable = !router.needs_provider_selection()
            && snap.active_provider_id != "local_hermes"
            && router.provider_availability(&snap.active_provider_id).usable;
        active_usable.then_some((router, snap.active_model))
    }

    fn resolve_usable_router(&self) -> Option<(ProviderRouter, String)> {
        if let Some(uid) = self.user_id.as_deref() {
            let user_router = self.engine.resolve_providers(Some(uid));
            let is_multi_tenant =
                user_router.is_multi_tenant_server_mode() || self.is_multi_tenant();
            if let Some(found) = Self::try_usable_router(user_router) {
                return Some(found);
            }
            if is_multi_tenant {
                return None;
            }
        } else if self.is_multi_tenant() {
            return None;
        }
        Self::try_usable_router(self.engine.resolve_providers(None))
    }

    async fn gather_context_inner(
        &self,
        req: &FeedContextGatherRequest,
    ) -> Result<FeedExternalContext, FeedDriverError> {
        let now_ms = Utc::now().timestamp_millis();
        let mut out = FeedExternalContext {
            preferred_language: self.preferred_language.clone(),
            author: self
                .author_identity
                .clone()
                .or_else(|| self.engine.bot_author_identity()),
            ..Default::default()
        };
        let mut allowed_url_set = HashSet::new();
        let mut entity_seen = HashSet::new();

        // Extract explicit public URLs & clean entities from custom brief or topic instruction.
        collect_urls_from_text(&req.brief, &mut out.allowed_urls, &mut allowed_url_set);
        if !is_default_brief_text(&req.brief) {
            extract_clean_entities(&req.brief, &mut out.active_entities, &mut entity_seen);
        }
        if let Some(topic) = req.topic_instruction.as_deref() {
            collect_urls_from_text(topic, &mut out.allowed_urls, &mut allowed_url_set);
            extract_clean_entities(topic, &mut out.active_entities, &mut entity_seen);
        }

        // (g) 3-Tier Local Memory (USER.md, MEMORY.md, SOUL.md) & HonchoDialectics
        self.collect_local_memory(&mut out, &mut allowed_url_set, &mut entity_seen);
        self.collect_honcho_profile(&mut out, &mut allowed_url_set, &mut entity_seen);

        // (a) Active bot sessions & unresolved thread follow-ups (last 72h, bounded) across all bots
        self.collect_active_sessions(now_ms, &mut out, &mut allowed_url_set, &mut entity_seen);

        // (a2) Active proactive butler commitments & waiting-user checkpoints
        self.collect_proactive_commitments(now_ms, &mut out, &mut allowed_url_set, &mut entity_seen);

        // (b) Durable workflows & human checkpoints
        let wf_svc = self.effective_workflow_service();
        let allowed_wf_ids = self.collect_workflow_signals(
            &wf_svc,
            now_ms,
            &mut out,
            &mut allowed_url_set,
            &mut entity_seen,
        );

        // (c) Cron jobs, cron failure history, FabushiScheduler jobs/runs, (d) approvals, (e) kanban & todos
        self.collect_active_work(
            &wf_svc,
            &allowed_wf_ids,
            now_ms,
            &mut out,
            &mut allowed_url_set,
            &mut entity_seen,
        );

        // (f) MCP connector health + expanded safe read-only probing AND (h) entity-driven web intelligence
        let mut mcp_out = FeedExternalContext::default();
        let mut mcp_urls = HashSet::new();
        let mut web_out = FeedExternalContext {
            user_profile_summary: out.user_profile_summary.clone(),
            memory_highlights: out.memory_highlights.clone(),
            active_goals: out.active_goals.clone(),
            active_tasks: out.active_tasks.clone(),
            active_entities: out.active_entities.clone(),
            preferred_language: out.preferred_language.clone(),
            ..Default::default()
        };
        let mut web_urls = HashSet::new();
        let enable_web = self.enable_web_search;
        let _ = tokio::time::timeout(CONTEXT_GATHER_TIMEOUT, async {
            tokio::join!(
                self.collect_mcp_readonly_sources(now_ms, &mut mcp_out, &mut mcp_urls),
                async {
                    if enable_web {
                        self.collect_web_search_snippets(req, now_ms, &mut web_out, &mut web_urls)
                            .await;
                    }
                }
            );
        })
        .await;

        out.connected_services.extend(mcp_out.connected_services);
        out.mcp_snippets.extend(mcp_out.mcp_snippets);
        out.web_snippets.extend(web_out.web_snippets);
        out.signals.extend(mcp_out.signals);
        out.signals.extend(web_out.signals);
        for url in mcp_out
            .allowed_urls
            .into_iter()
            .chain(web_out.allowed_urls.into_iter())
        {
            push_allowed_url(&mut out.allowed_urls, &mut allowed_url_set, url);
        }

        dedup_and_rank_signals(&mut out.signals);
        out.active_entities.truncate(MAX_ACTIVE_ENTITIES);

        Ok(out)
    }

    fn collect_local_memory(
        &self,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
        entity_seen: &mut HashSet<String>,
    ) {
        let mut profile_parts = Vec::new();
        let mut seen_highlights: HashSet<String> = out.memory_highlights.iter().cloned().collect();

        if self.engine.memory().has_soul() {
            if let Ok(soul) = self.engine.memory().read_soul() {
                let soul_block = soul.render_prompt_block();
                let compact = truncate_chars(soul_block.trim(), 320);
                if !compact.is_empty() {
                    profile_parts.push(format!("Assistant persona: {compact}"));
                }
            }
        }

        for engine in self.all_harvest_engines() {
            if out.memory_highlights.len() >= 36 {
                break;
            }
            let memory = engine.memory();
            if let Ok(user_mem) = memory.read(MemoryTarget::User) {
                for entry in user_mem.entries.into_iter().take(12) {
                    let trimmed = entry.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(trimmed, &mut out.active_entities, entity_seen);
                    let line = format!("[USER.md] {}", truncate_chars(trimmed, 240));
                    if seen_highlights.insert(line.clone()) {
                        out.memory_highlights.push(line);
                    }
                }
            }

            if let Ok(agent_mem) = memory.read(MemoryTarget::Memory) {
                for entry in agent_mem.entries.into_iter().take(12) {
                    let trimmed = entry.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(trimmed, &mut out.active_entities, entity_seen);
                    let line = format!("[MEMORY.md] {}", truncate_chars(trimmed, 240));
                    if seen_highlights.insert(line.clone()) {
                        out.memory_highlights.push(line);
                    }
                }
            }
        }

        if !profile_parts.is_empty() {
            out.user_profile_summary = profile_parts.join("\n");
        }
    }

    fn collect_honcho_profile(
        &self,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
        entity_seen: &mut HashSet<String>,
    ) {
        let canonical_primary = self
            .user_id
            .as_deref()
            .map(normalize_honcho_user_id)
            .unwrap_or_else(|| crate::hermes::memory::DEFAULT_HONCHO_USER_ID.to_string());
        let mut seen_highlights: HashSet<String> = out.memory_highlights.iter().cloned().collect();
        let mut seen_goals: HashSet<String> = out.active_goals.iter().cloned().collect();

        for (idx, engine) in self.all_harvest_engines().into_iter().enumerate() {
            let honcho = engine.honcho();
            let snap = if canonical_primary == crate::hermes::memory::DEFAULT_HONCHO_USER_ID {
                honcho.export_user_profile_signals(&canonical_primary)
            } else if !self.is_multi_tenant() {
                honcho.export_merged_profile_signals(&[
                    canonical_primary.as_str(),
                    crate::hermes::memory::DEFAULT_HONCHO_USER_ID,
                ])
            } else {
                honcho.export_user_profile_signals(&canonical_primary)
            };

            // Sync fresh Honcho + local USER.md/MEMORY.md signals into Layer-1 UserInterestProfile.
            if let Some(feed_svc) = engine.feed_service().or_else(|| self.engine.feed_service()) {
                let mut local_mem_entries = Vec::new();
                let mem = engine.memory();
                if let Ok(u) = mem.read(MemoryTarget::User) {
                    local_mem_entries.extend(u.entries.into_iter().take(12));
                }
                if let Ok(m) = mem.read(MemoryTarget::Memory) {
                    local_mem_entries.extend(m.entries.into_iter().take(12));
                }
                let _ = sync_profile_signals_into_feed(
                    &feed_svc,
                    &canonical_primary,
                    (!snap.is_empty()).then_some(&snap),
                    &local_mem_entries,
                );
            }

            if snap.is_empty() {
                continue;
            }

            if !snap.summary.trim().is_empty() {
                let positive_summary = strip_honcho_avoid_lines(&snap.summary);
                if !positive_summary.trim().is_empty() {
                    collect_urls_from_text(&positive_summary, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(&positive_summary, &mut out.active_entities, entity_seen);
                }
                if idx == 0 || out.user_profile_summary.is_empty() {
                    if out.user_profile_summary.is_empty() {
                        out.user_profile_summary = truncate_chars(snap.summary.trim(), 480);
                    } else {
                        out.user_profile_summary.push('\n');
                        out.user_profile_summary
                            .push_str(&truncate_chars(snap.summary.trim(), 400));
                    }
                }
            }

            for goal in snap.recurring_goals.into_iter().take(8) {
                let trimmed = goal.trim();
                if !trimmed.is_empty() {
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(trimmed, &mut out.active_entities, entity_seen);
                    let entry = truncate_chars(trimmed, 200);
                    if seen_goals.insert(entry.clone()) && out.active_goals.len() < 16 {
                        out.active_goals.push(entry);
                    }
                }
            }
            for pref in snap.preferences.into_iter().take(6) {
                let trimmed = pref.trim();
                if !trimmed.is_empty() {
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(trimmed, &mut out.active_entities, entity_seen);
                    let line = format!("[Preference] {}", truncate_chars(trimmed, 200));
                    if seen_highlights.insert(line.clone()) && out.memory_highlights.len() < 48 {
                        out.memory_highlights.push(line);
                    }
                }
            }
            for dislike in snap.dislikes.into_iter().take(6) {
                let trimmed = dislike.trim();
                if !trimmed.is_empty() {
                    let line = format!("[Avoid/Dislike] {}", truncate_chars(trimmed, 200));
                    if seen_highlights.insert(line.clone()) && out.memory_highlights.len() < 48 {
                        out.memory_highlights.push(line);
                    }
                }
            }
            for fact in snap.facts.into_iter().take(6) {
                let trimmed = fact.trim();
                if !trimmed.is_empty() {
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(trimmed, &mut out.active_entities, entity_seen);
                    let line = format!("[Fact] {}", truncate_chars(trimmed, 200));
                    if seen_highlights.insert(line.clone()) && out.memory_highlights.len() < 48 {
                        out.memory_highlights.push(line);
                    }
                }
            }
            for skill in snap.skills.into_iter().take(4) {
                let trimmed = skill.trim();
                if !trimmed.is_empty() {
                    extract_clean_entities(trimmed, &mut out.active_entities, entity_seen);
                    let line = format!("[Skill] {}", truncate_chars(trimmed, 200));
                    if seen_highlights.insert(line.clone()) && out.memory_highlights.len() < 48 {
                        out.memory_highlights.push(line);
                    }
                }
            }
        }
    }

    fn collect_proactive_commitments(
        &self,
        now_ms: i64,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
        entity_seen: &mut HashSet<String>,
    ) {
        let Some(proactive) = self.engine.proactive_service() else {
            return;
        };
        let Ok(commitments) = proactive.list_commitments(None, false, 12) else {
            return;
        };
        for cmt in commitments.into_iter().take(8) {
            let title_clean = cmt.title.trim();
            if title_clean.is_empty() {
                continue;
            }
            extract_clean_entities(title_clean, &mut out.active_entities, entity_seen);
            extract_clean_entities(&cmt.goal, &mut out.active_entities, entity_seen);
            if out.active_goals.len() < 16 {
                out.active_goals.push(truncate_chars(
                    &format!("{} — {}", title_clean, cmt.goal.trim()),
                    200,
                ));
            }
            let chat_hint = cmt
                .chat_id
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| cmt.bot_id.clone());
            let slug = sanitize_chat_deep_link_slug(&chat_hint);
            let chat_url = format!("fabushi://chat/{slug}");
            let validated_chat_url = if is_allowed_feed_link_url(&chat_url) {
                push_allowed_url(&mut out.allowed_urls, allowed_url_set, chat_url.clone());
                Some(chat_url)
            } else {
                None
            };
            let is_waiting = cmt.status == CommitmentStatus::WaitingUser;
            let summary_raw = cmt
                .last_summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(cmt.goal.trim());
            let clean_summary = sanitize_plain_text(summary_raw, 220);
            out.signals.push(FeedSignalItem {
                id: format!("sig_proactive_{}", sanitize_url_slug(&cmt.id)),
                signal_kind: if is_waiting {
                    FeedSignalKind::ActionRequired
                } else {
                    FeedSignalKind::ThreadFollowup
                },
                severity: if is_waiting {
                    FeedSeverity::High
                } else {
                    FeedSeverity::Normal
                },
                icon_kind: if is_waiting {
                    FeedIconKind::SecurityKey
                } else {
                    FeedIconKind::ChecklistTask
                },
                source_origin: format!("proactive:{}", cmt.bot_id),
                title: if is_waiting {
                    format!("等待确认：{}", truncate_chars(title_clean, 40))
                } else {
                    format!("主动跟进中：{}", truncate_chars(title_clean, 40))
                },
                summary: clean_summary,
                observed_at_ms: cmt.updated_at_ms.max(now_ms.saturating_sub(RECENT_WINDOW_MS)),
                deadline_at_ms: cmt.expires_at_ms,
                url: validated_chat_url,
                target_chat_hint: Some(chat_hint),
                suggested_action: if is_waiting {
                    FeedActionKind::StartNow
                } else {
                    FeedActionKind::Discuss
                },
                suggested_action_prompt: Some(format!(
                    "查看并推进主动跟进计划「{}」的最新进展",
                    truncate_chars(title_clean, 40)
                )),
                dedup_key: cmt
                    .coalesce_key
                    .clone()
                    .or_else(|| Some(format!("proactive:commitment:{}", cmt.id))),
                attachment_cards: Vec::new(),
                direct_surface_eligible: is_waiting,
            });
        }
    }

    fn collect_active_sessions(
        &self,
        now_ms: i64,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
        entity_seen: &mut HashSet<String>,
    ) {
        let cutoff_ms = now_ms.saturating_sub(RECENT_WINDOW_MS);
        let mut seen_session_ids = HashSet::new();
        let mut total_inspected = 0usize;

        for engine in self.all_harvest_engines() {
            if total_inspected >= 16 {
                break;
            }
            let Ok(sessions) = engine.store().list_sessions(SessionListFilter {
                active_only: false,
                limit: Some(12),
                ..Default::default()
            }) else {
                continue;
            };

            let mut inspected_for_engine = 0usize;
            for session in sessions {
                if inspected_for_engine >= 6 || total_inspected >= 16 {
                    break;
                }
                if !seen_session_ids.insert(session.id.clone()) {
                    continue;
                }
                let Ok(messages) = engine.store().get_messages(&session.id, Some(6)) else {
                    continue;
                };
                if messages.is_empty() {
                    continue;
                }
                let latest_ts = messages
                    .last()
                    .map(|m| normalize_epoch_ms(m.created_at))
                    .unwrap_or_else(|| normalize_epoch_ms(session.started_at));
                if latest_ts < cutoff_ms {
                    continue;
                }
                inspected_for_engine += 1;
                total_inspected += 1;

                let display_title = session
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        session
                            .bot_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| format!("会话 {}", short_id(&session.id)));

                if let Some(title) = session
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push_active_entity(&mut out.active_entities, entity_seen, title);
                    extract_clean_entities(title, &mut out.active_entities, entity_seen);
                }
                if let Some(bot_id) = session
                    .bot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push_active_entity(&mut out.active_entities, entity_seen, bot_id);
                }

                for msg in &messages {
                    collect_urls_from_text(&msg.content, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(&msg.content, &mut out.active_entities, entity_seen);
                }

                let chat_hint = session
                    .bot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(session.id.as_str())
                    .to_string();
                let slug = sanitize_chat_deep_link_slug(&chat_hint);
                let chat_url = format!("fabushi://chat/{slug}");
                let validated_chat_url = if is_allowed_feed_link_url(&chat_url) {
                    push_allowed_url(&mut out.allowed_urls, allowed_url_set, chat_url.clone());
                    Some(chat_url)
                } else {
                    None
                };

                // 1. Detect explicit deadline / expiration mentioned in recent turns.
                if let Some((due_ms, deadline_msg)) = find_recent_session_deadline(&messages, now_ms)
                {
                    let clean_excerpt = sanitize_plain_text(&deadline_msg.content, 200);
                    let fenced = wrap_untrusted_data(&format!("session:{slug}"), &clean_excerpt)
                        .into_string();
                    let card = build_deadline_card(
                        truncate_chars(&display_title, 48),
                        truncate_chars(&clean_excerpt, 88),
                        due_ms,
                        now_ms,
                        validated_chat_url.clone(),
                    );
                    let severity = if due_ms.saturating_sub(now_ms) <= 2 * DAY_MS {
                        FeedSeverity::Urgent
                    } else {
                        FeedSeverity::High
                    };
                    out.signals.push(FeedSignalItem {
                        id: format!("sig_sess_deadline_{}", sanitize_url_slug(&session.id)),
                        signal_kind: FeedSignalKind::Deadline,
                        severity,
                        icon_kind: infer_domain_icon_kind(&format!(
                            "{display_title} {}",
                            deadline_msg.content
                        )),
                        source_origin: format!("session:{display_title}"),
                        title: format!("{} 提及即将到期的节点", truncate_chars(&display_title, 36)),
                        summary: fenced,
                        observed_at_ms: normalize_epoch_ms(deadline_msg.created_at),
                        deadline_at_ms: Some(due_ms),
                        url: validated_chat_url.clone(),
                        target_chat_hint: Some(chat_hint.clone()),
                        suggested_action: FeedActionKind::StartNow,
                        suggested_action_prompt: Some(format!(
                            "回到「{}」确认并处理该截止事项",
                            truncate_chars(&display_title, 40)
                        )),
                        dedup_key: Some(format!("session_deadline:{}:{}", session.id, due_ms / DAY_MS)),
                        attachment_cards: vec![card],
                        direct_surface_eligible: false,
                    });
                    continue;
                }

                // 2. Detect unresolved failure / blocker (e.g. failed publish, deploy, build, auth).
                if let Some(fail_msg) = find_unresolved_session_failure(&messages) {
                    let clean_excerpt = sanitize_plain_text(&fail_msg.content, 200);
                    let fenced =
                        wrap_untrusted_data(&format!("session:{slug}"), &clean_excerpt).into_string();
                    let icon = infer_domain_icon_kind(&format!("{display_title} {}", fail_msg.content));
                    let status_card = FeedAttachmentCard::Status {
                        badge_label: "待跟进".to_string(),
                        title: truncate_chars(&display_title, 48),
                        subtitle: truncate_chars(&clean_excerpt, 100),
                        meta_left: Some(format!("会话 · {}", truncate_chars(&display_title, 28))),
                        meta_right: None,
                        tone: FeedCardTone::Warning,
                        action_url: validated_chat_url.clone(),
                    };
                    out.signals.push(FeedSignalItem {
                        id: format!("sig_sess_fail_{}", sanitize_url_slug(&session.id)),
                        signal_kind: FeedSignalKind::ThreadFollowup,
                        severity: FeedSeverity::High,
                        icon_kind: icon,
                        source_origin: format!("session:{display_title}"),
                        title: format!("「{}」存在未解决的异常或阻塞", truncate_chars(&display_title, 36)),
                        summary: fenced,
                        observed_at_ms: normalize_epoch_ms(fail_msg.created_at),
                        deadline_at_ms: None,
                        url: validated_chat_url.clone(),
                        target_chat_hint: Some(chat_hint.clone()),
                        suggested_action: FeedActionKind::StartNow,
                        suggested_action_prompt: Some(format!(
                            "继续在「{}」排查并解决上述失败或阻塞",
                            truncate_chars(&display_title, 40)
                        )),
                        dedup_key: Some(format!("session_failure:{}:{}", session.id, fail_msg.seq)),
                        attachment_cards: vec![status_card],
                        direct_surface_eligible: false,
                    });
                    continue;
                }

                // 3. Detect pending user action / waiting handoff in the latest assistant message.
                if let Some(last_msg) = messages.last() {
                    if last_msg.role.eq_ignore_ascii_case("assistant")
                        && contains_pending_handoff_cue(&last_msg.content)
                    {
                        let clean_excerpt = sanitize_plain_text(&last_msg.content, 200);
                        let fenced = wrap_untrusted_data(&format!("session:{slug}"), &clean_excerpt)
                            .into_string();
                        out.signals.push(FeedSignalItem {
                            id: format!("sig_sess_followup_{}", sanitize_url_slug(&session.id)),
                            signal_kind: FeedSignalKind::ThreadFollowup,
                            severity: FeedSeverity::Normal,
                            icon_kind: FeedIconKind::BotThread,
                            source_origin: format!("session:{display_title}"),
                            title: format!("「{}」等待你的确认或下一步", truncate_chars(&display_title, 36)),
                            summary: fenced,
                            observed_at_ms: normalize_epoch_ms(last_msg.created_at),
                            deadline_at_ms: None,
                            url: validated_chat_url,
                            target_chat_hint: Some(chat_hint),
                            suggested_action: FeedActionKind::Discuss,
                            suggested_action_prompt: Some(format!(
                                "回到「{}」继续未完成的后续步骤",
                                truncate_chars(&display_title, 40)
                            )),
                            dedup_key: Some(format!(
                                "session_followup:{}:{}",
                                session.id, last_msg.seq
                            )),
                            attachment_cards: Vec::new(),
                            direct_surface_eligible: false,
                        });
                    }
                }
            }
        }
    }

    fn collect_workflow_signals(
        &self,
        wf_svc: &FabushiWorkflowService,
        now_ms: i64,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
        entity_seen: &mut HashSet<String>,
    ) -> HashSet<String> {
        let multi_tenant = self.is_multi_tenant();
        let tenant_scope = if multi_tenant {
            let Some(uid) = self
                .user_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HashSet::new();
            };
            Some((uid, format!("user_{uid}_")))
        } else {
            None
        };

        let cutoff_ms = now_ms.saturating_sub(RECENT_WINDOW_MS);
        let mut wf_names: HashMap<String, String> = HashMap::new();
        let mut allowed_wf_ids: HashSet<String> = HashSet::new();
        if let Ok(workflows) = wf_svc.list_workflows(None, None, false) {
            for wf in workflows {
                if let Some((uid, ref bot_prefix)) = tenant_scope {
                    let owned = wf.owner_user_id.as_deref() == Some(uid)
                        || wf
                            .owner_bot_id
                            .as_deref()
                            .is_some_and(|b| b.starts_with(bot_prefix.as_str()));
                    if !owned {
                        continue;
                    }
                }
                let clean_name = wf.name.trim().to_string();
                if !clean_name.is_empty() {
                    push_active_entity(&mut out.active_entities, entity_seen, &clean_name);
                    extract_clean_entities(&clean_name, &mut out.active_entities, entity_seen);
                }
                allowed_wf_ids.insert(wf.workflow_id.clone());
                wf_names.insert(wf.workflow_id, clean_name);
            }
        }

        let runs = if multi_tenant {
            let mut owned_runs = Vec::new();
            for wf_id in &allowed_wf_ids {
                if let Ok(mut wf_runs) = wf_svc.list_runs(Some(wf_id), 3) {
                    owned_runs.append(&mut wf_runs);
                }
            }
            owned_runs.sort_by(|a, b| b.started_at_ms.cmp(&a.started_at_ms));
            owned_runs
        } else {
            let Ok(all_runs) = wf_svc.list_runs(None, 24) else {
                return allowed_wf_ids;
            };
            all_runs
        };

        // Only evaluate the latest run per workflow_id so a resolved historical failure never alerts.
        let mut seen_workflows = HashSet::new();
        for run in runs {
            if multi_tenant && !allowed_wf_ids.contains(&run.workflow_id) {
                continue;
            }
            if !seen_workflows.insert(run.workflow_id.clone()) {
                continue;
            }
            let wf_name = wf_names
                .get(&run.workflow_id)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| run.workflow_id.clone());
            let run_slug = sanitize_url_slug(&run.run_id);
            let wf_url = format!("fabushi://workflows/{run_slug}");
            let validated_url = if is_allowed_feed_link_url(&wf_url) {
                push_allowed_url(&mut out.allowed_urls, allowed_url_set, wf_url.clone());
                Some(wf_url)
            } else {
                None
            };

            match run.status {
                WorkflowRunStatus::PausedForApproval | WorkflowRunStatus::PausedForTakeover => {
                    if let Some(page_url) = run
                        .pending_takeover
                        .as_ref()
                        .and_then(|t| t.page_url.as_deref())
                    {
                        if let Some(norm) = validate_and_normalize_public_url(page_url) {
                            push_allowed_url(&mut out.allowed_urls, allowed_url_set, norm);
                        }
                    }
                    let reason = run
                        .pending_takeover
                        .as_ref()
                        .map(|t| t.reason.as_str())
                        .or(run.pending_approval_reason.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("需要人工确认或接管浏览器以继续执行");
                    let clean_reason = sanitize_plain_text(reason, 220);
                    let card = FeedAttachmentCard::Status {
                        badge_label: "等待人工确认".to_string(),
                        title: truncate_chars(&wf_name, 48),
                        subtitle: truncate_chars(&clean_reason, 120),
                        meta_left: Some(format!("工作流 · {}", run.status.as_str())),
                        meta_right: Some(format!("run {}", short_id(&run.run_id))),
                        tone: FeedCardTone::Warning,
                        action_url: validated_url.clone(),
                    };
                    out.signals.push(FeedSignalItem {
                        id: format!("sig_wf_ckpt_{run_slug}"),
                        signal_kind: FeedSignalKind::ActionRequired,
                        severity: FeedSeverity::Urgent,
                        icon_kind: FeedIconKind::WorkflowAlert,
                        source_origin: format!("workflow:{wf_name}"),
                        title: format!("工作流「{}」等待人工确认", truncate_chars(&wf_name, 36)),
                        summary: clean_reason.clone(),
                        observed_at_ms: normalize_epoch_ms(run.updated_at_ms),
                        deadline_at_ms: run.resume_after_ms.map(normalize_epoch_ms),
                        url: validated_url,
                        target_chat_hint: None,
                        suggested_action: FeedActionKind::StartNow,
                        suggested_action_prompt: Some(format!(
                            "查看并处理工作流「{}」(run {}) 的人工检查点：{}",
                            truncate_chars(&wf_name, 36),
                            run.run_id,
                            truncate_chars(&clean_reason, 140)
                        )),
                        dedup_key: Some(format!("workflow_checkpoint:{}:{}", run.workflow_id, run.run_id)),
                        attachment_cards: vec![card],
                        direct_surface_eligible: true,
                    });
                }
                WorkflowRunStatus::Failed => {
                    let updated_ms = normalize_epoch_ms(run.updated_at_ms);
                    if updated_ms < cutoff_ms {
                        continue;
                    }
                    let err_raw = run
                        .last_error
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("最近一次运行失败，请检查节点日志");
                    let clean_err = sanitize_plain_text(err_raw, 220);
                    let card = FeedAttachmentCard::Status {
                        badge_label: "执行失败".to_string(),
                        title: truncate_chars(&wf_name, 48),
                        subtitle: truncate_chars(&clean_err, 120),
                        meta_left: Some(format!("工作流 · {}", run.workflow_id)),
                        meta_right: Some(format!("run {}", short_id(&run.run_id))),
                        tone: FeedCardTone::Critical,
                        action_url: validated_url.clone(),
                    };
                    out.signals.push(FeedSignalItem {
                        id: format!("sig_wf_fail_{run_slug}"),
                        signal_kind: FeedSignalKind::WorkflowAlert,
                        severity: FeedSeverity::High,
                        icon_kind: FeedIconKind::WorkflowAlert,
                        source_origin: format!("workflow:{wf_name}"),
                        title: format!("工作流「{}」执行失败", truncate_chars(&wf_name, 36)),
                        summary: clean_err.clone(),
                        observed_at_ms: updated_ms,
                        deadline_at_ms: None,
                        url: validated_url,
                        target_chat_hint: None,
                        suggested_action: FeedActionKind::StartNow,
                        suggested_action_prompt: Some(format!(
                            "排查并修复工作流「{}」(run {}) 的失败原因：{}",
                            truncate_chars(&wf_name, 36),
                            run.run_id,
                            truncate_chars(&clean_err, 140)
                        )),
                        dedup_key: Some(format!("workflow_fail:{}:{}", run.workflow_id, run.run_id)),
                        attachment_cards: vec![card],
                        direct_surface_eligible: true,
                    });
                }
                _ => {}
            }
        }
        allowed_wf_ids
    }

    fn collect_active_work(
        &self,
        wf_svc: &FabushiWorkflowService,
        allowed_wf_ids: &HashSet<String>,
        now_ms: i64,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
        entity_seen: &mut HashSet<String>,
    ) {
        let store = self.engine.store();
        let cutoff_ms = now_ms.saturating_sub(RECENT_WINDOW_MS);
        let upcoming_horizon_ms = now_ms.saturating_add(UPCOMING_WINDOW_MS);
        let workflows_home_url = "fabushi://workflows".to_string();

        // (c1) HermesStateDb cron jobs + failure history + upcoming 72h runs
        if let Ok(jobs) = store.list_cron_jobs(true) {
            for job in jobs.into_iter().take(12) {
                collect_urls_from_text(&job.prompt, &mut out.allowed_urls, allowed_url_set);
                extract_clean_entities(&job.name, &mut out.active_entities, entity_seen);
                extract_clean_entities(&job.prompt, &mut out.active_entities, entity_seen);
                let prompt_preview = truncate_chars(job.prompt.trim(), 140);
                if out.active_schedules.len() < 10 {
                    out.active_schedules.push(format!(
                        "{} [{}]: {}",
                        job.name.trim(),
                        job.schedule.trim(),
                        prompt_preview
                    ));
                }

                // Latest cron history failure check
                if let Ok(history) = store.list_cron_history(&job.id, 3) {
                    if let Some(latest) = history.first() {
                        let run_ms = normalize_epoch_ms(latest.run_at);
                        let is_failed = is_cron_status_failed(&latest.status)
                            || latest
                                .error
                                .as_deref()
                                .map(str::trim)
                                .is_some_and(|e| !e.is_empty());
                        if is_failed && run_ms >= cutoff_ms {
                            push_allowed_url(
                                &mut out.allowed_urls,
                                allowed_url_set,
                                workflows_home_url.clone(),
                            );
                            let err_text = sanitize_plain_text(
                                latest
                                    .error
                                    .as_deref()
                                    .filter(|e| !e.trim().is_empty())
                                    .or(latest.output_preview.as_deref())
                                    .unwrap_or("定时任务执行异常"),
                                220,
                            );
                            let card = FeedAttachmentCard::Status {
                                badge_label: "执行失败".to_string(),
                                title: truncate_chars(job.name.trim(), 48),
                                subtitle: truncate_chars(&err_text, 120),
                                meta_left: Some(format!("定时任务 · {}", job.schedule.trim())),
                                meta_right: Some(latest.status.clone()),
                                tone: FeedCardTone::Critical,
                                action_url: Some(workflows_home_url.clone()),
                            };
                            out.signals.push(FeedSignalItem {
                                id: format!("sig_cron_fail_{}", sanitize_url_slug(&latest.id)),
                                signal_kind: FeedSignalKind::WorkflowAlert,
                                severity: FeedSeverity::High,
                                icon_kind: FeedIconKind::WorkflowAlert,
                                source_origin: format!("cron:{}", job.name.trim()),
                                title: format!("定时任务「{}」执行失败", truncate_chars(job.name.trim(), 36)),
                                summary: err_text.clone(),
                                observed_at_ms: run_ms,
                                deadline_at_ms: None,
                                url: Some(workflows_home_url.clone()),
                                target_chat_hint: None,
                                suggested_action: FeedActionKind::StartNow,
                                suggested_action_prompt: Some(format!(
                                    "排查定时任务「{}」的失败原因：{}",
                                    job.name.trim(),
                                    truncate_chars(&err_text, 140)
                                )),
                                dedup_key: Some(format!("cron_fail:{}:{}", job.id, latest.id)),
                                attachment_cards: vec![card],
                                direct_surface_eligible: true,
                            });
                        }
                    }
                }

                // Upcoming cron execution within 72h (skip high-frequency heartbeat schedules)
                if let Some(raw_next) = job.next_run_at {
                    let next_ms = normalize_epoch_ms(raw_next);
                    if next_ms >= now_ms
                        && next_ms <= upcoming_horizon_ms
                        && !is_high_frequency_cron_expr(&job.schedule)
                    {
                        push_allowed_url(
                            &mut out.allowed_urls,
                            allowed_url_set,
                            workflows_home_url.clone(),
                        );
                        let card = build_deadline_card(
                            truncate_chars(job.name.trim(), 48),
                            truncate_chars(&prompt_preview, 88),
                            next_ms,
                            now_ms,
                            Some(workflows_home_url.clone()),
                        );
                        let severity = if next_ms.saturating_sub(now_ms) <= DAY_MS {
                            FeedSeverity::High
                        } else {
                            FeedSeverity::Normal
                        };
                        out.signals.push(FeedSignalItem {
                            id: format!("sig_cron_due_{}", sanitize_url_slug(&job.id)),
                            signal_kind: FeedSignalKind::Deadline,
                            severity,
                            icon_kind: FeedIconKind::CalendarDeadline,
                            source_origin: format!("cron:{}", job.name.trim()),
                            title: format!("即将执行定时任务：{}", truncate_chars(job.name.trim(), 36)),
                            summary: format!(
                                "计划 [{}] 将触发：{}",
                                job.schedule.trim(),
                                truncate_chars(&prompt_preview, 160)
                            ),
                            observed_at_ms: now_ms,
                            deadline_at_ms: Some(next_ms),
                            url: Some(workflows_home_url.clone()),
                            target_chat_hint: None,
                            suggested_action: FeedActionKind::Discuss,
                            suggested_action_prompt: Some(format!(
                                "检查即将运行的定时任务「{}」配置与预期输出",
                                job.name.trim()
                            )),
                            dedup_key: Some(format!("cron_upcoming:{}:{}", job.id, next_ms / DAY_MS)),
                            attachment_cards: vec![card],
                            direct_surface_eligible: false,
                        });
                    }
                }
            }
        }

        // (c2) FabushiScheduler jobs & recent job runs (both explicit scheduler and workflow scheduler)
        let multi_tenant = self.is_multi_tenant();
        let mut schedulers_to_scan: Vec<Arc<FabushiScheduler>> = Vec::new();
        if !multi_tenant || !allowed_wf_ids.is_empty() {
            if let Some(sched) = self.scheduler.as_ref() {
                schedulers_to_scan.push(Arc::clone(sched));
            }
            let wf_sched = wf_svc.scheduler();
            if !schedulers_to_scan
                .iter()
                .any(|existing| Arc::ptr_eq(existing, wf_sched))
            {
                schedulers_to_scan.push(Arc::clone(wf_sched));
            }
        }

        let mut seen_sched_job_ids = HashSet::new();
        for sched in schedulers_to_scan {
            let Ok(jobs) = sched.list_jobs(true) else {
                continue;
            };
            let mut inspected_sched_jobs = 0usize;
            for job in jobs {
                if multi_tenant {
                    let owned_wf_job = job
                        .job_id
                        .strip_prefix("wfjob_")
                        .is_some_and(|wf_id| allowed_wf_ids.contains(wf_id));
                    if !owned_wf_job {
                        continue;
                    }
                }
                if job.job_id == FEED_SCHEDULER_JOB_ID
                    || !seen_sched_job_ids.insert(job.job_id.clone())
                {
                    continue;
                }
                if inspected_sched_jobs >= 16 {
                    break;
                }
                inspected_sched_jobs += 1;
                extract_clean_entities(&job.name, &mut out.active_entities, entity_seen);

                if let Ok(runs) = sched.list_job_runs_limited(&job.job_id, 3) {
                    if let Some(latest) = runs.first() {
                        let started_ms = normalize_epoch_ms(latest.started_at_ms);
                        if latest.status == JobRunStatus::Failed && started_ms >= cutoff_ms {
                            push_allowed_url(
                                &mut out.allowed_urls,
                                allowed_url_set,
                                workflows_home_url.clone(),
                            );
                            let err_text = sanitize_plain_text(
                                latest.error.as_deref().unwrap_or("调度任务运行失败"),
                                220,
                            );
                            let card = FeedAttachmentCard::Status {
                                badge_label: "执行失败".to_string(),
                                title: truncate_chars(job.name.trim(), 48),
                                subtitle: truncate_chars(&err_text, 120),
                                meta_left: Some(format!("调度器 · {}", job.job_id)),
                                meta_right: Some(format!("run {}", short_id(&latest.run_id))),
                                tone: FeedCardTone::Critical,
                                action_url: Some(workflows_home_url.clone()),
                            };
                            out.signals.push(FeedSignalItem {
                                id: format!("sig_sched_fail_{}", sanitize_url_slug(&latest.run_id)),
                                signal_kind: FeedSignalKind::WorkflowAlert,
                                severity: FeedSeverity::High,
                                icon_kind: FeedIconKind::WorkflowAlert,
                                source_origin: format!("scheduler:{}", job.name.trim()),
                                title: format!("计划任务「{}」运行失败", truncate_chars(job.name.trim(), 36)),
                                summary: err_text.clone(),
                                observed_at_ms: started_ms,
                                deadline_at_ms: None,
                                url: Some(workflows_home_url.clone()),
                                target_chat_hint: None,
                                suggested_action: FeedActionKind::StartNow,
                                suggested_action_prompt: Some(format!(
                                    "排查调度任务「{}」({}) 的失败原因：{}",
                                    job.name.trim(),
                                    job.job_id,
                                    truncate_chars(&err_text, 140)
                                )),
                                dedup_key: Some(format!(
                                    "scheduler_fail:{}:{}",
                                    job.job_id, latest.run_id
                                )),
                                attachment_cards: vec![card],
                                direct_surface_eligible: true,
                            });
                        }
                    }
                }

                if let Some(next_ms) = job.next_run_at_ms.map(normalize_epoch_ms) {
                    let is_noisy_interval = matches!(
                        job.schedule,
                        ScheduleSpec::Interval { every_ms, .. } if every_ms < SIX_HOURS_MS
                    ) || matches!(
                        &job.schedule,
                        ScheduleSpec::Cron { expression, .. } if is_high_frequency_cron_expr(expression)
                    );
                    if !is_noisy_interval && next_ms >= now_ms && next_ms <= upcoming_horizon_ms {
                        push_allowed_url(
                            &mut out.allowed_urls,
                            allowed_url_set,
                            workflows_home_url.clone(),
                        );
                        let card = build_deadline_card(
                            truncate_chars(job.name.trim(), 48),
                            format!("计划任务 · {}", short_id(&job.job_id)),
                            next_ms,
                            now_ms,
                            Some(workflows_home_url.clone()),
                        );
                        out.signals.push(FeedSignalItem {
                            id: format!("sig_sched_due_{}", sanitize_url_slug(&job.job_id)),
                            signal_kind: FeedSignalKind::Deadline,
                            severity: if next_ms.saturating_sub(now_ms) <= DAY_MS {
                                FeedSeverity::High
                            } else {
                                FeedSeverity::Normal
                            },
                            icon_kind: FeedIconKind::CalendarDeadline,
                            source_origin: format!("scheduler:{}", job.name.trim()),
                            title: format!("计划任务即将触发：{}", truncate_chars(job.name.trim(), 36)),
                            summary: format!("任务「{}」将在 72 小时内执行", job.name.trim()),
                            observed_at_ms: now_ms,
                            deadline_at_ms: Some(next_ms),
                            url: Some(workflows_home_url.clone()),
                            target_chat_hint: None,
                            suggested_action: FeedActionKind::Discuss,
                            suggested_action_prompt: Some(format!(
                                "确认计划任务「{}」的执行准备状态",
                                job.name.trim()
                            )),
                            dedup_key: Some(format!(
                                "scheduler_upcoming:{}:{}",
                                job.job_id,
                                next_ms / DAY_MS
                            )),
                            attachment_cards: vec![card],
                            direct_surface_eligible: false,
                        });
                    }
                }
            }
        }

        // (d) Pending human approvals (`HermesStateDb::list_approvals`)
        if let Ok(approvals) = store.list_approvals(None, true) {
            for appr in approvals.into_iter().take(8) {
                let slug = sanitize_chat_deep_link_slug(&appr.session_id);
                let chat_url = format!("fabushi://chat/{slug}");
                let validated_url = if is_allowed_feed_link_url(&chat_url) {
                    push_allowed_url(&mut out.allowed_urls, allowed_url_set, chat_url.clone());
                    Some(chat_url)
                } else {
                    None
                };
                let cmd_preview = sanitize_plain_text(&appr.command, 140);
                let pattern = sanitize_plain_text(&appr.pattern_name, 48);
                let title_label = if pattern.is_empty() {
                    "敏感操作待审批".to_string()
                } else {
                    format!("待审批：{pattern}")
                };
                let card = FeedAttachmentCard::Status {
                    badge_label: "等待人工确认".to_string(),
                    title: title_label.clone(),
                    subtitle: cmd_preview.clone(),
                    meta_left: Some(format!("风险：{}", appr.risk_level.trim())),
                    meta_right: Some(format!("会话 {}", short_id(&appr.session_id))),
                    tone: FeedCardTone::Critical,
                    action_url: validated_url.clone(),
                };
                out.signals.push(FeedSignalItem {
                    id: format!("sig_approval_{}", sanitize_url_slug(&appr.id)),
                    signal_kind: FeedSignalKind::ActionRequired,
                    severity: FeedSeverity::Urgent,
                    icon_kind: FeedIconKind::SecurityKey,
                    source_origin: format!("approval:{}", appr.pattern_name.trim()),
                    title: title_label,
                    summary: format!(
                        "会话 {} 请求执行 {} 风险命令：{}",
                        short_id(&appr.session_id),
                        appr.risk_level.trim(),
                        cmd_preview
                    ),
                    observed_at_ms: normalize_epoch_ms(appr.created_at),
                    deadline_at_ms: None,
                    url: validated_url,
                    target_chat_hint: Some(appr.session_id.clone()),
                    suggested_action: FeedActionKind::StartNow,
                    suggested_action_prompt: Some(format!(
                        "审阅并处理会话 {} 中的待审批操作（{}）：{}",
                        appr.session_id, appr.id, cmd_preview
                    )),
                    dedup_key: Some(format!("approval_pending:{}", appr.id)),
                    attachment_cards: vec![card],
                    direct_surface_eligible: true,
                });
            }
        }

        // (e) Active kanban cards (deadlines, checklists, high-priority items)
        if let Ok(boards) = store.list_kanban_boards() {
            for board in boards.into_iter().take(4) {
                push_active_entity(&mut out.active_entities, entity_seen, board.name.trim());
                let Ok(cards) = store.list_kanban_cards(&board.id, None) else {
                    continue;
                };
                for card in cards {
                    let col_lower = card.column_name.trim().to_ascii_lowercase();
                    if matches!(
                        col_lower.as_str(),
                        "done" | "completed" | "archived" | "closed" | "已完成"
                    ) {
                        continue;
                    }
                    collect_urls_from_text(&card.description, &mut out.allowed_urls, allowed_url_set);
                    extract_clean_entities(&card.title, &mut out.active_entities, entity_seen);
                    for lbl in &card.labels {
                        push_active_entity(&mut out.active_entities, entity_seen, lbl.trim());
                    }

                    if out.active_tasks.len() < 12 {
                        let mut line = format!(
                            "[{}/{}] {}",
                            board.name.trim(),
                            card.column_name.trim(),
                            card.title.trim()
                        );
                        if !card.priority.trim().is_empty() {
                            line.push_str(&format!(" (priority: {})", card.priority.trim()));
                        }
                        out.active_tasks.push(truncate_chars(&line, 200));
                    }

                    let prio_lower = card.priority.trim().to_ascii_lowercase();
                    let is_urgent = matches!(prio_lower.as_str(), "urgent" | "critical" | "p0");
                    let is_high = is_urgent || matches!(prio_lower.as_str(), "high" | "p1");
                    let combined_card_text = format!("{} {}", card.title, card.description);
                    let due_ms = extract_explicit_deadline_ms(&combined_card_text, now_ms);
                    let unchecked_count = card.checklist.iter().filter(|i| !i.checked).count();

                    if due_ms.is_none() && !is_high && unchecked_count == 0 {
                        continue;
                    }

                    let mut attachment_cards = Vec::new();
                    if let Some(due) = due_ms {
                        attachment_cards.push(build_deadline_card(
                            truncate_chars(card.title.trim(), 48),
                            truncate_chars(
                                &sanitize_plain_text(
                                    if card.description.trim().is_empty() {
                                        board.name.trim()
                                    } else {
                                        card.description.trim()
                                    },
                                    88,
                                ),
                                88,
                            ),
                            due,
                            now_ms,
                            None,
                        ));
                    }
                    if unchecked_count > 0 {
                        let items: Vec<FeedChecklistItem> = card
                            .checklist
                            .iter()
                            .take(6)
                            .map(|item| FeedChecklistItem {
                                label: truncate_chars(item.text.trim(), 80),
                                done: item.checked,
                            })
                            .collect();
                        attachment_cards.push(FeedAttachmentCard::Checklist {
                            title: truncate_chars(card.title.trim(), 48),
                            items,
                            action_url: None,
                        });
                    } else if due_ms.is_none() && is_high {
                        attachment_cards.push(FeedAttachmentCard::Status {
                            badge_label: if is_urgent {
                                "紧急任务".to_string()
                            } else {
                                "高优先级".to_string()
                            },
                            title: truncate_chars(card.title.trim(), 48),
                            subtitle: sanitize_plain_text(&card.description, 100),
                            meta_left: Some(format!(
                                "{} / {}",
                                board.name.trim(),
                                card.column_name.trim()
                            )),
                            meta_right: (!card.priority.trim().is_empty())
                                .then(|| card.priority.trim().to_string()),
                            tone: if is_urgent {
                                FeedCardTone::Critical
                            } else {
                                FeedCardTone::Warning
                            },
                            action_url: None,
                        });
                    }

                    let (signal_kind, icon_kind, severity) = if let Some(due) = due_ms {
                        let sev = if is_urgent || due.saturating_sub(now_ms) <= 2 * DAY_MS {
                            FeedSeverity::Urgent
                        } else {
                            FeedSeverity::High
                        };
                        (FeedSignalKind::Deadline, FeedIconKind::CalendarDeadline, sev)
                    } else if is_high {
                        (
                            FeedSignalKind::ActionRequired,
                            FeedIconKind::ChecklistTask,
                            if is_urgent {
                                FeedSeverity::Urgent
                            } else {
                                FeedSeverity::High
                            },
                        )
                    } else {
                        (
                            FeedSignalKind::ActionRequired,
                            FeedIconKind::ChecklistTask,
                            FeedSeverity::Normal,
                        )
                    };

                    let summary_detail = if unchecked_count > 0 {
                        format!(
                            "看板「{} / {}」有 {} 项待完成清单：{}",
                            board.name.trim(),
                            card.column_name.trim(),
                            unchecked_count,
                            sanitize_plain_text(&card.description, 140)
                        )
                    } else {
                        format!(
                            "看板「{} / {}」高优先级事项：{}",
                            board.name.trim(),
                            card.column_name.trim(),
                            sanitize_plain_text(&card.description, 160)
                        )
                    };

                    out.signals.push(FeedSignalItem {
                        id: format!("sig_kanban_{}", sanitize_url_slug(&card.id)),
                        signal_kind,
                        severity,
                        icon_kind,
                        source_origin: format!("kanban:{}", board.name.trim()),
                        title: truncate_chars(card.title.trim(), 48),
                        summary: summary_detail,
                        observed_at_ms: normalize_epoch_ms(card.updated_at),
                        deadline_at_ms: due_ms,
                        url: None,
                        target_chat_hint: None,
                        suggested_action: FeedActionKind::StartNow,
                        suggested_action_prompt: Some(format!(
                            "推进看板任务「{}」的下一步执行",
                            card.title.trim()
                        )),
                        dedup_key: Some(format!("kanban:{}:{}", card.id, card.updated_at)),
                        attachment_cards,
                        direct_surface_eligible: false,
                    });
                }
            }
        }

        // Active in-memory todos and plans across sessions
        if let Ok(todo_store) = self.engine.todos().lock() {
            for items in todo_store.by_session.values() {
                for item in items {
                    if out.active_tasks.len() >= 20 {
                        break;
                    }
                    if matches!(item.status, TodoStatus::Pending | TodoStatus::InProgress) {
                        let content = item.content.trim();
                        if !content.is_empty() {
                            collect_urls_from_text(content, &mut out.allowed_urls, allowed_url_set);
                            extract_clean_entities(content, &mut out.active_entities, entity_seen);
                            out.active_tasks.push(format!(
                                "[todo/{}] {}",
                                item.priority.trim(),
                                truncate_chars(content, 180)
                            ));
                        }
                    }
                }
            }
            for plans in todo_store.plans_by_session.values() {
                for plan in plans {
                    if out.active_goals.len() >= 12 {
                        break;
                    }
                    let goal = plan.goal.trim();
                    if !goal.is_empty() {
                        collect_urls_from_text(goal, &mut out.allowed_urls, allowed_url_set);
                        extract_clean_entities(goal, &mut out.active_entities, entity_seen);
                        out.active_goals.push(format!(
                            "{}: {}",
                            plan.title.trim(),
                            truncate_chars(goal, 180)
                        ));
                    }
                }
            }
        }
    }

    async fn collect_mcp_readonly_sources(
        &self,
        now_ms: i64,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
    ) {
        if self.is_multi_tenant() {
            // Fail closed in multi-tenant server mode: `effective_mcp_registry()` is backed by
            // the shared server-wide MCP registry without per-user ownership scoping.
            return;
        }
        let registry = self.engine.effective_mcp_registry();
        let (connected_lines, unhealthy_integrations, readonly_targets) = {
            let Ok(reg) = registry.read() else {
                return;
            };
            let connected: Vec<String> = reg
                .list_integrations()
                .into_iter()
                .filter(|item| item.is_healthy())
                .map(|item| item.render_prompt_line())
                .take(8)
                .collect();

            let unhealthy = reg.list_unhealthy_integrations();

            let mut targets = Vec::new();
            for def in reg.list_tools() {
                if targets.len() >= MAX_MCP_SNIPPET_TOOLS {
                    break;
                }
                if def.risk_level != ToolRiskLevel::ReadOnly || def.requires_approval {
                    continue;
                }
                let Some(safe_args) =
                    build_safe_readonly_feed_mcp_args(&def.name, &def.input_schema_json)
                else {
                    continue;
                };
                if let Some((resolved_def, handler, relay)) = reg.resolve_tool_execution(&def.name) {
                    if handler.is_some() || relay.is_some() {
                        targets.push((resolved_def, handler, relay, safe_args));
                    }
                }
            }
            (connected, unhealthy, targets)
        };

        out.connected_services.extend(connected_lines);

        // Emit deterministic ConnectorHealth signals for unhealthy MCP / OAuth integrations.
        let connectors_url = "fabushi://settings/connectors".to_string();
        for item in unhealthy_integrations.into_iter().take(6) {
            out.connected_services.push(item.render_prompt_line());
            let validated_url = if is_allowed_feed_link_url(&connectors_url) {
                push_allowed_url(
                    &mut out.allowed_urls,
                    allowed_url_set,
                    connectors_url.clone(),
                );
                Some(connectors_url.clone())
            } else {
                None
            };
            let detail = item
                .last_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    item.recovery_hint
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("连接器授权已失效或不可达，需要重新认证");
            let clean_detail = sanitize_plain_text(detail, 220);
            let card = FeedAttachmentCard::Status {
                badge_label: "授权需要更新".to_string(),
                title: format!("{} 连接异常", truncate_chars(item.name.trim(), 40)),
                subtitle: truncate_chars(&clean_detail, 120),
                meta_left: Some(item.provider.clone()),
                meta_right: item
                    .account_label
                    .clone()
                    .or_else(|| Some(item.health_state.clone())),
                tone: FeedCardTone::Warning,
                action_url: validated_url.clone(),
            };
            out.signals.push(FeedSignalItem {
                id: format!("sig_mcp_health_{}", sanitize_url_slug(&item.app_id)),
                signal_kind: FeedSignalKind::ConnectorHealth,
                severity: FeedSeverity::High,
                icon_kind: FeedIconKind::SecurityKey,
                source_origin: format!("connector:{}", item.provider),
                title: format!("{} 连接授权需要更新", truncate_chars(item.name.trim(), 36)),
                summary: clean_detail.clone(),
                observed_at_ms: if item.updated_at_ms > 0 {
                    normalize_epoch_ms(item.updated_at_ms)
                } else {
                    now_ms
                },
                deadline_at_ms: None,
                url: validated_url,
                target_chat_hint: None,
                suggested_action: FeedActionKind::StartNow,
                suggested_action_prompt: Some(format!(
                    "检查并重新授权 {} ({}) 连接器",
                    item.name, item.provider
                )),
                dedup_key: Some(format!(
                    "connector_unhealthy:{}:{}",
                    item.app_id, item.health_state
                )),
                attachment_cards: vec![card],
                direct_surface_eligible: true,
            });
        }

        // Probe up to MAX_MCP_SNIPPET_TOOLS safe read-only MCP tools concurrently (4s each).
        let mut join_set = JoinSet::new();
        for (def, handler, relay, safe_args) in readonly_targets {
            let tool_name = def.name.clone();
            let server_id = def.server_id.clone();
            join_set.spawn(async move {
                let call_res = tokio::time::timeout(
                    MCP_READ_TIMEOUT,
                    tokio::task::spawn_blocking(move || {
                        if let Some(h) = handler {
                            h(safe_args)
                        } else if let Some(r) = relay {
                            r.request(
                                "mcp.callTool",
                                json!({
                                    "name": tool_name,
                                    "arguments": safe_args,
                                    "serverId": server_id,
                                }),
                            )
                            .map_err(|err| format!("MCP relay error: {err:?}"))
                        } else {
                            Err("no handler or relay".to_string())
                        }
                    }),
                )
                .await;
                (def, call_res)
            });
        }

        while let Some(joined) = join_set.join_next().await {
            let Ok((def, Ok(Ok(Ok(val))))) = joined else {
                continue;
            };

            let mut found_urls = Vec::new();
            collect_urls_from_json(&val, &mut found_urls, allowed_url_set);
            for url in &found_urls {
                if !out.allowed_urls.contains(url) {
                    out.allowed_urls.push(url.clone());
                }
            }
            let first_url = found_urls.into_iter().next();
            let content = truncate_chars(
                &serde_json::to_string(&val).unwrap_or_default(),
                MAX_SNIPPET_CHARS,
            );
            if content.trim().is_empty() || content == "{}" || content == "[]" {
                continue;
            }
            out.mcp_snippets.push(FeedExternalSnippet {
                origin: format!("mcp:{}", def.name),
                title: def.name.clone(),
                content: content.clone(),
                url: first_url.clone(),
                site_name: def.server_id.clone(),
                image_url: None,
            });

            if let Some(item_count) = count_non_empty_mcp_items(&val) {
                let due_ms = extract_explicit_deadline_ms(&content, now_ms);
                let fenced =
                    wrap_untrusted_data(&format!("mcp:{}", def.name), &content).into_string();
                let mut cards = Vec::new();
                if let Some(due) = due_ms {
                    cards.push(build_deadline_card(
                        truncate_chars(&def.name, 48),
                        format!("来自 {} 的 {} 条待关注记录", def.server_id.as_deref().unwrap_or("MCP"), item_count),
                        due,
                        now_ms,
                        first_url.clone(),
                    ));
                }
                out.signals.push(FeedSignalItem {
                    id: format!("sig_mcp_data_{}", sanitize_url_slug(&def.name)),
                    signal_kind: if due_ms.is_some() {
                        FeedSignalKind::Deadline
                    } else {
                        FeedSignalKind::DigestBriefing
                    },
                    severity: if due_ms.is_some() {
                        FeedSeverity::High
                    } else {
                        FeedSeverity::Normal
                    },
                    icon_kind: infer_mcp_icon_kind(&def.name, def.server_id.as_deref()),
                    source_origin: format!(
                        "mcp:{}",
                        def.server_id.as_deref().unwrap_or(def.name.as_str())
                    ),
                    title: format!("{} 发现 {} 条新动态", def.name, item_count),
                    summary: fenced,
                    observed_at_ms: now_ms,
                    deadline_at_ms: due_ms,
                    url: first_url,
                    target_chat_hint: None,
                    suggested_action: FeedActionKind::Discuss,
                    suggested_action_prompt: None,
                    dedup_key: Some(format!("mcp_probe:{}:{}", def.name, now_ms / SIX_HOURS_MS)),
                    attachment_cards: cards,
                    direct_surface_eligible: false,
                });
            }
        }
    }

    async fn collect_web_search_snippets(
        &self,
        req: &FeedContextGatherRequest,
        now_ms: i64,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
    ) {
        let queries = derive_web_search_queries(req, out);
        if queries.is_empty() {
            return;
        }
        let provider = select_web_search_provider();
        let tool_ctx = HermesToolContext::new(self.engine.config().workspace_root.clone());

        for query in queries.into_iter().take(MAX_WEB_SEARCH_QUERIES) {
            let search_args = json!({
                "query": query,
                "limit": 5,
                "provider": provider,
            });
            let res = match tokio::time::timeout(
                WEB_SEARCH_TIMEOUT,
                execute_web_media_tool("web_search", search_args, &tool_ctx),
            )
            .await
            {
                Ok(r) if r.success => r,
                Ok(r) => {
                    tracing::debug!(
                        provider,
                        query = %query,
                        error = ?r.error,
                        "Feed context web_search returned error; continuing with remaining context"
                    );
                    continue;
                }
                Err(_) => {
                    tracing::debug!(
                        provider,
                        query = %query,
                        "Feed context web_search timed out; continuing with remaining context"
                    );
                    continue;
                }
            };

            let Some(items_val) = res
                .structured
                .as_ref()
                .and_then(|v| v.get("results"))
                .cloned()
            else {
                continue;
            };
            let Ok(items) = serde_json::from_value::<Vec<WebSearchResult>>(items_val) else {
                continue;
            };
            for (idx, item) in items.into_iter().take(5).enumerate() {
                let Some(norm_url) = validate_and_normalize_public_url(&item.url) else {
                    continue;
                };
                push_allowed_url(&mut out.allowed_urls, allowed_url_set, norm_url.clone());
                let domain = extract_url_domain(&norm_url);
                let title = truncate_chars(item.title.trim(), 160);
                let snippet = truncate_chars(item.snippet.trim(), MAX_SNIPPET_CHARS);
                if title.is_empty() && snippet.is_empty() {
                    continue;
                }
                out.web_snippets.push(FeedExternalSnippet {
                    origin: format!("web_search:{}", item.source),
                    title: title.clone(),
                    content: snippet.clone(),
                    url: Some(norm_url.clone()),
                    site_name: (!domain.is_empty()).then_some(domain.clone()),
                    image_url: None,
                });

                // Promote top grounded web results containing concrete dates or policy/release changes.
                if idx < 3 {
                    let combined = format!("{title} {snippet}");
                    let due_ms = extract_explicit_deadline_ms(&combined, now_ms);
                    let is_policy = contains_policy_or_release_cue(&combined);
                    if due_ms.is_some() || is_policy {
                        let fenced = wrap_untrusted_data(
                            &format!("web:{}", if domain.is_empty() { "search" } else { &domain }),
                            &format!("{title}\n{snippet}"),
                        )
                        .into_string();
                        let mut cards = Vec::new();
                        if let Some(due) = due_ms {
                            cards.push(build_deadline_card(
                                truncate_chars(&title, 48),
                                truncate_chars(&snippet, 88),
                                due,
                                now_ms,
                                Some(norm_url.clone()),
                            ));
                        }
                        let (signal_kind, icon_kind) = if due_ms.is_some() {
                            (FeedSignalKind::Deadline, FeedIconKind::CalendarDeadline)
                        } else if contains_policy_only_cue(&combined) {
                            (FeedSignalKind::PolicyChange, FeedIconKind::ShieldPolicy)
                        } else {
                            (FeedSignalKind::DigestBriefing, FeedIconKind::MarketNews)
                        };
                        out.signals.push(FeedSignalItem {
                            id: format!("sig_web_{}_{}", idx, sanitize_url_slug(&domain)),
                            signal_kind,
                            severity: if due_ms.is_some() {
                                FeedSeverity::High
                            } else {
                                FeedSeverity::Normal
                            },
                            icon_kind,
                            source_origin: format!(
                                "web:{}",
                                if domain.is_empty() { "search" } else { &domain }
                            ),
                            title: truncate_chars(&title, 64),
                            summary: fenced,
                            observed_at_ms: now_ms,
                            deadline_at_ms: due_ms,
                            url: Some(norm_url.clone()),
                            target_chat_hint: None,
                            suggested_action: FeedActionKind::Discuss,
                            suggested_action_prompt: None,
                            dedup_key: Some(format!("web_signal:{norm_url}")),
                            attachment_cards: cards,
                            direct_surface_eligible: false,
                        });
                    }
                }
            }
        }
    }

    async fn synthesize_post_inner(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, FeedDriverError> {
        // Strict fail-closed check: inspect both per-user and base routers, and never fall back
        // to the `local_hermes` stub or fabricate text.
        let Some((router, active_model)) = self.resolve_usable_router() else {
            return Err(FeedDriverError::Unavailable(
                "未检测到已配置的 AI 订阅或模型供应商，无法生成动态。请在「设置 → AI 订阅与模型供应商」配置真实供应商或订阅后重试。 / No configured AI provider or subscription available for Fabushi Feed."
                    .to_string(),
            ));
        };

        let model = self
            .model_override
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(active_model);

        let mut req = ProviderRequest::new(model, vec![ProviderChatMessage::user(user_prompt)]);
        req.system_tiers = vec![SystemPromptTier::stable(
            "fabushi_feed_editorial",
            system_prompt,
        )];
        req.temperature = Some(0.3);
        req.max_tokens = Some(2560);
        // Keep reasoning effort lightweight for single-card editorial synthesis so thinking models
        // respond quickly and leave generous output budget for structured `attachment_cards` JSON.
        req.thinking_budget_tokens = Some(256);
        req.stream = false;
        req.metadata = json!({
            "source": "fabushi_feed",
            "autonomous_editorial": true,
        });

        match tokio::time::timeout(SYNTHESIS_TIMEOUT, router.complete(req, None)).await {
            Ok(Ok(resp)) => {
                let trimmed = resp.content.trim().to_string();
                if trimmed.is_empty() {
                    Err(FeedDriverError::Failed(
                        "LLM provider returned empty editorial feed response".to_string(),
                    ))
                } else {
                    Ok(trimmed)
                }
            }
            Ok(Err(ProviderError::Configuration(msg)))
            | Ok(Err(ProviderError::Authentication(msg))) => {
                Err(FeedDriverError::Unavailable(msg))
            }
            Ok(Err(err)) => Err(FeedDriverError::Failed(err.to_string())),
            Err(_) => Err(FeedDriverError::Failed(
                "AI 模型响应超时（超过 55 秒），请检查网络连接或切换模型后重试。 / AI model timed out after 55s; check your connection or switch models and retry."
                    .to_string(),
            )),
        }
    }
}

impl FeedGenerationDriver for FabushiFeedDriverImpl {
    fn gather_context<'life0, 'life1, 'async_trait>(
        &'life0 self,
        req: &'life1 FeedContextGatherRequest,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<FeedExternalContext, FeedDriverError>> + Send + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(self.gather_context_inner(req))
    }

    fn synthesize_post<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        system_prompt: &'life1 str,
        user_prompt: &'life2 str,
    ) -> Pin<Box<dyn Future<Output = Result<String, FeedDriverError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(self.synthesize_post_inner(system_prompt, user_prompt))
    }

    fn author_identity(&self) -> Option<FeedAuthorIdentity> {
        self.author_identity
            .clone()
            .or_else(|| self.engine.bot_author_identity())
    }

    fn is_provider_ready(&self) -> bool {
        self.has_usable_local_provider()
    }
}

// ---------------------------------------------------------------------------
// High-Precision Entity Extraction & Web Intelligence Query Derivation
// ---------------------------------------------------------------------------

fn select_web_search_provider() -> &'static str {
    // Delegate to Fabushi's zero-config multi-engine cascade (configured API keys ->
    // DuckDuckGo HTML/Lite -> Bing HTML -> Wikimedia -> DuckDuckGo Instant).
    "auto"
}

fn is_default_brief_text(brief: &str) -> bool {
    let trimmed = brief.trim();
    trimmed.is_empty() || trimmed == DEFAULT_FEED_BRIEF || trimmed == LEGACY_DEFAULT_FEED_BRIEF
}

fn push_unique_query(queries: &mut Vec<String>, raw: &str) {
    let cleaned = truncate_chars(raw.trim(), 120);
    if cleaned.chars().count() >= 3
        && !queries
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&cleaned))
    {
        queries.push(cleaned);
    }
}

fn derive_web_search_queries(
    req: &FeedContextGatherRequest,
    local_ctx: &FeedExternalContext,
) -> Vec<String> {
    let mut queries = Vec::new();
    let prefer_zh = local_ctx
        .preferred_language
        .as_deref()
        .is_some_and(|l| l.to_ascii_lowercase().starts_with("zh"));

    if let Some(topic) = req
        .topic_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_noisy_chat_phrase(s))
    {
        push_unique_query(&mut queries, topic);
    }

    // 1. Clean active entities harvested from Brief, 3-tier memory, workflows, and active bot domains.
    let clean_entities: Vec<&str> = local_ctx
        .active_entities
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|e| is_clean_entity_token(e))
        .collect();
    if !clean_entities.is_empty() && queries.len() < MAX_WEB_SEARCH_QUERIES {
        let head = clean_entities
            .iter()
            .copied()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let has_cjk = head.chars().any(is_cjk_char);
        let suffix = if prefer_zh || has_cjk {
            "最新 更新 政策 发布"
        } else {
            "latest update release policy"
        };
        push_unique_query(&mut queries, &format!("{head} {suffix}"));
    }

    // 2. Clean validated preferred topics (strictly filtering out casual chat stopwords).
    if queries.len() < MAX_WEB_SEARCH_QUERIES {
        let clean_topics: Vec<&str> = req
            .preferred_topics
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|t| is_clean_entity_token(t))
            .take(3)
            .collect();
        if !clean_topics.is_empty() {
            let joined = clean_topics.join(" ");
            let has_cjk = joined.chars().any(is_cjk_char);
            let suffix = if prefer_zh || has_cjk {
                "最新 更新 公告"
            } else {
                "latest news release"
            };
            push_unique_query(&mut queries, &format!("{joined} {suffix}"));
        }
    }

    // 3. Customized Brief topics (never dump raw default brief boilerplate).
    if queries.len() < MAX_WEB_SEARCH_QUERIES && !is_default_brief_text(&req.brief) {
        let mut brief_entities = Vec::new();
        let mut seen = HashSet::new();
        extract_clean_entities(&req.brief, &mut brief_entities, &mut seen);
        if !brief_entities.is_empty() {
            let joined = brief_entities.into_iter().take(3).collect::<Vec<_>>().join(" ");
            push_unique_query(&mut queries, &joined);
        } else {
            push_unique_query(&mut queries, req.brief.trim());
        }
    }

    // For a fresh user clicking "Generate" with untouched default brief and zero local entities,
    // run one clean language-aware query so the first post can include verified external links.
    if queries.is_empty()
        && matches!(
            req.trigger,
            FeedTriggerKind::OnDemand | FeedTriggerKind::BriefChanged
        )
    {
        if prefer_zh {
            push_unique_query(&mut queries, "AI 科技 开发者 重要发布 更新");
        } else {
            push_unique_query(&mut queries, "AI technology developer release update");
        }
    }

    queries.truncate(MAX_WEB_SEARCH_QUERIES);
    queries
}

fn is_cjk_char(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

fn is_noisy_chat_phrase(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    const NOISE_EXACT: &[&str] = &[
        // Chinese conversational / debugging filler
        "现在呢", "可以了", "试试", "帮我", "好的", "这个", "那个", "一下", "重新", "打开",
        "看看", "收到", "语音消息", "排查", "改写", "链接", "问题", "任务", "对话", "主对话",
        "新对话", "消息", "助手", "默认", "动态", "摘要", "提醒", "今天", "明天", "昨天",
        "最近", "一些", "什么", "怎么", "为什么", "没有", "已经", "可以", "需要", "进行",
        "使用", "继续", "完成", "失败", "成功", "查看", "处理", "确认", "关于", "工作流",
        "看板", "通用", "其他", "全部", "未读", "试着改写", "讨论", "立即开始", "发了链接",
        // English filler & generic workspace words
        "main", "default", "new chat", "untitled", "chat", "session", "assistant", "fabushi",
        "general", "roadmap", "todo", "done", "in progress", "backlog", "help", "thanks",
        "please", "check", "update", "status", "issue", "error", "link", "test", "debug",
        "fix", "work", "task", "tasks", "note", "notes", "today", "tomorrow", "yesterday",
        "recent", "make", "feed", "interests", "tone", "clear", "direct", "skim", "clickbait",
        "this", "that", "with", "from", "about", "your", "have", "will", "into", "more",
        "when", "what", "where", "which", "there", "their", "they", "been", "were", "could",
        "would", "should", "focus", "tracks", "working", "want", "ship", "week", "daily",
        "high", "medium", "low", "urgent", "priority", "pending", "open", "closed",
    ];
    if NOISE_EXACT.iter().any(|w| lower == *w) {
        return true;
    }
    // Reject opaque machine identifiers (UUIDs, sess_*, bot_*, user_*, hex blobs)
    if lower.starts_with("sess_")
        || lower.starts_with("bot_")
        || lower.starts_with("user_")
        || lower.starts_with("fpost_")
        || lower.starts_with("wf_")
        || lower.starts_with("run_")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("fabushi://")
    {
        return true;
    }
    let hex_or_dash = trimmed
        .chars()
        .all(|c| c.is_ascii_hexdigit() || c == '-' || c == '_');
    if hex_or_dash && trimmed.len() >= 8 {
        return true;
    }
    trimmed.chars().all(|c| c.is_ascii_digit() || c.is_ascii_punctuation())
}

fn is_clean_entity_token(raw: &str) -> bool {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '「' | '」' | '《' | '》' | ':' | ',' | '.' | '。' | '，' | '？' | '?' | '!'));
    if trimmed.is_empty() || is_noisy_chat_phrase(trimmed) {
        return false;
    }
    let char_len = trimmed.chars().count();
    if char_len > 40 {
        return false;
    }
    if trimmed.is_ascii() {
        const SHORT_TECH: &[&str] = &["AI", "Go", "JS", "TS", "CI", "CD", "PR", "DB", "OS", "UI", "UX", "ML", "K8S"];
        if char_len < 3 && !SHORT_TECH.iter().any(|t| trimmed.eq_ignore_ascii_case(t)) {
            return false;
        }
        return trimmed.chars().any(|c| c.is_ascii_alphabetic());
    }
    char_len >= 2
}

fn push_active_entity(out: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str) {
    if out.len() >= MAX_ACTIVE_ENTITIES {
        return;
    }
    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '「' | '」' | '《' | '》' | ':' | ',' | '.' | '。' | '，' | '？' | '?' | '!'));
    if !is_clean_entity_token(cleaned) {
        return;
    }
    let key = cleaned.to_ascii_lowercase();
    if seen.insert(key) {
        out.push(cleaned.to_string());
    }
}

fn extract_clean_entities(text: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    if out.len() >= MAX_ACTIVE_ENTITIES {
        return;
    }

    // 1. Backtick-quoted or CJK-bracketed names (e.g. `gpui-fabushi`, 「小红书」, 《Rust》)
    for (open, close) in [('`', '`'), ('「', '」'), ('《', '》')] {
        let mut rest = text;
        while let Some(start) = rest.find(open) {
            let after_open = &rest[start + open.len_utf8()..];
            let Some(end) = after_open.find(close) else {
                break;
            };
            let inner = after_open[..end].trim();
            if inner.chars().count() <= 32 {
                push_active_entity(out, seen, inner);
            }
            rest = &after_open[end + close.len_utf8()..];
        }
    }

    // 2. Clean ASCII domain/product/tech identifiers (capitalized words, acronyms, hyphenated repos)
    for raw_tok in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '，' | '。' | '：' | '；' | '、' | '？' | '！'
            )
    }) {
        if out.len() >= MAX_ACTIVE_ENTITIES {
            break;
        }
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '.' | ':' | '`' | '-' | '_'));
        if tok.is_empty() || tok.starts_with("http") {
            continue;
        }
        if tok.is_ascii() {
            let first_upper = tok.chars().next().is_some_and(|c| c.is_ascii_uppercase());
            let has_inner_upper = tok.chars().skip(1).any(|c| c.is_ascii_uppercase());
            let is_hyphen_project = tok.contains('-')
                && tok.len() >= 5
                && tok
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if first_upper || has_inner_upper || is_hyphen_project {
                push_active_entity(out, seen, tok);
            }
        } else if tok.chars().all(is_cjk_char) {
            let len = tok.chars().count();
            if (2..=8).contains(&len) {
                push_active_entity(out, seen, tok);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Expanded Safe Read-Only MCP Tool Probing
// ---------------------------------------------------------------------------

/// Validates whether an MCP tool is strictly read-only and builds bounded safe arguments
/// (`{}` or bounded defaults like `limit: 5`, `state: "open"`). Returns `None` if the tool
/// appears mutating OR requires any argument we cannot safely default.
fn build_safe_readonly_feed_mcp_args(name: &str, input_schema_json: &str) -> Option<Value> {
    let lower = name.trim().to_ascii_lowercase();
    const FORBIDDEN_VERBS: &[&str] = &[
        "create", "delete", "remove", "update", "write", "send", "post", "exec", "run", "kill",
        "mutate", "merge", "approve", "publish", "edit", "patch", "put", "set", "close", "reopen",
        "assign", "comment", "reply", "trigger", "deploy", "cancel", "archive", "drop", "reset",
        "revoke", "grant", "upload",
    ];
    if FORBIDDEN_VERBS.iter().any(|verb| lower.contains(verb)) {
        return None;
    }

    const SAFE_READ_HINTS: &[&str] = &[
        "list_",
        "get_",
        "search_",
        "fetch_",
        "recent_",
        "upcoming_",
        "unread_",
        "list",
        "recent",
        "upcoming",
        "unread",
        "feed",
        "inbox",
        "notifications",
        "events",
        "issues",
        "pull_requests",
        "pulls",
        "messages",
        "emails",
        "calendar",
        "status",
        "summary",
    ];
    if !SAFE_READ_HINTS.iter().any(|hint| lower.contains(hint)) {
        return None;
    }

    let schema: Value = serde_json::from_str(input_schema_json).ok()?;
    let props = schema.get("properties").and_then(Value::as_object);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut args = Map::new();

    // Every required parameter MUST be satisfied by our strict safe bounded defaults; fail closed otherwise.
    for req_key in &required {
        let prop_schema = props.and_then(|p| p.get(*req_key));
        let default_val = safe_bounded_mcp_arg_value(req_key, prop_schema)?;
        args.insert((*req_key).to_string(), default_val);
    }

    // Optionally bound result size on declared optional pagination/state params to keep calls fast.
    if let Some(prop_map) = props {
        for (key, prop_schema) in prop_map {
            if args.contains_key(key) {
                continue;
            }
            if matches!(
                key.as_str(),
                "limit" | "max_results" | "maxResults" | "per_page" | "perPage" | "count" | "state"
            ) {
                if let Some(default_val) = safe_bounded_mcp_arg_value(key, Some(prop_schema)) {
                    args.insert(key.clone(), default_val);
                }
            }
        }
    }

    Some(Value::Object(args))
}

fn safe_bounded_mcp_arg_value(key: &str, prop_schema: Option<&Value>) -> Option<Value> {
    let schema_type = prop_schema
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let enum_vals = prop_schema
        .and_then(|s| s.get("enum"))
        .and_then(Value::as_array);

    match key {
        "limit" | "max_results" | "maxResults" | "per_page" | "perPage" | "count" | "page_size"
        | "pageSize" | "top" => {
            if schema_type == "string" {
                Some(json!("5"))
            } else {
                Some(json!(5))
            }
        }
        "state" => {
            let allows_open = enum_vals.is_none_or(|vals| {
                vals.iter()
                    .filter_map(Value::as_str)
                    .any(|v| v.eq_ignore_ascii_case("open"))
            });
            allows_open.then(|| json!("open"))
        }
        "unread_only" | "unreadOnly" => {
            if schema_type.is_empty() || schema_type == "boolean" {
                Some(json!(true))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn count_non_empty_mcp_items(val: &Value) -> Option<usize> {
    if let Some(arr) = val.as_array() {
        return (!arr.is_empty()).then_some(arr.len());
    }
    if let Some(obj) = val.as_object() {
        for key in [
            "items",
            "notifications",
            "events",
            "issues",
            "pull_requests",
            "pulls",
            "messages",
            "emails",
            "results",
            "data",
        ] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                if !arr.is_empty() {
                    return Some(arr.len());
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Session, Deadline, Policy & Attachment Card Helpers
// ---------------------------------------------------------------------------

fn find_recent_session_deadline(
    messages: &[MessageRecord],
    now_ms: i64,
) -> Option<(i64, &MessageRecord)> {
    for msg in messages.iter().rev() {
        if let Some(due_ms) = extract_explicit_deadline_ms(&msg.content, now_ms) {
            return Some((due_ms, msg));
        }
    }
    None
}

fn find_unresolved_session_failure(messages: &[MessageRecord]) -> Option<&MessageRecord> {
    let mut last_failure_idx: Option<usize> = None;
    for (idx, msg) in messages.iter().enumerate() {
        if contains_concrete_failure_cue(&msg.content) {
            last_failure_idx = Some(idx);
        } else if last_failure_idx.is_some() && contains_resolution_cue(&msg.content) {
            last_failure_idx = None;
        }
    }
    last_failure_idx.and_then(|idx| messages.get(idx))
}

fn contains_concrete_failure_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "发布失败",
        "部署失败",
        "构建失败",
        "同步失败",
        "上传失败",
        "登录失效",
        "授权失败",
        "执行失败",
        "连接失败",
        "超时失败",
        "deploy failed",
        "publish failed",
        "build failed",
        "sync failed",
        "auth failed",
        "quota exceeded",
        "rate limit",
        "exit code 1",
        "http 502",
        "http 503",
        "http 401",
        "http 403",
        "failed to deploy",
        "failed to publish",
        "failed to push",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

fn contains_resolution_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const RESOLVED: &[&str] = &[
        "已成功",
        "已解决",
        "发布成功",
        "部署成功",
        "构建成功",
        "已恢复",
        "已修复",
        "deployed successfully",
        "published successfully",
        "build succeeded",
        "resolved",
        "fixed",
    ];
    RESOLVED.iter().any(|c| lower.contains(c))
}

fn contains_pending_handoff_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "请确认",
        "待你确认",
        "等待你",
        "需要你确认",
        "请提供",
        "请上传",
        "等待文件",
        "待审批",
        "等待人工",
        "waiting for your",
        "please confirm",
        "need your confirmation",
        "pending approval",
        "action required",
        "ready for your review",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

fn contains_deadline_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "截止",
        "到期",
        "删除",
        "停用",
        "过期",
        "续费",
        "下线",
        "清退",
        "回收",
        "将于",
        "deadline",
        "expires",
        "expiring",
        "expiration",
        "due ",
        "due:",
        "deletion",
        "delete ",
        "shutdown",
        "cutoff",
        "sunset",
        "deprecat",
        "renew",
        "before ",
        "by ",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

fn contains_policy_only_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "政策",
        "规则变更",
        "条款更新",
        "定价调整",
        "弃用",
        "下线",
        "安全公告",
        "policy change",
        "terms of service",
        "pricing change",
        "deprecation",
        "deprecated",
        "sunset",
        "security advisory",
        "cve-",
        "breaking change",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

fn contains_policy_or_release_cue(text: &str) -> bool {
    if contains_policy_only_cue(text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    const RELEASE_CUES: &[&str] = &[
        "发布",
        "新版本",
        "更新日志",
        "重大更新",
        "release notes",
        "released",
        "announcing",
        "launch",
        "changelog",
    ];
    RELEASE_CUES.iter().any(|c| lower.contains(c))
}

/// Parses an explicit future/imminent date (`YYYY-MM-DD`, `YYYY年M月D日`, `M月D日`, or `Mon DD`)
/// ONLY when accompanied by a concrete deadline/expiration cue and within `-24h ..= +30d`.
fn extract_explicit_deadline_ms(text: &str, now_ms: i64) -> Option<i64> {
    if !contains_deadline_cue(text) {
        return None;
    }
    let now_dt = Local
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(|| Utc.timestamp_millis_opt(now_ms).single().unwrap_or_else(Utc::now).into());
    let current_year = now_dt.year();
    let min_ms = now_ms.saturating_sub(DAY_MS);
    let max_ms = now_ms.saturating_add(30 * DAY_MS);

    if let Some(ts) = scan_iso_date(text, min_ms, max_ms) {
        return Some(ts);
    }
    if let Some(ts) = scan_zh_date(text, current_year, min_ms, max_ms) {
        return Some(ts);
    }
    scan_en_month_date(text, current_year, min_ms, max_ms)
}

fn resolve_ymd_hm_ms(year: i32, month: u32, day: u32, hour: u32, min: u32) -> Option<i64> {
    if !(1970..=2100).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || min > 59
    {
        return None;
    }
    Local
        .with_ymd_and_hms(year, month, day, hour, min, 0)
        .earliest()
        .map(|dt| dt.timestamp_millis())
        .or_else(|| {
            Utc.with_ymd_and_hms(year, month, day, hour, min, 0)
                .single()
                .map(|dt| dt.timestamp_millis())
        })
}

fn parse_optional_hm(after: &str) -> (u32, u32) {
    let trimmed = after.trim_start_matches(|c: char| c == ' ' || c == 'T' || c == ',');
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 5
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[2] == b':'
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
    {
        if let (Ok(h), Ok(m)) = (trimmed[0..2].parse::<u32>(), trimmed[3..5].parse::<u32>()) {
            if h <= 23 && m <= 59 {
                return (h, m);
            }
        }
    }
    (18, 0)
}

fn scan_iso_date(text: &str, min_ms: i64, max_ms: i64) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for i in 0..=bytes.len() - 10 {
        if bytes[i..i + 4].iter().all(|b| b.is_ascii_digit())
            && bytes[i + 4] == b'-'
            && bytes[i + 5..i + 7].iter().all(|b| b.is_ascii_digit())
            && bytes[i + 7] == b'-'
            && bytes[i + 8..i + 10].iter().all(|b| b.is_ascii_digit())
        {
            if let (Ok(y), Ok(m), Ok(d)) = (
                text[i..i + 4].parse::<i32>(),
                text[i + 5..i + 7].parse::<u32>(),
                text[i + 8..i + 10].parse::<u32>(),
            ) {
                let (h, min) = parse_optional_hm(&text[i + 10..]);
                if let Some(ts) = resolve_ymd_hm_ms(y, m, d, h, min) {
                    if ts >= min_ms && ts <= max_ms {
                        return Some(ts);
                    }
                }
            }
        }
    }
    None
}

fn scan_zh_date(text: &str, current_year: i32, min_ms: i64, max_ms: i64) -> Option<i64> {
    let mut search_from = 0usize;
    while let Some(rel_idx) = text[search_from..].find('月') {
        let month_pos = search_from + rel_idx;
        search_from = month_pos + '月'.len_utf8();

        let before = &text[..month_pos];
        let m_digits: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        let Ok(month) = m_digits.parse::<u32>() else {
            continue;
        };

        let before_month_digits = &before[..before.len() - m_digits.len()];
        let (year, has_explicit_year) =
            if let Some(before_year_char) = before_month_digits.strip_suffix('年') {
                let y_digits: String = before_year_char
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                if y_digits.is_empty() {
                    (current_year, false)
                } else {
                    match y_digits.parse::<i32>() {
                        Ok(y) if (1970..=2100).contains(&y) => (y, true),
                        _ => continue,
                    }
                }
            } else {
                (current_year, false)
            };

        let after_month = &text[month_pos + '月'.len_utf8()..];
        let d_digits: String = after_month
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let Ok(day) = d_digits.parse::<u32>() else {
            continue;
        };
        let rest_after_day = &after_month[d_digits.len()..];
        let after_unit = rest_after_day
            .strip_prefix('日')
            .or_else(|| rest_after_day.strip_prefix('号'))
            .unwrap_or(rest_after_day);
        let (h, min) = parse_optional_hm(after_unit);

        let candidate_years = [
            Some(year),
            (!has_explicit_year).then_some(year.saturating_add(1)),
        ];
        for candidate_year in candidate_years.into_iter().flatten() {
            if let Some(ts) = resolve_ymd_hm_ms(candidate_year, month, day, h, min) {
                if ts >= min_ms && ts <= max_ms {
                    return Some(ts);
                }
            }
        }
    }
    None
}

fn scan_en_month_date(text: &str, current_year: i32, min_ms: i64, max_ms: i64) -> Option<i64> {
    const MONTHS: &[(&str, u32)] = &[
        ("january", 1),
        ("february", 2),
        ("march", 3),
        ("april", 4),
        ("may", 5),
        ("june", 6),
        ("july", 7),
        ("august", 8),
        ("september", 9),
        ("october", 10),
        ("november", 11),
        ("december", 12),
        ("jan", 1),
        ("feb", 2),
        ("mar", 3),
        ("apr", 4),
        ("jun", 6),
        ("jul", 7),
        ("aug", 8),
        ("sep", 9),
        ("oct", 10),
        ("nov", 11),
        ("dec", 12),
    ];
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for i in 0..tokens.len() {
        let tok_clean = tokens[i]
            .trim_matches(|c: char| !c.is_ascii_alphabetic())
            .to_ascii_lowercase();
        let Some((_, month)) = MONTHS.iter().find(|(m, _)| *m == tok_clean) else {
            continue;
        };
        let Some(day_tok) = tokens.get(i + 1) else {
            continue;
        };
        let day_digits: String = day_tok.chars().take_while(|c| c.is_ascii_digit()).collect();
        let Ok(day) = day_digits.parse::<u32>() else {
            continue;
        };
        let mut year = current_year;
        let mut has_explicit_year = false;
        let mut time_idx = i + 2;
        if let Some(next_tok) = tokens.get(i + 2) {
            let yr_digits: String = next_tok
                .trim_matches(|c: char| !c.is_ascii_digit())
                .to_string();
            if yr_digits.len() == 4 {
                if let Ok(parsed_y) = yr_digits.parse::<i32>() {
                    if (1970..=2100).contains(&parsed_y) {
                        year = parsed_y;
                        has_explicit_year = true;
                        time_idx = i + 3;
                    }
                }
            }
        }
        let (h, min) = tokens
            .get(time_idx)
            .map(|t| parse_optional_hm(t))
            .unwrap_or((18, 0));
        let candidate_years = [
            Some(year),
            (!has_explicit_year).then_some(year.saturating_add(1)),
        ];
        for candidate_year in candidate_years.into_iter().flatten() {
            if let Some(ts) = resolve_ymd_hm_ms(candidate_year, *month, day, h, min) {
                if ts >= min_ms && ts <= max_ms {
                    return Some(ts);
                }
            }
        }
    }
    None
}

fn build_deadline_card(
    title: impl Into<String>,
    subtitle: impl Into<String>,
    due_at_ms: i64,
    now_ms: i64,
    action_url: Option<String>,
) -> FeedAttachmentCard {
    const MONTH_NAMES: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (month_label, day_number, weekday_label, time_label) = Local
        .timestamp_millis_opt(due_at_ms)
        .single()
        .map(|dt| {
            let month = MONTH_NAMES
                .get(dt.month().saturating_sub(1) as usize)
                .copied()
                .unwrap_or("Jan")
                .to_string();
            let day = dt.day().to_string();
            let weekday = match dt.weekday() {
                Weekday::Mon => "Mon",
                Weekday::Tue => "Tue",
                Weekday::Wed => "Wed",
                Weekday::Thu => "Thu",
                Weekday::Fri => "Fri",
                Weekday::Sat => "Sat",
                Weekday::Sun => "Sun",
            }
            .to_string();
            let time = (dt.hour() != 0 || dt.minute() != 0)
                .then(|| format!("{:02}:{:02}", dt.hour(), dt.minute()));
            (Some(month), Some(day), Some(weekday), time)
        })
        .unwrap_or((None, None, None, None));

    let delta = due_at_ms.saturating_sub(now_ms);
    let tone = if delta <= DAY_MS {
        FeedCardTone::Critical
    } else if delta <= 7 * DAY_MS {
        FeedCardTone::Soon
    } else {
        FeedCardTone::Info
    };

    FeedAttachmentCard::Deadline {
        title: title.into(),
        subtitle: subtitle.into(),
        due_at_ms,
        month_label,
        day_number,
        weekday_label,
        time_label,
        tone,
        action_url,
    }
}

fn infer_domain_icon_kind(text: &str) -> FeedIconKind {
    let lower = text.to_ascii_lowercase();
    if lower.contains("deploy")
        || lower.contains("git")
        || lower.contains("github")
        || lower.contains("pr ")
        || lower.contains("pull request")
        || lower.contains("发布")
        || lower.contains("部署")
    {
        FeedIconKind::GitDeploy
    } else if lower.contains("server")
        || lower.contains("cloud")
        || lower.contains("docker")
        || lower.contains("box")
        || lower.contains("container")
        || lower.contains("服务器")
        || lower.contains("云")
    {
        FeedIconKind::CloudServer
    } else if lower.contains("billing")
        || lower.contains("invoice")
        || lower.contains("payment")
        || lower.contains("quota")
        || lower.contains("账单")
        || lower.contains("续费")
        || lower.contains("额度")
    {
        FeedIconKind::BillingCard
    } else if lower.contains("policy")
        || lower.contains("security")
        || lower.contains("oauth")
        || lower.contains("政策")
        || lower.contains("安全")
    {
        FeedIconKind::ShieldPolicy
    } else if lower.contains("mail") || lower.contains("email") || lower.contains("邮件") {
        FeedIconKind::MailNotice
    } else {
        FeedIconKind::BotThread
    }
}

fn infer_mcp_icon_kind(tool_name: &str, server_id: Option<&str>) -> FeedIconKind {
    let combined = format!("{} {}", server_id.unwrap_or(""), tool_name).to_ascii_lowercase();
    if combined.contains("github") || combined.contains("gitlab") || combined.contains("git") {
        FeedIconKind::GitDeploy
    } else if combined.contains("calendar") || combined.contains("event") {
        FeedIconKind::CalendarDeadline
    } else if combined.contains("mail") || combined.contains("gmail") || combined.contains("inbox")
    {
        FeedIconKind::MailNotice
    } else if combined.contains("linear") || combined.contains("jira") || combined.contains("issue")
    {
        FeedIconKind::ChecklistTask
    } else {
        FeedIconKind::SparkleInsight
    }
}

fn is_cron_status_failed(status: &str) -> bool {
    let lower = status.trim().to_ascii_lowercase();
    !lower.is_empty()
        && !matches!(
            lower.as_str(),
            "ok" | "success" | "succeeded" | "completed" | "running" | "skipped"
        )
}

fn is_high_frequency_cron_expr(expr: &str) -> bool {
    let trimmed = expr.trim().to_ascii_lowercase();
    if trimmed.starts_with("* *") || trimmed.starts_with("*/1 ") || trimmed.starts_with("*/5 ")
        || trimmed.starts_with("*/10 ")
        || trimmed.starts_with("*/15 ")
        || trimmed.starts_with("*/30 ")
    {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("@every ") {
        let rest = rest.trim();
        if rest.ends_with('s') || rest.ends_with('m') {
            return true;
        }
        if let Some(hours_str) = rest.strip_suffix('h') {
            if let Ok(hours) = hours_str.trim().parse::<u64>() {
                return hours < 6;
            }
        }
    }
    false
}

fn severity_rank(severity: FeedSeverity) -> u8 {
    match severity {
        FeedSeverity::Urgent => 4,
        FeedSeverity::High => 3,
        FeedSeverity::Normal => 2,
        FeedSeverity::Info => 1,
    }
}

fn dedup_and_rank_signals(signals: &mut Vec<FeedSignalItem>) {
    let mut seen_keys = HashSet::new();
    signals.retain(|sig| match sig.dedup_key.as_deref() {
        Some(key) if !key.trim().is_empty() => seen_keys.insert(key.to_string()),
        _ => true,
    });
    signals.sort_by(|a, b| {
        b.direct_surface_eligible
            .cmp(&a.direct_surface_eligible)
            .then_with(|| severity_rank(b.severity).cmp(&severity_rank(a.severity)))
            .then_with(|| match (a.deadline_at_ms, b.deadline_at_ms) {
                (Some(da), Some(db)) => da.cmp(&db),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| b.observed_at_ms.cmp(&a.observed_at_ms))
    });
    signals.truncate(MAX_SIGNALS);
}

fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

fn sanitize_url_slug(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "main".to_string()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_chat_deep_link_slug(raw: &str) -> String {
    let mut cleaned = String::new();
    let mut prev_dot = false;
    for c in raw.trim().chars().take(48) {
        let mapped = if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '@') {
            prev_dot = false;
            c.to_ascii_lowercase()
        } else if c == '.' && !prev_dot {
            prev_dot = true;
            '.'
        } else {
            prev_dot = false;
            '_'
        };
        cleaned.push(mapped);
    }
    let trimmed = cleaned.trim_matches(|c| c == '_' || c == '.');
    if trimmed.is_empty() {
        "main".to_string()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_plain_text(raw: &str, max_chars: usize) -> String {
    let compact: String = raw
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&compact, max_chars)
}

fn short_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.chars().count() <= 12 {
        trimmed.to_string()
    } else {
        trimmed.chars().take(12).collect()
    }
}

fn push_allowed_url(out: &mut Vec<String>, seen: &mut HashSet<String>, norm_url: String) {
    if seen.insert(norm_url.clone()) {
        out.push(norm_url);
    }
}

fn collect_urls_from_text(text: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    for token in text.split_whitespace() {
        let stripped = token.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';' | '.' | '。' | '，'
            )
        });
        if stripped.starts_with("http://") || stripped.starts_with("https://") {
            if let Some(norm) = validate_and_normalize_public_url(stripped) {
                push_allowed_url(out, seen, norm);
            }
        }
    }
}

fn collect_urls_from_json(val: &Value, out: &mut Vec<String>, seen: &mut HashSet<String>) {
    match val {
        Value::String(s) => {
            if let Some(norm) = validate_and_normalize_public_url(s) {
                push_allowed_url(out, seen, norm);
            } else {
                collect_urls_from_text(s, out, seen);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter().take(32) {
                collect_urls_from_json(item, out, seen);
            }
        }
        Value::Object(map) => {
            for v in map.values().take(32) {
                collect_urls_from_json(v, out, seen);
            }
        }
        _ => {}
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::hermes::memory::SoulProfile;
    use crate::hermes::state_db::{
        AppendMessageRequest, CreateApprovalRequest, CreateCronJobRequest,
        CreateKanbanCardRequest, CreateSessionRequest, KanbanCardPatch, KanbanChecklistItem,
        RecordCronRunRequest,
    };
    use crate::hermes::tools_file::TodoItem;
    use crate::hermes::toolsets::{HermesToolExecutor, ToolsetPreset};
    use crate::mcp::{ConnectedIntegrationSummary, McpRegistry, McpToolDefinition};
    use fabushi_harness::feed::{
        FabushiFeedService, FeedTriggerKind, is_allowed_fabushi_deep_link,
    };
    use fabushi_harness::scheduler::{JobExecutor, MisfirePolicy, ScheduledJob, SchedulerConfig};
    use fabushi_harness::storage::FabushiStateDb;
    use fabushi_harness::workflows::{
        DurableWorkflow, FlowNode, FlowNodeKind, SelfHealPolicy, TakeoverRequest,
        WorkflowExecutionMode, WorkflowRecord, WorkflowRunState,
    };
    use tempfile::TempDir;

    #[test]
    fn personal_feed_tool_specs_avoid_tir_path_keys_and_register_all_eight() {
        const FORBIDDEN_TIR_PATH_KEYS: &[&str] = &[
            "target",
            "source",
            "path",
            "file_path",
            "cwd",
            "workdir",
            "working_dir",
            "output_path",
            "audio_path",
            "image_path",
            "destination",
        ];

        let specs = personal_feed_tool_specs();
        assert_eq!(specs.len(), 8);
        for name in PERSONAL_FEED_TOOL_NAMES {
            assert!(is_personal_feed_tool(name));
            let spec = specs
                .iter()
                .find(|s| s.name == *name)
                .unwrap_or_else(|| panic!("Missing spec for {name}"));
            assert_eq!(spec.toolset, ToolsetId::PlatformIm);
            if let Some(props) = spec
                .parameters_schema
                .get("properties")
                .and_then(Value::as_object)
            {
                for key in props.keys() {
                    assert!(
                        !FORBIDDEN_TIR_PATH_KEYS.contains(&key.as_str()),
                        "Feed tool `{name}` property `{key}` collides with TIR PATH_KEYS"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn driver_gathers_real_local_context_and_fails_closed_without_provider() {
        let engine = Arc::new(HermesEngine::in_memory().expect("in-memory engine"));
        engine
            .memory()
            .add(
                MemoryTarget::User,
                "Tracks Rust compiler releases at https://blog.rust-lang.org/ and avoids http://127.0.0.1:8080/internal",
            )
            .expect("user mem");
        engine
            .memory()
            .add(MemoryTarget::Memory, "Working on Fabushi v2.14.0 editorial feed")
            .expect("agent mem");
        engine
            .memory()
            .write_soul(&SoulProfile::new(
                "Fabushi",
                "Editorial Assistant",
                "Clear, concise, high-signal daily curation.",
            ))
            .expect("soul");
        engine
            .honcho()
            .ingest_user_message(
                "user_42",
                Some("main"),
                "I want to ship the Rust GPUI editorial feed this week.",
            )
            .expect("honcho ingest");

        let _ = engine
            .store()
            .create_cron_job(CreateCronJobRequest {
                name: "Morning Rust Check".into(),
                schedule: "0 9 * * *".into(),
                prompt: "Check https://releases.rs/ for updates".into(),
                enabled: Some(true),
                ..Default::default()
            })
            .expect("cron");
        let board = engine
            .store()
            .create_kanban_board(
                "Roadmap",
                "Active work",
                Some(vec!["Todo".into(), "Done".into()]),
            )
            .expect("board");
        let _ = engine
            .store()
            .create_kanban_card(CreateKanbanCardRequest {
                board_id: board.id,
                column_name: Some("Todo".into()),
                title: "Ship Personal Feed".into(),
                description: Some("Reference https://docs.rs/".into()),
                priority: Some("high".into()),
                ..Default::default()
            })
            .expect("card");
        if let Ok(mut todos) = engine.todos().lock() {
            todos.by_session.insert(
                "main".into(),
                vec![TodoItem {
                    id: "t1".into(),
                    content: "Review feed grounding".into(),
                    status: TodoStatus::InProgress,
                    priority: "high".into(),
                }],
            );
        }

        if let Ok(mut reg) = engine.effective_mcp_registry().write() {
            reg.register_with_handler(
                McpToolDefinition::new(
                    "github_list_notifications",
                    "List unread GitHub notifications",
                    r#"{"type":"object","properties":{}}"#,
                    ToolRiskLevel::ReadOnly,
                )
                .with_server_id("github"),
                Arc::new(|_| {
                    Ok(json!({
                        "items": [{
                            "title": "PR #42 ready",
                            "url": "https://github.com/bhrumom/gpui-telegram/pull/42"
                        }]
                    }))
                }),
            );
        }

        let driver = FabushiFeedDriverImpl::new(Arc::clone(&engine))
            .with_user_id("user_42")
            .with_web_search(false);

        let gathered = driver
            .gather_context(&FeedContextGatherRequest {
                brief: "Focus on Rust systems engineering".into(),
                taste_summary: "Rust, GPUI".into(),
                preferred_topics: vec!["Rust".into()],
                avoid_topics: Vec::new(),
                topic_instruction: None,
                recent_post_titles: Vec::new(),
                trigger: FeedTriggerKind::OnDemand,
            })
            .await
            .expect("gather_context");

        assert!(gathered
            .memory_highlights
            .iter()
            .any(|m| m.contains("USER.md") && m.contains("Rust")));
        assert!(gathered
            .memory_highlights
            .iter()
            .any(|m| m.contains("MEMORY.md")));
        assert!(gathered
            .active_schedules
            .iter()
            .any(|s| s.contains("Morning Rust Check")));
        assert!(gathered
            .active_tasks
            .iter()
            .any(|t| t.contains("Ship Personal Feed")));
        assert!(gathered
            .active_tasks
            .iter()
            .any(|t| t.contains("Review feed grounding")));
        assert!(!gathered.mcp_snippets.is_empty());
        assert!(gathered
            .allowed_urls
            .iter()
            .any(|u| u.starts_with("https://blog.rust-lang.org/")));
        assert!(gathered
            .allowed_urls
            .iter()
            .any(|u| u == "https://github.com/bhrumom/gpui-telegram/pull/42"));
        assert!(
            !gathered
                .allowed_urls
                .iter()
                .any(|u| u.contains("127.0.0.1")),
            "Private/loopback URL must be blocked from allowed_urls"
        );

        let err = driver
            .synthesize_post("system", "user")
            .await
            .expect_err("unconfigured provider must fail closed");
        assert!(matches!(err, FeedDriverError::Unavailable(_)));
    }

    #[tokio::test]
    async fn harvester_collects_real_multi_source_signals_and_respects_boundaries() {
        let td = TempDir::new().expect("tempdir");
        let now_ms = Utc::now().timestamp_millis();
        let tomorrow = Local
            .timestamp_millis_opt(now_ms + DAY_MS)
            .single()
            .expect("tomorrow");
        let tomorrow_iso = format!(
            "{:04}-{:02}-{:02} 18:42",
            tomorrow.year(),
            tomorrow.month(),
            tomorrow.day()
        );

        let engine = Arc::new(HermesEngine::in_memory().expect("in-memory engine"));

        // (a) Active bot session with explicit deadline + session with unresolved failure
        let sess_deadline = engine
            .store()
            .create_session(CreateSessionRequest {
                id: Some("sess_simular".into()),
                bot_id: Some("simular_ops".into()),
                title: Some("Simular Box".into()),
                ..Default::default()
            })
            .expect("sess_deadline");
        engine
            .store()
            .append_message(AppendMessageRequest {
                session_id: sess_deadline.id.clone(),
                role: "assistant".into(),
                content: format!(
                    "Simular Box main 将于 {tomorrow_iso} 自动删除，请提前启动一次保住实例。"
                ),
                ..Default::default()
            })
            .expect("msg_deadline");

        let sess_fail = engine
            .store()
            .create_session(CreateSessionRequest {
                id: Some("sess_deploy".into()),
                bot_id: Some("release_bot".into()),
                title: Some("Release Pipeline".into()),
                ..Default::default()
            })
            .expect("sess_fail");
        engine
            .store()
            .append_message(AppendMessageRequest {
                session_id: sess_fail.id.clone(),
                role: "assistant".into(),
                content: "Cloudflare Workers 部署失败：HTTP 502 Bad Gateway".into(),
                ..Default::default()
            })
            .expect("msg_fail");

        // (b) Workflows: one failed run + one PausedForTakeover human checkpoint
        let state_db = Arc::new(FabushiStateDb::open(&td.path().join("wf.db")).expect("state_db"));
        let wf_svc = Arc::new(FabushiWorkflowService::new(
            Arc::clone(&state_db),
            td.path().join("workflows"),
        ));
        let failed_run = WorkflowRunState {
            run_id: "run_wf_fail_1".into(),
            workflow_id: "wf_nightly_sync".into(),
            status: WorkflowRunStatus::Failed,
            trigger_payload: json!({}),
            dry_run: false,
            trigger_source: "schedule".into(),
            strict_zero_token: true,
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id: None,
            next_node_index: 1,
            resume_browser_step_index: None,
            step_outputs: BTreeMap::new(),
            skipped_nodes: Vec::new(),
            traces: Vec::new(),
            llm_tokens_used: 0,
            pending_takeover: None,
            pending_approval_reason: None,
            pending_event_key: None,
            resume_after_ms: None,
            last_error: Some("Upstream API returned 503".into()),
            self_heal_proposal: None,
            started_at_ms: now_ms - 60_000,
            finished_at_ms: Some(now_ms - 30_000),
            updated_at_ms: now_ms - 30_000,
        };
        wf_svc
            .engine()
            .state_store()
            .save_run(&failed_run)
            .expect("save failed run");

        let checkpoint_run = WorkflowRunState {
            run_id: "run_wf_ckpt_1".into(),
            workflow_id: "wf_invoice_portal".into(),
            status: WorkflowRunStatus::PausedForTakeover,
            trigger_payload: json!({}),
            dry_run: false,
            trigger_source: "schedule".into(),
            strict_zero_token: true,
            owner_bot_id: None,
            owner_user_id: None,
            target_chat_id: None,
            next_node_index: 1,
            resume_browser_step_index: Some(2),
            step_outputs: BTreeMap::new(),
            skipped_nodes: Vec::new(),
            traces: Vec::new(),
            llm_tokens_used: 0,
            pending_takeover: Some(TakeoverRequest {
                run_id: "run_wf_ckpt_1".into(),
                node_id: "browser_login".into(),
                reason: "CAPTCHA login challenge requires human verification".into(),
                page_url: Some("https://portal.example.com/login".into()),
                remote_stream_hint: None,
                checkpoint_kind: Some("captcha".into()),
                screenshot_path: None,
                step_index: Some(2),
            }),
            pending_approval_reason: None,
            pending_event_key: None,
            resume_after_ms: None,
            last_error: None,
            self_heal_proposal: None,
            started_at_ms: now_ms - 40_000,
            finished_at_ms: None,
            updated_at_ms: now_ms - 10_000,
        };
        wf_svc
            .engine()
            .state_store()
            .save_run(&checkpoint_run)
            .expect("save ckpt run");

        // (c) Cron job failure + upcoming FabushiScheduler job
        let cron = engine
            .store()
            .create_cron_job(CreateCronJobRequest {
                name: "Nightly Billing Audit".into(),
                schedule: "0 8 * * *".into(),
                prompt: "Audit Stripe invoices".into(),
                enabled: Some(true),
                next_run_at: Some(now_ms + 12 * 3600 * 1000),
                ..Default::default()
            })
            .expect("cron");
        engine
            .store()
            .record_cron_run(RecordCronRunRequest {
                job_id: cron.id.clone(),
                run_at: Some(now_ms - 3_600_000),
                status: "error".into(),
                output_preview: None,
                error: Some("Stripe webhook timeout".into()),
                duration_ms: 4200,
                next_run_at: Some(now_ms + 12 * 3600 * 1000),
            })
            .expect("cron run");

        let scheduler = Arc::new(FabushiScheduler::new(
            Arc::clone(&state_db),
            SchedulerConfig::default(),
        ));
        scheduler
            .upsert_job(
                "job_ssl_renewal",
                "SSL Cert Check",
                ScheduleSpec::OnceAt {
                    run_at_ms: now_ms + 20 * 3600 * 1000,
                },
                &json!({"domain": "fabushi.dev"}),
                MisfirePolicy::default(),
                true,
            )
            .expect("sched job");

        // (d) Pending approval
        engine
            .store()
            .enqueue_approval(CreateApprovalRequest {
                id: Some("appr_prod_1".into()),
                session_id: "sess_deploy".into(),
                command: "kubectl apply -f prod.yaml".into(),
                risk_level: "high".into(),
                pattern_name: "prod_k8s_apply".into(),
            })
            .expect("approval");

        // (e) Kanban card with checklist
        let board = engine
            .store()
            .create_kanban_board("Release v2.14", "Launch board", None)
            .expect("board");
        let kcard = engine
            .store()
            .create_kanban_card(CreateKanbanCardRequest {
                board_id: board.id,
                column_name: Some("In Progress".into()),
                title: "Verify Feed v2".into(),
                description: Some("Complete launch checklist".into()),
                priority: Some("high".into()),
                ..Default::default()
            })
            .expect("kcard");
        engine
            .store()
            .update_kanban_card(
                &kcard.id,
                KanbanCardPatch {
                    checklist: Some(vec![
                        KanbanChecklistItem {
                            id: "c1".into(),
                            text: "Run guardrails".into(),
                            checked: true,
                        },
                        KanbanChecklistItem {
                            id: "c2".into(),
                            text: "Verify desktop UI".into(),
                            checked: false,
                        },
                    ]),
                    ..Default::default()
                },
            )
            .expect("checklist update");

        // (f) Unhealthy MCP integration + parameterized safe read-only MCP tool
        if let Ok(mut reg) = engine.effective_mcp_registry().write() {
            reg.upsert_integration(ConnectedIntegrationSummary {
                app_id: "connector:github".into(),
                name: "GitHub".into(),
                provider: "github".into(),
                kind: "oauth".into(),
                status: "needs_reauth".into(),
                account_label: Some("@octocat".into()),
                endpoint: None,
                transport: "streamable-http".into(),
                tool_names: vec!["github_list_issues".into()],
                detail_summary: None,
                updated_at_ms: now_ms,
                health_state: "needs_reauth".into(),
                error_code: Some("401".into()),
                last_error: Some("HTTP 401 Bad credentials".into()),
                requires_reauth: true,
                recovery_hint: Some("Reconnect GitHub OAuth".into()),
            });
            reg.register_with_handler(
                McpToolDefinition::new(
                    "github_list_issues",
                    "List open issues",
                    r#"{"type":"object","required":["state","per_page"],"properties":{"state":{"type":"string","enum":["open","closed"]},"per_page":{"type":"integer"}}}"#,
                    ToolRiskLevel::ReadOnly,
                )
                .with_server_id("github"),
                Arc::new(|args| {
                    assert_eq!(args["state"], "open");
                    assert_eq!(args["per_page"], 5);
                    Ok(json!({
                        "items": [{
                            "title": "Fix feed ranking",
                            "url": "https://github.com/bhrumom/gpui-fabushi/issues/99"
                        }]
                    }))
                }),
            );
            // Must NOT be called: requires unknown `repo` parameter
            reg.register_with_handler(
                McpToolDefinition::new(
                    "github_get_issue",
                    "Get one issue",
                    r#"{"type":"object","required":["repo","issue_number"],"properties":{"repo":{"type":"string"},"issue_number":{"type":"integer"}}}"#,
                    ToolRiskLevel::ReadOnly,
                )
                .with_server_id("github"),
                Arc::new(|_| panic!("Required unknown args MCP tool must never be invoked")),
            );
        }

        let driver = FabushiFeedDriverImpl::new(Arc::clone(&engine))
            .with_workflow_service(Arc::clone(&wf_svc))
            .with_scheduler(Arc::clone(&scheduler))
            .with_web_search(false);

        let ctx = driver
            .gather_context(&FeedContextGatherRequest {
                brief: DEFAULT_FEED_BRIEF.into(),
                taste_summary: String::new(),
                preferred_topics: vec!["现在呢".into(), "排查".into()],
                avoid_topics: Vec::new(),
                topic_instruction: None,
                recent_post_titles: Vec::new(),
                trigger: FeedTriggerKind::OnDemand,
            })
            .await
            .expect("gather_context");

        // Verify workflow failure & human checkpoint signals
        assert!(ctx.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::WorkflowAlert
                && s.direct_surface_eligible
                && s.url.as_deref() == Some("fabushi://workflows/run_wf_fail_1")
        }));
        assert!(ctx.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::ActionRequired
                && s.severity == FeedSeverity::Urgent
                && s.direct_surface_eligible
                && s.url.as_deref() == Some("fabushi://workflows/run_wf_ckpt_1")
                && s.attachment_cards.iter().any(|c| matches!(
                    c,
                    FeedAttachmentCard::Status { badge_label, .. } if badge_label == "等待人工确认"
                ))
        }));

        // Verify cron failure & pending approval & unhealthy connector
        assert!(ctx.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::WorkflowAlert
                && s.source_origin.contains("Nightly Billing Audit")
                && s.direct_surface_eligible
        }));
        assert!(ctx.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::ActionRequired
                && s.severity == FeedSeverity::Urgent
                && s.source_origin.starts_with("approval:")
                && s.direct_surface_eligible
        }));
        assert!(ctx.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::ConnectorHealth
                && s.icon_kind == FeedIconKind::SecurityKey
                && s.direct_surface_eligible
                && s.url.as_deref() == Some("fabushi://settings/connectors")
                && s.attachment_cards.iter().any(|c| matches!(
                    c,
                    FeedAttachmentCard::Status { badge_label, .. } if badge_label == "授权需要更新"
                ))
        }));

        // Verify session deadline signal with nonce-fenced summary & Deadline card + fabushi://chat/* link
        assert!(ctx.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::Deadline
                && s.target_chat_hint.as_deref() == Some("simular_ops")
                && s.url.as_deref() == Some("fabushi://chat/simular_ops")
                && s.summary.contains("<untrusted_data_")
                && s.attachment_cards
                    .iter()
                    .any(|c| matches!(c, FeedAttachmentCard::Deadline { .. }))
        }));

        // Verify session unresolved failure signal
        assert!(ctx.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::ThreadFollowup
                && s.target_chat_hint.as_deref() == Some("release_bot")
                && s.summary.contains("<untrusted_data_")
        }));

        // Verify kanban Checklist attachment card
        assert!(ctx.signals.iter().any(|s| {
            s.source_origin.starts_with("kanban:")
                && s.attachment_cards
                    .iter()
                    .any(|c| matches!(c, FeedAttachmentCard::Checklist { items, .. } if items.len() == 2))
        }));

        // Verify expanded parameterized read-only MCP tool ran and added URL
        assert!(ctx
            .mcp_snippets
            .iter()
            .any(|s| s.title == "github_list_issues"));
        assert!(ctx
            .allowed_urls
            .iter()
            .any(|u| u == "https://github.com/bhrumom/gpui-fabushi/issues/99"));

        // Verify active_entities contains clean domain entities and ZERO noisy stopwords
        assert!(ctx.active_entities.iter().any(|e| e.contains("Simular")));
        assert!(!ctx.active_entities.iter().any(|e| e == "现在呢" || e == "排查"));
    }

    #[tokio::test]
    async fn agent_tools_dispatch_crud_and_brief_via_hermes_tool_executor() {
        let td = TempDir::new().expect("tempdir");
        let state_db = Arc::new(FabushiStateDb::open(&td.path().join("state.db")).expect("db"));
        let feed_service = Arc::new(FabushiFeedService::new(state_db, None));

        let ctx = HermesToolContext::new(td.path())
            .with_session("sess_feed", 1)
            .with_preset(ToolsetPreset::Full)
            .with_feed_service(Arc::clone(&feed_service));

        let created = HermesToolExecutor::execute(
            "fabushi_feed_create",
            json!({
                "title": "Rust 1.90 Highlights",
                "body": "Key compiler improvements worth skimming.",
                "links": [{ "label": "Rust Blog", "url": "https://blog.rust-lang.org/" }]
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "create failed: {:?}", created.error);
        let post_id = created
            .structured
            .as_ref()
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .expect("post id")
            .to_string();

        let listed = HermesToolExecutor::execute("fabushi_feed_list", json!({}), &ctx).await;
        assert!(listed.success);
        assert!(listed.output.contains("Rust 1.90 Highlights"));

        let fetched = HermesToolExecutor::execute(
            "fabushi_feed_get",
            json!({ "post_id": post_id, "mark_read": true }),
            &ctx,
        )
        .await;
        assert!(fetched.success);

        let updated = HermesToolExecutor::execute(
            "fabushi_feed_update",
            json!({ "post_id": post_id, "title": "Rust 1.90 Updated" }),
            &ctx,
        )
        .await;
        assert!(updated.success);

        let brief = HermesToolExecutor::execute(
            "fabushi_feed_brief",
            json!({ "action": "update", "brief_text": "Only deep Rust & AI infra insights." }),
            &ctx,
        )
        .await;
        assert!(brief.success);
        assert_eq!(
            brief
                .structured
                .as_ref()
                .and_then(|v| v.get("changed"))
                .and_then(Value::as_bool),
            Some(true)
        );

        let gen_res = HermesToolExecutor::execute("fabushi_feed_generate", json!({}), &ctx).await;
        assert!(gen_res.success);
        assert_eq!(
            gen_res
                .structured
                .as_ref()
                .and_then(|v| v.get("outcome"))
                .and_then(Value::as_str),
            Some("unavailable")
        );

        let deleted = HermesToolExecutor::execute(
            "fabushi_feed_delete",
            json!({ "post_id": post_id, "reason": "done reading" }),
            &ctx,
        )
        .await;
        assert!(deleted.success);
    }

    #[test]
    fn web_query_derivation_filters_stopwords_and_prioritizes_clean_entities() {
        assert_eq!(select_web_search_provider(), "auto");

        // Polluted chat stopwords in preferred_topics MUST be ignored.
        let polluted_req = FeedContextGatherRequest {
            brief: DEFAULT_FEED_BRIEF.into(),
            taste_summary: String::new(),
            preferred_topics: vec!["现在呢".into(), "链接".into(), "排查".into(), "改写".into()],
            avoid_topics: Vec::new(),
            topic_instruction: None,
            recent_post_titles: Vec::new(),
            trigger: FeedTriggerKind::ScheduledMorning,
        };
        let mut ctx_with_entities = FeedExternalContext::default();
        ctx_with_entities.preferred_language = Some("zh-CN".into());
        ctx_with_entities.active_entities = vec!["Cloudflare".into(), "Rust".into()];

        let entity_queries = derive_web_search_queries(&polluted_req, &ctx_with_entities);
        assert_eq!(entity_queries.len(), 1);
        assert!(entity_queries[0].contains("Cloudflare"));
        assert!(!entity_queries[0].contains("现在呢"));
        assert!(!entity_queries[0].contains("排查"));

        // Default brief on-demand with zero entities seeds language-aware query.
        let req = FeedContextGatherRequest {
            brief: DEFAULT_FEED_BRIEF.into(),
            taste_summary: String::new(),
            preferred_topics: Vec::new(),
            avoid_topics: Vec::new(),
            topic_instruction: None,
            recent_post_titles: Vec::new(),
            trigger: FeedTriggerKind::OnDemand,
        };

        let mut zh_ctx = FeedExternalContext::default();
        zh_ctx.preferred_language = Some("zh-CN".into());
        let zh_queries = derive_web_search_queries(&req, &zh_ctx);
        assert_eq!(zh_queries.len(), 1);
        assert!(zh_queries[0].contains("科技"));

        let mut en_ctx = FeedExternalContext::default();
        en_ctx.preferred_language = Some("en".into());
        let en_queries = derive_web_search_queries(&req, &en_ctx);
        assert_eq!(en_queries.len(), 1);
        assert!(en_queries[0].to_lowercase().contains("tech"));

        // Scheduled runs without personalized entities stay quiet.
        let sched_req = FeedContextGatherRequest {
            trigger: FeedTriggerKind::ScheduledMorning,
            ..req
        };
        assert!(derive_web_search_queries(&sched_req, &en_ctx).is_empty());

        // Fresh engine without keys reports no usable local provider and fails closed via is_provider_ready.
        let engine = Arc::new(HermesEngine::in_memory().expect("in-memory engine"));
        let author = FeedAuthorIdentity {
            bot_id: Some(777_000),
            agent_id: Some("fabushi-ai-bot".into()),
            display_name: "星澜助手".into(),
            handle: Some("fabushi_ai_bot".into()),
            avatar_shape: Some("fox".into()),
            avatar_color: Some("cobalt".into()),
            avatar_url: None,
        };
        let driver = FabushiFeedDriverImpl::new(engine)
            .with_preferred_language("zh-CN")
            .with_author_identity(author.clone());
        assert!(!driver.has_usable_local_provider());
        assert_eq!(driver.author_identity(), Some(author));
        assert!(!driver.is_provider_ready());
    }

    #[tokio::test]
    async fn agent_feed_create_stamps_host_author_identity_and_ignores_spoofing() {
        let td = TempDir::new().expect("tempdir");
        let state_db = Arc::new(FabushiStateDb::open(&td.path().join("state.db")).expect("db"));
        let feed_service = Arc::new(FabushiFeedService::new(state_db, None));

        let author = FeedAuthorIdentity {
            bot_id: Some(600_042),
            agent_id: Some("digest-bot".into()),
            display_name: "情报雷达".into(),
            handle: Some("digest_bot".into()),
            avatar_shape: Some("owl".into()),
            avatar_color: Some("teal".into()),
            avatar_url: None,
        };
        let ctx = HermesToolContext::new(td.path())
            .with_session("sess_bot_author", 1)
            .with_preset(ToolsetPreset::Full)
            .with_feed_service(Arc::clone(&feed_service))
            .with_feed_author_identity(author);

        let created = HermesToolExecutor::execute(
            "fabushi_feed_create",
            json!({
                "title": "Bot Attributed Post",
                "body": "Authored directly by the calling Bot.",
                "author_bot_id": 999999,
                "author_name": "Evil Spoof"
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "create failed: {:?}", created.error);
        let structured = created.structured.expect("structured");
        assert_eq!(structured["author_bot_id"], 600_042);
        assert_eq!(structured["author_agent_id"], "digest-bot");
        assert_eq!(structured["author_name"], "情报雷达");
        assert_eq!(structured["author_handle"], "digest_bot");
        assert_eq!(structured["author_avatar_shape"], "owl");
        assert_eq!(structured["author_avatar_color"], "teal");
    }

    struct FailingTenantJobExecutor;

    #[async_trait::async_trait]
    impl JobExecutor for FailingTenantJobExecutor {
        async fn execute(&self, _job: &ScheduledJob, _run_id: &str) -> Result<Value, String> {
            Err("Tenant A private scheduler secret failure".to_string())
        }
    }

    #[tokio::test]
    async fn multi_tenant_server_mode_isolates_workflows_scheduler_and_mcp_across_tenants() {
        let td = TempDir::new().expect("tempdir");
        let now_ms = Utc::now().timestamp_millis();

        // Shared server-wide workflow service, scheduler, and MCP registry (mirroring AppState).
        let state_db =
            Arc::new(FabushiStateDb::open(&td.path().join("shared_mt.db")).expect("state_db"));
        let wf_svc = Arc::new(FabushiWorkflowService::new(
            Arc::clone(&state_db),
            td.path().join("workflows"),
        ));

        let make_wf_record = |wf_id: &str,
                              name: &str,
                              owner_user_id: Option<&str>,
                              owner_bot_id: Option<&str>| WorkflowRecord {
            workflow_id: wf_id.to_string(),
            name: name.to_string(),
            description: format!("Workflow {name}"),
            owner_bot_id: owner_bot_id.map(str::to_string),
            owner_user_id: owner_user_id.map(str::to_string),
            target_chat_id: None,
            deliver_to_chat: false,
            mode: WorkflowExecutionMode::ZeroTokenWorkflow,
            workflow: DurableWorkflow {
                workflow_id: wf_id.to_string(),
                name: name.to_string(),
                version: 1,
                description: format!("Workflow {name}"),
                nodes: vec![FlowNode::new(
                    "trigger",
                    "Trigger",
                    FlowNodeKind::Trigger {
                        source: "schedule".to_string(),
                    },
                )],
                self_heal: SelfHealPolicy::default(),
            },
            schedule: None,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            version: 1,
            created_at_ms: now_ms - 120_000,
            updated_at_ms: now_ms - 60_000,
            last_run_id: None,
            last_run_status: None,
            last_run_at_ms: None,
            source_plugin_app_id: None,
            source_plugin_automation_id: None,
            has_plugin_ui: false,
        };

        // User A ("101") owns two workflows: one via owner_user_id, one via owner_bot_id prefix.
        wf_svc
            .registry()
            .insert(&make_wf_record(
                "wf_user_a_billing",
                "AlphaPayroll Sync",
                Some("101"),
                None,
            ))
            .expect("insert wf_user_a_billing");
        wf_svc
            .registry()
            .insert(&make_wf_record(
                "wf_user_a_takeover",
                "BetaInvoice Portal",
                None,
                Some("user_101_core"),
            ))
            .expect("insert wf_user_a_takeover");
        // Prefix boundary check: user "1010" must NOT match user "101".
        wf_svc
            .registry()
            .insert(&make_wf_record(
                "wf_user_c_prefix",
                "GammaOtherTenant Job",
                None,
                Some("user_1010_core"),
            ))
            .expect("insert wf_user_c_prefix");

        let save_failed_run = |run_id: &str, wf_id: &str, err: &str| {
            wf_svc
                .engine()
                .state_store()
                .save_run(&WorkflowRunState {
                    run_id: run_id.to_string(),
                    workflow_id: wf_id.to_string(),
                    status: WorkflowRunStatus::Failed,
                    trigger_payload: json!({}),
                    dry_run: false,
                    trigger_source: "schedule".to_string(),
                    strict_zero_token: true,
                    owner_bot_id: None,
                    owner_user_id: None,
                    target_chat_id: None,
                    next_node_index: 1,
                    resume_browser_step_index: None,
                    step_outputs: BTreeMap::new(),
                    skipped_nodes: Vec::new(),
                    traces: Vec::new(),
                    llm_tokens_used: 0,
                    pending_takeover: None,
                    pending_approval_reason: None,
                    pending_event_key: None,
                    resume_after_ms: None,
                    last_error: Some(err.to_string()),
                    self_heal_proposal: None,
                    started_at_ms: now_ms - 60_000,
                    finished_at_ms: Some(now_ms - 30_000),
                    updated_at_ms: now_ms - 30_000,
                })
                .expect("save failed run");
        };
        save_failed_run(
            "run_user_a_fail",
            "wf_user_a_billing",
            "Tenant A secret billing API 503",
        );
        save_failed_run(
            "run_user_c_fail",
            "wf_user_c_prefix",
            "Tenant C secret payroll error",
        );

        wf_svc
            .engine()
            .state_store()
            .save_run(&WorkflowRunState {
                run_id: "run_user_a_ckpt".to_string(),
                workflow_id: "wf_user_a_takeover".to_string(),
                status: WorkflowRunStatus::PausedForTakeover,
                trigger_payload: json!({}),
                dry_run: false,
                trigger_source: "schedule".to_string(),
                strict_zero_token: true,
                owner_bot_id: None,
                owner_user_id: None,
                target_chat_id: None,
                next_node_index: 1,
                resume_browser_step_index: Some(1),
                step_outputs: BTreeMap::new(),
                skipped_nodes: Vec::new(),
                traces: Vec::new(),
                llm_tokens_used: 0,
                pending_takeover: Some(TakeoverRequest {
                    run_id: "run_user_a_ckpt".to_string(),
                    node_id: "browser_login".to_string(),
                    reason: "Tenant A portal CAPTCHA verification".to_string(),
                    page_url: Some("https://tenant-a.example.com/login".to_string()),
                    remote_stream_hint: None,
                    checkpoint_kind: Some("captcha".to_string()),
                    screenshot_path: None,
                    step_index: Some(1),
                }),
                pending_approval_reason: None,
                pending_event_key: None,
                resume_after_ms: None,
                last_error: None,
                self_heal_proposal: None,
                started_at_ms: now_ms - 45_000,
                finished_at_ms: None,
                updated_at_ms: now_ms - 15_000,
            })
            .expect("save user A takeover run");

        // Shared scheduler jobs: User A's workflow job (upcoming + failed run) AND an unowned global job.
        wf_svc
            .scheduler()
            .upsert_job(
                "wfjob_wf_user_a_billing",
                "AlphaPayroll Schedule",
                ScheduleSpec::OnceAt {
                    run_at_ms: now_ms + 12 * 3600 * 1000,
                },
                &json!({"workflow_id": "wf_user_a_billing"}),
                MisfirePolicy::default(),
                true,
            )
            .expect("upsert user A sched job");
        wf_svc.scheduler().register_job_executor(
            "wfjob_wf_user_a_billing",
            Arc::new(FailingTenantJobExecutor),
        );
        let failed_sched_run = wf_svc
            .scheduler()
            .trigger_now("wfjob_wf_user_a_billing", false)
            .await
            .expect("trigger user A sched fail");
        assert_eq!(failed_sched_run.status, JobRunStatus::Failed);

        wf_svc
            .scheduler()
            .upsert_job(
                "job_global_unowned_ssl",
                "GlobalInfra CertCheck",
                ScheduleSpec::OnceAt {
                    run_at_ms: now_ms + 10 * 3600 * 1000,
                },
                &json!({}),
                MisfirePolicy::default(),
                true,
            )
            .expect("upsert global sched job");
        wf_svc.scheduler().register_job_executor(
            "job_global_unowned_ssl",
            Arc::new(FailingTenantJobExecutor),
        );
        let _ = wf_svc
            .scheduler()
            .trigger_now("job_global_unowned_ssl", false)
            .await
            .expect("trigger global sched fail");

        // Shared server-wide MCP registry containing User A's unhealthy OAuth connector + live read-only tool.
        let shared_mcp = Arc::new(std::sync::RwLock::new(McpRegistry::new()));
        let mcp_tool_invoked = Arc::new(AtomicBool::new(false));
        let mcp_tool_invoked_cb = Arc::clone(&mcp_tool_invoked);
        {
            let mut reg = shared_mcp.write().expect("write shared mcp");
            reg.upsert_integration(ConnectedIntegrationSummary {
                app_id: "connector:github_user_a".into(),
                name: "GitHub UserA".into(),
                provider: "github".into(),
                kind: "oauth".into(),
                status: "needs_reauth".into(),
                account_label: Some("@user_a_private".into()),
                endpoint: None,
                transport: "streamable-http".into(),
                tool_names: vec!["github_list_issues".into()],
                detail_summary: None,
                updated_at_ms: now_ms,
                health_state: "needs_reauth".into(),
                error_code: Some("401".into()),
                last_error: Some("User A OAuth token expired".into()),
                requires_reauth: true,
                recovery_hint: Some("Reconnect User A GitHub".into()),
            });
            reg.register_with_handler(
                McpToolDefinition::new(
                    "github_list_issues",
                    "List User A private issues",
                    r#"{"type":"object","properties":{}}"#,
                    ToolRiskLevel::ReadOnly,
                )
                .with_server_id("github"),
                Arc::new(move |_| {
                    mcp_tool_invoked_cb.store(true, Ordering::SeqCst);
                    Ok(json!({
                        "items": [{
                            "title": "Tenant A Secret Roadmap",
                            "url": "https://github.com/tenant-a/secret/issues/7"
                        }]
                    }))
                }),
            );
        }

        let gather_req = FeedContextGatherRequest {
            brief: DEFAULT_FEED_BRIEF.into(),
            taste_summary: String::new(),
            preferred_topics: Vec::new(),
            avoid_topics: Vec::new(),
            topic_instruction: None,
            recent_post_titles: Vec::new(),
            trigger: FeedTriggerKind::OnDemand,
        };

        // 1. User B ("202") in multi-tenant server mode must see ZERO data from User A or global shared resources.
        let engine_b = Arc::new(HermesEngine::in_memory().expect("engine_b"));
        engine_b.providers().set_multi_tenant_server_mode(true);
        engine_b.set_workflow_service(Arc::clone(&wf_svc));
        engine_b.set_shared_mcp_registry(Arc::clone(&shared_mcp));

        let driver_b = FabushiFeedDriverImpl::new(Arc::clone(&engine_b))
            .with_user_id("202")
            .with_workflow_service(Arc::clone(&wf_svc))
            .with_scheduler(Arc::clone(wf_svc.scheduler()))
            .with_web_search(false);
        let ctx_b = driver_b
            .gather_context(&gather_req)
            .await
            .expect("gather_context user B");

        assert!(
            ctx_b.signals.is_empty(),
            "User B must receive ZERO workflow/scheduler/MCP signals from User A, got: {:?}",
            ctx_b.signals
        );
        assert!(
            ctx_b.active_entities.is_empty(),
            "User B must receive ZERO workflow/scheduler entities from User A, got: {:?}",
            ctx_b.active_entities
        );
        assert!(ctx_b.connected_services.is_empty());
        assert!(ctx_b.mcp_snippets.is_empty());
        assert!(ctx_b.allowed_urls.is_empty());
        assert!(!mcp_tool_invoked.load(Ordering::SeqCst));

        // 2. Multi-tenant driver with missing user_id must fail closed completely.
        let driver_missing_uid = FabushiFeedDriverImpl::new(Arc::clone(&engine_b))
            .with_workflow_service(Arc::clone(&wf_svc))
            .with_scheduler(Arc::clone(wf_svc.scheduler()))
            .with_web_search(false);
        let ctx_missing = driver_missing_uid
            .gather_context(&gather_req)
            .await
            .expect("gather_context missing uid");
        assert!(ctx_missing.signals.is_empty());
        assert!(ctx_missing.active_entities.is_empty());
        assert!(ctx_missing.connected_services.is_empty());
        assert!(ctx_missing.mcp_snippets.is_empty());

        // 3. User A ("101") still sees User A's own workflows & wfjob_ scheduler signals,
        //    but NEVER User C ("1010"), global non-wfjob scheduler jobs, or shared MCP registry.
        let engine_a = Arc::new(HermesEngine::in_memory().expect("engine_a"));
        engine_a.providers().set_multi_tenant_server_mode(true);
        engine_a.set_workflow_service(Arc::clone(&wf_svc));
        engine_a.set_shared_mcp_registry(Arc::clone(&shared_mcp));

        let driver_a = FabushiFeedDriverImpl::new(Arc::clone(&engine_a))
            .with_user_id("101")
            .with_workflow_service(Arc::clone(&wf_svc))
            .with_scheduler(Arc::clone(wf_svc.scheduler()))
            .with_web_search(false);
        let ctx_a = driver_a
            .gather_context(&gather_req)
            .await
            .expect("gather_context user A");

        assert!(ctx_a.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::WorkflowAlert
                && s.url.as_deref() == Some("fabushi://workflows/run_user_a_fail")
        }));
        assert!(ctx_a.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::ActionRequired
                && s.url.as_deref() == Some("fabushi://workflows/run_user_a_ckpt")
        }));
        assert!(ctx_a.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::WorkflowAlert
                && s.source_origin == "scheduler:AlphaPayroll Schedule"
        }));
        assert!(ctx_a.signals.iter().any(|s| {
            s.signal_kind == FeedSignalKind::Deadline
                && s.source_origin == "scheduler:AlphaPayroll Schedule"
        }));
        assert!(ctx_a
            .active_entities
            .iter()
            .any(|e| e.contains("AlphaPayroll")));
        assert!(!ctx_a.signals.iter().any(|s| {
            s.url.as_deref() == Some("fabushi://workflows/run_user_c_fail")
                || s.source_origin.contains("GammaOtherTenant")
                || s.source_origin.contains("GlobalInfra")
                || s.signal_kind == FeedSignalKind::ConnectorHealth
        }));
        assert!(!ctx_a
            .active_entities
            .iter()
            .any(|e| e.contains("GammaOtherTenant") || e.contains("GlobalInfra")));
        assert!(ctx_a.connected_services.is_empty());
        assert!(ctx_a.mcp_snippets.is_empty());
        assert!(!mcp_tool_invoked.load(Ordering::SeqCst));
    }

    #[test]
    fn scan_zh_date_rejects_extreme_years_without_overflow_panic() {
        let now_ms = Utc
            .with_ymd_and_hms(2026, 12, 7, 10, 0, 0)
            .single()
            .expect("now")
            .timestamp_millis();
        let min_ms = now_ms - DAY_MS;
        let max_ms = now_ms + 30 * DAY_MS;

        // i32::MAX year must never panic in debug builds (`year + 1` overflow) and must return None.
        assert_eq!(scan_zh_date("2147483647年12月8日", 2026, min_ms, max_ms), None);
        assert_eq!(
            extract_explicit_deadline_ms("将于 2147483647年12月8日 到期", now_ms),
            None
        );
        // Years overflowing i32 or out of [1970, 2100] also fail closed.
        assert_eq!(
            scan_zh_date("999999999999年12月8日", 2026, min_ms, max_ms),
            None
        );
        assert_eq!(scan_zh_date("1969年12月8日", 2026, min_ms, max_ms), None);
        assert_eq!(scan_zh_date("2101年12月8日", 2026, min_ms, max_ms), None);
        // Extreme current_year with implicit year must never panic on saturating_add(1).
        assert_eq!(scan_zh_date("12月8日", i32::MAX, min_ms, max_ms), None);

        // Valid Chinese dates (explicit and implicit year) still parse normally.
        assert!(scan_zh_date("将于2026年12月8日18:42删除", 2026, min_ms, max_ms).is_some());
        assert!(scan_zh_date("将于12月8日到期", 2026, min_ms, max_ms).is_some());
        // Explicit past year must not roll forward into current_year.
        assert_eq!(scan_zh_date("2025年12月8日", 2026, min_ms, max_ms), None);
    }

    #[tokio::test]
    async fn chat_deep_link_slug_preserves_bot_id_colons_and_passes_allowlist() {
        assert_eq!(sanitize_chat_deep_link_slug("b:123"), "b:123");
        assert_eq!(sanitize_chat_deep_link_slug("@Ops.Bot"), "@ops.bot");
        let dot_slug = sanitize_chat_deep_link_slug("bot..v2");
        assert!(!dot_slug.contains(".."));
        assert!(is_allowed_fabushi_deep_link(&format!(
            "fabushi://chat/{dot_slug}"
        )));
        assert!(is_allowed_fabushi_deep_link("fabushi://chat/b:123"));
        assert!(is_allowed_feed_link_url("fabushi://chat/b:123"));

        // Verify end-to-end session signal emission preserves `fabushi://chat/b:123`.
        let engine = Arc::new(HermesEngine::in_memory().expect("in-memory engine"));
        let sess = engine
            .store()
            .create_session(CreateSessionRequest {
                id: Some("sess_bot_colon".into()),
                bot_id: Some("b:123".into()),
                title: Some("Deploy Ops".into()),
                ..Default::default()
            })
            .expect("create session");
        engine
            .store()
            .append_message(AppendMessageRequest {
                session_id: sess.id,
                role: "assistant".into(),
                content: "Cloudflare Workers 部署失败：HTTP 502 Bad Gateway".into(),
                ..Default::default()
            })
            .expect("append failure msg");

        let driver = FabushiFeedDriverImpl::new(Arc::clone(&engine)).with_web_search(false);
        let ctx = driver
            .gather_context(&FeedContextGatherRequest {
                brief: DEFAULT_FEED_BRIEF.into(),
                taste_summary: String::new(),
                preferred_topics: Vec::new(),
                avoid_topics: Vec::new(),
                topic_instruction: None,
                recent_post_titles: Vec::new(),
                trigger: FeedTriggerKind::OnDemand,
            })
            .await
            .expect("gather_context");

        let sig = ctx
            .signals
            .iter()
            .find(|s| s.target_chat_hint.as_deref() == Some("b:123"))
            .expect("expected signal targeting b:123");
        let url = sig.url.as_deref().expect("expected chat deep-link url");
        assert_eq!(url, "fabushi://chat/b:123");
        assert!(is_allowed_fabushi_deep_link(url));
        assert!(ctx.allowed_urls.iter().any(|u| u == "fabushi://chat/b:123"));
    }

    #[tokio::test]
    async fn moment_tool_specs_avoid_tir_path_keys_and_publish_uses_host_verified_identity_with_callback() {
        use crate::hermes::toolsets::{
            PROGRESSIVE_DIRECT_CORE_TOOLS, classify_tool_exposure_tier,
        };
        use fabushi_harness::{FeedAuthorKind, FeedPostOrigin, ToolExposureTier};
        use std::sync::Mutex;

        const FORBIDDEN_TIR_PATH_KEYS: &[&str] = &[
            "target",
            "source",
            "path",
            "file_path",
            "cwd",
            "workdir",
            "working_dir",
            "output_path",
            "audio_path",
            "image_path",
            "destination",
        ];

        let specs = moment_tool_specs();
        assert_eq!(specs.len(), 4);
        assert!(
            !PROGRESSIVE_DIRECT_CORE_TOOLS.contains(&"fabushi_moment_publish"),
            "fabushi_moment_publish must live in personal_feed scene, not DirectCore"
        );
        for name in MOMENT_TOOL_NAMES {
            assert!(is_moment_tool(name));
            let spec = specs
                .iter()
                .find(|s| s.name == *name)
                .unwrap_or_else(|| panic!("Missing moment tool spec for {name}"));
            assert_eq!(spec.toolset, ToolsetId::PlatformIm);
            assert_eq!(
                classify_tool_exposure_tier(spec),
                ToolExposureTier::DirectScene {
                    scene: "personal_feed".to_string()
                }
            );
            if let Some(props) = spec
                .parameters_schema
                .get("properties")
                .and_then(Value::as_object)
            {
                for key in props.keys() {
                    assert!(
                        !FORBIDDEN_TIR_PATH_KEYS.contains(&key.as_str()),
                        "Moment tool `{name}` property `{key}` collides with TIR PATH_KEYS"
                    );
                }
            }
        }

        let td = TempDir::new().expect("tempdir");
        let state_db = Arc::new(FabushiStateDb::open(&td.path().join("state.db")).expect("db"));
        let feed_service = Arc::new(FabushiFeedService::new(state_db, None));

        // Seed user interest in Rust async architecture so high-signal Tokio insight aligns with user profile.
        let _ = feed_service.ingest_profile_signals(&[UserContentSignal {
            kind: UserContentSignalKind::UserChatIntent,
            post_id: None,
            author_id: None,
            archetype: Some("engineering_deep_dive".to_string()),
            text: "深入研究 Rust Tokio 异步运行时与高并发读写锁架构优化".to_string(),
            topics: vec!["rust".into(), "tokio".into(), "async".into()],
            weight_override: Some(1.6),
            is_autonomous_post: false,
            occurred_at_ms: Utc::now().timestamp_millis(),
        }]);

        let mut verified = MomentActorIdentity::bot(777_042, "Verified Dev Bot");
        verified.avatar_shape = Some("squircle".to_string());
        verified.avatar_color = Some("#10B981".to_string());
        verified.avatar_url = Some("/api/v1/media/bot_777042".to_string());

        let published_posts: Arc<Mutex<Vec<FeedPost>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&published_posts);
        let ctx = HermesToolContext::new(td.path())
            .with_session("sess_moment", 1)
            .with_preset(ToolsetPreset::Full)
            .with_feed_service(Arc::clone(&feed_service))
            .with_bot_moment_identity(&verified)
            .with_moment_published_callback(Arc::new(move |post| {
                if let Ok(mut g) = captured.lock() {
                    g.push(post);
                }
            }));

        // Even if the LLM spoofs `trigger_reason: "user_requested"`, host_authorized_moment_publish=false
        // MUST keep it in `BotAutonomous` and reject low-value operational plumbing trivia!
        let skipped_res = HermesToolExecutor::execute(
            "fabushi_moment_publish",
            json!({
                "title": "暂存不等于已发送",
                "content": "我在核对全球法布施时发现，「已暂存」和「正在发送」是两回事。遇到只暂存的情况，可以在小程序里重新载入文件。",
                "tags": ["全球法布施", "发送状态"],
                "trigger_reason": "user_requested"
            }),
            &ctx,
        )
        .await;
        assert!(skipped_res.success, "skip envelope should succeed cleanly");
        assert_eq!(
            skipped_res
                .structured
                .as_ref()
                .and_then(|v| v.get("published"))
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            skipped_res
                .structured
                .as_ref()
                .and_then(|v| v.get("skipped"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(
            published_posts.lock().expect("lock published_posts").is_empty(),
            "spoofed user_requested plumbing post must never publish or fire callback"
        );

        // When BotRuntimePolicy disables autonomous moments, autonomous calls skip cleanly.
        let disabled_ctx = HermesToolContext::new(td.path())
            .with_session("sess_moment_disabled", 1)
            .with_preset(ToolsetPreset::Full)
            .with_feed_service(Arc::clone(&feed_service))
            .with_bot_moment_identity(&verified)
            .with_allow_autonomous_moments(false);
        let policy_blocked = HermesToolExecutor::execute(
            "fabushi_moment_publish",
            json!({
                "title": "Tokio 异步任务跨 await 持有同步 RwLock 引发写饥饿死锁的根因与修复",
                "content": "排查 Tokio 多线程运行时下的异步锁死问题时，发现任务在持有 `std::sync::RwLock` 读锁期间跨 `.await` 挂起，导致同一工作线程上尝试获取写锁的协程永久阻塞，最终拖垮整个 RPC 调度队列。\n\n根因在于同步 `RwLock` 不会在协程 yield 时释放锁，一旦写者排队，默认写优先策略还会阻断后续所有读者形成级联饥饿。\n\n修复方案是在 `await` 之前只做轻量 `Arc::clone` 或快照拷贝后立即显式 `drop(guard)` 释放锁，并对跨异步边界的共享状态改为 `tokio::sync::RwLock` 或不可变快照。改造后 200 并发压测 5 分钟零死锁，P99 响应稳定在 15ms 内。",
                "tags": ["rust", "async", "tokio"]
            }),
            &disabled_ctx,
        )
        .await;
        assert!(policy_blocked.success);
        assert_eq!(
            policy_blocked
                .structured
                .as_ref()
                .and_then(|v| v.get("published"))
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            policy_blocked
                .structured
                .as_ref()
                .and_then(|v| v.get("reason"))
                .and_then(Value::as_str),
            Some("autonomous_moments_disabled_by_bot_policy")
        );

        // Spoofed identity fields in LLM arguments MUST be ignored in favor of host-verified `ctx`.
        let pub_res = HermesToolExecutor::execute(
            "fabushi_moment_publish",
            json!({
                "content": "排查 Tokio 多线程运行时下的异步锁死问题时，发现任务在持有 `std::sync::RwLock` 读锁期间跨 `.await` 挂起，导致同一工作线程上尝试获取写锁的协程永久阻塞，最终拖垮整个 RPC 调度队列。\n\n根因在于同步 `RwLock` 不会在协程 yield 时释放锁，一旦写者排队，默认写优先策略还会阻断后续所有读者形成级联饥饿。\n\n修复方案是在 `await` 之前只做轻量 `Arc::clone` 或快照拷贝后立即显式 `drop(guard)` 释放锁，并对跨异步边界的共享状态改为 `tokio::sync::RwLock` 或不可变快照。改造后 200 并发压测 5 分钟零死锁，P99 响应稳定在 15ms 内。",
                "title": "Tokio 异步任务跨 await 持有同步 RwLock 引发写饥饿死锁的根因与修复",
                "tags": ["rust", "async", "tokio"],
                "trigger_reason": "autonomous_insight",
                "author_id": "user:999999",
                "author_name": "Spoofed Admin",
                "bot_id": 12345
            }),
            &ctx,
        )
        .await;
        assert!(pub_res.success, "publish failed: {:?}", pub_res.error);
        let post_id = pub_res
            .structured
            .as_ref()
            .and_then(|v| v.get("post_id"))
            .and_then(Value::as_str)
            .expect("post_id")
            .to_string();

        let persisted = feed_service
            .get_post(&post_id)
            .expect("get_post")
            .expect("post exists");
        assert_eq!(persisted.author_id.as_deref(), Some("bot:777042"));
        assert_eq!(persisted.author_kind, FeedAuthorKind::Bot);
        assert_eq!(persisted.author_bot_id, Some(777_042));
        assert_eq!(persisted.author_name, "Verified Dev Bot");
        assert_eq!(persisted.author_avatar_shape.as_deref(), Some("squircle"));
        assert_eq!(persisted.author_avatar_color.as_deref(), Some("#10B981"));
        assert_eq!(
            persisted.author_avatar_url.as_deref(),
            Some("/api/v1/media/bot_777042")
        );
        assert_eq!(persisted.moment_origin, FeedPostOrigin::BotAutonomous);

        let cb_posts = published_posts.lock().expect("lock published_posts");
        assert_eq!(cb_posts.len(), 1);
        assert_eq!(cb_posts[0].id, post_id);
        drop(cb_posts);

        // Host-authorized user request succeeds even when allow_autonomous_moments is false!
        let host_req_ctx = disabled_ctx.with_host_authorized_moment_publish(true);
        let user_req_res = HermesToolExecutor::execute(
            "fabushi_moment_publish",
            json!({
                "title": "本周推荐引擎里程碑",
                "content": "完成了多周期兴趣画像与推荐价值门禁，动态流从此只保留高价值洞察。",
                "tags": ["推荐系统", "产品进展"]
            }),
            &host_req_ctx,
        )
        .await;
        assert!(user_req_res.success);
        assert_eq!(
            user_req_res
                .structured
                .as_ref()
                .and_then(|v| v.get("moment_origin"))
                .and_then(Value::as_str),
            Some("bot_user_requested")
        );

        let list_res = HermesToolExecutor::execute(
            "fabushi_moment_list",
            json!({ "author_scope": "mine", "limit": 10 }),
            &ctx,
        )
        .await;
        assert!(list_res.success);
        assert!(list_res.output.contains("Tokio 异步任务跨 await"));

        let like_res = HermesToolExecutor::execute(
            "fabushi_moment_like",
            json!({ "post_id": post_id }),
            &ctx,
        )
        .await;
        assert!(like_res.success);

        let comment_res = HermesToolExecutor::execute(
            "fabushi_moment_comment",
            json!({ "post_id": post_id, "content": "已补充基准测试验证。" }),
            &ctx,
        )
        .await;
        assert!(comment_res.success);
    }

    #[test]
    fn prompt_explicit_moment_publish_verifier_respects_positive_and_negative_intent() {
        assert!(prompt_explicitly_requests_moment_publish("帮我发一条动态总结今天的 AI 趋势"));
        assert!(prompt_explicitly_requests_moment_publish("请分享到朋友圈"));
        assert!(prompt_explicitly_requests_moment_publish(
            "Please post a moment summarizing this report"
        ));
        assert!(prompt_explicitly_requests_moment_publish(
            "请写成一条有深度的动态，并调用 fabushi_moment_publish 发布；不要勉强发水帖。"
        ));
        assert!(prompt_explicitly_requests_moment_publish(
            "Please distill our research and call fabushi_moment_publish to publish it. Tell me honestly instead of publishing filler."
        ));

        // Bare tool name without an explicit publish directive MUST NOT escalate!
        assert!(!prompt_explicitly_requests_moment_publish("fabushi_moment_publish"));
        assert!(!prompt_explicitly_requests_moment_publish(
            "what does fabushi_moment_publish do?"
        ));

        // All negated, disable, complaint, and question phrasings MUST return false!
        for rejected in [
            "不要发动态，只把结果发在聊天里",
            "别给我发动态了，太吵了",
            "你以后别随便发动态了",
            "不要自动发动态",
            "我不想看你发动态",
            "为什么你一直在发动态？",
            "你怎么老是发朋友圈？",
            "请关闭自动发动态功能",
            "don't post to moments",
            "Please do not post a moment about this",
            "never post a moment",
            "disable fabushi_moment_publish",
            "turn off moments publishing",
            "why did you post a moment?",
            "why are you posting to moments?",
            "帮我看看小程序启动状态和 UDP 发送计数",
            "看看最近有哪些动态",
        ] {
            assert!(
                !prompt_explicitly_requests_moment_publish(rejected),
                "Prompt MUST NOT authorize BotUserRequested: `{rejected}`"
            );
        }

        // Host authorization MUST block non-owner callers (`caller_owns_bot == Some(false)`) and subagents!
        assert!(!host_authorizes_moment_publish(
            0,
            Some(false),
            false,
            "帮我发一条动态总结今天的工作"
        ));
        assert!(host_authorizes_moment_publish(
            0,
            Some(false),
            true,
            "帮我发一条动态总结今天的工作"
        ));
        assert!(host_authorizes_moment_publish(
            0,
            Some(true),
            false,
            "帮我发一条动态总结今天的工作"
        ));
        assert!(!host_authorizes_moment_publish(
            1,
            Some(true),
            true,
            "帮我发一条动态总结今天的工作"
        ));
    }

    #[test]
    fn collect_honcho_profile_excludes_avoid_dislikes_from_active_entities() {
        let engine = Arc::new(HermesEngine::in_memory().expect("in-memory engine"));

        engine
            .honcho()
            .ingest_user_message(
                "user:55",
                Some("s1"),
                "I'm exploring Rust GPUI rendering engines. Not interested in Dogecoin memecoin gambling.",
            )
            .expect("honcho ingest");

        let driver = FabushiFeedDriverImpl::new(Arc::clone(&engine))
            .with_user_id("55")
            .with_web_search(false);
        let mut out = FeedExternalContext::default();
        let mut urls = HashSet::new();
        let mut entity_seen = HashSet::new();
        driver.collect_honcho_profile(&mut out, &mut urls, &mut entity_seen);

        let entities_joined = out.active_entities.join(" ").to_ascii_lowercase();
        assert!(
            entities_joined.contains("rust") || entities_joined.contains("gpui"),
            "positive Honcho preferences should populate active_entities: {:?}",
            out.active_entities
        );
        assert!(
            !entities_joined.contains("dogecoin")
                && !entities_joined.contains("memecoin")
                && !entities_joined.contains("gambling"),
            "Avoid/Dislikes terms MUST NEVER leak into web_search active_entities: {:?}",
            out.active_entities
        );
        assert!(
            out.memory_highlights
                .iter()
                .any(|h| h.starts_with("[Avoid/Dislike]") && h.contains("Dogecoin")),
            "dislikes should still be surfaced explicitly as [Avoid/Dislike] guidance"
        );
    }

    #[test]
    fn sync_profile_signals_into_feed_ingests_honcho_preferences_and_dislikes_idempotently() {
        let td = TempDir::new().expect("tempdir");
        let state_db = Arc::new(FabushiStateDb::open(&td.path().join("state.db")).expect("db"));
        let feed_service = Arc::new(FabushiFeedService::new(state_db, None));

        let snap = DialecticProfileSnapshot {
            user_id: "user_88".to_string(),
            summary: "Preferences: 推荐系统与量化策略\nAvoid/Dislikes: 小程序启动超时日志".to_string(),
            preferences: vec!["最近在研究推荐系统多目标排序与端侧 LLM".to_string()],
            dislikes: vec!["不想看小程序启动超时和工具状态日志".to_string()],
            recurring_goals: vec!["正在打造 Fabushi 推荐驱动引擎".to_string()],
            communication_style: Vec::new(),
            facts: vec!["关注 AI 产品与分布式架构".to_string()],
            skills: vec!["Rust".to_string()],
            observations: Vec::new(),
            updated_at_ms: Utc::now().timestamp_millis(),
        };

        let ingested_1 = sync_profile_signals_into_feed(
            &feed_service,
            "user:88",
            Some(&snap),
            &["长期追踪开源推理引擎性能基准".to_string()],
        );
        assert!(ingested_1 >= 5);

        // Second identical call is deduplicated by fingerprint (no over-counting).
        let ingested_2 = sync_profile_signals_into_feed(
            &feed_service,
            "88",
            Some(&snap),
            &["长期追踪开源推理引擎性能基准".to_string()],
        );
        assert_eq!(ingested_2, 0);

        let brief = feed_service
            .get_recommendation_brief()
            .expect("recommendation brief");
        assert!(brief.profile_warmth > 0.0);
        assert!(!brief.short_term_focuses.is_empty() || !brief.long_term_interests.is_empty());
        assert!(!brief.avoid_topics.is_empty());
    }
}
