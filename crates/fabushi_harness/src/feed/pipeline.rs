//! End-to-end proactive intelligence feed pipeline orchestrating context gathering,
//! deterministic operational signal surfacing, zero-evidence honest skip gating,
//! Muse-grade LLM synthesis, deterministic anti-platitude quality gating, and targeted repair.

use std::sync::Arc;

use chrono::Utc;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::feed::author::{
    apply_author_identity_to_post, clean_opt_str, normalize_author_handle,
    sanitize_author_avatar_url,
};
use crate::feed::generator::{
    FeedGenerationDriver, collect_grounded_url_sets, materialize_grounded_post,
    sanitize_manual_links, sanitize_manual_preview_cards,
};
use crate::feed::parser::{GeneratedPostDraft, parse_llm_post_payload};
use crate::feed::prompt::{build_generation_prompts_with_reco, build_repair_user_prompt};
use crate::feed::quality::{QualityContext, evaluate_draft_quality, normalize_and_enrich_post};
use crate::feed::signals::{
    contains_cjk, has_concrete_evidence, materialize_operational_signal_post, prefers_chinese,
};
use crate::feed::store::FeedStore;
use crate::feed::store_posts::UpsertPostOutcome;
use crate::feed::types::{
    FeedAuthorIdentity, FeedBrief, FeedContextGatherRequest, FeedDriverError, FeedEvent,
    FeedGenerationStage, FeedPost, FeedTasteProfile, FeedTriggerKind,
};
use crate::memory::FabushiMemoryService;

