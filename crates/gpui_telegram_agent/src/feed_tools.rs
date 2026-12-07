//! First-class Personal Editorial Feed ("动态") agent tools and real [`FeedGenerationDriver`]
//! implementation backed by [`HermesEngine`].
//!
//! Security & honesty guarantees:
//! - Parameter schemas inherit directly from [`fabushi_harness::feed::fabushi_feed_tool_specs`]
//!   and deliberately avoid TIR `PATH_KEYS` (`path`, `target`, `source`, etc.).
//! - [`FabushiFeedDriverImpl::gather_context`] collects real local memory (`USER.md`, `MEMORY.md`,
//!   `SOUL.md`), `HonchoDialectics` user profile, active `cron_jobs`, `kanban_cards`, `todos`,
//!   live SSRF-safe `web_search`, and read-only connected `McpRegistry` sources — validating every
//!   collected URL through `validate_and_normalize_public_url` (`SafeHttpPolicy` + `browser_policy`).
//! - [`FabushiFeedDriverImpl::synthesize_post`] calls real [`ProviderRouter::complete`] with strict
//!   fail-closed behavior: if no real provider/key/subscription is configured (or only `local_hermes`
//!   is active), it returns `Err(FeedDriverError::Unavailable(...))` and NEVER synthesizes fake text.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use fabushi_harness::feed::{
    DEFAULT_FEED_BRIEF, FEED_TOOL_NAMES, FeedAuthorIdentity, FeedContextGatherRequest,
    FeedDriverError, FeedExternalContext, FeedExternalSnippet, FeedGenerationDriver,
    FeedTriggerKind, execute_feed_tool_with_author, extract_url_domain, fabushi_feed_tool_specs,
    is_feed_tool, validate_and_normalize_public_url,
};
use serde_json::{Value, json};

use crate::hermes::HermesEngine;
use crate::hermes::memory::MemoryTarget;
use crate::hermes::providers::{
    ProviderChatMessage, ProviderError, ProviderRequest, ProviderRouter, SystemPromptTier,
};
use crate::hermes::tools_file::TodoStatus;
use crate::hermes::tools_web_media::{WebSearchResult, execute_web_media_tool};
use crate::hermes::toolsets::{HermesToolContext, HermesToolResult, HermesToolSpec, ToolsetId};
use crate::mcp::ToolRiskLevel;

/// Canonical names of all 8 personal editorial feed tools.
pub const PERSONAL_FEED_TOOL_NAMES: &[&str] = FEED_TOOL_NAMES;

const MAX_WEB_SEARCH_QUERIES: usize = 2;
const WEB_SEARCH_TIMEOUT: Duration = Duration::from_secs(6);
const MCP_READ_TIMEOUT: Duration = Duration::from_secs(3);
const CONTEXT_GATHER_TIMEOUT: Duration = Duration::from_secs(10);
const SYNTHESIS_TIMEOUT: Duration = Duration::from_secs(55);
const MAX_MCP_SNIPPET_TOOLS: usize = 3;
const MAX_SNIPPET_CHARS: usize = 520;

