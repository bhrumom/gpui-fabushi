//! High-level Recommendation Engine service methods on [`FabushiFeedService`]:
//! closed-loop feedback ingestion, multi-source signal ingestion, autonomous value
//! gating + auditing, pre-LLM turn prescreening, and personalized MMR-ranked Moments.

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::feed::FabushiFeedService;
use crate::feed::moments_types::{FeedPostOrigin, MomentsListFilter};
use crate::feed::reco_engine::{
    AutonomousPostCandidate, AutonomousValueDecision, MomentRankMode, PreScreenDecision,
    RankedMoment, evaluate_autonomous_value_gate, prescreen_turn_for_user,
    rank_moments_for_user_with_impressions,
};
use crate::feed::reco_plumbing::assess_internal_plumbing;
use crate::feed::reco_profile::{
    UserContentSignal, UserContentSignalKind, UserInterestProfile, UserRecommendationBrief,
};
use crate::feed::reco_store::AutonomousPublishAuditRow;
use crate::feed::types::{FeedEngagementKind, FeedError, FeedEvent, FeedPost};

/// User feedback actions supported by [`FabushiFeedService::record_moment_feedback`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MomentFeedbackKind {
    NotInterested,
    Hide,
    ShowMore,
    Click,
    Dwell { dwell_ms: u64 },
    Impression,
    MuteTopic { topic: String },
    MuteAuthor { author_id: String },
}

/// Outcome returned by [`FabushiFeedService::record_moment_feedback`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MomentFeedbackOutcome {
    pub ok: bool,
    pub post_id: String,
    pub hidden: bool,
    pub profile_warmth: f32,
}

impl FabushiFeedService {
    /// Returns the persisted multi-horizon [`UserInterestProfile`].
    pub fn get_user_interest_profile(&self) -> Result<UserInterestProfile, FeedError> {
        self.store().get_user_interest_profile()
    }

