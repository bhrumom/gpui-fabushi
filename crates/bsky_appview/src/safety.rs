//! All 5 Bluesky AppView safety gates (`BSKY-F13`):
//! 1. `rkey`-bound Threadgate (`allow` rules + `hiddenReplies`)
//! 2. `rkey`-bound Postgate (`#disableRule` + `detachedEmbeddingUris`)
//! 3. Bi-directional direct Blocks & subscribed `#modlist` ListBlocks
//! 4. Unilateral per-viewer Actor Mutes (`onlyReposts`/`onlyQuoteposts`), List Mutes & Thread Mutes
//! 5. RFC-9651 `atproto-accept-labelers` & `;redact` takedown/suspend enforcement

use std::collections::{HashMap, HashSet};

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::feed::{
    PostgateEmbeddingRule, PostgateRecord, ThreadgateAllowRule, ThreadgateRecord,
};
use atproto_core::lexicon::com_atproto::label::Label;
use atproto_core::syntax::{AtUri, Datetime, Did};

use crate::error::AppViewResult;
use crate::labelers::{AcceptedLabeler, is_no_self_label, is_redacting_label_val};
use crate::store::{AppViewStore, PostRow, PostgateRow, ThreadgateRow};

/// Resolved bi-directional block relationship between `viewer` and `target`.
#[derive(Clone, Debug, Default)]
pub struct BlockStatus {
    pub blocking: Option<AtUri>,
    pub blocked_by: bool,
    pub blocking_by_list_uri: Option<String>,
    pub blocked_by_list_uri: Option<String>,
}

impl BlockStatus {
    /// Returns `true` if either party directly blocks or modlist-blocks the other.
    pub fn is_blocked(&self) -> bool {
        self.blocking.is_some()
            || self.blocked_by
            || self.blocking_by_list_uri.is_some()
            || self.blocked_by_list_uri.is_some()
    }
}

/// Resolved unilateral mute state from `viewer` toward `target`.
#[derive(Clone, Debug, Default)]
pub struct MuteStatus {
    pub full_mute: bool,
    pub only_reposts: bool,
    pub only_quoteposts: bool,
    pub muted_by_list_uri: Option<String>,
}

impl MuteStatus {
    /// Returns `true` if any actor-level or list-level mute is active on `target`.
    pub fn is_muted_any(&self) -> bool {
        self.full_mute || self.muted_by_list_uri.is_some()
    }
}

/// Resolves direct `app.bsky.graph.block` and `#modlist` `app.bsky.graph.listblock` bi-directionally.
pub fn resolve_block_status(
    store: &AppViewStore,
    viewer_did: &Did,
    target_did: &str,
) -> AppViewResult<BlockStatus> {
    if viewer_did.as_str() == target_did {
        return Ok(BlockStatus::default());
    }
    let mut status = BlockStatus::default();
    if let Some(uri_str) = store.find_direct_block_uri(viewer_did.as_str(), target_did)?
        && let Ok(uri) = AtUri::parse(&uri_str)
    {
        status.blocking = Some(uri);
    }
    if store.find_direct_block_uri(target_did, viewer_did.as_str())?.is_some() {
        status.blocked_by = true;
    }
    if let Some((lb_uri_str, list_uri)) = store.find_modlist_block(viewer_did.as_str(), target_did)? {
        status.blocking_by_list_uri = Some(list_uri);
        if status.blocking.is_none()
            && let Ok(uri) = AtUri::parse(&lb_uri_str)
        {
            status.blocking = Some(uri);
        }
    }
    if let Some((_lb_uri, list_uri)) = store.find_modlist_block(target_did, viewer_did.as_str())? {
        status.blocked_by = true;
        status.blocked_by_list_uri = Some(list_uri);
    }
    Ok(status)
}

/// Resolves unilateral actor mute and muted-list membership for `viewer` toward `target`.
pub fn resolve_mute_status(
    store: &AppViewStore,
    viewer_did: &Did,
    target_did: &Did,
) -> AppViewResult<MuteStatus> {
    if viewer_did == target_did {
        return Ok(MuteStatus::default());
    }
    let mut status = MuteStatus::default();
    if let Some(m) = store.get_actor_mute(viewer_did, target_did)? {
        if !m.only_reposts && !m.only_quoteposts {
            status.full_mute = true;
        } else {
            status.only_reposts = m.only_reposts;
            status.only_quoteposts = m.only_quoteposts;
        }
    }
    if let Some(list_uri) = store.find_muted_list_for_actor(viewer_did, target_did)? {
        status.muted_by_list_uri = Some(list_uri);
    }
    Ok(status)
}

