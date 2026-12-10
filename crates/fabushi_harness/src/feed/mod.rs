//! Unified local autonomous Proactive Intelligence Feed ("动态") engine inside `fabushi_harness`.
//!
//! Coordinates:
//! - Versioned SQLite v4 -> v6 -> v7 -> v8 persistence ([`store::FeedStore`]) inside [`crate::storage::FabushiStateDb`].
//! - Rich structured attachment cards (`Deadline`, `Status`, `Checklist`), semantic signal kinds,
//!   contextual vector icon keys, and validated `https://` + `fabushi://` link allowlists ([`cards`]).
//! - Social Moments timeline, multi-actor likes, inline comments, profiles, and remote sync ([`moments_types`], [`moments_tools`]).
//! - Deterministic operational signal surfacing & dedup-key upserts ([`signals`]).
//! - Clean taste hygiene filtering casual chat filler & self-healing legacy profiles ([`taste`]).
//! - Muse-grade prompt assembly + deterministic anti-platitude & evidence quality gate ([`prompt`], [`quality`]).
//! - Two-bucket severity/deadline/usefulness ranking excluding dismissed items ([`ranking`]).
//! - Adaptive local morning/evening scheduling on [`crate::scheduler::FabushiScheduler`] ([`scheduler`]).
//! - 8 progressive `fabushi_feed_*` editorial tools ([`tools`]) + 4 `fabushi_moment_*` social tools ([`moments_tools`]).

pub mod author;
pub mod cards;
pub mod generator;
pub mod goods_tools;
pub mod moments_quality;
mod moments_quality_rules;
pub mod moments_schema;
mod moments_service;
mod moments_store;
mod moments_store_sync;
pub mod moments_tools;
pub mod moments_types;
pub mod parser;
mod pipeline;
pub mod prompt;
pub mod quality;
pub mod ranking;
pub mod reco_embed;
pub mod reco_engine;
pub mod reco_plumbing;
pub mod reco_profile;
pub mod reco_ranker;
pub mod reco_service;
pub mod reco_signals;
pub mod reco_store;
pub mod scheduler;
pub mod schema;
mod service_ops;
pub mod signals;
pub mod store;
mod store_posts;
pub mod taste;
pub mod tools;
pub mod types;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

