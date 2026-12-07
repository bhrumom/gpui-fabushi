//! Smart two-bucket ranking for Fabushi Proactive Intelligence Feed posts.
//!
//! - Excludes soft-deleted AND user-dismissed posts.
//! - Recent bucket (`age <= 72h`): ranked by usefulness score combining unread status,
//!   severity (`Urgent`/`High`), signal kind (`Deadline`/`ActionRequired`/`WorkflowAlert`/
//!   `ConnectorHealth`/`PolicyChange`), actionable CTA, approaching deadline urgency,
//!   structured attachment richness, expired deadline sink, and recency tiebreaker — while
//!   honoring explicit `manual_rank` placement from reorder or brief-triggered top stacking.
//! - Archive bucket (`age > 72h`): strictly reverse-chronological (`created_at_ms DESC`).

use std::cmp::Ordering;

use crate::feed::cards::{FeedSeverity, FeedSignalKind};
use crate::feed::types::{FeedActionKind, FeedPost, FeedRankedItem, RECENT_WINDOW_MS};

const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * HOUR_MS;

/// Score boosts & penalties for recent (`<= 72h`) posts.
pub const UNREAD_BOOST: f64 = 40.0;
pub const ACTIONABLE_BOOST: f64 = 28.0;
pub const SEVERITY_URGENT_BOOST: f64 = 45.0;
pub const SEVERITY_HIGH_BOOST: f64 = 26.0;
pub const SEVERITY_NORMAL_BOOST: f64 = 6.0;
pub const SIGNAL_DEADLINE_ACTION_BOOST: f64 = 18.0;
pub const SIGNAL_ALERT_HEALTH_BOOST: f64 = 15.0;
pub const SIGNAL_POLICY_BOOST: f64 = 12.0;
pub const SIGNAL_THREAD_BOOST: f64 = 8.0;
pub const ATTACHMENT_CARD_BOOST: f64 = 8.0;
pub const DEADLINE_24H_BOOST: f64 = 50.0;
pub const DEADLINE_72H_BOOST: f64 = 30.0;
pub const DEADLINE_7D_BOOST: f64 = 14.0;
pub const DEADLINE_EXPIRED_PENALTY: f64 = -65.0;
pub const RECENCY_MAX_TIEBREAKER: f64 = 15.0;

/// Computes the usefulness score for a single post at `now_ms`.
pub fn compute_usefulness_score(post: &FeedPost, now_ms: i64) -> f64 {
    let mut score = 0.0;

    if !post.is_read {
        score += UNREAD_BOOST;
    }

    score += match post.severity {
        FeedSeverity::Urgent => SEVERITY_URGENT_BOOST,
        FeedSeverity::High => SEVERITY_HIGH_BOOST,
        FeedSeverity::Normal => SEVERITY_NORMAL_BOOST,
        FeedSeverity::Info => 0.0,
    };

    score += match post.signal_kind {
        FeedSignalKind::Deadline | FeedSignalKind::ActionRequired => SIGNAL_DEADLINE_ACTION_BOOST,
        FeedSignalKind::WorkflowAlert | FeedSignalKind::ConnectorHealth => {
            SIGNAL_ALERT_HEALTH_BOOST
        }
        FeedSignalKind::PolicyChange => SIGNAL_POLICY_BOOST,
        FeedSignalKind::ThreadFollowup => SIGNAL_THREAD_BOOST,
        FeedSignalKind::DigestBriefing => 0.0,
    };

    let is_actionable = post.action_kind == FeedActionKind::StartNow
        || post
            .action_prompt
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
    if is_actionable {
        score += ACTIONABLE_BOOST;
    }

    if !post.attachment_cards.is_empty() {
        score += ATTACHMENT_CARD_BOOST;
    }

    if let Some(deadline_ms) = post.deadline_at_ms {
        let remaining = deadline_ms.saturating_sub(now_ms);
        if remaining <= 0 {
            score += DEADLINE_EXPIRED_PENALTY;
        } else if remaining <= DAY_MS {
            score += DEADLINE_24H_BOOST;
        } else if remaining <= 3 * DAY_MS {
            score += DEADLINE_72H_BOOST;
        } else if remaining <= 7 * DAY_MS {
            score += DEADLINE_7D_BOOST;
        }
    }

    let age_ms = now_ms.saturating_sub(post.created_at_ms).clamp(0, RECENT_WINDOW_MS);
    let freshness = 1.0 - (age_ms as f64 / RECENT_WINDOW_MS as f64);
    score += RECENCY_MAX_TIEBREAKER * freshness;
    score
}

/// Returns `true` when `post` falls inside the recent 72-hour usefulness-ranked bucket.
pub fn is_in_recent_bucket(post: &FeedPost, now_ms: i64) -> bool {
    now_ms.saturating_sub(post.created_at_ms) <= RECENT_WINDOW_MS
}

/// Ranks visible active feed posts into the recent (`<= 72h`) usefulness bucket followed by
/// the older (`> 72h`) strictly reverse-chronological archive bucket.
pub fn rank_posts(posts: Vec<FeedPost>, now_ms: i64) -> Vec<FeedRankedItem> {
    let mut recent = Vec::new();
    let mut older = Vec::new();

    for post in posts {
        if post.deleted_at_ms.is_some() || post.dismissed {
            continue;
        }
        let score = compute_usefulness_score(&post, now_ms);
        if is_in_recent_bucket(&post, now_ms) {
            recent.push(FeedRankedItem {
                post,
                usefulness_score: score,
                is_recent_bucket: true,
            });
        } else {
            older.push(FeedRankedItem {
                post,
                usefulness_score: score,
                is_recent_bucket: false,
            });
        }
    }

    recent.sort_by(compare_recent_items);
    older.sort_by(compare_older_items);

    recent.extend(older);
    recent
}

fn compare_recent_items(a: &FeedRankedItem, b: &FeedRankedItem) -> Ordering {
    match (a.post.manual_rank, b.post.manual_rank) {
        (Some(ra), Some(rb)) => ra
            .cmp(&rb)
            .then_with(|| b.usefulness_score.total_cmp(&a.usefulness_score))
            .then_with(|| b.post.created_at_ms.cmp(&a.post.created_at_ms))
            .then_with(|| a.post.id.cmp(&b.post.id)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b
            .usefulness_score
            .total_cmp(&a.usefulness_score)
            .then_with(|| b.post.created_at_ms.cmp(&a.post.created_at_ms))
            .then_with(|| a.post.id.cmp(&b.post.id)),
    }
}

fn compare_older_items(a: &FeedRankedItem, b: &FeedRankedItem) -> Ordering {
    b.post
        .created_at_ms
        .cmp(&a.post.created_at_ms)
        .then_with(|| a.post.id.cmp(&b.post.id))
}
