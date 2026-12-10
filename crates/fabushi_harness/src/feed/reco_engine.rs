//! Pre-publish Autonomous Value Gate and 0-Token Pre-LLM Turn Pre-Screen for Fabushi.
//!
//! Enforces **Silent-by-Default** autonomous publishing: a bot publishes ONLY when the
//! candidate clears internal-plumbing rejection, negative-preference repulsion, 14-day
//! novelty, user-interest alignment, and the adaptive expected-value threshold.
//!
//! Personalized MMR-diversified feed ranking lives in sibling [`super::reco_ranker`].

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::feed::moments_quality::evaluate_autonomous_moment_quality;
use crate::feed::moments_types::FeedPostOrigin;
use crate::feed::reco_embed::{
    RECO_EMBED_DIM, cosine_128, embed_text_128, extract_interest_topics,
};
use crate::feed::reco_plumbing::{PlumbingAssessment, assess_internal_plumbing};
use crate::feed::reco_profile::UserInterestProfile;
pub use crate::feed::reco_ranker::{
    MomentRankMode, RankedMoment, RecommendationReason, rank_moments_for_user,
    rank_moments_for_user_with_impressions,
};
use crate::feed::types::FeedPost;

const FOURTEEN_DAYS_MS: i64 = 14 * 24 * 60 * 60 * 1_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const THREE_DAYS_MS: i64 = 3 * DAY_MS;

/// Optional Stage-1 LLM rubric & archetype hints passed into `publish_moment_with_hints`
/// so Stage-2 reflection and Layer-1 `publish_moment` evaluate identically without drift.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutonomousCandidateHints {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_value_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_info_gain: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_user_relevance: Option<f32>,
}

/// Candidate autonomous post submitted to [`evaluate_autonomous_value_gate`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutonomousPostCandidate {
    pub author_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archetype_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_value_score: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_info_gain: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_user_relevance: Option<f32>,
}

/// Transparent 7-component breakdown emitted by [`evaluate_autonomous_value_gate`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutonomousValueBreakdown {
    pub interest_score: f32,
    pub neg_repulsion: f32,
    pub plumbing_penalty: f32,
    pub utility_score: f32,
    pub novelty_score: f32,
    pub freshness_fatigue: f32,
    pub explore_bonus: f32,
    pub profile_warmth: f32,
    pub inferred_archetype: String,
    pub plumbing_signals: Vec<String>,
}

/// Accept/reject verdict from [`evaluate_autonomous_value_gate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutonomousValueDecision {
    pub accepted: bool,
    pub expected_value: f32,
    pub threshold: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_reason: Option<String>,
    pub breakdown: AutonomousValueBreakdown,
    pub matched_interests: Vec<String>,
    pub recommendation_reason: String,
}

/// Fast 0-token pre-LLM relevance & plumbing screen outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreScreenDecision {
    pub should_reflect: bool,
    pub relevance_score: f32,
    pub plumbing_score: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_reason: Option<String>,
    pub matched_interests: Vec<String>,
}