pub use author::{apply_author_identity_to_post, normalize_author_identity};
pub use cards::{
    FeedAttachmentCard, FeedCardTone, FeedChecklistItem, FeedIconKind, FeedSeverity,
    FeedSignalKind, build_deadline_attachment_card, canonical_action_label,
    is_allowed_fabushi_deep_link, is_allowed_feed_link_url, sanitize_attachment_cards,
    validate_and_normalize_feed_link,
};
pub use generator::{
    FeedGenerationDriver, build_generation_prompts, collect_grounded_url_sets, extract_url_domain,
    find_duplicate_reason, sanitize_manual_links, sanitize_manual_preview_cards,
    strip_ungrounded_urls_from_text, validate_and_normalize_public_url,
};
pub use goods_tools::{
    DEFAULT_GOODS_CATEGORY, DEFAULT_GOODS_CURRENCY, GOODS_SCENE_NAME, GOODS_TOOL_NAMES,
    GoodsCreateArgs, GoodsDeleteArgs, GoodsListArgs, GoodsToolSpec, GoodsUpdateArgs,
    MAX_GOODS_CATEGORY_CHARS, MAX_GOODS_DESCRIPTION_CHARS, MAX_GOODS_IMAGES,
    MAX_GOODS_LIST_LIMIT, MAX_GOODS_PRICE_CENTS, MAX_GOODS_STOCK, MAX_GOODS_TITLE_CHARS,
    ParsedGoodsToolCall, goods_tool_specs, is_goods_tool, normalize_goods_status,
    parse_goods_create_args, parse_goods_delete_args, parse_goods_list_args,
    parse_goods_price_to_cents, parse_goods_tool_call, parse_goods_update_args,
    register_goods_tools_into_catalog, validate_goods_image_url,
};
pub use moments_quality::{
    AutonomousMomentQualityVerdict, AutonomousPacingStats, AutonomousRateLimitBlock,
    AutonomousSemanticMatch, evaluate_autonomous_moment_quality, evaluate_autonomous_pacing,
    extract_semantic_features, find_semantic_duplicate, sanitize_autonomous_tags,
};
pub use moments_tools::{
    MOMENT_TOOL_NAMES, MomentToolSpec, execute_moment_tool, execute_moment_tool_with_policy,
    is_moment_tool, moment_tool_specs, register_moment_tools_into_catalog,
};
pub use moments_types::{
    AddMomentCommentInput, BOT_AUTONOMOUS_COOLDOWN_MS, BOT_AUTONOMOUS_DAILY_CAP_GLOBAL,
    BOT_AUTONOMOUS_DAILY_CAP_PER_BOT, BOT_AUTONOMOUS_DEDUP_WINDOW_MS,
    BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS, BOT_AUTONOMOUS_SEMANTIC_DEDUP_WINDOW_MS,
    DEFAULT_COVER_PRESET, FeedAuthorKind, FeedMomentComment, FeedMomentLike, FeedMomentMedia,
    FeedMomentProfile, FeedPostOrigin, MAX_MOMENT_BODY_CHARS, MAX_MOMENT_COMMENT_CHARS,
    MAX_MOMENT_MEDIA_ITEMS, MAX_MOMENT_TAGS, MAX_MOMENT_TITLE_CHARS, MomentActorIdentity,
    MomentsListFilter, PublishMomentInput,
};
pub use parser::{GeneratedPostDraft, parse_llm_post_payload};
pub use prompt::build_generation_prompts_with_reco;
pub use quality::{
    QualityContext, QualityVerdict, evaluate_draft_quality, normalize_and_enrich_post,
};
pub use ranking::{
    compute_profile_adjustment, compute_usefulness_score, is_in_recent_bucket, rank_posts,
    rank_posts_with_profile,
};
pub use reco_embed::{
    RECO_EMBED_DIM, blend_signed_ema_128, bytes_to_vec_128, cosine_128, embed_text_128,
    exp_decay_factor, extract_interest_topics, is_nonzero_vec_128, is_operational_noise_topic,
    normalize_topic_key, vec_to_bytes_128,
};
pub use reco_engine::{
    AutonomousCandidateHints, AutonomousPostCandidate, AutonomousValueBreakdown,
    AutonomousValueDecision, MomentRankMode, PreScreenDecision, RankedMoment, RecommendationReason,
    evaluate_autonomous_baseline_hygiene, evaluate_autonomous_value_gate, prescreen_turn_for_user,
    rank_moments_for_user, rank_moments_for_user_with_impressions,
};
pub use reco_plumbing::{PLUMBING_HARD_THRESHOLD, PlumbingAssessment, assess_internal_plumbing};
pub use reco_profile::{
    AUTHOR_HALF_LIFE_MS, ArchetypeAffinity, AuthorAffinity, LONG_TERM_HALF_LIFE_MS,
    NEGATIVE_HALF_LIFE_MS, SHORT_TERM_HALF_LIFE_MS, SIGNAL_SRC_BOOKMARK, SIGNAL_SRC_BROWSER,
    SIGNAL_SRC_CHAT, SIGNAL_SRC_COMMENT, SIGNAL_SRC_COMMUNITY, SIGNAL_SRC_LIKE, SIGNAL_SRC_MEMORY,
    SIGNAL_SRC_MINIAPP, SIGNAL_SRC_NEGATIVE, SIGNAL_SRC_SHARE, SIGNAL_SRC_SKILL,
    SIGNAL_SRC_USER_POST, SIGNAL_SRC_WORKFLOW, TopicAffinity, UserContentSignal,
    UserContentSignalKind, UserInterestProfile, UserRecommendationBrief,
};
pub use reco_service::{MomentFeedbackKind, MomentFeedbackOutcome};
pub use reco_store::AutonomousPublishAuditRow;
pub use scheduler::{
    EditorialWindow, FeedSchedulerJobExecutor, PlannedEditorialSlot, compute_next_local_slot,
    compute_next_slot_in_tz,
};
pub use signals::{
    FeedSignalItem, has_concrete_evidence, is_default_brief, materialize_operational_signal_post,
    prefers_chinese,
};
pub use store::FeedStore;
pub use store_posts::UpsertPostOutcome;
pub use taste::{
    apply_engagement_signal, apply_main_chat_signal, decayed_activity_score, extract_topic_tokens,
    is_low_signal_token, sanitize_taste_profile, synthesize_taste_summary,
};
pub use tools::{
    FEED_TOOL_NAMES, FeedToolSpec, execute_feed_tool, execute_feed_tool_with_author,
    fabushi_feed_tool_specs, is_feed_tool, register_feed_and_moment_tools_into_catalog,
    register_feed_tools_into_catalog,
};
pub use types::{
    CreateFeedPostInput, DEFAULT_FEED_BRIEF, FEED_SCHEDULER_JOB_ID, FeedActionKind,
    FeedAuthorIdentity, FeedBrief, FeedBriefUpdateResult, FeedContextGatherRequest,
    FeedDriverError, FeedEngagement, FeedEngagementKind, FeedError, FeedEvent, FeedExternalContext,
    FeedExternalSnippet, FeedGenerationOutcome, FeedGenerationStage, FeedMainChatTurn, FeedPost,
    FeedPostCreate, FeedPostPatch, FeedPreviewCard, FeedRankedItem, FeedScheduleState,
    FeedSnapshot, FeedSourceLink, FeedTasteProfile, FeedTriggerKind, LEGACY_DEFAULT_FEED_BRIEF,
    RECENT_WINDOW_MS, UpdateFeedPostPatch,
};

