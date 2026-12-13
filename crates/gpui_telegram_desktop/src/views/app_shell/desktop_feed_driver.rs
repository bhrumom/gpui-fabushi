//! Desktop composite [`FeedGenerationDriver`] unifying local `FabushiBotHost` providers
//! (OAuth subscriptions, local Ollama, 3-tier memory, Honcho, MCP, zero-config web search)
//! with seamless authenticated server fallback (`POST /api/v1/fabushi/feed/generate`) when
//! the user configured API-key providers on the server or while local vault bootstrap is pending.
//!
//! Strictly fail-closed: if neither local nor server has a real configured AI provider, returns
//! `Err(FeedDriverError::Unavailable(..))` and NEVER fabricates posts.

use std::sync::Arc;

use async_trait::async_trait;
use fabushi_harness::feed::{
    FabushiFeedService, FeedActionKind, FeedAttachmentCard, FeedAuthorIdentity, FeedCardTone,
    FeedChecklistItem, FeedContextGatherRequest, FeedDriverError, FeedExternalContext,
    FeedGenerationDriver, FeedIconKind, FeedPost, FeedPreviewCard, FeedSeverity, FeedSignalKind,
    FeedSourceLink, FeedTriggerKind, UserContentSignal, UserContentSignalKind,
    extract_interest_topics,
};
use fabushi_harness::memory::FabushiMemoryService;
use fabushi_harness::scheduler::FabushiScheduler;
use fabushi_harness::workflows::FabushiWorkflowService;
use gpui_telegram_agent::FabushiFeedDriverImpl;
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_client::{HttpClientError, TelegramClient};
use gpui_telegram_proto::fabushi_harness_contracts::{
    FabushiFeedAttachmentCardDto, FabushiFeedGenerateRequest, FabushiFeedPostDto,
};
use parking_lot::RwLock;

/// Live Desktop feed driver installed on `FabushiLocalHarness::feed_service()`.
///
/// Dynamically observes `shared_local_fabushi`, `workflow_service`, `scheduler`, `feed_service`,
/// `memory_service`, `user_id`, `language_id`, and `author_identity` so late-booted local hosts,
/// account switches, bot renames, multi-bot user memories, and locale changes take effect
/// immediately without stale handles.
pub struct DesktopCompositeFeedDriver {
    shared_local_fabushi: Arc<RwLock<Option<Arc<FabushiBotHost>>>>,
    workflow_service: Arc<RwLock<Option<Arc<FabushiWorkflowService>>>>,
    scheduler: Arc<RwLock<Option<Arc<FabushiScheduler>>>>,
    feed_service: Arc<RwLock<Option<Arc<FabushiFeedService>>>>,
    memory_service: Arc<RwLock<Option<Arc<FabushiMemoryService>>>>,
    last_profile_sync_fingerprint: Arc<RwLock<Option<u64>>>,
    client: Arc<TelegramClient>,
    user_id: Arc<RwLock<Option<String>>>,
    language_id: Arc<RwLock<String>>,
    author_identity: Arc<RwLock<Option<FeedAuthorIdentity>>>,
}

impl std::fmt::Debug for DesktopCompositeFeedDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopCompositeFeedDriver")
            .field("has_local_host", &self.shared_local_fabushi.read().is_some())
            .field("has_workflow_service", &self.workflow_service.read().is_some())
            .field("has_scheduler", &self.scheduler.read().is_some())
            .field("has_feed_service", &self.feed_service.read().is_some())
            .field("has_memory_service", &self.memory_service.read().is_some())
            .field("user_id", &self.user_id.read().as_deref())
            .field("language_id", &self.language_id.read().as_str())
            .field(
                "author_bot_id",
                &self.author_identity.read().as_ref().and_then(|a| a.bot_id),
            )
            .finish()
    }
}

impl DesktopCompositeFeedDriver {
    pub fn new(
        shared_local_fabushi: Arc<RwLock<Option<Arc<FabushiBotHost>>>>,
        client: Arc<TelegramClient>,
        user_id: Option<String>,
        language_id: impl Into<String>,
    ) -> Self {
        Self {
            shared_local_fabushi,
            workflow_service: Arc::new(RwLock::new(None)),
            scheduler: Arc::new(RwLock::new(None)),
            feed_service: Arc::new(RwLock::new(None)),
            memory_service: Arc::new(RwLock::new(None)),
            last_profile_sync_fingerprint: Arc::new(RwLock::new(None)),
            client,
            user_id: Arc::new(RwLock::new(
                user_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            )),
            language_id: Arc::new(RwLock::new(language_id.into())),
            author_identity: Arc::new(RwLock::new(None)),
        }
    }

