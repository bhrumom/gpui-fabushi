//! Unified local autonomous Editorial Feed ("动态") engine inside `fabushi_harness`.
//!
//! Coordinates:
//! - Versioned SQLite v4 persistence ([`store::FeedStore`]) inside [`crate::storage::FabushiStateDb`].
//! - Two-bucket usefulness + archive ranking ([`ranking::rank_posts`]).
//! - Distilled Taste Profile learning from reactions, discussions, and MAIN chat only ([`taste`]).
//! - Fail-closed LLM generation with strict public-URL grounding and nonce-fenced evidence ([`generator`]).
//! - Adaptive morning/evening local scheduling on [`crate::scheduler::FabushiScheduler`] ([`scheduler`]).
//! - 8 progressive `fabushi_feed_*` agent tools ([`tools`]).

pub mod generator;
pub mod ranking;
pub mod scheduler;
pub mod schema;
pub mod store;
pub mod taste;
pub mod tools;
pub mod types;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use uuid::Uuid;

pub use generator::{
    FeedGenerationDriver, build_generation_prompts, collect_grounded_url_sets, extract_url_domain,
    find_duplicate_reason, sanitize_manual_links, sanitize_manual_preview_cards,
    validate_and_normalize_public_url,
};
pub use ranking::{compute_usefulness_score, is_in_recent_bucket, rank_posts};
pub use scheduler::{
    EditorialWindow, FeedSchedulerJobExecutor, PlannedEditorialSlot, compute_next_local_slot,
    compute_next_slot_in_tz,
};
pub use store::FeedStore;
pub use taste::{
    apply_engagement_signal, apply_main_chat_signal, decayed_activity_score, extract_topic_tokens,
    synthesize_taste_summary,
};
pub use tools::{
    FEED_TOOL_NAMES, FeedToolSpec, execute_feed_tool, fabushi_feed_tool_specs, is_feed_tool,
    register_feed_tools_into_catalog,
};
pub use types::{
    CreateFeedPostInput, DEFAULT_FEED_BRIEF, FEED_SCHEDULER_JOB_ID, FeedActionKind, FeedBrief,
    FeedBriefUpdateResult, FeedContextGatherRequest, FeedDriverError, FeedEngagement,
    FeedEngagementKind, FeedError, FeedEvent, FeedExternalContext, FeedExternalSnippet,
    FeedGenerationOutcome, FeedMainChatTurn, FeedPost, FeedPreviewCard, FeedRankedItem,
    FeedScheduleState, FeedSnapshot, FeedSourceLink, FeedTasteProfile, FeedTriggerKind,
    RECENT_WINDOW_MS, UpdateFeedPostPatch,
};

use crate::feed::generator::{materialize_grounded_post, parse_llm_post_payload};
use crate::feed::scheduler::arm_next_scheduled_slot;
use crate::memory::FabushiMemoryService;
use crate::scheduler::FabushiScheduler;
use crate::storage::FabushiStateDb;

const EVENT_CHANNEL_CAPACITY: usize = 64;

struct GeneratingFlagGuard(Arc<AtomicBool>);

impl Drop for GeneratingFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Single authoritative local autonomous Editorial Feed service inside `fabushi_harness`.
pub struct FabushiFeedService {
    store: FeedStore,
    memory: Option<Arc<FabushiMemoryService>>,
    driver: RwLock<Option<Arc<dyn FeedGenerationDriver>>>,
    scheduler: Mutex<Option<Arc<FabushiScheduler>>>,
    runtime_handle: RwLock<Option<tokio::runtime::Handle>>,
    events_tx: broadcast::Sender<FeedEvent>,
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
    /// Creates a new feed service anchored to the shared [`FabushiStateDb`] and optional 3-tier memory.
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

    /// Builder helper attaching a real [`FeedGenerationDriver`].
    pub fn with_driver(self, driver: Arc<dyn FeedGenerationDriver>) -> Self {
        *self.driver.write() = Some(driver);
        self
    }