use crate::feed::pipeline::{PipelineResult, execute_generation_pipeline};
use crate::feed::scheduler::arm_next_scheduled_slot;
use crate::memory::FabushiMemoryService;
use crate::scheduler::FabushiScheduler;
use crate::storage::FabushiStateDb;

const EVENT_CHANNEL_CAPACITY: usize = 64;
const MAX_GENERATION_TOTAL_SECS: u64 = 75;

struct GeneratingFlagGuard(Arc<AtomicBool>);

impl GeneratingFlagGuard {
    fn clear(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Drop for GeneratingFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Single authoritative local autonomous Proactive Intelligence Feed service inside `fabushi_harness`.
pub struct FabushiFeedService {
    pub(crate) store: FeedStore,
    memory: Option<Arc<FabushiMemoryService>>,
    pub(crate) driver: RwLock<Option<Arc<dyn FeedGenerationDriver>>>,
    scheduler: Mutex<Option<Arc<FabushiScheduler>>>,
    runtime_handle: RwLock<Option<tokio::runtime::Handle>>,
    pub(crate) events_tx: broadcast::Sender<FeedEvent>,
    generation_lock: Arc<tokio::sync::Mutex<()>>,
    is_generating: Arc<AtomicBool>,
}

impl std::fmt::Debug for FabushiFeedService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FabushiFeedService")
            .field("has_memory", &self.memory.is_some())
            .field("has_driver", &self.has_driver())
            .field("is_generating", &self.is_generating())
            .finish()
    }
}

impl FabushiFeedService {
    pub fn new(db: Arc<FabushiStateDb>, memory: Option<Arc<FabushiMemoryService>>) -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            store: FeedStore::new(db),
            memory,
            driver: RwLock::new(None),
            scheduler: Mutex::new(None),
            runtime_handle: RwLock::new(None),
            events_tx,
            generation_lock: Arc::new(tokio::sync::Mutex::new(())),
            is_generating: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_driver(self, driver: Arc<dyn FeedGenerationDriver>) -> Self {
        *self.driver.write() = Some(driver);
        self
    }

    pub fn set_driver(&self, driver: Arc<dyn FeedGenerationDriver>) {
        *self.driver.write() = Some(driver);
    }

    pub fn clear_driver(&self) {
        *self.driver.write() = None;
    }

    pub fn has_driver(&self) -> bool {
        self.driver.read().is_some()
    }

    pub fn set_runtime_handle(&self, handle: tokio::runtime::Handle) {
        *self.runtime_handle.write() = Some(handle);
    }

    pub fn is_generating(&self) -> bool {
        self.is_generating.load(Ordering::SeqCst)
    }