    /// Attaches local [`FabushiWorkflowService`] and [`FabushiScheduler`] handles so real
    /// workflow failures, human checkpoints, and scheduled jobs feed directly into signal triage.
    pub fn attach_harness_services(
        &self,
        workflow_service: Arc<FabushiWorkflowService>,
        scheduler: Arc<FabushiScheduler>,
    ) {
        *self.workflow_service.write() = Some(workflow_service);
        *self.scheduler.write() = Some(scheduler);
    }

    /// Attaches local [`FabushiFeedService`] and [`FabushiMemoryService`] handles so multi-bot
    /// user memories and Layer-1 L1/L2 memory facts continuously enrich `UserInterestProfile`.
    pub fn attach_profile_services(
        &self,
        feed_service: Arc<FabushiFeedService>,
        memory_service: Option<Arc<FabushiMemoryService>>,
    ) {
        *self.feed_service.write() = Some(feed_service);
        *self.memory_service.write() = memory_service;
        *self.last_profile_sync_fingerprint.write() = None;
    }

    pub fn set_user_id(&self, user_id: Option<String>) {
        *self.user_id.write() = user_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        *self.last_profile_sync_fingerprint.write() = None;
    }

    pub fn set_language_id(&self, language_id: impl Into<String>) {
        let trimmed = language_id.into().trim().to_string();
        if !trimmed.is_empty() {
            *self.language_id.write() = trimmed;
        }
    }

    pub fn set_author_identity(&self, identity: Option<FeedAuthorIdentity>) {
        *self.author_identity.write() = identity;
    }

    pub fn get_author_identity(&self) -> Option<FeedAuthorIdentity> {
        self.author_identity.read().clone()
    }

    fn resolve_author_identity(&self) -> Option<FeedAuthorIdentity> {
        self.author_identity.read().clone()
    }