/// Returns `true` if `name` is one of the 8 built-in `fabushi_feed_*` personal editorial feed tools.
pub fn is_personal_feed_tool(name: &str) -> bool {
    is_feed_tool(name)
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

/// Concise system-prompt doctrine teaching agents how to manage the user's personal "动态" feed
/// without confusing it with the public multi-citizen `community_*` plaza.
pub fn personal_feed_prompt_guidance() -> &'static str {
    "Personal Editorial Feed (\"动态\" / Feed): you have 8 native tools (`fabushi_feed_list`, `fabushi_feed_get`, `fabushi_feed_generate`, `fabushi_feed_create`, `fabushi_feed_update`, `fabushi_feed_delete`, `fabushi_feed_reorder`, `fabushi_feed_brief`) for the user's private local autonomous editorial feed (separate from the public `community_*` plaza). When the user asks to inspect, edit, delete, reorder, or create items in their personal \"动态\" / feed, update their feed brief / taste preferences (\"口味\" / \"偏好\" / \"brief\"), or generate a fresh post right now, invoke these `fabushi_feed_*` tools directly and report verified post IDs, brief revisions, or honest `unavailable` provider status."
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

/// Real [`FeedGenerationDriver`] implementation backed by a [`HermesEngine`] instance.
///
/// Gathers live local context (3-tier memory files, Honcho user dialectics, active cron jobs,
/// kanban cards, todos, SSRF-safe web search, and connected read-only MCP sources) and calls the
/// real configured [`ProviderRouter`] with strict fail-closed semantics.
pub struct FabushiFeedDriverImpl {
    engine: Arc<HermesEngine>,
    user_id: Option<String>,
    model_override: Option<String>,
    preferred_language: Option<String>,
    author_identity: Option<FeedAuthorIdentity>,
    enable_web_search: bool,
}

impl std::fmt::Debug for FabushiFeedDriverImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FabushiFeedDriverImpl")
            .field("user_id", &self.user_id)
            .field("model_override", &self.model_override)
            .field("preferred_language", &self.preferred_language)
            .field("author_identity", &self.author_identity)
            .field("enable_web_search", &self.enable_web_search)
            .finish()
    }
}