    pub fn store(&self) -> &FeedStore {
        &self.store
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<FeedEvent> {
        self.events_tx.subscribe()
    }

    pub fn start_autonomous_scheduler(
        self: &Arc<Self>,
        scheduler: Arc<FabushiScheduler>,
    ) -> Result<FeedScheduleState, FeedError> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.set_runtime_handle(handle);
        }
        *self.scheduler.lock() = Some(Arc::clone(&scheduler));
        let now_ms = Utc::now().timestamp_millis();
        let state = arm_next_scheduled_slot(self, &scheduler, now_ms)?;
        let executor = Arc::new(FeedSchedulerJobExecutor::new(
            Arc::clone(self),
            Arc::clone(&scheduler),
        ));
        scheduler.register_job_executor(FEED_SCHEDULER_JOB_ID, executor);
        scheduler.ensure_started();
        Ok(state)
    }

    pub fn start_autonomous_scheduler_on(
        self: &Arc<Self>,
        scheduler: Arc<FabushiScheduler>,
        handle: &tokio::runtime::Handle,
    ) -> Result<FeedScheduleState, FeedError> {
        self.set_runtime_handle(handle.clone());
        let _guard = handle.enter();
        self.start_autonomous_scheduler(scheduler)
    }

    pub fn get_brief(&self) -> Result<FeedBrief, FeedError> {
        self.store.get_brief()
    }

    pub fn get_taste_profile(&self) -> Result<FeedTasteProfile, FeedError> {
        self.store.get_taste_profile()
    }

    pub fn get_schedule_state(&self) -> Result<FeedScheduleState, FeedError> {
        self.store.get_schedule_state()
    }

    pub fn get_post(&self, post_id: &str) -> Result<Option<FeedPost>, FeedError> {
        self.store.get_post(post_id)
    }

    pub fn list_ranked_posts(&self, limit: usize) -> Result<Vec<FeedRankedItem>, FeedError> {
        self.list_ranked_posts_at(limit, Utc::now().timestamp_millis())
    }

    pub fn list_ranked_posts_at(
        &self,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<FeedRankedItem>, FeedError> {
        let posts = self.store.list_active_posts(limit.max(50))?;
        let profile = self.store.get_user_interest_profile().ok();
        let mut ranked = rank_posts_with_profile(posts, profile.as_ref(), now_ms);
        ranked.truncate(limit.clamp(1, 500));
        Ok(ranked)
    }

    pub fn snapshot(&self, limit: usize) -> Result<FeedSnapshot, FeedError> {
        let items = self.list_ranked_posts(limit)?;
        let unread_count = items.iter().filter(|i| !i.post.is_read).count();
        let brief = self.store.get_brief()?;
        let taste = self.store.get_taste_profile()?;
        let schedule = self.store.get_schedule_state()?;
        Ok(FeedSnapshot {
            items,
            brief,
            taste,
            schedule,
            unread_count,
            is_generating: self.is_generating(),
        })
    }

    pub fn update_brief(
        self: &Arc<Self>,
        new_brief: &str,
        updated_by: &str,
    ) -> Result<FeedBriefUpdateResult, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let (brief, changed) = self.store.save_brief(new_brief, updated_by, now_ms)?;
        let triggered_generation = if changed {
            let _ = self.trigger_generate_async(FeedTriggerKind::BriefChanged, None);
            true
        } else {
            false
        };
        let _ = self.events_tx.send(FeedEvent::BriefUpdated {
            revision: brief.revision,
            triggered_generation,
        });
        Ok(FeedBriefUpdateResult {
            brief,
            changed,
            triggered_generation,
        })
    }

    pub fn trigger_generate_async(
        self: &Arc<Self>,
        trigger: FeedTriggerKind,
        topic_instruction: Option<String>,
    ) -> Option<JoinHandle<Result<FeedGenerationOutcome, FeedDriverError>>> {
        let handle = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.runtime_handle.read().clone())?;
        Some(self.trigger_generate_on_handle(&handle, trigger, topic_instruction))
    }

    pub fn trigger_generate_on_handle(
        self: &Arc<Self>,
        handle: &tokio::runtime::Handle,
        trigger: FeedTriggerKind,
        topic_instruction: Option<String>,
    ) -> JoinHandle<Result<FeedGenerationOutcome, FeedDriverError>> {
        let svc = Arc::clone(self);
        handle.spawn(async move { svc.generate_now(topic_instruction, trigger).await })
    }

    /// Executes one full autonomous or on-demand proactive intelligence generation cycle.
    pub async fn generate_now(
        &self,
        topic_instruction: Option<String>,
        trigger: FeedTriggerKind,
    ) -> Result<FeedGenerationOutcome, FeedDriverError> {
        let _gen_guard = self.generation_lock.lock().await;
        self.is_generating.store(true, Ordering::SeqCst);
        let flag_guard = GeneratingFlagGuard(Arc::clone(&self.is_generating));

        let _ = self
            .events_tx
            .send(FeedEvent::GenerationStarted { trigger });

        let now_ms = Utc::now().timestamp_millis();
        let Some(driver) = self.driver.read().clone() else {
            let msg = "未检测到已连接的本地或云端 AI 供应商，无法生成动态。请在「设置 → AI 订阅与模型供应商」配置后重试。 / No real AI provider driver is connected for Fabushi Feed. Configure an AI provider or subscription in Settings.".to_string();
            flag_guard.clear();
            self.record_generation_failure(trigger, true, &msg, now_ms);
            return Err(FeedDriverError::Unavailable(msg));
        };

        let brief = self
            .store
            .get_brief()
            .map_err(|e| FeedDriverError::Failed(e.to_string()))?;
        let taste = self
            .store
            .get_taste_profile()
            .map_err(|e| FeedDriverError::Failed(e.to_string()))?;
        let recent_posts = self
            .store
            .list_recent_for_dedup(24)
            .map_err(|e| FeedDriverError::Failed(e.to_string()))?;

        let top_rank = if trigger == FeedTriggerKind::BriefChanged {
            let min_rank = self
                .store
                .min_recent_manual_rank(now_ms)
                .map_err(|e| FeedDriverError::Failed(e.to_string()))?;
            Some(min_rank.unwrap_or(1).saturating_sub(1))
        } else {
            None
        };

        let pipeline_res = match tokio::time::timeout(
            Duration::from_secs(MAX_GENERATION_TOTAL_SECS),
            execute_generation_pipeline(
                &driver,
                &self.store,
                self.memory.as_deref(),
                &self.events_tx,
                &brief,
                &taste,
                &recent_posts,
                topic_instruction.as_deref(),
                trigger,
                top_rank,
                now_ms,
            ),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => {
                let msg = "生成动态超时，请检查当前 AI 模型连接或网络代理后重试。 / Feed generation timed out — check your AI provider connection or network proxy and retry.".to_string();
                flag_guard.clear();
                self.record_generation_failure(trigger, false, &msg, Utc::now().timestamp_millis());
                return Err(FeedDriverError::Failed(msg));
            }
        };

        let finish_ms = Utc::now().timestamp_millis();
        let post = match pipeline_res {
            Ok(PipelineResult::AlreadyPersisted(post)) => {
                flag_guard.clear();
                self.record_generation_success(trigger, finish_ms);
                return Ok(FeedGenerationOutcome::Created { post });
            }
            Ok(PipelineResult::Post(post)) => post,
            Ok(PipelineResult::Skipped(reason)) => {
                flag_guard.clear();
                self.record_generation_skipped(trigger, &reason, finish_ms);
                return Ok(FeedGenerationOutcome::SkippedDuplicate { reason });
            }
            Err(err) => {
                let unavailable = matches!(err, FeedDriverError::Unavailable(_));
                flag_guard.clear();
                self.record_generation_failure(trigger, unavailable, &err.to_string(), finish_ms);
                return Err(err);
            }
        };

        let strict_overlap = matches!(
            trigger,
            FeedTriggerKind::ScheduledMorning
                | FeedTriggerKind::ScheduledEvening
                | FeedTriggerKind::EngagementNudge
        ) && topic_instruction.is_none();
        if let Some(reason) = find_duplicate_reason(&post, &recent_posts, strict_overlap, finish_ms)
        {
            flag_guard.clear();
            self.record_generation_skipped(trigger, &reason, finish_ms);
            return Ok(FeedGenerationOutcome::SkippedDuplicate { reason });
        }

        if let Err(err) = self.store.insert_post(&post) {
            let msg = err.to_string();
            flag_guard.clear();
            self.record_generation_failure(trigger, false, &msg, finish_ms);
            return Err(FeedDriverError::Failed(msg));
        }

        flag_guard.clear();
        self.record_generation_success(trigger, finish_ms);
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: trigger.as_str().to_string(),
            post_id: Some(post.id.clone()),
        });
        Ok(FeedGenerationOutcome::Created { post })
    }

    pub(crate) fn save_schedule_state_and_notify(
        &self,
        state: &FeedScheduleState,
    ) -> Result<(), FeedError> {
        self.store.save_schedule_state(state)?;
        let _ = self.events_tx.send(FeedEvent::ScheduleUpdated {
            next_run_at_ms: state.next_run_at_ms,
            last_status: state.last_status.clone(),
        });
        Ok(())
    }

    pub(crate) fn update_taste_from_engagement(
        &self,
        post: &FeedPost,
        kind: FeedEngagementKind,
        note: Option<&str>,
        now_ms: i64,
    ) -> Result<(), FeedError> {
        let mut profile = self.store.get_taste_profile()?;
        apply_engagement_signal(&mut profile, post, kind, note, now_ms);
        self.store.save_taste_profile(&profile)?;
        let _ = self.events_tx.send(FeedEvent::TasteUpdated {
            activity_score: profile.activity_score,
        });
        Ok(())
    }

    pub(crate) fn mirror_engagement_to_user_profile(
        &self,
        post: &FeedPost,
        kind: FeedEngagementKind,
        note: Option<&str>,
        now_ms: i64,
    ) {
        let mapped = match kind {
            FeedEngagementKind::Like => Some(UserContentSignalKind::Like),
            FeedEngagementKind::Unlike => Some(UserContentSignalKind::Unlike),
            FeedEngagementKind::Bookmark => Some(UserContentSignalKind::Bookmark),
            FeedEngagementKind::Unbookmark => Some(UserContentSignalKind::Unbookmark),
            FeedEngagementKind::Repost => Some(UserContentSignalKind::Repost),
            FeedEngagementKind::Unrepost => None,
            FeedEngagementKind::Discuss => Some(UserContentSignalKind::Discuss),
            FeedEngagementKind::Act => Some(UserContentSignalKind::Act),
            FeedEngagementKind::Dismiss => Some(UserContentSignalKind::Dismiss),
            FeedEngagementKind::Delete => Some(if post.moment_origin == FeedPostOrigin::BotAutonomous {
                UserContentSignalKind::DeleteAutonomous
            } else {
                UserContentSignalKind::Dismiss
            }),
            FeedEngagementKind::Read => Some(UserContentSignalKind::Click),
            FeedEngagementKind::Unread => None,
        };
        if let Some(sig_kind) = mapped {
            self.record_post_signal_best_effort(post, sig_kind, note, now_ms);
        }
    }

    pub(crate) fn nudge_adaptive_schedule(&self, now_ms: i64) {
        let sched_opt = self.scheduler.lock().clone();
        scheduler::nudge_schedule_state(self, sched_opt.as_deref(), now_ms);
    }

    fn record_generation_success(&self, trigger: FeedTriggerKind, now_ms: i64) {
        scheduler::record_run_success(self, trigger, now_ms);
    }

    fn record_generation_skipped(&self, trigger: FeedTriggerKind, reason: &str, now_ms: i64) {
        scheduler::record_run_skipped(self, trigger, reason, now_ms);
    }

    pub(crate) fn emit_posts_changed(&self, reason: &str, post_id: Option<String>) {
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: reason.to_string(),
            post_id,
        });
    }

    fn record_generation_failure(
        &self,
        trigger: FeedTriggerKind,
        unavailable: bool,
        message: &str,
        now_ms: i64,
    ) {
        scheduler::record_run_failure(self, trigger, unavailable, message, now_ms);
        let _ = self.events_tx.send(FeedEvent::GenerationFailed {
            trigger,
            unavailable,
            message: message.to_string(),
        });
    }
}

#[cfg(test)]
mod quality_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_author;
#[cfg(test)]
mod moments_tests;
#[cfg(test)]
mod moments_quality_tests;
#[cfg(test)]
mod reco_tests;