    /// Aggregates `HonchoDialectics` (preferences, dislikes, recurring goals, facts, skills),
    /// `USER.md`, and `MEMORY.md` across ALL user-owned bot engines on `FabushiBotHost`
    /// (excluding group rooms & E2EE chats) plus Layer-1 `FabushiMemoryService` facts into
    /// `FabushiFeedService::ingest_profile_signals`.
    ///
    /// Fingerprinted on canonical signal contents so repeated calls without profile changes
    /// are strictly idempotent and never inflate EMA weights.
    pub fn sync_multi_bot_and_memory_profile_signals(&self) -> usize {
        let Some(feed_svc) = self.feed_service.read().clone() else {
            return 0;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut signals: Vec<UserContentSignal> = Vec::new();

        if let Some(mem_svc) = self.memory_service.read().clone() {
            if let Ok(mem_sigs) = mem_svc.export_profile_signals(40, now_ms) {
                signals.extend(mem_sigs);
            }
        }

        if let Some(host) = self.shared_local_fabushi.read().clone() {
            let uid_raw = self
                .user_id
                .read()
                .clone()
                .unwrap_or_else(|| "default_user".to_string());
            let mut engines: Vec<(Option<i64>, Arc<gpui_telegram_agent::hermes::HermesEngine>)> =
                if let Ok(uid_num) = uid_raw.trim().parse::<u64>() {
                    host.user_engines_for_user(uid_num, None)
                        .into_iter()
                        .map(|(bid, engine)| (Some(bid), engine))
                        .collect()
                } else {
                    Vec::new()
                };
            // Desktop local bots also reside in `host.all_engines()`; merge pointer-uniquely
            // so multi-bot aggregation covers every user-owned bot without duplicates.
            for (bid_opt, eng) in host.all_engines() {
                if !engines.iter().any(|(_, existing)| Arc::ptr_eq(existing, &eng)) {
                    engines.push((bid_opt, eng));
                }
            }

            let mut seen_texts = std::collections::HashSet::new();
            for (bot_opt, engine) in engines.into_iter().take(16) {
                let author_hint = bot_opt.map(|bid| format!("bot:{bid}"));
                let honcho_snap = engine.honcho().export_user_profile_signals(&uid_raw);
                for item in honcho_snap
                    .preferences
                    .iter()
                    .chain(honcho_snap.recurring_goals.iter())
                    .chain(honcho_snap.facts.iter())
                    .chain(honcho_snap.skills.iter())
                {
                    let cleaned = item.trim();
                    if cleaned.chars().count() < 4 || !seen_texts.insert(cleaned.to_string()) {
                        continue;
                    }
                    let topics = extract_interest_topics(cleaned, &[], 5);
                    if !topics.is_empty() {
                        signals.push(UserContentSignal {
                            kind: UserContentSignalKind::MemoryFact,
                            post_id: None,
                            author_id: author_hint.clone(),
                            archetype: None,
                            text: cleaned.to_string(),
                            topics,
                            weight_override: Some(1.1),
                            is_autonomous_post: false,
                            occurred_at_ms: now_ms,
                        });
                    }
                }
                for dislike in &honcho_snap.dislikes {
                    let cleaned = dislike.trim();
                    if cleaned.chars().count() < 2
                        || !seen_texts.insert(format!("dislike:{cleaned}"))
                    {
                        continue;
                    }
                    let topics = extract_interest_topics(cleaned, &[], 4);
                    if !topics.is_empty() {
                        signals.push(UserContentSignal {
                            kind: UserContentSignalKind::NotInterested,
                            post_id: None,
                            author_id: author_hint.clone(),
                            archetype: None,
                            text: cleaned.to_string(),
                            topics,
                            weight_override: Some(0.9),
                            is_autonomous_post: false,
                            occurred_at_ms: now_ms,
                        });
                    }
                }

                // Read per-bot USER.md & MEMORY.md frozen snapshot (personal 1:1 memory only; never group/E2EE)
                if let Ok(snap) = engine.memory().capture_session_snapshot("desktop_profile_sync") {
                    for (weight, raw_doc) in [(1.15f32, snap.user_raw), (0.85f32, snap.memory_raw)]
                    {
                        for line in raw_doc.lines().take(24) {
                            let cleaned = line
                                .trim()
                                .trim_start_matches(|c| matches!(c, '-' | '*' | '#' | '§' | ' '))
                                .trim();
                            if cleaned.chars().count() < 6
                                || !seen_texts.insert(cleaned.to_string())
                            {
                                continue;
                            }
                            let is_avoid_line = is_explicit_memory_avoid_line(cleaned);
                            let topics = extract_interest_topics(cleaned, &[], 5);
                            if !topics.is_empty() {
                                signals.push(UserContentSignal {
                                    kind: if is_avoid_line {
                                        UserContentSignalKind::NotInterested
                                    } else {
                                        UserContentSignalKind::MemoryFact
                                    },
                                    post_id: None,
                                    author_id: author_hint.clone(),
                                    archetype: None,
                                    text: cleaned.to_string(),
                                    topics,
                                    weight_override: Some(if is_avoid_line { 0.9 } else { weight }),
                                    is_autonomous_post: false,
                                    occurred_at_ms: now_ms,
                                });
                            }
                        }
                    }
                }
            }
        }

        if signals.is_empty() {
            return 0;
        }
        signals.truncate(80);
        let fp = compute_profile_signals_fingerprint(&signals);
        {
            let mut last = self.last_profile_sync_fingerprint.write();
            if *last == Some(fp) {
                return 0;
            }
            *last = Some(fp);
        }
        let count = signals.len();
        let _ = feed_svc.ingest_profile_signals(&signals);
        count
    }

    fn build_driver_for_bot(
        &self,
        host: &FabushiBotHost,
        bot_user_id: Option<i64>,
        attach_shared_services: bool,
        enable_web_search: bool,
        author_override: Option<FeedAuthorIdentity>,
    ) -> FabushiFeedDriverImpl {
        let engine = host.engine_for_bot(bot_user_id);
        let mut driver = FabushiFeedDriverImpl::new(engine).with_web_search(enable_web_search);
        if attach_shared_services {
            if let Some(wf) = self.workflow_service.read().clone() {
                driver = driver.with_workflow_service(wf);
            }
            if let Some(sched) = self.scheduler.read().clone() {
                driver = driver.with_scheduler(sched);
            }
        }
        if let Some(uid) = self.user_id.read().clone() {
            driver = driver.with_user_id(uid);
        }
        let lang = self.language_id.read().clone();
        if !lang.trim().is_empty() {
            driver = driver.with_preferred_language(lang);
        }
        if let Some(author) = author_override {
            driver = driver.with_author_identity(author);
        }
        driver
    }

    fn build_local_driver(&self) -> Option<FabushiFeedDriverImpl> {
        let host = self.shared_local_fabushi.read().clone()?;
        let author = self.resolve_author_identity();
        let preferred_bot_id = author.as_ref().and_then(|a| a.bot_id).filter(|&id| id > 0);
        if let Some(bid) = preferred_bot_id {
            let preferred_driver =
                self.build_driver_for_bot(&host, Some(bid), true, true, author.clone());
            if preferred_driver.has_usable_local_provider() {
                return Some(preferred_driver);
            }
        }
        let core_driver = self.build_driver_for_bot(&host, None, true, true, author.clone());
        if core_driver.has_usable_local_provider() {
            return Some(core_driver);
        }
        for active_bid in host.list_active_bot_ids().into_iter().take(8) {
            if let Ok(bid_i64) = i64::try_from(active_bid) {
                if Some(bid_i64) == preferred_bot_id {
                    continue;
                }
                let candidate =
                    self.build_driver_for_bot(&host, Some(bid_i64), true, true, author.clone());
                if candidate.has_usable_local_provider() {
                    return Some(candidate);
                }
            }
        }
        Some(core_driver)
    }

    fn can_attempt_server_fallback(&self) -> bool {
        if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return false;
        }
        self.client.token().is_some()
    }

