//! Personalized Moments / Feed Ranker with prefix-consistent greedy MMR diversity reranking
//! and localized recommendation explanations.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::feed::moments_quality::evaluate_autonomous_moment_quality;
use crate::feed::moments_types::{FeedAuthorKind, FeedPostOrigin};
use crate::feed::reco_embed::{
    RECO_EMBED_DIM, cosine_128, embed_text_128, exp_decay_factor, extract_interest_topics,
};
use crate::feed::reco_engine::{
    compute_interest_alignment, compute_negative_repulsion, evaluate_autonomous_baseline_hygiene,
};
use crate::feed::reco_plumbing::assess_internal_plumbing;
use crate::feed::reco_profile::UserInterestProfile;
use crate::feed::types::FeedPost;

const RANK_HALF_LIFE_MS: i64 = 24 * 60 * 60 * 1_000;

/// Ordering mode for [`rank_moments_for_user`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MomentRankMode {
    #[default]
    Recommended,
    Latest,
}

impl MomentRankMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recommended => "recommended",
            Self::Latest => "latest",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "latest" | "chronological" | "new" => Self::Latest,
            _ => Self::Recommended,
        }
    }
}

/// Localized, explainable recommendation badge for a ranked Moment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecommendationReason {
    pub code: String,
    pub label_zh: String,
    pub label_en: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_topic: Option<String>,
}

/// Personalized ranked Moment item emitted by [`rank_moments_for_user`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedMoment {
    pub post: FeedPost,
    pub score: f32,
    pub interest_score: f32,
    pub quality_score: f32,
    pub freshness_score: f32,
    pub reason: RecommendationReason,
}

/// Ranks Moments for the user in either personalized `Recommended` mode (multi-objective
/// scoring + greedy MMR diversity reranking) or reverse-chronological `Latest` mode.
pub fn rank_moments_for_user(
    posts: &[FeedPost],
    profile: &UserInterestProfile,
    mode: MomentRankMode,
    now_ms: i64,
) -> Vec<RankedMoment> {
    rank_moments_for_user_with_impressions(posts, profile, mode, None, now_ms)
}

/// Variant of [`rank_moments_for_user`] accepting per-post impression counts for fatigue damping.
pub fn rank_moments_for_user_with_impressions(
    posts: &[FeedPost],
    profile: &UserInterestProfile,
    mode: MomentRankMode,
    impression_counts: Option<&HashMap<String, u32>>,
    now_ms: i64,
) -> Vec<RankedMoment> {
    let mut eligible: Vec<ScoredCandidate> = Vec::with_capacity(posts.len());

    for post in posts {
        if post.deleted_at_ms.is_some() || post.dismissed {
            continue;
        }
        let author_key = post
            .author_id
            .as_deref()
            .unwrap_or(post.author_name.as_str())
            .trim();
        if profile.is_author_muted(author_key) {
            continue;
        }
        let combined = format!("{} {}", post.title, post.body);
        let topics = extract_interest_topics(&combined, &post.tags, 8);
        if post.tags.iter().any(|t| profile.is_topic_muted(t))
            || topics.iter().any(|t| profile.is_topic_muted(t))
        {
            continue;
        }

        let vec = embed_text_128(&format!("{} {} {}", post.title, post.tags.join(" "), post.body));
        let plumbing = assess_internal_plumbing(&post.title, &post.body, &post.tags, None);
        let (interest_score, matched_interests) = compute_interest_alignment(
            &vec,
            &topics,
            author_key,
            &plumbing.inferred_archetype,
            profile,
            now_ms,
        );
        let (neg_repulsion, _) =
            compute_negative_repulsion(&vec, &topics, &post.tags, author_key, profile, now_ms);

        let age_ms = now_ms.saturating_sub(post.created_at_ms).max(0);
        let freshness_score = exp_decay_factor(age_ms, RANK_HALF_LIFE_MS);

        let eng_raw = (post.like_count as f32) * 1.2
            + (post.reply_count as f32) * 1.8
            + (post.repost_count as f32) * 2.0
            + if post.is_bookmarked { 2.2 } else { 0.0 };
        let eng_norm = (eng_raw.ln_1p() / 4.5).clamp(0.0, 1.0);
        let quality_base = if post.moment_origin == FeedPostOrigin::BotAutonomous {
            let legacy_score =
                evaluate_autonomous_moment_quality(&post.title, &post.body, &post.tags).score;
            let baseline_score =
                evaluate_autonomous_baseline_hygiene(&post.title, &post.body, &post.tags)
                    .map(|(s, _)| s)
                    .unwrap_or(0);
            (legacy_score.max(baseline_score) as f32 / 100.0).clamp(0.0, 1.0)
        } else {
            0.72
        };
        let quality_score = (0.65 * quality_base + 0.35 * eng_norm).clamp(0.0, 1.0);

        let seen = impression_counts
            .and_then(|m| m.get(&post.id).copied())
            .unwrap_or(0);
        let fatigue = 1.0 / (1.0 + 0.35 * (seen as f32));

        let author_aff = profile.effective_author_score(author_key, now_ms);
        let plumbing_pen = if post.moment_origin == FeedPostOrigin::BotAutonomous {
            plumbing.score * 0.65
        } else {
            plumbing.score * 0.20
        };
        let human_self_boost =
            if post.author_kind == FeedAuthorKind::Human && age_ms <= 6 * 3_600_000 {
                0.12
            } else {
                0.0
            };

        let score = ((0.38 * interest_score
            + 0.28 * quality_score
            + 0.24 * freshness_score
            + 0.10 * ((author_aff + 1.0) * 0.5)
            + human_self_boost)
            * fatigue
            - 0.45 * neg_repulsion
            - plumbing_pen)
            .clamp(-1.0, 1.5);

        let reason = build_recommendation_reason(
            post,
            &matched_interests,
            interest_score,
            author_aff,
            plumbing.score,
        );

        eligible.push(ScoredCandidate {
            post: post.clone(),
            score,
            interest_score,
            quality_score,
            freshness_score,
            vec,
            author_key: author_key.to_string(),
            is_autonomous: post.moment_origin == FeedPostOrigin::BotAutonomous,
            reason,
        });
    }

    if mode == MomentRankMode::Latest {
        eligible.sort_by(|a, b| {
            b.post
                .created_at_ms
                .cmp(&a.post.created_at_ms)
                .then_with(|| a.post.id.cmp(&b.post.id))
        });
        return eligible.into_iter().map(ScoredCandidate::into_ranked).collect();
    }

    mmr_rerank_candidates(eligible)
}