    /// Builds a prompt-ready and UI-ready [`UserRecommendationBrief`] at the current timestamp.
    pub fn get_recommendation_brief(&self) -> Result<UserRecommendationBrief, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let profile = self.store().get_user_interest_profile()?;
        Ok(profile.build_recommendation_brief(now_ms))
    }

    /// Ingests a batch of normalized multi-source user signals into [`UserInterestProfile`].
    pub fn ingest_profile_signals(
        &self,
        signals: &[UserContentSignal],
    ) -> Result<UserInterestProfile, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        self.store().record_user_content_signals_batch(signals, now_ms)
    }

    /// Records explicit or implicit user feedback on a Moment post, updating
    /// [`UserInterestProfile`], hiding/dismissing negative items, and emitting live events.
    pub fn record_moment_feedback(
        &self,
        post_id: &str,
        feedback: MomentFeedbackKind,
        reason: Option<&str>,
    ) -> Result<MomentFeedbackOutcome, FeedError> {
        let pid = post_id.trim();
        let now_ms = Utc::now().timestamp_millis();
        let post_opt = if pid.is_empty() {
            None
        } else {
            self.store().get_post(pid)?
        };

        let mut hidden = false;
        if matches!(feedback, MomentFeedbackKind::NotInterested | MomentFeedbackKind::Hide)
            && !pid.is_empty()
        {
            if let Some(dismissed_post) = self.store().dismiss_post(pid, now_ms)? {
                hidden = true;
                let _ = self.store().record_engagement(
                    pid,
                    FeedEngagementKind::Dismiss,
                    reason,
                    now_ms,
                );
                let _ = self.update_taste_from_engagement(
                    &dismissed_post,
                    FeedEngagementKind::Dismiss,
                    reason,
                    now_ms,
                );
                let _ = self.events_tx.send(FeedEvent::PostDismissed {
                    post_id: dismissed_post.id.clone(),
                });
                self.emit_posts_changed("moment_feedback_hidden", Some(dismissed_post.id));
            }
        }

        let sig = build_signal_from_feedback(pid, post_opt.as_ref(), &feedback, now_ms);
        let updated = self.store().record_user_content_signal(&sig)?;

        if matches!(feedback, MomentFeedbackKind::ShowMore) {
            if let Some(ref post) = post_opt {
                let _ = self.store().record_engagement(
                    &post.id,
                    FeedEngagementKind::Like,
                    reason,
                    now_ms,
                );
                let _ = self.update_taste_from_engagement(
                    post,
                    FeedEngagementKind::Like,
                    reason,
                    now_ms,
                );
            }
        }

        Ok(MomentFeedbackOutcome {
            ok: true,
            post_id: pid.to_string(),
            hidden,
            profile_warmth: updated.profile_warmth(now_ms),
        })
    }

    /// Evaluates an [`AutonomousPostCandidate`] against the current [`UserInterestProfile`] and
    /// 14-day Moments history without persisting any post.
    pub fn evaluate_autonomous_candidate(
        &self,
        candidate: &AutonomousPostCandidate,
    ) -> Result<AutonomousValueDecision, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let profile = self.store().get_user_interest_profile()?;
        let recent_posts = self.store().list_recent_autonomous_moments_since(
            now_ms.saturating_sub(14 * 24 * 60 * 60 * 1_000),
            80,
        )?;
        Ok(evaluate_autonomous_value_gate(
            candidate,
            &profile,
            &recent_posts,
            now_ms,
        ))
    }

    /// Fast 0-token pre-LLM relevance & plumbing screen for a completed agent turn.
    pub fn prescreen_autonomous_turn(
        &self,
        turn_summary: &str,
        tags: &[String],
    ) -> Result<PreScreenDecision, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let profile = self.store().get_user_interest_profile()?;
        Ok(prescreen_turn_for_user(turn_summary, tags, &profile, now_ms))
    }

    /// Lists Moments ranked in either personalized `Recommended` (multi-objective + MMR diversity)
    /// or reverse-chronological `Latest` mode.
    pub fn list_moments_ranked(
        &self,
        filter: MomentsListFilter,
        mode: MomentRankMode,
    ) -> Result<Vec<RankedMoment>, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let profile = self.store().get_user_interest_profile()?;
        let fetch_limit = if mode == MomentRankMode::Recommended {
            (filter.limit.max(20) * 2).min(240)
        } else {
            filter.limit
        };
        let mut fetch_filter = filter.clone();
        fetch_filter.limit = fetch_limit;
        let posts = self.store().list_moments(&fetch_filter)?;
        let post_ids: Vec<String> = posts.iter().map(|p| p.id.clone()).collect();
        let impressions = self.store().post_impression_counts(&post_ids).ok();
        let mut ranked = rank_moments_for_user_with_impressions(
            &posts,
            &profile,
            mode,
            impressions.as_ref(),
            now_ms,
        );
        ranked.truncate(filter.limit.max(1));
        Ok(ranked)
    }

    /// Lists newest autonomous Moment accept/reject audit entries.
    pub fn list_autonomous_publish_audit(
        &self,
        limit: usize,
    ) -> Result<Vec<AutonomousPublishAuditRow>, FeedError> {
        self.store().list_autonomous_publish_audit(limit)
    }

    pub(crate) fn record_post_signal_best_effort(
        &self,
        post: &FeedPost,
        kind: UserContentSignalKind,
        extra_text: Option<&str>,
        now_ms: i64,
    ) {
        let plumbing = assess_internal_plumbing(&post.title, &post.body, &post.tags, None);
        let mut text = format!("{} {}", post.title, post.body);
        if let Some(extra) = extra_text.map(str::trim).filter(|s| !s.is_empty()) {
            text.push(' ');
            text.push_str(extra);
        }
        let sig = UserContentSignal {
            kind,
            post_id: Some(post.id.clone()),
            author_id: post.author_id.clone(),
            archetype: Some(plumbing.inferred_archetype),
            text,
            topics: post.tags.clone(),
            weight_override: None,
            is_autonomous_post: post.moment_origin == FeedPostOrigin::BotAutonomous,
            occurred_at_ms: now_ms,
        };
        let _ = self.store().record_user_content_signal(&sig);
    }

    pub(crate) fn evaluate_and_audit_autonomous_post(
        &self,
        candidate: &AutonomousPostCandidate,
        recent_posts: &[FeedPost],
        now_ms: i64,
    ) -> Result<AutonomousValueDecision, FeedError> {
        let profile = self.store().get_user_interest_profile()?;
        let decision = evaluate_autonomous_value_gate(candidate, &profile, recent_posts, now_ms);
        let audit_row = AutonomousPublishAuditRow::from_decision(
            &candidate.author_id,
            candidate.bot_id,
            &candidate.title,
            &decision,
            now_ms,
        );
        let _ = self.store().record_autonomous_publish_audit(&audit_row);
        Ok(decision)
    }

    pub(crate) fn record_autonomous_gate_reject_audit(
        &self,
        author_id: &str,
        bot_id: Option<i64>,
        title: &str,
        body: &str,
        tags: &[String],
        reject_reason: String,
        now_ms: i64,
    ) {
        let plumbing = assess_internal_plumbing(title, body, tags, None);
        let threshold = self
            .store()
            .get_user_interest_profile()
            .map(|p| p.adaptive_publish_threshold(now_ms))
            .unwrap_or(0.68);
        let decision = AutonomousValueDecision {
            accepted: false,
            expected_value: 0.0,
            threshold,
            reject_reason: Some(reject_reason),
            breakdown: crate::feed::reco_engine::AutonomousValueBreakdown {
                plumbing_penalty: plumbing.score,
                inferred_archetype: plumbing.inferred_archetype,
                plumbing_signals: plumbing.matched_signals,
                ..Default::default()
            },
            matched_interests: Vec::new(),
            recommendation_reason: String::new(),
        };
        let row = AutonomousPublishAuditRow::from_decision(author_id, bot_id, title, &decision, now_ms);
        let _ = self.store().record_autonomous_publish_audit(&row);
    }
}