    fn no_provider_error(&self) -> FeedDriverError {
        let is_zh = self
            .language_id
            .read()
            .to_ascii_lowercase()
            .starts_with("zh");
        let msg = if is_zh {
            "未检测到已配置的 AI 订阅或模型供应商，无法生成动态。请在「设置 → AI 订阅与模型供应商」配置真实供应商或订阅后重试。"
        } else {
            "No configured AI provider or subscription is available for Fabushi Feed. Configure a provider in Settings → AI Subscriptions & Providers and retry."
        };
        FeedDriverError::Unavailable(msg.to_string())
    }
}

fn merge_feed_external_context(
    primary: &mut FeedExternalContext,
    extra: FeedExternalContext,
) {
    fn extend_dedup(target: &mut Vec<String>, items: Vec<String>, cap: usize) {
        for item in items {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            if target.len() >= cap {
                break;
            }
            if !target.iter().any(|existing| existing.trim().eq_ignore_ascii_case(trimmed)) {
                target.push(trimmed.to_string());
            }
        }
    }

    if primary.user_profile_summary.trim().is_empty() && !extra.user_profile_summary.trim().is_empty()
    {
        primary.user_profile_summary = extra.user_profile_summary;
    }
    extend_dedup(&mut primary.memory_highlights, extra.memory_highlights, 28);
    extend_dedup(&mut primary.active_goals, extra.active_goals, 18);
    extend_dedup(&mut primary.active_tasks, extra.active_tasks, 24);
    extend_dedup(&mut primary.active_schedules, extra.active_schedules, 18);
    extend_dedup(&mut primary.allowed_urls, extra.allowed_urls, 48);
    extend_dedup(&mut primary.connected_services, extra.connected_services, 24);
    extend_dedup(&mut primary.active_entities, extra.active_entities, 28);

    for snip in extra.mcp_snippets {
        if primary.mcp_snippets.len() >= 14 {
            break;
        }
        let dup = primary.mcp_snippets.iter().any(|existing| {
            existing.origin == snip.origin
                && existing.title.eq_ignore_ascii_case(&snip.title)
        });
        if !dup {
            primary.mcp_snippets.push(snip);
        }
    }
    for sig in extra.signals {
        if primary.signals.len() >= 36 {
            break;
        }
        let dup = primary.signals.iter().any(|existing| {
            if let (Some(a), Some(b)) = (&existing.dedup_key, &sig.dedup_key) {
                if !a.trim().is_empty() && a == b {
                    return true;
                }
            }
            existing.source_origin == sig.source_origin
                && existing.title.eq_ignore_ascii_case(&sig.title)
        });
        if !dup {
            primary.signals.push(sig);
        }
    }
}