    /// Dynamically attaches or replaces the real LLM/context driver (e.g. once Desktop initializes `FabushiBotHost`).
    pub fn set_driver(&self, driver: Arc<dyn FeedGenerationDriver>) {
        *self.driver.write() = Some(driver);
    }

    /// Clears the attached driver (mostly useful on logout / account switch).
    pub fn clear_driver(&self) {
        *self.driver.write() = None;
    }

    pub fn has_driver(&self) -> bool {
        self.driver.read().is_some()
    }

    /// Attaches a Tokio runtime handle so non-Tokio UI threads (e.g. GPUI) can trigger
    /// background generation seamlessly via `update_brief` and `trigger_generate_async`.
    pub fn set_runtime_handle(&self, handle: tokio::runtime::Handle) {
        *self.runtime_handle.write() = Some(handle);
    }

    pub fn is_generating(&self) -> bool {
        self.is_generating.load(Ordering::SeqCst)
    }

    pub fn store(&self) -> &FeedStore {
        &self.store
    }

    /// Subscribes to silent feed state updates (`PostsChanged`, `BriefUpdated`, `ScheduleUpdated`, etc.).
    pub fn subscribe_events(&self) -> broadcast::Receiver<FeedEvent> {
        self.events_tx.subscribe()
    }

    /// Arms and starts the zero-polling local morning/evening autonomous scheduler on `scheduler`.
    /// Must be called from within a Tokio runtime (or use [`Self::start_autonomous_scheduler_on`]).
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

    /// Starts the autonomous scheduler using an explicit Tokio runtime handle (safe from GPUI main thread).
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

    /// Lists ranked active posts using current UTC wall-clock time.
    pub fn list_ranked_posts(&self, limit: usize) -> Result<Vec<FeedRankedItem>, FeedError> {
        self.list_ranked_posts_at(limit, Utc::now().timestamp_millis())
    }