fn build_signal_from_feedback(
    post_id: &str,
    post: Option<&FeedPost>,
    feedback: &MomentFeedbackKind,
    now_ms: i64,
) -> UserContentSignal {
    let base_text = post
        .map(|p| format!("{} {}", p.title, p.body))
        .unwrap_or_default();
    let base_topics = post.map(|p| p.tags.clone()).unwrap_or_default();
    let base_author = post.and_then(|p| p.author_id.clone());
    let base_archetype = post.map(|p| {
        assess_internal_plumbing(&p.title, &p.body, &p.tags, None).inferred_archetype
    });
    let is_auto = post.is_some_and(|p| p.moment_origin == FeedPostOrigin::BotAutonomous);

    match feedback {
        MomentFeedbackKind::NotInterested => UserContentSignal {
            kind: UserContentSignalKind::NotInterested,
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: base_author,
            archetype: base_archetype,
            text: base_text,
            topics: base_topics,
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
        MomentFeedbackKind::Hide => UserContentSignal {
            kind: UserContentSignalKind::Hide,
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: base_author,
            archetype: base_archetype,
            text: base_text,
            topics: base_topics,
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
        MomentFeedbackKind::ShowMore => UserContentSignal {
            kind: UserContentSignalKind::ShowMore,
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: base_author,
            archetype: base_archetype,
            text: base_text,
            topics: base_topics,
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
        MomentFeedbackKind::Click => UserContentSignal {
            kind: UserContentSignalKind::Click,
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: base_author,
            archetype: base_archetype,
            text: base_text,
            topics: base_topics,
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
        MomentFeedbackKind::Dwell { dwell_ms } => UserContentSignal {
            kind: UserContentSignalKind::Dwell {
                dwell_ms: *dwell_ms,
            },
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: base_author,
            archetype: base_archetype,
            text: base_text,
            topics: base_topics,
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
        MomentFeedbackKind::Impression => UserContentSignal {
            kind: UserContentSignalKind::Impression,
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: base_author,
            archetype: base_archetype,
            text: String::new(),
            topics: base_topics,
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
        MomentFeedbackKind::MuteTopic { topic } => UserContentSignal {
            kind: UserContentSignalKind::MuteTopic,
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: None,
            archetype: None,
            text: topic.clone(),
            topics: vec![topic.clone()],
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
        MomentFeedbackKind::MuteAuthor { author_id } => UserContentSignal {
            kind: UserContentSignalKind::MuteAuthor,
            post_id: (!post_id.is_empty()).then(|| post_id.to_string()),
            author_id: Some(author_id.trim().to_string()),
            archetype: None,
            text: String::new(),
            topics: Vec::new(),
            weight_override: None,
            is_autonomous_post: is_auto,
            occurred_at_ms: now_ms,
        },
    }
}