#[async_trait]
impl FeedGenerationDriver for DesktopCompositeFeedDriver {
    fn author_identity(&self) -> Option<FeedAuthorIdentity> {
        self.resolve_author_identity()
    }

    fn is_provider_ready(&self) -> bool {
        self.build_local_driver()
            .is_some_and(|driver| driver.is_provider_ready())
            || self.can_attempt_server_fallback()
    }

    fn prefers_fallback_generation(&self) -> bool {
        let has_local = self
            .build_local_driver()
            .is_some_and(|driver| driver.has_usable_local_provider());
        !has_local && self.can_attempt_server_fallback()
    }

    async fn gather_context(
        &self,
        req: &FeedContextGatherRequest,
    ) -> Result<FeedExternalContext, FeedDriverError> {
        let _ = self.sync_multi_bot_and_memory_profile_signals();
        let Some(host) = self.shared_local_fabushi.read().clone() else {
            return Err(self.no_provider_error());
        };
        let author = self.resolve_author_identity();
        let preferred_bot_id = author.as_ref().and_then(|a| a.bot_id).filter(|&id| id > 0);
        let primary_bot_id = preferred_bot_id;
        let mut extra_engines = Vec::new();
        if primary_bot_id.is_some() {
            extra_engines.push(host.engine_for_bot(None));
        }
        let mut extra_targets: Vec<Option<i64>> = Vec::new();
        for active_bid in host.list_active_bot_ids().into_iter().take(8) {
            if let Ok(bid_i64) = i64::try_from(active_bid) {
                if Some(bid_i64) != primary_bot_id && !extra_targets.contains(&Some(bid_i64)) {
                    extra_targets.push(Some(bid_i64));
                    extra_engines.push(host.engine_for_bot(Some(bid_i64)));
                }
            }
        }
        let primary_driver = self
            .build_driver_for_bot(&host, primary_bot_id, true, true, author.clone())
            .with_extra_engines(extra_engines);
        let mut merged = primary_driver.gather_context(req).await?;

        // Also merge any per-bot MCP / task signals from active custom bot engines so nothing
        // outside `extra_engines` memory/Honcho/commitment harvesting is ever missed.
        for bot_opt in extra_targets {
            let extra_driver = self.build_driver_for_bot(&host, bot_opt, false, false, None);
            if let Ok(extra_ctx) = extra_driver.gather_context(req).await {
                merge_feed_external_context(&mut merged, extra_ctx);
            }
        }
        Ok(merged)
    }

    async fn synthesize_post(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, FeedDriverError> {
        let Some(driver) = self.build_local_driver() else {
            return Err(self.no_provider_error());
        };
        driver.synthesize_post(system_prompt, user_prompt).await
    }

    async fn fallback_generate_post(
        &self,
        req: &FeedContextGatherRequest,
        _now_ms: i64,
    ) -> Result<Option<FeedPost>, FeedDriverError> {
        if !self.can_attempt_server_fallback() {
            return Ok(None);
        }
        let lang = self.language_id.read().clone();
        let brief_trimmed = req.brief.trim();
        let brief_override = (!brief_trimmed.is_empty()).then(|| brief_trimmed.to_string());
        let preferred_bot_id = self.resolve_author_identity().and_then(|a| a.bot_id);
        let api_req = FabushiFeedGenerateRequest {
            topic_instruction: req
                .topic_instruction
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            brief_text: brief_override,
            preferred_language: (!lang.trim().is_empty()).then_some(lang.clone()),
            bot_id: preferred_bot_id,
        };

        match self
            .client
            .fabushi_feed_generate_with_active_token(&api_req)
            .await
        {
            Ok(resp) => {
                if let Some(dto) = resp.post {
                    return Ok(Some(feed_post_from_dto(dto)));
                }
                let reason = resp
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        if lang.to_ascii_lowercase().starts_with("zh") {
                            "暂未发现需要新增的新动态，可尝试修改 Brief 或输入指定主题重试。"
                                .to_string()
                        } else {
                            "No fresh post was produced; try refining your Brief or specifying a topic."
                                .to_string()
                        }
                    });
                Err(FeedDriverError::Failed(reason))
            }
            Err(HttpClientError::Api { status: 503, message }) => {
                let clean = message.trim();
                if clean.is_empty() {
                    Err(self.no_provider_error())
                } else {
                    Err(FeedDriverError::Unavailable(clean.to_string()))
                }
            }
            Err(HttpClientError::Unauthorized(_)) => Ok(None),
            Err(err) => {
                let is_zh = lang.to_ascii_lowercase().starts_with("zh");
                let msg = if is_zh {
                    format!("生成动态失败：{err}")
                } else {
                    format!("Failed to generate feed post: {err}")
                };
                Err(FeedDriverError::Failed(msg))
            }
        }
    }
}