/// Evaluates whether `replier_did` is permitted to reply under an `rkey`-bound Threadgate.
///
/// - The root post's author is ALWAYS permitted.
/// - `allow: None` permits all replies (only `hiddenReplies` applies).
/// - `allow: Some([])` disables replies for everyone except the root author.
/// - `allow: Some(rules)` evaluates OR across `#mentionRule`, `#followerRule`, `#followingRule`, `#listRule`.
pub fn can_reply_under_threadgate(
    store: &AppViewStore,
    threadgate: &ThreadgateRow,
    root_post: &PostRow,
    replier_did: &str,
) -> AppViewResult<bool> {
    if replier_did == root_post.author_did {
        return Ok(true);
    }
    // Defensive double-check of rkey-binding invariant.
    let expected_uri = format!(
        "at://{}/app.bsky.feed.post/{}",
        threadgate.author_did, threadgate.rkey
    );
    if expected_uri != root_post.uri {
        return Ok(true);
    }

    let Ok(rec) = serde_json::from_str::<ThreadgateRecord>(&threadgate.record_json) else {
        return Ok(true);
    };
    let Some(rules) = rec.allow else {
        return Ok(true);
    };
    if rules.is_empty() {
        return Ok(false);
    }

    let mentions: Vec<String> = root_post
        .mentions_json
        .as_deref()
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or_default();

    for rule in &rules {
        match rule {
            ThreadgateAllowRule::MentionRule {} => {
                if mentions.iter().any(|m| m == replier_did) {
                    return Ok(true);
                }
            }
            ThreadgateAllowRule::FollowerRule {} => {
                if store
                    .find_follow_uri(replier_did, &root_post.author_did)?
                    .is_some()
                {
                    return Ok(true);
                }
            }
            ThreadgateAllowRule::FollowingRule {} => {
                if store
                    .find_follow_uri(&root_post.author_did, replier_did)?
                    .is_some()
                {
                    return Ok(true);
                }
            }
            ThreadgateAllowRule::ListRule { list } => {
                if store.is_member_of_list(list.as_str(), replier_did)? {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Returns `true` if `reply_uri` is listed in `threadgate.hiddenReplies`.
pub fn is_reply_hidden_by_threadgate(threadgate: &ThreadgateRow, reply_uri: &str) -> bool {
    let Ok(rec) = serde_json::from_str::<ThreadgateRecord>(&threadgate.record_json) else {
        return false;
    };
    rec.hidden_replies
        .as_ref()
        .is_some_and(|hidden| hidden.iter().any(|u| u.as_str() == reply_uri))
}

/// Returns `true` if the `rkey`-bound Postgate disables quoting/embedding for `viewer_did`.
pub fn is_embedding_disabled_by_postgate(
    postgate: &PostgateRow,
    post_author_did: &str,
    viewer_did: Option<&Did>,
) -> bool {
    if let Some(v) = viewer_did
        && v.as_str() == post_author_did
    {
        return false;
    }
    let Ok(rec) = serde_json::from_str::<PostgateRecord>(&postgate.record_json) else {
        return false;
    };
    rec.embedding_rules.as_ref().is_some_and(|rules| {
        rules
            .iter()
            .any(|r| matches!(r, PostgateEmbeddingRule::DisableRule {}))
    })
}

/// Returns `true` if `quoting_post_uri` has been detached by the quoted post's Postgate.
pub fn is_quote_detached_by_postgate(postgate: &PostgateRow, quoting_post_uri: &str) -> bool {
    let Ok(rec) = serde_json::from_str::<PostgateRecord>(&postgate.record_json) else {
        return false;
    };
    rec.detached_embedding_uris
        .as_ref()
        .is_some_and(|uris| uris.iter().any(|u| u.as_str() == quoting_post_uri))
}

/// Pre-hydrated label lookup context for a single AppView request.
#[derive(Clone, Debug, Default)]
pub struct LabelContext {
    pub accepted_labelers: Vec<AcceptedLabeler>,
    third_party_by_uri: HashMap<String, Vec<Label>>,
    redacted_uris: HashSet<String>,
}

impl LabelContext {
    /// Builds a `LabelContext` from accepted labelers and all active labels fetched from them.
    pub fn from_active_labels(
        accepted_labelers: Vec<AcceptedLabeler>,
        active_labels: Vec<Label>,
    ) -> Self {
        let redact_dids: HashSet<Did> = accepted_labelers
            .iter()
            .filter(|l| l.redact)
            .map(|l| l.did.clone())
            .collect();
        let accepted_dids: HashSet<Did> = accepted_labelers.iter().map(|l| l.did.clone()).collect();

        let mut third_party_by_uri: HashMap<String, Vec<Label>> = HashMap::new();
        let mut redacted_uris: HashSet<String> = HashSet::new();

        for label in active_labels {
            if !accepted_dids.contains(&label.src) {
                continue;
            }
            if label.neg.unwrap_or(false) {
                continue;
            }
            if redact_dids.contains(&label.src) && is_redacting_label_val(&label.val) {
                redacted_uris.insert(label.uri.clone());
            }
            third_party_by_uri
                .entry(label.uri.clone())
                .or_default()
                .push(label);
        }

        Self {
            accepted_labelers,
            third_party_by_uri,
            redacted_uris,
        }
    }

    /// Returns `true` if `subject_uri` (post AT-URI or actor DID) is redacted by a `;redact` labeler.
    pub fn is_redacted(&self, subject_uri: &str) -> bool {
        self.redacted_uris.contains(subject_uri)
    }

    /// Combines sanitized self-labels with active third-party labels from accepted labelers.
    pub fn labels_for_subject(
        &self,
        subject_uri: &str,
        self_labels_json: Option<&str>,
        src_did: &Did,
        cid: Option<CidV1>,
        cts: Datetime,
    ) -> Vec<Label> {
        let mut out: Vec<Label> = Vec::new();
        if let Some(raw_json) = self_labels_json
            && let Ok(vals) = serde_json::from_str::<Vec<String>>(raw_json)
        {
            for val in vals {
                if !val.is_empty() && val.len() <= 128 && !is_no_self_label(&val) {
                    out.push(Label {
                        ver: Some(1),
                        src: src_did.clone(),
                        uri: subject_uri.to_owned(),
                        cid: cid.clone(),
                        val,
                        neg: None,
                        cts: cts.clone(),
                        exp: None,
                        sig: None,
                    });
                }
            }
        }
        if let Some(ext) = self.third_party_by_uri.get(subject_uri) {
            out.extend(ext.iter().cloned());
        }
        out
    }
}