    /// Deterministic timestamp variant of [`Self::list_ranked_posts`].
    pub fn list_ranked_posts_at(
        &self,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<FeedRankedItem>, FeedError> {
        let posts = self.store.list_active_posts(limit.max(50))?;
        let mut ranked = rank_posts(posts, now_ms);
        ranked.truncate(limit.clamp(1, 500));
        Ok(ranked)
    }

    /// Builds a full UI/API snapshot in one synchronous WAL read pass.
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

    /// Updates the user's editorial brief. When the normalized brief genuinely changes,
    /// sets `triggered_generation = true`, broadcasts `BriefUpdated`, and spawns immediate
    /// background generation stacked at the top of the feed.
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

    /// Non-blocking trigger spawning [`Self::generate_now`] onto the current or configured Tokio runtime.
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

    /// Non-blocking trigger spawning [`Self::generate_now`] onto an explicit Tokio runtime handle.
    pub fn trigger_generate_on_handle(
        self: &Arc<Self>,
        handle: &tokio::runtime::Handle,
        trigger: FeedTriggerKind,
        topic_instruction: Option<String>,
    ) -> JoinHandle<Result<FeedGenerationOutcome, FeedDriverError>> {
        let svc = Arc::clone(self);
        handle.spawn(async move { svc.generate_now(topic_instruction, trigger).await })
    }

    /// Executes one full autonomous or on-demand post generation cycle.
    ///
    /// Strictly fail-closed: returns `Err(FeedDriverError::Unavailable(..))` if no real driver
    /// is attached or if the underlying LLM provider is unconfigured. NEVER fabricates posts.
    pub async fn generate_now(
        &self,
        topic_instruction: Option<String>,
        trigger: FeedTriggerKind,
    ) -> Result<FeedGenerationOutcome, FeedDriverError> {
        let _gen_guard = self.generation_lock.lock().await;
        self.is_generating.store(true, Ordering::SeqCst);
        let _flag_guard = GeneratingFlagGuard(Arc::clone(&self.is_generating));

        let _ = self
            .events_tx
            .send(FeedEvent::GenerationStarted { trigger });

        let now_ms = Utc::now().timestamp_millis();
        let Some(driver) = self.driver.read().clone() else {
            let msg = "No real local AI provider driver is connected for Fabushi Feed. Configure an AI provider or subscription in Settings.".to_string();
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
            .list_active_posts(20)
            .map_err(|e| FeedDriverError::Failed(e.to_string()))?;

        let gather_req = FeedContextGatherRequest {
            brief: brief.brief_text.clone(),
            taste_summary: taste.summary_text.clone(),
            preferred_topics: taste.preferred_topics.clone(),
            avoid_topics: taste.avoid_topics.clone(),
            topic_instruction: topic_instruction.clone(),
            recent_post_titles: recent_posts
                .iter()
                .take(12)
                .map(|p| p.title.clone())
                .collect(),
            trigger,
        };

        let external = match driver.gather_context(&gather_req).await {
            Ok(ctx) => ctx,
            Err(err) => {
                let unavailable = matches!(err, FeedDriverError::Unavailable(_));
                self.record_generation_failure(trigger, unavailable, &err.to_string(), now_ms);
                return Err(err);
            }
        };

        let (allowed_urls, allowed_images) = collect_grounded_url_sets(
            &external,
            &brief.brief_text,
            topic_instruction.as_deref(),
        );
        let (system_prompt, user_prompt) = build_generation_prompts(
            &brief,
            &taste,
            self.memory.as_deref(),
            &external,
            &recent_posts,
            topic_instruction.as_deref(),
            trigger,
            &allowed_urls,
        );

        let raw_output = match driver.synthesize_post(&system_prompt, &user_prompt).await {
            Ok(out) => out,
            Err(err) => {
                let unavailable = matches!(err, FeedDriverError::Unavailable(_));
                self.record_generation_failure(trigger, unavailable, &err.to_string(), now_ms);
                return Err(err);
            }
        };

        let draft = match parse_llm_post_payload(&raw_output) {
            Ok(d) => d,
            Err(err) => {
                self.record_generation_failure(trigger, false, &err.to_string(), now_ms);
                return Err(err);
            }
        };

        if let Some(skip) = draft
            .skip_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.record_generation_skipped(trigger, skip, now_ms);
            return Ok(FeedGenerationOutcome::SkippedDuplicate {
                reason: skip.to_string(),
            });
        }

        let finish_ms = Utc::now().timestamp_millis();
        let top_rank = if trigger == FeedTriggerKind::BriefChanged {
            let min_rank = self
                .store
                .min_recent_manual_rank(finish_ms)
                .map_err(|e| FeedDriverError::Failed(e.to_string()))?;
            Some(min_rank.unwrap_or(1).saturating_sub(1))
        } else {
            None
        };

        let post = match materialize_grounded_post(
            draft,
            &allowed_urls,
            &allowed_images,
            trigger,
            top_rank,
            finish_ms,
        ) {
            Ok(p) => p,
            Err(err) => {
                self.record_generation_failure(trigger, false, &err.to_string(), finish_ms);
                return Err(err);
            }
        };

        let strict_overlap =
            trigger != FeedTriggerKind::BriefChanged && topic_instruction.is_none();
        if let Some(reason) = find_duplicate_reason(&post, &recent_posts, strict_overlap, finish_ms)
        {
            self.record_generation_skipped(trigger, &reason, finish_ms);
            return Ok(FeedGenerationOutcome::SkippedDuplicate { reason });
        }

        self.store
            .insert_post(&post)
            .map_err(|e| FeedDriverError::Failed(e.to_string()))?;
        self.record_generation_success(trigger, finish_ms);

        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: trigger.as_str().to_string(),
            post_id: Some(post.id.clone()),
        });
        Ok(FeedGenerationOutcome::Created { post })
    }

    /// Creates a post directly (user or agent CRUD) with SSRF public-URL sanitization.
    pub fn create_post(&self, input: CreateFeedPostInput) -> Result<FeedPost, FeedError> {
        let title = input.title.trim();
        let body = input.body.trim();
        if title.is_empty() || body.is_empty() {
            return Err(FeedError::InvalidArgument(
                "title and body must be non-empty".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        let action_label = input
            .action_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| input.action_kind.default_label())
            .to_string();
        let post = FeedPost {
            id: format!("fpost_{}", Uuid::new_v4().simple()),
            title: title.to_string(),
            body: body.to_string(),
            icon: input
                .icon
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("✨")
                .to_string(),
            category: input
                .category
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("general")
                .to_string(),
            why_shown: input
                .why_shown
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
            source_links: sanitize_manual_links(input.source_links),
            preview_cards: sanitize_manual_preview_cards(input.preview_cards),
            action_kind: input.action_kind,
            action_label,
            action_prompt: input
                .action_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            deadline_at_ms: input.deadline_at_ms,
            is_read: false,
            is_liked: false,
            manual_rank: input.manual_rank,
            author_name: input
                .author_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Fabushi")
                .to_string(),
            trigger_kind: input.trigger_kind.unwrap_or(FeedTriggerKind::UserCreated),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            deleted_at_ms: None,
        };
        self.store.insert_post(&post)?;
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_created".to_string(),
            post_id: Some(post.id.clone()),
        });
        Ok(post)
    }

    /// Updates an existing feed post with SSRF link sanitization.
    pub fn update_post(
        &self,
        post_id: &str,
        mut patch: UpdateFeedPostPatch,
    ) -> Result<FeedPost, FeedError> {
        if let Some(links) = patch.source_links.take() {
            patch.source_links = Some(sanitize_manual_links(links));
        }
        if let Some(cards) = patch.preview_cards.take() {
            patch.preview_cards = Some(sanitize_manual_preview_cards(cards));
        }
        let now_ms = Utc::now().timestamp_millis();
        let updated = self.store.update_post(post_id, &patch, now_ms)?;
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_updated".to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(updated)
    }

    /// Soft-deletes a post and distills an avoid signal into the taste profile.
    pub fn delete_post(&self, post_id: &str, reason: Option<&str>) -> Result<bool, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let Some(deleted_post) = self.store.soft_delete_post(post_id, now_ms)? else {
            return Ok(false);
        };
        let _ = self
            .store
            .record_engagement(post_id, FeedEngagementKind::Delete, reason, now_ms);
        self.update_taste_from_engagement(&deleted_post, FeedEngagementKind::Delete, reason, now_ms)?;
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_deleted".to_string(),
            post_id: Some(post_id.to_string()),
        });
        Ok(true)
    }

    /// Reorders posts explicitly via `manual_rank` and returns the newly ranked list.
    pub fn reorder_posts(&self, ordered_post_ids: &[String]) -> Result<Vec<FeedRankedItem>, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        self.store.reorder_posts(ordered_post_ids, now_ms)?;
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "posts_reordered".to_string(),
            post_id: ordered_post_ids.first().cloned(),
        });
        self.list_ranked_posts_at(100, now_ms)
    }

    /// Moves a single post up (`delta < 0`) or down (`delta > 0`) in the current ranked order.
    pub fn move_post(&self, post_id: &str, delta: isize) -> Result<Vec<FeedRankedItem>, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let ranked = self.list_ranked_posts_at(100, now_ms)?;
        let mut ids: Vec<String> = ranked
            .iter()
            .filter(|i| i.is_recent_bucket)
            .map(|i| i.post.id.clone())
            .collect();
        let Some(pos) = ids.iter().position(|id| id == post_id) else {
            return Err(FeedError::NotFound(post_id.to_string()));
        };
        let target = (pos as isize + delta).clamp(0, ids.len().saturating_sub(1) as isize) as usize;
        if target != pos {
            let item = ids.remove(pos);
            ids.insert(target, item);
            return self.reorder_posts(&ids);
        }
        Ok(ranked)
    }

    pub fn mark_read(&self, post_id: &str, is_read: bool) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let updated = self.store.set_post_read(post_id, is_read, now_ms)?;
        let kind = if is_read {
            FeedEngagementKind::Read
        } else {
            FeedEngagementKind::Unread
        };
        let _ = self.store.record_engagement(post_id, kind, None, now_ms);
        if is_read {
            let _ = self.update_taste_from_engagement(&updated, kind, None, now_ms);
        }
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_read_toggled".to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(updated)
    }

    pub fn mark_all_read(&self) -> Result<usize, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let count = self.store.mark_all_read(now_ms)?;
        if count > 0 {
            let _ = self.events_tx.send(FeedEvent::PostsChanged {
                reason: "mark_all_read".to_string(),
                post_id: None,
            });
        }
        Ok(count)
    }

    /// Toggles like on a post, updates taste profile, and gently nudges adaptive schedule cadence.
    pub fn toggle_like(&self, post_id: &str) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let (updated, now_liked) = self.store.toggle_like(post_id, now_ms)?;
        let kind = if now_liked {
            FeedEngagementKind::Like
        } else {
            FeedEngagementKind::Unlike
        };
        let _ = self.store.record_engagement(post_id, kind, None, now_ms);
        self.update_taste_from_engagement(&updated, kind, None, now_ms)?;
        self.nudge_adaptive_schedule(now_ms);
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: "post_liked".to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(updated)
    }

    /// Records a discussion engagement (`💬 讨论`), marks the post read, updates taste, and nudges cadence.
    pub fn record_discussion(&self, post_id: &str, note: Option<&str>) -> Result<FeedPost, FeedError> {
        self.record_positive_cta(post_id, FeedEngagementKind::Discuss, note)
    }

    /// Records an action engagement (`✨ 立即开始`), marks the post read, updates taste, and nudges cadence.
    pub fn record_action(&self, post_id: &str, note: Option<&str>) -> Result<FeedPost, FeedError> {
        self.record_positive_cta(post_id, FeedEngagementKind::Act, note)
    }

    /// Distills a completed **main chat** turn into the Taste Profile (strictly ignoring side chats,
    /// threads, forum topics, and group rooms). Returns `true` if ingested.
    pub fn ingest_main_chat_signal(&self, turn: FeedMainChatTurn) -> Result<bool, FeedError> {
        let mut profile = self.store.get_taste_profile()?;
        if !apply_main_chat_signal(&mut profile, &turn) {
            return Ok(false);
        }
        self.store.save_taste_profile(&profile)?;
        let _ = self.events_tx.send(FeedEvent::TasteUpdated {
            activity_score: profile.activity_score,
        });
        self.nudge_adaptive_schedule(turn.occurred_at_ms);
        Ok(true)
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

    fn record_positive_cta(
        &self,
        post_id: &str,
        kind: FeedEngagementKind,
        note: Option<&str>,
    ) -> Result<FeedPost, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let updated = self.store.set_post_read(post_id, true, now_ms)?;
        let _ = self.store.record_engagement(post_id, kind, note, now_ms);
        self.update_taste_from_engagement(&updated, kind, note, now_ms)?;
        self.nudge_adaptive_schedule(now_ms);
        let _ = self.events_tx.send(FeedEvent::PostsChanged {
            reason: kind.as_str().to_string(),
            post_id: Some(updated.id.clone()),
        });
        Ok(updated)
    }

    fn update_taste_from_engagement(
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

    fn nudge_adaptive_schedule(&self, now_ms: i64) {
        let sched_opt = self.scheduler.lock().clone();
        scheduler::nudge_schedule_state(self, sched_opt.as_deref(), now_ms);
    }

    fn record_generation_success(&self, trigger: FeedTriggerKind, now_ms: i64) {
        scheduler::record_run_success(self, trigger, now_ms);
    }

    fn record_generation_skipped(&self, trigger: FeedTriggerKind, reason: &str, now_ms: i64) {
        scheduler::record_run_skipped(self, trigger, reason, now_ms);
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
mod tests;