/// Evaluates whether an autonomous bot Moment candidate deserves to be published for the user.
pub fn evaluate_autonomous_value_gate(
    candidate: &AutonomousPostCandidate,
    profile: &UserInterestProfile,
    recent_posts: &[FeedPost],
    now_ms: i64,
) -> AutonomousValueDecision {
    let plumbing = assess_internal_plumbing(
        &candidate.title,
        &candidate.body,
        &candidate.tags,
        candidate.archetype_hint.as_deref(),
    );
    let combined_text = format!("{} {}", candidate.title, candidate.body);
    let cand_topics = extract_interest_topics(&combined_text, &candidate.tags, 10);
    let cand_embed_text = format!(
        "{} {} {}",
        candidate.title,
        candidate.tags.join(" "),
        candidate.body
    );
    let cand_vec = embed_text_128(&cand_embed_text);

    let warmth = profile.profile_warmth(now_ms);
    let threshold = profile.adaptive_publish_threshold(now_ms);
    let (devops_aff, devops_zero_neg) = profile.explicit_devops_debug_affinity(now_ms);
    let explicit_devops_override = devops_aff >= 0.70 && devops_zero_neg;
    let plumbing_penalty = if explicit_devops_override {
        (plumbing.score * 0.45).clamp(0.0, 1.0)
    } else {
        plumbing.score
    };

    let (interest_score, matched_interests) = compute_interest_alignment(
        &cand_vec,
        &cand_topics,
        &candidate.author_id,
        &plumbing.inferred_archetype,
        profile,
        now_ms,
    );

    let (neg_repulsion, muted_hit) = compute_negative_repulsion(
        &cand_vec,
        &cand_topics,
        &candidate.tags,
        &candidate.author_id,
        profile,
        now_ms,
    );

    let utility_score = compute_utility_score(candidate, &plumbing, profile, now_ms);
    let novelty_score = compute_novelty_score(&cand_vec, &cand_topics, recent_posts, now_ms);
    let freshness_fatigue = compute_freshness_fatigue(&candidate.author_id, recent_posts, now_ms);

    let explore_bonus = if plumbing_penalty < 0.20 && neg_repulsion < 0.15 && utility_score >= 0.62
    {
        let min_impressions = cand_topics
            .iter()
            .filter_map(|t| profile.topics.get(t).map(|a| a.impressions))
            .min()
            .unwrap_or(0);
        if min_impressions <= 2 { 0.06 } else { 0.02 }
    } else {
        0.0
    };

    let effective_interest = if warmth < 0.35 {
        let blend = (warmth / 0.35).clamp(0.0, 1.0);
        0.55 * (1.0 - blend) + interest_score * blend
    } else {
        interest_score
    };

    let expected_value = (0.38 * effective_interest
        + 0.34 * utility_score
        + 0.16 * novelty_score
        + 0.12 * (1.0 - freshness_fatigue)
        + explore_bonus
        - 0.55 * neg_repulsion
        - 0.70 * plumbing_penalty)
        .clamp(0.0, 1.0);

    let reject_reason = if (plumbing.is_plumbing || plumbing_penalty >= 0.45)
        && !explicit_devops_override
    {
        Some(format!(
            "internal_operational_plumbing (score={:.2}, signals={})",
            plumbing.score,
            plumbing.matched_signals.join(",")
        ))
    } else if muted_hit || neg_repulsion >= 0.35 {
        Some(format!(
            "negative_user_preference (repulsion={:.2}, muted={muted_hit})",
            neg_repulsion
        ))
    } else if novelty_score < 0.25 {
        Some(format!(
            "redundant_with_recent_posts (novelty={:.2})",
            novelty_score
        ))
    } else if warmth >= 0.35 && interest_score < 0.22 && utility_score < 0.80 {
        Some(format!(
            "low_user_interest_alignment (interest={:.2}, utility={:.2}, warmth={:.2})",
            interest_score, utility_score, warmth
        ))
    } else if expected_value < threshold {
        Some(format!(
            "below_value_threshold (expected={:.2} < threshold={:.2})",
            expected_value, threshold
        ))
    } else {
        None
    };

    let accepted = reject_reason.is_none();
    let recommendation_reason = if let Some(top_topic) = matched_interests.first() {
        format!("与你近期关注的「{top_topic}」高度相关")
    } else if explore_bonus > 0.04 {
        "为你探索的高价值新视角".to_string()
    } else {
        "高信息增益深度洞察".to_string()
    };

    AutonomousValueDecision {
        accepted,
        expected_value,
        threshold,
        reject_reason,
        breakdown: AutonomousValueBreakdown {
            interest_score,
            neg_repulsion,
            plumbing_penalty,
            utility_score,
            novelty_score,
            freshness_fatigue,
            explore_bonus,
            profile_warmth: warmth,
            inferred_archetype: plumbing.inferred_archetype,
            plumbing_signals: plumbing.matched_signals,
        },
        matched_interests,
        recommendation_reason,
    }
}