pub(crate) enum PipelineResult {
    Post(FeedPost),
    /// Operational signal post was already deterministically upserted & broadcast.
    AlreadyPersisted(FeedPost),
    Skipped(String),
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_generation_pipeline(
    driver: &Arc<dyn FeedGenerationDriver>,
    store: &FeedStore,
    memory: Option<&FabushiMemoryService>,
    events_tx: &broadcast::Sender<FeedEvent>,
    brief: &FeedBrief,
    taste: &FeedTasteProfile,
    recent_posts: &[FeedPost],
    topic_instruction: Option<&str>,
    trigger: FeedTriggerKind,
    top_rank: Option<i64>,
    now_ms: i64,
) -> Result<PipelineResult, FeedDriverError> {
    let gather_req = FeedContextGatherRequest {
        brief: brief.brief_text.clone(),
        taste_summary: taste.summary_text.clone(),
        preferred_topics: taste.preferred_topics.clone(),
        avoid_topics: taste.avoid_topics.clone(),
        topic_instruction: topic_instruction.map(ToString::to_string),
        recent_post_titles: recent_posts
            .iter()
            .take(14)
            .map(|p| p.title.clone())
            .collect(),
        trigger,
    };

    let _ = events_tx.send(FeedEvent::GenerationProgress {
        trigger,
        stage: FeedGenerationStage::GatheringContext,
    });

    let driver_author = driver.author_identity();

    if driver.prefers_fallback_generation() {
        let _ = events_tx.send(FeedEvent::GenerationProgress {
            trigger,
            stage: FeedGenerationStage::Synthesizing,
        });
        if let Some(post) = driver.fallback_generate_post(&gather_req, now_ms).await? {
            let _ = events_tx.send(FeedEvent::GenerationProgress {
                trigger,
                stage: FeedGenerationStage::Saving,
            });
            let finish_ms = Utc::now().timestamp_millis();
            return Ok(PipelineResult::Post(sanitize_fallback_post(
                post,
                driver_author.as_ref(),
                trigger,
                top_rank,
                finish_ms,
            )?));
        }
    }

    let external = match driver.gather_context(&gather_req).await {
        Ok(ctx) => ctx,
        Err(FeedDriverError::Unavailable(orig_msg)) => {
            let _ = events_tx.send(FeedEvent::GenerationProgress {
                trigger,
                stage: FeedGenerationStage::Synthesizing,
            });
            if let Some(post) = driver.fallback_generate_post(&gather_req, now_ms).await? {
                let _ = events_tx.send(FeedEvent::GenerationProgress {
                    trigger,
                    stage: FeedGenerationStage::Saving,
                });
                let finish_ms = Utc::now().timestamp_millis();
                return Ok(PipelineResult::Post(sanitize_fallback_post(
                    post,
                    driver_author.as_ref(),
                    trigger,
                    top_rank,
                    finish_ms,
                )?));
            }
            return Err(FeedDriverError::Unavailable(orig_msg));
        }
        Err(err) => return Err(err),
    };

    let effective_author = external.author.clone().or(driver_author);
    let zh = prefers_chinese(&external, brief, topic_instruction);

    // 1. Deterministically surface any fresh `direct_surface_eligible` urgent/high operational
    //    signals (failed workflows, human checkpoints, pending approvals, expired OAuth, <48h
    //    deadlines) without hallucination or wasted LLM tokens.
    let surfaced_ops = surface_eligible_operational_signals(
        store,
        events_tx,
        &external.signals,
        effective_author.as_ref(),
        zh,
        now_ms,
    );
    if let Some(top_op) = surfaced_ops.into_iter().next() {
        if topic_instruction.is_none() && trigger != FeedTriggerKind::BriefChanged {
            return Ok(PipelineResult::AlreadyPersisted(top_op));
        }
    }

    // 2. Concrete evidence gate: NEVER force the LLM to invent communication tips or platitudes
    //    when no concrete signals, memory, tasks, custom brief, or external evidence exist.
    let has_evidence = has_concrete_evidence(&external, memory, brief, topic_instruction);
    if !has_evidence {
        if !driver.is_provider_ready() {
            return Err(FeedDriverError::Unavailable(
                "未检测到已连接的本地或云端 AI 供应商，无法生成动态。请在「设置 → AI 订阅与模型供应商」配置后重试。 / No configured AI provider or subscription available for Fabushi Feed.".to_string(),
            ));
        }
        let reason = if zh {
            "当前暂无新的截止提醒、任务阻塞或可验证外部动态；可编辑 Brief 指定关注方向，或在连接服务后再试。"
        } else {
            "No concrete upcoming deadlines, workflow blockers, or verified external updates right now. Customize your Brief or connect a service and retry."
        };
        return Ok(PipelineResult::Skipped(reason.to_string()));
    }

    let (allowed_urls, allowed_images) =
        collect_grounded_url_sets(&external, &brief.brief_text, topic_instruction);
    let reco_brief = store
        .get_user_interest_profile()
        .ok()
        .map(|p| p.build_recommendation_brief(now_ms));
    let (system_prompt, user_prompt) = build_generation_prompts_with_reco(
        brief,
        taste,
        reco_brief.as_ref(),
        memory,
        &external,
        recent_posts,
        topic_instruction,
        trigger,
        &allowed_urls,
    );

    let _ = events_tx.send(FeedEvent::GenerationProgress {
        trigger,
        stage: FeedGenerationStage::Synthesizing,
    });

    let raw_output = match driver.synthesize_post(&system_prompt, &user_prompt).await {
        Ok(out) => out,
        Err(FeedDriverError::Unavailable(orig_msg)) => {
            if let Some(post) = driver.fallback_generate_post(&gather_req, now_ms).await? {
                let _ = events_tx.send(FeedEvent::GenerationProgress {
                    trigger,
                    stage: FeedGenerationStage::Saving,
                });
                let finish_ms = Utc::now().timestamp_millis();
                return Ok(PipelineResult::Post(sanitize_fallback_post(
                    post,
                    effective_author.as_ref(),
                    trigger,
                    top_rank,
                    finish_ms,
                )?));
            }
            return Err(FeedDriverError::Unavailable(orig_msg));
        }
        Err(err) => return Err(err),
    };

    let qctx = QualityContext {
        external: &external,
        brief,
        topic_instruction,
        has_concrete_evidence: has_evidence,
        allowed_urls: &allowed_urls,
        now_ms,
    };

    let draft = match decode_and_validate_or_repair(
        driver,
        &system_prompt,
        &user_prompt,
        &raw_output,
        &qctx,
    )
    .await?
    {
        DecodeOutcome::Draft(d) => d,
        DecodeOutcome::Skipped(reason) => return Ok(PipelineResult::Skipped(reason)),
    };

    let _ = events_tx.send(FeedEvent::GenerationProgress {
        trigger,
        stage: FeedGenerationStage::Saving,
    });

    let finish_ms = Utc::now().timestamp_millis();
    let post = materialize_grounded_post(
        draft,
        &allowed_urls,
        &allowed_images,
        effective_author.as_ref(),
        trigger,
        top_rank,
        zh,
        finish_ms,
    )?;
    Ok(PipelineResult::Post(post))
}

enum DecodeOutcome {
    Draft(GeneratedPostDraft),
    Skipped(String),
}

async fn decode_and_validate_or_repair(
    driver: &Arc<dyn FeedGenerationDriver>,
    system_prompt: &str,
    user_prompt: &str,
    raw_output: &str,
    qctx: &QualityContext<'_>,
) -> Result<DecodeOutcome, FeedDriverError> {
    let first_issues: Vec<String> = match parse_llm_post_payload(raw_output) {
        Ok(draft) => {
            if let Some(skip) = non_empty_skip_reason(&draft) {
                return Ok(DecodeOutcome::Skipped(skip.to_string()));
            }
            let verdict = evaluate_draft_quality(&draft, qctx);
            if verdict.passed {
                return Ok(DecodeOutcome::Draft(draft));
            }
            verdict.reasons
        }
        Err(err) => vec![err.to_string()],
    };

    let repair_prompt = build_repair_user_prompt(user_prompt, &first_issues);
    let repaired_raw = driver.synthesize_post(system_prompt, &repair_prompt).await?;
    let repaired = parse_llm_post_payload(&repaired_raw)?;
    if let Some(skip) = non_empty_skip_reason(&repaired) {
        return Ok(DecodeOutcome::Skipped(skip.to_string()));
    }
    let second_verdict = evaluate_draft_quality(&repaired, qctx);
    if !second_verdict.passed {
        return Ok(DecodeOutcome::Skipped(format!(
            "quality gate rejected draft: {}",
            second_verdict.reasons.join("; ")
        )));
    }
    Ok(DecodeOutcome::Draft(repaired))
}

fn non_empty_skip_reason(draft: &GeneratedPostDraft) -> Option<&str> {
    draft
        .skip_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn surface_eligible_operational_signals(
    store: &FeedStore,
    events_tx: &broadcast::Sender<FeedEvent>,
    signals: &[crate::feed::signals::FeedSignalItem],
    author: Option<&FeedAuthorIdentity>,
    prefers_zh: bool,
    now_ms: i64,
) -> Vec<FeedPost> {
    let mut eligible: Vec<&crate::feed::signals::FeedSignalItem> = signals
        .iter()
        .filter(|s| s.direct_surface_eligible)
        .collect();
    if eligible.is_empty() {
        return Vec::new();
    }
    eligible.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| {
                a.deadline_at_ms
                    .unwrap_or(i64::MAX)
                    .cmp(&b.deadline_at_ms.unwrap_or(i64::MAX))
            })
            .then_with(|| b.observed_at_ms.cmp(&a.observed_at_ms))
    });

    let mut surfaced = Vec::new();
    for sig in eligible {
        let Some(mut candidate) = materialize_operational_signal_post(sig, prefers_zh, now_ms)
        else {
            continue;
        };
        if let Some(identity) = author {
            apply_author_identity_to_post(&mut candidate, identity);
        }
        if let Ok(outcome) = store.upsert_by_dedup_key(&candidate, now_ms) {
            match outcome {
                UpsertPostOutcome::Created(post) | UpsertPostOutcome::Updated(post) => {
                    let _ = events_tx.send(FeedEvent::PostsChanged {
                        reason: "operational_signal".to_string(),
                        post_id: Some(post.id.clone()),
                    });
                    surfaced.push(post);
                }
                UpsertPostOutcome::SkippedDismissed | UpsertPostOutcome::SkippedUnchanged => {}
            }
        }
    }
    surfaced
}