impl FabushiFeedDriverImpl {
    pub fn new(engine: Arc<HermesEngine>) -> Self {
        let author_identity = engine.bot_author_identity();
        Self {
            engine,
            user_id: None,
            model_override: None,
            preferred_language: None,
            author_identity,
            enable_web_search: true,
        }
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
            let is_multi_tenant = user_router.is_multi_tenant_server_mode()
                || self.engine.providers().is_multi_tenant_server_mode();
            if let Some(found) = Self::try_usable_router(user_router) {
                return Some(found);
            }
            if is_multi_tenant {
                return None;
            }
        }
        Self::try_usable_router(self.engine.resolve_providers(None))
    }

    async fn gather_context_inner(
        &self,
        req: &FeedContextGatherRequest,
    ) -> Result<FeedExternalContext, FeedDriverError> {
        let mut out = FeedExternalContext {
            preferred_language: self.preferred_language.clone(),
            author: self
                .author_identity
                .clone()
                .or_else(|| self.engine.bot_author_identity()),
            ..Default::default()
        };
        let mut allowed_url_set = HashSet::new();

        // Extract any explicit public HTTP(S) URLs from brief or topic instruction.
        collect_urls_from_text(&req.brief, &mut out.allowed_urls, &mut allowed_url_set);
        if let Some(topic) = req.topic_instruction.as_deref() {
            collect_urls_from_text(topic, &mut out.allowed_urls, &mut allowed_url_set);
        }

        // 1. Local MemoryManager (USER.md, MEMORY.md, SOUL.md)
        self.collect_local_memory(&mut out, &mut allowed_url_set);

        // 2. HonchoDialectics user profile
        self.collect_honcho_profile(&mut out, &mut allowed_url_set);

        // 3. Active cron_jobs, kanban_cards, and todos
        self.collect_active_work(&mut out, &mut allowed_url_set);

        // 4 & 5. Run connected read-only MCP sources and live SSRF-safe web search concurrently
        // under a tight total budget so slow external endpoints never stall feed generation.
        let mut mcp_out = FeedExternalContext::default();
        let mut mcp_urls = HashSet::new();
        let mut web_out = FeedExternalContext {
            user_profile_summary: out.user_profile_summary.clone(),
            memory_highlights: out.memory_highlights.clone(),
            active_goals: out.active_goals.clone(),
            active_tasks: out.active_tasks.clone(),
            preferred_language: out.preferred_language.clone(),
            ..Default::default()
        };
        let mut web_urls = HashSet::new();
        let enable_web = self.enable_web_search;
        let _ = tokio::time::timeout(CONTEXT_GATHER_TIMEOUT, async {
            tokio::join!(
                self.collect_mcp_readonly_sources(&mut mcp_out, &mut mcp_urls),
                async {
                    if enable_web {
                        self.collect_web_search_snippets(req, &mut web_out, &mut web_urls)
                            .await;
                    }
                }
            );
        })
        .await;

        out.connected_services.extend(mcp_out.connected_services);
        out.mcp_snippets.extend(mcp_out.mcp_snippets);
        out.web_snippets.extend(web_out.web_snippets);
        for url in mcp_out
            .allowed_urls
            .into_iter()
            .chain(web_out.allowed_urls.into_iter())
        {
            push_allowed_url(&mut out.allowed_urls, &mut allowed_url_set, url);
        }

        Ok(out)
    }

    fn collect_local_memory(
        &self,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
    ) {
        let memory = self.engine.memory();
        let mut profile_parts = Vec::new();

        if memory.has_soul() {
            if let Ok(soul) = memory.read_soul() {
                let soul_block = soul.render_prompt_block();
                let compact = truncate_chars(soul_block.trim(), 320);
                if !compact.is_empty() {
                    profile_parts.push(format!("Assistant persona: {compact}"));
                }
            }
        }

        if let Ok(user_mem) = memory.read(MemoryTarget::User) {
            for entry in user_mem.entries.into_iter().take(12) {
                let trimmed = entry.trim();
                if trimmed.is_empty() {
                    continue;
                }
                collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                out.memory_highlights
                    .push(format!("[USER.md] {}", truncate_chars(trimmed, 240)));
            }
        }

        if let Ok(agent_mem) = memory.read(MemoryTarget::Memory) {
            for entry in agent_mem.entries.into_iter().take(12) {
                let trimmed = entry.trim();
                if trimmed.is_empty() {
                    continue;
                }
                collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                out.memory_highlights
                    .push(format!("[MEMORY.md] {}", truncate_chars(trimmed, 240)));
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
    ) {
        let mut candidate_keys = Vec::new();
        if let Some(uid) = self.user_id.as_deref() {
            candidate_keys.push(uid);
        }
        if !candidate_keys.contains(&"default") {
            candidate_keys.push("default");
        }

        let honcho = self.engine.honcho();
        for key in candidate_keys {
            let Ok(profile) = honcho.profile(key) else {
                continue;
            };
            let has_data = !profile.summary.trim().is_empty()
                || !profile.recurring_goals.is_empty()
                || !profile.preferences.is_empty()
                || !profile.facts.is_empty();
            if !has_data {
                continue;
            }

            if !profile.summary.trim().is_empty() {
                collect_urls_from_text(&profile.summary, &mut out.allowed_urls, allowed_url_set);
                if out.user_profile_summary.is_empty() {
                    out.user_profile_summary = truncate_chars(profile.summary.trim(), 480);
                } else {
                    out.user_profile_summary.push('\n');
                    out.user_profile_summary
                        .push_str(&truncate_chars(profile.summary.trim(), 400));
                }
            }

            for goal in profile.recurring_goals.into_iter().take(8) {
                let trimmed = goal.trim();
                if !trimmed.is_empty() {
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    out.active_goals.push(truncate_chars(trimmed, 200));
                }
            }
            for pref in profile.preferences.into_iter().take(6) {
                let trimmed = pref.trim();
                if !trimmed.is_empty() {
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    out.memory_highlights
                        .push(format!("[Preference] {}", truncate_chars(trimmed, 200)));
                }
            }
            for fact in profile.facts.into_iter().take(6) {
                let trimmed = fact.trim();
                if !trimmed.is_empty() {
                    collect_urls_from_text(trimmed, &mut out.allowed_urls, allowed_url_set);
                    out.memory_highlights
                        .push(format!("[Fact] {}", truncate_chars(trimmed, 200)));
                }
            }
            break;
        }
    }

    fn collect_active_work(
        &self,
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
    ) {
        let store = self.engine.store();

        // Active cron jobs
        if let Ok(jobs) = store.list_cron_jobs(true) {
            for job in jobs.into_iter().take(8) {
                collect_urls_from_text(&job.prompt, &mut out.allowed_urls, allowed_url_set);
                let prompt_preview = truncate_chars(job.prompt.trim(), 140);
                out.active_schedules.push(format!(
                    "{} [{}]: {}",
                    job.name.trim(),
                    job.schedule.trim(),
                    prompt_preview
                ));
            }
        }

        // Active kanban cards (excluding done/completed/archived columns)
        if let Ok(boards) = store.list_kanban_boards() {
            for board in boards.into_iter().take(4) {
                if out.active_tasks.len() >= 12 {
                    break;
                }
                let Ok(cards) = store.list_kanban_cards(&board.id, None) else {
                    continue;
                };
                for card in cards {
                    if out.active_tasks.len() >= 12 {
                        break;
                    }
                    let col_lower = card.column_name.trim().to_ascii_lowercase();
                    if matches!(
                        col_lower.as_str(),
                        "done" | "completed" | "archived" | "closed" | "已完成"
                    ) {
                        continue;
                    }
                    collect_urls_from_text(&card.description, &mut out.allowed_urls, allowed_url_set);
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
        out: &mut FeedExternalContext,
        allowed_url_set: &mut HashSet<String>,
    ) {
        let registry = self.engine.effective_mcp_registry();
        let (connected_lines, readonly_targets) = {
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

            let mut targets = Vec::new();
            for def in reg.list_tools() {
                if targets.len() >= MAX_MCP_SNIPPET_TOOLS {
                    break;
                }
                if def.risk_level != ToolRiskLevel::ReadOnly || def.requires_approval {
                    continue;
                }
                if !is_safe_zero_arg_readonly_feed_mcp_tool(&def.name, &def.input_schema_json) {
                    continue;
                }
                if let Some((resolved_def, handler, relay)) = reg.resolve_tool_execution(&def.name) {
                    if handler.is_some() || relay.is_some() {
                        targets.push((resolved_def, handler, relay));
                    }
                }
            }
            (connected, targets)
        };

        out.connected_services.extend(connected_lines);

        for (def, handler, relay) in readonly_targets {
            let tool_name = def.name.clone();
            let server_id = def.server_id.clone();
            let call_res = tokio::time::timeout(
                MCP_READ_TIMEOUT,
                tokio::task::spawn_blocking(move || {
                    if let Some(h) = handler {
                        h(json!({}))
                    } else if let Some(r) = relay {
                        r.request(
                            "mcp.callTool",
                            json!({
                                "name": tool_name,
                                "arguments": {},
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

            let Ok(Ok(Ok(val))) = call_res else {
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
                content,
                url: first_url,
                site_name: def.server_id.clone(),
                image_url: None,
            });
        }
    }

    async fn collect_web_search_snippets(
        &self,
        req: &FeedContextGatherRequest,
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
            for item in items.into_iter().take(5) {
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
                    title,
                    content: snippet,
                    url: Some(norm_url),
                    site_name: (!domain.is_empty()).then_some(domain),
                    image_url: None,
                });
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
        req.temperature = Some(0.5);
        req.max_tokens = Some(3072);
        // Keep reasoning effort lightweight for single-card editorial synthesis so thinking models
        // respond quickly and do not starve the JSON output budget.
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
}

fn select_web_search_provider() -> &'static str {
    // Delegate to Fabushi's zero-config multi-engine cascade (configured API keys ->
    // DuckDuckGo HTML/Lite -> Bing HTML -> Wikimedia -> DuckDuckGo Instant).
    "auto"
}

fn push_unique_query(queries: &mut Vec<String>, raw: &str) {
    let cleaned = truncate_chars(raw.trim(), 120);
    if cleaned.len() >= 3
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

    if let Some(topic) = req
        .topic_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push_unique_query(&mut queries, topic);
    }

    if !req.preferred_topics.is_empty() {
        let joined = req
            .preferred_topics
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .take(3)
            .collect::<Vec<_>>()
            .join(" ");
        push_unique_query(&mut queries, &joined);
    }

    let brief_trimmed = req.brief.trim();
    if !brief_trimmed.is_empty() && brief_trimmed != DEFAULT_FEED_BRIEF {
        push_unique_query(&mut queries, brief_trimmed);
    }

    if queries.len() < MAX_WEB_SEARCH_QUERIES {
        if let Some(goal) = local_ctx.active_goals.first() {
            push_unique_query(&mut queries, goal);
        } else if let Some(task) = local_ctx.active_tasks.first() {
            push_unique_query(&mut queries, task);
        } else if let Some(mem) = local_ctx.memory_highlights.first() {
            let cleaned_mem = mem
                .split_once(']')
                .map(|(_, rest)| rest.trim())
                .unwrap_or(mem.trim());
            push_unique_query(&mut queries, cleaned_mem);
        }
    }

    // For a fresh user clicking "Generate first post" with default brief and no local history yet,
    // run one lightweight timely query so the very first post can include real grounded links.
    if queries.is_empty()
        && matches!(
            req.trigger,
            FeedTriggerKind::OnDemand | FeedTriggerKind::BriefChanged
        )
    {
        let prefer_zh = local_ctx
            .preferred_language
            .as_deref()
            .is_some_and(|l| l.to_ascii_lowercase().starts_with("zh"));
        if prefer_zh {
            push_unique_query(&mut queries, "AI 科技 开发者 今日热点");
        } else {
            push_unique_query(&mut queries, "AI technology developer news today");
        }
    }

    queries.truncate(MAX_WEB_SEARCH_QUERIES);
    queries
}

fn is_safe_zero_arg_readonly_feed_mcp_tool(name: &str, input_schema_json: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    const FORBIDDEN_VERBS: &[&str] = &[
        "create", "delete", "remove", "update", "write", "send", "post", "exec", "run", "kill",
        "mutate", "merge", "approve", "publish",
    ];
    if FORBIDDEN_VERBS.iter().any(|verb| lower.contains(verb)) {
        return false;
    }
    const SAFE_READ_HINTS: &[&str] = &[
        "list",
        "recent",
        "feed",
        "unread",
        "inbox",
        "notifications",
        "issues",
        "pulls",
        "events",
        "calendar",
        "status",
        "summary",
    ];
    if !SAFE_READ_HINTS.iter().any(|hint| lower.contains(hint)) {
        return false;
    }
    let Ok(schema) = serde_json::from_str::<Value>(input_schema_json) else {
        return false;
    };
    let has_required = schema
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    !has_required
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
    use crate::hermes::memory::SoulProfile;
    use crate::hermes::state_db::{CreateCronJobRequest, CreateKanbanCardRequest};
    use crate::hermes::tools_file::TodoItem;
    use crate::hermes::toolsets::{HermesToolExecutor, ToolsetPreset};
    use crate::mcp::McpToolDefinition;
    use fabushi_harness::feed::{FabushiFeedService, FeedTriggerKind};
    use fabushi_harness::storage::FabushiStateDb;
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
            .add(MemoryTarget::Memory, "Working on Fabushi v2.5.0 editorial feed")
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
    fn default_brief_on_demand_seeds_language_aware_query_and_uses_auto_search() {
        assert_eq!(select_web_search_provider(), "auto");

        let req = FeedContextGatherRequest {
            brief: fabushi_harness::feed::DEFAULT_FEED_BRIEF.into(),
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

        // Scheduled runs without personalized signals should stay quiet and not spam searches.
        let sched_req = FeedContextGatherRequest {
            trigger: FeedTriggerKind::ScheduledMorning,
            ..req
        };
        assert!(derive_web_search_queries(&sched_req, &en_ctx).is_empty());

        // Fresh engine without keys reports no usable local provider.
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
}