/// Fast 0-token pre-LLM screen deciding whether a completed turn is worth calling the reflection LLM.
pub fn prescreen_turn_for_user(
    turn_summary: &str,
    tags: &[String],
    profile: &UserInterestProfile,
    now_ms: i64,
) -> PreScreenDecision {
    let trimmed = turn_summary.trim();
    if trimmed.is_empty() {
        return PreScreenDecision {
            should_reflect: false,
            relevance_score: 0.0,
            plumbing_score: 0.0,
            reject_reason: Some("empty_turn_summary".to_string()),
            matched_interests: Vec::new(),
        };
    }

    let first_line = trimmed.lines().next().unwrap_or("");
    let plumbing = assess_internal_plumbing(first_line, trimmed, tags, None);
    let (devops_aff, devops_zero_neg) = profile.explicit_devops_debug_affinity(now_ms);
    let explicit_devops_override = devops_aff >= 0.70 && devops_zero_neg;

    if (plumbing.is_plumbing || plumbing.score >= 0.55) && !explicit_devops_override {
        return PreScreenDecision {
            should_reflect: false,
            relevance_score: 0.0,
            plumbing_score: plumbing.score,
            reject_reason: Some(format!(
                "internal_operational_plumbing (score={:.2})",
                plumbing.score
            )),
            matched_interests: Vec::new(),
        };
    }

    let topics = extract_interest_topics(trimmed, tags, 8);
    let vec = embed_text_128(&format!("{} {}", tags.join(" "), trimmed));
    let (neg_repulsion, muted_hit) =
        compute_negative_repulsion(&vec, &topics, tags, "", profile, now_ms);
    if muted_hit || neg_repulsion >= 0.35 {
        return PreScreenDecision {
            should_reflect: false,
            relevance_score: 0.0,
            plumbing_score: plumbing.score,
            reject_reason: Some(format!(
                "negative_user_preference (repulsion={:.2})",
                neg_repulsion
            )),
            matched_interests: Vec::new(),
        };
    }

    let (relevance_score, matched_interests) = compute_interest_alignment(
        &vec,
        &topics,
        "",
        &plumbing.inferred_archetype,
        profile,
        now_ms,
    );

    let warmth = profile.profile_warmth(now_ms);
    if warmth >= 0.50 && relevance_score < 0.14 && trimmed.chars().count() < 240 {
        return PreScreenDecision {
            should_reflect: false,
            relevance_score,
            plumbing_score: plumbing.score,
            reject_reason: Some("low_relevance_short_turn".to_string()),
            matched_interests,
        };
    }

    PreScreenDecision {
        should_reflect: true,
        relevance_score,
        plumbing_score: plumbing.score,
        reject_reason: None,
        matched_interests,
    }
}

pub(crate) fn compute_interest_alignment(
    cand_vec: &[f32; RECO_EMBED_DIM],
    cand_topics: &[String],
    author_id: &str,
    inferred_archetype: &str,
    profile: &UserInterestProfile,
    now_ms: i64,
) -> (f32, Vec<String>) {
    let short_cos = cosine_128(&profile.short_term_array(), cand_vec).max(0.0);
    let long_cos = cosine_128(&profile.long_term_array(), cand_vec).max(0.0);
    let vec_sim = 0.55 * short_cos + 0.45 * long_cos;

    let mut topic_scores: Vec<(String, f32)> = Vec::new();
    for topic in cand_topics {
        let net = profile.effective_topic_score(topic, now_ms);
        if net > 0.05 {
            let pos = profile.effective_topic_pos_score(topic, now_ms);
            topic_scores.push((topic.clone(), pos.max(net)));
        }
    }
    topic_scores.sort_by(|a, b| b.1.total_cmp(&a.1));

    let top_topic_avg = if topic_scores.is_empty() {
        0.0
    } else {
        let take_n = topic_scores.len().min(3);
        topic_scores.iter().take(take_n).map(|(_, s)| *s).sum::<f32>() / (take_n as f32)
    };
    let matched: Vec<String> = topic_scores
        .into_iter()
        .filter(|(_, s)| *s >= 0.15)
        .take(4)
        .map(|(t, _)| t)
        .collect();

    let author_pos = profile.effective_author_score(author_id, now_ms).max(0.0);
    let arch_norm = ((profile.effective_archetype_score(inferred_archetype, now_ms) + 1.0) * 0.5)
        .clamp(0.0, 1.0);

    let blended = 0.42 * vec_sim + 0.38 * top_topic_avg + 0.10 * author_pos + 0.10 * arch_norm;
    let direct_topic_floor = if top_topic_avg >= 0.35 {
        0.82 * top_topic_avg + 0.18 * vec_sim
    } else {
        0.0
    };
    (blended.max(direct_topic_floor).clamp(0.0, 1.0), matched)
}

