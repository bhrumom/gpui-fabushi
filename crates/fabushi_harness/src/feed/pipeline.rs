//! End-to-end editorial feed generation pipeline orchestrating context gathering,
//! local LLM synthesis, fail-closed server fallback, single-shot JSON repair, and SSRF grounding.

use std::sync::Arc;

use chrono::Utc;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::feed::author::{
    apply_author_identity_to_post, clean_opt_str, normalize_author_handle,
    sanitize_author_avatar_url,
};
use crate::feed::generator::{
    FeedGenerationDriver, build_generation_prompts, build_repair_user_prompt,
    collect_grounded_url_sets, materialize_grounded_post, sanitize_manual_links,
    sanitize_manual_preview_cards,
};
use crate::feed::parser::{GeneratedPostDraft, parse_llm_post_payload};
use crate::feed::types::{
    FeedAuthorIdentity, FeedBrief, FeedContextGatherRequest, FeedDriverError, FeedEvent,
    FeedGenerationStage, FeedPost, FeedTasteProfile, FeedTriggerKind,
};
use crate::memory::FabushiMemoryService;

pub(crate) enum PipelineResult {
    Post(FeedPost),
    Skipped(String),
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_generation_pipeline(
    driver: &Arc<dyn FeedGenerationDriver>,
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
            .take(12)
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
        match driver.fallback_generate_post(&gather_req, now_ms).await? {
            Some(post) => {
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
            None => {}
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

    let (allowed_urls, allowed_images) =
        collect_grounded_url_sets(&external, &brief.brief_text, topic_instruction);
    let (system_prompt, user_prompt) = build_generation_prompts(
        brief,
        taste,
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

    let must_generate = matches!(
        trigger,
        FeedTriggerKind::OnDemand | FeedTriggerKind::BriefChanged
    ) || recent_posts.is_empty();

    let draft = decode_or_repair_draft(
        driver,
        &system_prompt,
        &user_prompt,
        &raw_output,
        must_generate,
    )
    .await?;

    if let Some(skip) = draft
        .skip_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if draft.title.trim().is_empty() || draft.body.trim().is_empty() || !must_generate {
            return Ok(PipelineResult::Skipped(skip.to_string()));
        }
    }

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
        finish_ms,
    )?;
    Ok(PipelineResult::Post(post))
}

async fn decode_or_repair_draft(
    driver: &Arc<dyn FeedGenerationDriver>,
    system_prompt: &str,
    user_prompt: &str,
    raw_output: &str,
    must_generate: bool,
) -> Result<GeneratedPostDraft, FeedDriverError> {
    let first_issue = match parse_llm_post_payload(raw_output) {
        Ok(draft) => {
            let has_skip = draft
                .skip_reason
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            let has_content = !draft.title.trim().is_empty() && !draft.body.trim().is_empty();
            if has_content && (!has_skip || must_generate) {
                return Ok(draft);
            }
            if has_skip && !must_generate {
                return Ok(draft);
            }
            if has_skip {
                "returned skip_reason for an explicit user generation request".to_string()
            } else {
                "missing non-empty title or body".to_string()
            }
        }
        Err(err) => {
            if !must_generate {
                return Err(err);
            }
            err.to_string()
        }
    };

    let repair_prompt = build_repair_user_prompt(user_prompt, &first_issue);
    let repaired_raw = driver.synthesize_post(system_prompt, &repair_prompt).await?;
    parse_llm_post_payload(&repaired_raw)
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
    if post.icon.trim().is_empty() {
        post.icon = "✨".to_string();
    }
    if post.category.trim().is_empty() {
        post.category = "insight".to_string();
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
    if post.action_label.trim().is_empty() {
        post.action_label = post.action_kind.default_label().to_string();
    }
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
    post.created_at_ms = now_ms;
    post.updated_at_ms = now_ms;
    post.deleted_at_ms = None;
    Ok(post)
}