struct ScoredCandidate {
    post: FeedPost,
    score: f32,
    interest_score: f32,
    quality_score: f32,
    freshness_score: f32,
    vec: [f32; RECO_EMBED_DIM],
    author_key: String,
    is_autonomous: bool,
    reason: RecommendationReason,
}

impl ScoredCandidate {
    fn into_ranked(self) -> RankedMoment {
        RankedMoment {
            post: self.post,
            score: self.score,
            interest_score: self.interest_score,
            quality_score: self.quality_score,
            freshness_score: self.freshness_score,
            reason: self.reason,
        }
    }
}

fn mmr_rerank_candidates(mut pool: Vec<ScoredCandidate>) -> Vec<RankedMoment> {
    if pool.len() <= 1 {
        return pool.into_iter().map(ScoredCandidate::into_ranked).collect();
    }
    pool.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.post.created_at_ms.cmp(&a.post.created_at_ms))
    });

    const LAMBDA: f32 = 0.78;
    const WINDOW: usize = 12;
    const AUTHOR_CAP: usize = 2;

    let mut selected: Vec<ScoredCandidate> = Vec::with_capacity(pool.len());
    while !pool.is_empty() {
        let win_start = selected.len().saturating_sub(WINDOW);
        let recent_win = &selected[win_start..];
        let prev_auto_author = selected
            .last()
            .filter(|s| s.is_autonomous)
            .map(|s| s.author_key.as_str());

        let mut best_idx: Option<usize> = None;
        let mut best_mmr = f32::NEG_INFINITY;

        for strict in [true, false] {
            for (idx, cand) in pool.iter().enumerate() {
                if strict {
                    let author_in_win = recent_win
                        .iter()
                        .filter(|s| s.author_key == cand.author_key)
                        .count();
                    if author_in_win >= AUTHOR_CAP {
                        continue;
                    }
                    if cand.is_autonomous && prev_auto_author == Some(cand.author_key.as_str()) {
                        continue;
                    }
                }
                let max_sim = recent_win
                    .iter()
                    .map(|s| cosine_128(&cand.vec, &s.vec).max(0.0))
                    .fold(0.0f32, f32::max);
                let mmr = LAMBDA * cand.score - (1.0 - LAMBDA) * max_sim;
                if mmr > best_mmr {
                    best_mmr = mmr;
                    best_idx = Some(idx);
                }
            }
            if best_idx.is_some() {
                break;
            }
        }

        let pick = best_idx.unwrap_or(0);
        selected.push(pool.remove(pick));
    }

    selected.into_iter().map(ScoredCandidate::into_ranked).collect()
}

fn build_recommendation_reason(
    post: &FeedPost,
    matched_interests: &[String],
    interest_score: f32,
    author_aff: f32,
    plumbing_score: f32,
) -> RecommendationReason {
    if post.author_kind == FeedAuthorKind::Human {
        return RecommendationReason {
            code: "human_authored".to_string(),
            label_zh: "你发布的动态".to_string(),
            label_en: "Your post".to_string(),
            matched_topic: None,
        };
    }
    if let Some(topic) = matched_interests.first() {
        return RecommendationReason {
            code: "topic_match".to_string(),
            label_zh: format!("与你近期关注的「{topic}」高度相关"),
            label_en: format!("Matches your interest in \"{topic}\""),
            matched_topic: Some(topic.clone()),
        };
    }
    if author_aff >= 0.25 {
        return RecommendationReason {
            code: "author_affinity".to_string(),
            label_zh: "来自你常互动的作者".to_string(),
            label_en: "From an author you engage with".to_string(),
            matched_topic: None,
        };
    }
    if interest_score < 0.20 && plumbing_score < 0.20 {
        return RecommendationReason {
            code: "explore".to_string(),
            label_zh: "为你探索的新视角".to_string(),
            label_en: "Fresh perspective to explore".to_string(),
            matched_topic: None,
        };
    }
    RecommendationReason {
        code: "high_value".to_string(),
        label_zh: "精选高价值内容".to_string(),
        label_en: "High-value highlight".to_string(),
        matched_topic: None,
    }
}