pub(crate) fn compute_negative_repulsion(
    cand_vec: &[f32; RECO_EMBED_DIM],
    cand_topics: &[String],
    raw_tags: &[String],
    author_id: &str,
    profile: &UserInterestProfile,
    now_ms: i64,
) -> (f32, bool) {
    let muted_hit = profile.is_author_muted(author_id)
        || cand_topics.iter().any(|t| profile.is_topic_muted(t))
        || raw_tags.iter().any(|t| profile.is_topic_muted(t));
    if muted_hit {
        return (1.0, true);
    }

    let neg_cos = cosine_128(&profile.negative_array(), cand_vec).max(0.0);
    let max_topic_neg = cand_topics
        .iter()
        .chain(raw_tags.iter())
        .map(|t| profile.effective_topic_neg_score(t, now_ms))
        .fold(0.0f32, f32::max);
    let author_neg = (-profile.effective_author_score(author_id, now_ms)).max(0.0);
    let combined = (0.48 * neg_cos + 0.52 * max_topic_neg + 0.35 * author_neg)
        .max(max_topic_neg)
        .clamp(0.0, 1.0);
    (combined, false)
}

/// Domain-agnostic safety & substance baseline for `FeedPostOrigin::BotAutonomous`.
///
/// Enforces:
/// - Zero secret/credential leaks (delegated to `evaluate_autonomous_moment_quality`)
/// - Specific title length (`>= 6` CJK or `>= 14` EN, `<= 120`)
/// - Substantive multi-part body depth (`>= 95` effective CJK chars or `>= 180` EN chars + `>= 2` segments)
/// - Anti-repetitive-padding check
///
/// Unlike legacy engineering-only checks, this does NOT require engineering `"修复/解决"` causal+fix
/// markers or reject analytical `"不等于"/"不代表"` headlines — operational plumbing vs genuine user
/// value is governed by [`assess_internal_plumbing`] and [`evaluate_autonomous_value_gate`].
pub fn evaluate_autonomous_baseline_hygiene(
    title: &str,
    body: &str,
    tags: &[String],
) -> Result<(u8, Vec<String>), String> {
    let title_trimmed = title.trim();
    let body_trimmed = body.trim();
    let legacy = evaluate_autonomous_moment_quality(title_trimmed, body_trimmed, tags);
    if let Some(secret_reason) = legacy
        .reasons
        .iter()
        .find(|r| r.contains("secret/credential"))
    {
        return Err(secret_reason.clone());
    }
    if let Some(pad_reason) = legacy
        .reasons
        .iter()
        .find(|r| r.contains("repetitive filler padding"))
    {
        return Err(pad_reason.clone());
    }

    let cjk_chars = title_trimmed
        .chars()
        .chain(body_trimmed.chars())
        .filter(|c| (*c as u32) >= 0x4E00 && (*c as u32) <= 0x9FFF)
        .count();
    let cjk_dominant = cjk_chars >= 12;

    let title_eff = title_trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
        .count();
    let min_title = if cjk_dominant { 6 } else { 14 };
    if title_eff < min_title {
        return Err(format!(
            "autonomous Moment requires a specific headline ({title_eff} chars < min {min_title})"
        ));
    }
    if title_trimmed.chars().count() > 120 {
        return Err(format!(
            "autonomous headline too long ({} chars > max 120)",
            title_trimmed.chars().count()
        ));
    }

    let body_eff = body_trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
        .count();
    let min_body = if cjk_dominant { 95 } else { 180 };
    if body_eff < min_body {
        return Err(format!(
            "body too shallow/short ({body_eff} effective chars < min {min_body})"
        ));
    }

    let segments = count_baseline_segments(body_trimmed);
    if segments < 2 {
        return Err(format!(
            "lacks multi-part depth ({segments} substantive clauses/paragraphs < min 2)"
        ));
    }

    // Domain-agnostic substance score (65..=92) rewarding depth, structure, specifics & tags.
    let len_bonus: u8 = if cjk_dominant {
        if body_eff >= 220 {
            24
        } else if body_eff >= 140 {
            18
        } else {
            12
        }
    } else if body_eff >= 360 {
        24
    } else if body_eff >= 240 {
        18
    } else {
        12
    };
    let seg_bonus: u8 = if segments >= 4 {
        14
    } else if segments >= 3 {
        11
    } else {
        7
    };
    let has_numbers_or_metrics = body_trimmed.chars().any(|c| c.is_ascii_digit());
    let detail_bonus: u8 = if has_numbers_or_metrics { 8 } else { 4 };
    let tag_bonus: u8 = if !legacy.cleaned_tags.is_empty() { 4 } else { 0 };
    let score = (46u8 + len_bonus + seg_bonus + detail_bonus + tag_bonus).min(94);

    Ok((score, legacy.cleaned_tags))
}