fn sanitize_fallback_post(
    mut post: FeedPost,
    fallback_author: Option<&FeedAuthorIdentity>,
    trigger: FeedTriggerKind,
    top_rank: Option<i64>,
    now_ms: i64,
) -> Result<FeedPost, FeedDriverError> {
    post.title = post.title.trim().to_string();
    post.body = post.body.trim().to_string();
    if post.title.is_empty() || post.body.is_empty() {
        return Err(FeedDriverError::Failed(
            "Fallback generated editorial post missing non-empty title or body".to_string(),
        ));
    }
    if post.id.trim().is_empty() {
        post.id = format!("fpost_{}", Uuid::new_v4().simple());
    }
    if post.category.trim().is_empty() {
        post.category = post.signal_kind.as_str().to_string();
    }
    post.author_bot_id = post.author_bot_id.filter(|&id| id > 0);
    post.author_agent_id = clean_opt_str(post.author_agent_id.as_deref());
    post.author_handle = normalize_author_handle(post.author_handle.as_deref());
    post.author_avatar_shape = clean_opt_str(post.author_avatar_shape.as_deref());
    post.author_avatar_color = clean_opt_str(post.author_avatar_color.as_deref());
    post.author_avatar_url = sanitize_author_avatar_url(post.author_avatar_url.as_deref());
    if post.author_bot_id.is_none() {
        if let Some(author) = fallback_author {
            apply_author_identity_to_post(&mut post, author);
        }
    }
    if post.author_name.trim().is_empty() {
        post.author_name = "Fabushi".to_string();
    }
    let zh = contains_cjk(&post.title) || contains_cjk(&post.body);
    post.source_links = sanitize_manual_links(post.source_links);
    post.preview_cards = sanitize_manual_preview_cards(post.preview_cards);
    post.trigger_kind = trigger;
    if top_rank.is_some() {
        post.manual_rank = top_rank;
    }
    post.is_read = false;
    post.is_liked = false;
    post.is_bookmarked = false;
    post.is_reposted = false;
    post.like_count = 0;
    post.reply_count = 0;
    post.repost_count = 0;
    post.dismissed = false;
    post.created_at_ms = now_ms;
    post.updated_at_ms = now_ms;
    post.deleted_at_ms = None;
    normalize_and_enrich_post(&mut post, zh, None, now_ms);
    Ok(post)
}