fn parse_card_tone(raw: &str) -> FeedCardTone {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" | "urgent" | "danger" | "error" => FeedCardTone::Critical,
        "soon" | "upcoming" => FeedCardTone::Soon,
        "warning" | "warn" | "amber" => FeedCardTone::Warning,
        "success" | "ok" | "done" => FeedCardTone::Success,
        _ => FeedCardTone::Info,
    }
}

fn attachment_card_from_dto(dto: FabushiFeedAttachmentCardDto) -> FeedAttachmentCard {
    match dto {
        FabushiFeedAttachmentCardDto::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone,
            action_url,
        } => FeedAttachmentCard::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone: parse_card_tone(&tone),
            action_url,
        },
        FabushiFeedAttachmentCardDto::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone,
            action_url,
        } => FeedAttachmentCard::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone: parse_card_tone(&tone),
            action_url,
        },
        FabushiFeedAttachmentCardDto::Checklist {
            title,
            items,
            action_url,
        } => FeedAttachmentCard::Checklist {
            title,
            items: items
                .into_iter()
                .map(|it| FeedChecklistItem {
                    label: it.label,
                    done: it.done,
                })
                .collect(),
            action_url,
        },
    }
}

pub(crate) fn feed_post_from_dto(dto: FabushiFeedPostDto) -> FeedPost {
    let signal_kind = FeedSignalKind::from_str_lossy(&dto.signal_kind);
    let severity = FeedSeverity::from_str_lossy(&dto.severity);
    let icon_kind = if dto.icon_kind.trim().is_empty() {
        FeedIconKind::infer_from_legacy_icon_and_kind(&dto.icon, signal_kind)
    } else {
        FeedIconKind::from_str_lossy(&dto.icon_kind)
    };
    FeedPost {
        id: dto.id,
        title: dto.title,
        body: dto.body,
        icon: dto.icon,
        category: dto.category,
        why_shown: dto.why_shown,
        signal_kind,
        severity,
        icon_kind,
        attachment_cards: dto
            .attachment_cards
            .into_iter()
            .map(attachment_card_from_dto)
            .collect(),
        source_origin: dto.source_origin,
        dedup_key: dto.dedup_key,
        dismissed: dto.dismissed,
        target_chat_hint: dto.target_chat_hint,
        source_links: dto
            .source_links
            .into_iter()
            .map(|l| FeedSourceLink {
                label: l.label,
                url: l.url,
                domain: l.domain,
            })
            .collect(),
        preview_cards: dto
            .preview_cards
            .into_iter()
            .map(|c| FeedPreviewCard {
                title: c.title,
                excerpt: c.excerpt,
                url: c.url,
                site_name: c.site_name,
                domain: c.domain,
                image_url: c.image_url,
            })
            .collect(),
        action_kind: FeedActionKind::parse(&dto.action_kind),
        action_label: dto.action_label,
        action_prompt: dto.action_prompt,
        deadline_at_ms: dto.deadline_at_ms,
        is_read: dto.is_read,
        is_liked: dto.is_liked,
        is_bookmarked: dto.is_bookmarked,
        is_reposted: dto.is_reposted,
        like_count: dto.like_count,
        reply_count: dto.reply_count,
        repost_count: dto.repost_count,
        manual_rank: dto.manual_rank,
        author_name: dto.author_name,
        author_bot_id: dto.author_bot_id,
        author_agent_id: dto.author_agent_id,
        author_handle: dto.author_handle,
        author_avatar_shape: dto.author_avatar_shape,
        author_avatar_color: dto.author_avatar_color,
        author_avatar_url: dto.author_avatar_url,
        trigger_kind: FeedTriggerKind::parse(&dto.trigger_kind),
        created_at_ms: dto.created_at_ms,
        updated_at_ms: dto.updated_at_ms,
        deleted_at_ms: None,
        ..Default::default()
    }
}