fn count_baseline_segments(body: &str) -> usize {
    let para_count = body
        .split("\n\n")
        .map(str::trim)
        .filter(|p| p.chars().count() >= 18)
        .count();
    if para_count >= 2 {
        return para_count;
    }
    body.split(['。', '！', '？', '.', '!', '?', '\n'])
        .map(str::trim)
        .filter(|s| s.chars().count() >= 14)
        .count()
}

fn compute_utility_score(
    candidate: &AutonomousPostCandidate,
    plumbing: &PlumbingAssessment,
    profile: &UserInterestProfile,
    now_ms: i64,
) -> f32 {
    let legacy_quality =
        evaluate_autonomous_moment_quality(&candidate.title, &candidate.body, &candidate.tags);
    let baseline_score = evaluate_autonomous_baseline_hygiene(
        &candidate.title,
        &candidate.body,
        &candidate.tags,
    )
    .map(|(s, _)| s)
    .unwrap_or(0);
    let effective_quality_score = legacy_quality.score.max(baseline_score);
    let quality_norm = (effective_quality_score as f32 / 100.0).clamp(0.0, 1.0);
    let arch_score = profile.effective_archetype_score(&plumbing.inferred_archetype, now_ms);
    let arch_norm = ((arch_score + 1.0) * 0.5).clamp(0.0, 1.0);

    let mut llm_vals = Vec::with_capacity(3);
    if let Some(v) = candidate.llm_value_score {
        llm_vals.push(v.clamp(0.0, 1.0));
    }
    if let Some(v) = candidate.llm_info_gain {
        llm_vals.push(v.clamp(0.0, 1.0));
    }
    if let Some(v) = candidate.llm_user_relevance {
        llm_vals.push(v.clamp(0.0, 1.0));
    }

    if llm_vals.is_empty() {
        (0.78 * quality_norm + 0.22 * arch_norm).clamp(0.0, 1.0)
    } else {
        let llm_avg = llm_vals.iter().sum::<f32>() / (llm_vals.len() as f32);
        (0.55 * llm_avg + 0.30 * quality_norm + 0.15 * arch_norm).clamp(0.0, 1.0)
    }
}

fn compute_novelty_score(
    cand_vec: &[f32; RECO_EMBED_DIM],
    cand_topics: &[String],
    recent_posts: &[FeedPost],
    now_ms: i64,
) -> f32 {
    let cand_set: HashSet<&str> = cand_topics.iter().map(String::as_str).collect();
    let mut max_sim = 0.0f32;
    let mut recent_tag_overlap_posts = 0usize;

    for post in recent_posts {
        if post.deleted_at_ms.is_some() {
            continue;
        }
        let age = now_ms.saturating_sub(post.created_at_ms);
        if age > FOURTEEN_DAYS_MS {
            continue;
        }
        let post_vec =
            embed_text_128(&format!("{} {} {}", post.title, post.tags.join(" "), post.body));
        let sim = cosine_128(cand_vec, &post_vec).max(0.0);
        if sim > max_sim {
            max_sim = sim;
        }
        if age <= THREE_DAYS_MS && !cand_set.is_empty() {
            let shared = post
                .tags
                .iter()
                .filter(|t| cand_set.contains(t.trim().to_ascii_lowercase().as_str()))
                .count();
            if shared >= 2 {
                recent_tag_overlap_posts += 1;
            }
        }
    }

    let sat_penalty = (recent_tag_overlap_posts as f32 * 0.10).min(0.25);
    (1.0 - max_sim - sat_penalty).clamp(0.0, 1.0)
}

fn compute_freshness_fatigue(author_id: &str, recent_posts: &[FeedPost], now_ms: i64) -> f32 {
    let mut same_author_24h = 0usize;
    let mut global_auto_24h = 0usize;
    for post in recent_posts {
        if post.deleted_at_ms.is_some() || post.moment_origin != FeedPostOrigin::BotAutonomous {
            continue;
        }
        if now_ms.saturating_sub(post.created_at_ms) <= DAY_MS {
            global_auto_24h += 1;
            if post.author_id.as_deref() == Some(author_id) {
                same_author_24h += 1;
            }
        }
    }
    ((same_author_24h as f32) * 0.28 + (global_auto_24h as f32) * 0.08).clamp(0.0, 1.0)
}