fn is_explicit_memory_avoid_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.starts_with("avoid")
        || lower.starts_with("dislike")
        || lower.contains("avoid/dislike")
        || lower.contains("not interested")
        || lower.starts_with("不喜欢")
        || lower.starts_with("少看")
        || lower.starts_with("屏蔽")
        || lower.starts_with("别推")
        || lower.contains("不喜欢:")
        || lower.contains("不喜欢：")
        || lower.contains("屏蔽话题")
}

fn compute_profile_signals_fingerprint(signals: &[UserContentSignal]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for sig in signals {
        std::mem::discriminant(&sig.kind).hash(&mut hasher);
        sig.author_id.hash(&mut hasher);
        sig.text.hash(&mut hasher);
        sig.topics.hash(&mut hasher);
        let q_weight = sig.weight_override.map(|w| (w * 100.0).round() as i32);
        q_weight.hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_client::ClientConfig;

    #[std::prelude::v1::test]
    fn feed_post_from_dto_preserves_bot_author_and_engagement_fields() {
        let dto = FabushiFeedPostDto {
            id: "post-42".to_string(),
            title: "Rust 1.90 发布要点".to_string(),
            body: "编译器增量构建提速并优化诊断信息。".to_string(),
            icon: "🦀".to_string(),
            category: "tech".to_string(),
            why_shown: "Matches Rust engineering interests".to_string(),
            source_links: Vec::new(),
            preview_cards: Vec::new(),
            action_kind: "discuss".to_string(),
            action_label: "讨论".to_string(),
            action_prompt: None,
            deadline_at_ms: None,
            is_read: false,
            is_liked: true,
            is_bookmarked: true,
            is_reposted: true,
            like_count: 5,
            reply_count: 2,
            repost_count: 1,
            manual_rank: None,
            author_name: "法布施研究助手".to_string(),
            author_bot_id: Some(777_001),
            author_agent_id: Some("research-bot".to_string()),
            author_handle: Some("research_bot".to_string()),
            author_avatar_shape: Some("plush:nexo".to_string()),
            author_avatar_color: Some("#3f7ee8".to_string()),
            author_avatar_url: Some("https://cdn.example.com/bot.png".to_string()),
            trigger_kind: "on_demand".to_string(),
            created_at_ms: 1_765_000_000_000,
            updated_at_ms: 1_765_000_000_100,
            signal_kind: "workflow_alert".to_string(),
            severity: "high".to_string(),
            icon_kind: "git_deploy".to_string(),
            attachment_cards: vec![FabushiFeedAttachmentCardDto::Status {
                badge_label: "Build".to_string(),
                title: "Rust 1.90 CI".to_string(),
                subtitle: "Incremental build improved".to_string(),
                meta_left: Some("cargo".to_string()),
                meta_right: Some("ok".to_string()),
                tone: "success".to_string(),
                action_url: Some("https://blog.rust-lang.org".to_string()),
            }],
            source_origin: Some("workflow:rust-ci".to_string()),
            dedup_key: Some("rust-1.90".to_string()),
            dismissed: false,
            target_chat_hint: Some("b:777001".to_string()),
        };

        let post = feed_post_from_dto(dto);
        assert_eq!(post.author_bot_id, Some(777_001));
        assert_eq!(post.author_agent_id.as_deref(), Some("research-bot"));
        assert_eq!(post.author_name, "法布施研究助手");
        assert_eq!(post.author_handle.as_deref(), Some("research_bot"));
        assert_eq!(post.author_avatar_shape.as_deref(), Some("plush:nexo"));
        assert_eq!(post.author_avatar_color.as_deref(), Some("#3f7ee8"));
        assert_eq!(
            post.author_avatar_url.as_deref(),
            Some("https://cdn.example.com/bot.png")
        );
        assert!(post.is_liked);
        assert!(post.is_bookmarked);
        assert!(post.is_reposted);
        assert_eq!(post.like_count, 5);
        assert_eq!(post.reply_count, 2);
        assert_eq!(post.repost_count, 1);
        assert_eq!(post.signal_kind, FeedSignalKind::WorkflowAlert);
        assert_eq!(post.severity, FeedSeverity::High);
        assert_eq!(post.icon_kind, FeedIconKind::GitDeploy);
        assert_eq!(post.attachment_cards.len(), 1);
        assert_eq!(post.source_origin.as_deref(), Some("workflow:rust-ci"));
        assert_eq!(post.dedup_key.as_deref(), Some("rust-1.90"));
        assert!(!post.dismissed);
        assert_eq!(post.target_chat_hint.as_deref(), Some("b:777001"));
    }

    #[std::prelude::v1::test]
    fn is_provider_ready_fails_closed_when_unconfigured() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let client = Arc::new(
            TelegramClient::open_with_dir(ClientConfig::default(), tmp.path())
                .expect("open isolated TelegramClient"),
        );
        let shared_host = Arc::new(RwLock::new(None));
        let driver = DesktopCompositeFeedDriver::new(shared_host, client, None, "zh-CN");
        assert!(
            !driver.is_provider_ready(),
            "driver must fail closed (false) when neither local host nor server auth token is present"
        );
    }

    #[std::prelude::v1::test]
    fn sync_multi_bot_and_memory_profile_signals_enriches_feed_profile() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let client = Arc::new(
            TelegramClient::open_with_dir(ClientConfig::default(), tmp.path())
                .expect("open isolated TelegramClient"),
        );
        let db = Arc::new(
            fabushi_harness::storage::FabushiStateDb::open(tmp.path().join("state.db"))
                .expect("open state db"),
        );
        let mem = Arc::new(
            FabushiMemoryService::open(
                tmp.path().join("mem_l1"),
                Arc::clone(&db),
                tmp.path().join("search_cache.db"),
                fabushi_harness::memory::L1MemoryLimits::default(),
            )
            .expect("open memory service"),
        );
        mem.write_l1_user("- 关注 人工智能 与 经济学 前沿趋势")
            .expect("write USER.md");
        mem.add_memory_fact(
            "workspace",
            "深入研究 Rust 编译器优化 与 独立音乐制作",
            vec!["rust".into(), "独立音乐".into()],
            true,
        )
        .expect("add fact");

        let feed_svc = Arc::new(FabushiFeedService::new(Arc::clone(&db), Some(Arc::clone(&mem))));
        let shared_host = Arc::new(RwLock::new(None));
        let driver = DesktopCompositeFeedDriver::new(shared_host, client, Some("42".into()), "zh-CN");
        driver.attach_profile_services(Arc::clone(&feed_svc), Some(mem));

        let synced = driver.sync_multi_bot_and_memory_profile_signals();
        assert!(synced >= 2, "expected >=2 memory profile signals, got {synced}");
        let profile = feed_svc
            .get_user_interest_profile()
            .expect("read user interest profile");
        assert!(
            profile.topics.contains_key("rust") || profile.topics.contains_key("独立音乐"),
            "expected synced memory topics in UserInterestProfile: {:?}",
            profile.topics.keys().collect::<Vec<_>>()
        );
        let engagements_after_first = profile.total_engagements;

        // Second sync with unchanged memory must be strictly idempotent (no EMA inflation).
        let synced_again = driver.sync_multi_bot_and_memory_profile_signals();
        assert_eq!(synced_again, 0, "unchanged profile signals must skip duplicate ingestion");
        let profile_after_second = feed_svc
            .get_user_interest_profile()
            .expect("read user interest profile after second sync");
        assert_eq!(profile_after_second.total_engagements, engagements_after_first);

        assert!(is_explicit_memory_avoid_line("Avoid/Dislikes: crypto meme coins"));
        assert!(is_explicit_memory_avoid_line("不喜欢：八卦新闻和短视频"));
        assert!(!is_explicit_memory_avoid_line("关注 人工智能 与 经济学 前沿趋势"));
    }
}
