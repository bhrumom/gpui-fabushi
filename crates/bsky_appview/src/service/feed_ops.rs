//! All 16 `app.bsky.feed.*` service operations on [`AppViewService`].

use std::collections::HashSet;
use std::str::FromStr;

use chrono::Utc;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::feed::{
    FeedReason, FeedViewPost, GeneratorView, GetFeedSkeletonOutput, PostView, SendInteractionsInput,
    SkeletonReason,
};
use atproto_core::syntax::{AtIdentifier, AtUri, Datetime, Did};
use atproto_pds::jwt::issue_service_auth_jwt;

use crate::error::{AppViewError, AppViewResult};
use crate::labelers::AcceptedLabeler;
use crate::safety::resolve_block_status;
use crate::search::{
    PostSearchFilter, PostSearchSort, parse_inline_search_operators, parse_search_timestamp_ms,
};
use crate::service::AppViewService;
use crate::store::{FeedItemCandidate, format_time_cursor, parse_offset_cursor};
use crate::types::{
    GetActorFeedsOutput, GetActorLikesOutput, GetAuthorFeedOutput, GetFeedGeneratorOutput,
    GetFeedGeneratorsOutput, GetFeedOutput, GetLikesOutput, GetListFeedOutput, GetPostThreadOutput,
    GetPostsOutput, GetQuotesOutput, GetRepostedByOutput, GetSuggestedFeedsOutput,
    GetTimelineOutput, LikeView, SearchPostsOutput,
};

/// Query parameters for `app.bsky.feed.searchPosts`.
#[derive(Clone, Debug, Default)]
pub struct SearchPostsParams {
    pub q: String,
    pub sort: Option<String>,
    pub author: Option<String>,
    pub mentions: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub lang: Option<String>,
    pub domain: Option<String>,
    pub url: Option<String>,
    pub tag: Vec<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

impl AppViewService {
    /// `app.bsky.feed.getTimeline` (requires auth).
    pub async fn get_timeline(
        &self,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetTimelineOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let candidates = self
            .inner
            .store
            .get_timeline_candidates(viewer.as_str(), limit, cursor)?;
        let post_uris: Vec<String> = candidates.iter().map(|c| c.post_uri.clone()).collect();
        let subjects = self.collect_post_label_subjects(&post_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);

        let mut feed: Vec<FeedViewPost> = Vec::new();
        let mut last_cursor_source: Option<(i64, String)> = None;
        let mut has_more = false;

        for cand in &candidates {
            if let Some(item) = ctx.hydrate_feed_view_post(cand, true)? {
                if feed.len() == limit {
                    has_more = true;
                    break;
                }
                last_cursor_source = Some((cand.sort_ts_ms, cand.sort_key.clone()));
                feed.push(item);
            }
        }
        let next_cursor = if has_more {
            last_cursor_source.map(|(ts, key)| format_time_cursor(ts, &key))
        } else {
            None
        };
        Ok(GetTimelineOutput {
            cursor: next_cursor,
            feed,
        })
    }

    /// `app.bsky.feed.getAuthorFeed` (supports all 6 filters + `includePins`).
    pub async fn get_author_feed(
        &self,
        actor: &AtIdentifier,
        filter: Option<&str>,
        include_pins: bool,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<(GetAuthorFeedOutput, Did)> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let filter_str = filter.unwrap_or("posts_with_replies");
        if !matches!(
            filter_str,
            "posts_with_replies"
                | "posts_and_replies_only"
                | "posts_no_replies"
                | "posts_with_media"
                | "posts_and_author_threads"
                | "posts_with_video"
                | "posts_with_replies_and_reposts"
        ) {
            return Err(AppViewError::InvalidRequest(format!(
                "unsupported getAuthorFeed filter '{filter_str}'"
            )));
        }

        let author_did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;

        let candidates = self.inner.store.get_author_feed_candidates(
            author_did.as_str(),
            filter_str,
            include_pins,
            limit,
            cursor,
        )?;
        let post_uris: Vec<String> = candidates.iter().map(|c| c.post_uri.clone()).collect();
        let mut subjects = self.collect_post_label_subjects(&post_uris)?;
        subjects.push(author_did.to_string());
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut feed = Vec::new();
        let mut last_cursor_source: Option<(i64, String)> = None;
        let mut has_more = false;
        for cand in &candidates {
            if let Some(item) = ctx.hydrate_feed_view_post(cand, false)? {
                if feed.len() == limit {
                    has_more = true;
                    break;
                }
                if !cand.is_pin {
                    last_cursor_source = Some((cand.sort_ts_ms, cand.sort_key.clone()));
                }
                feed.push(item);
            }
        }
        let next_cursor = if has_more {
            last_cursor_source.map(|(ts, key)| format_time_cursor(ts, &key))
        } else {
            None
        };
        Ok((
            GetAuthorFeedOutput {
                cursor: next_cursor,
                feed,
            },
            author_did,
        ))
    }

    /// `app.bsky.feed.getPostThread` (enforces `depth 0..=1000`, `parentHeight 0..=1000`,
    /// Threadgate, Postgate, Blocks/ModLists, and `;redact` labels).
    pub async fn get_post_thread(
        &self,
        uri: &AtUri,
        depth: Option<i64>,
        parent_height: Option<i64>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetPostThreadOutput> {
        let depth = match depth {
            None => 6usize,
            Some(v) if (0..=1000).contains(&v) => v as usize,
            Some(v) => {
                return Err(AppViewError::InvalidRequest(format!(
                    "depth {v} must be in 0..=1000"
                )));
            }
        };
        let parent_height = match parent_height {
            None => 80usize,
            Some(v) if (0..=1000).contains(&v) => v as usize,
            Some(v) => {
                return Err(AppViewError::InvalidRequest(format!(
                    "parentHeight {v} must be in 0..=1000"
                )));
            }
        };

        // Gather all URIs in the thread neighborhood for a single label lookup batch.
        let mut related_uris = vec![uri.to_string()];
        if let Some(anchor) = self.inner.store.get_post(uri.as_str())? {
            let mut cur_parent = anchor.reply_parent_uri.clone();
            let mut steps = 0usize;
            while let Some(pu) = cur_parent {
                if steps >= parent_height {
                    break;
                }
                related_uris.push(pu.clone());
                cur_parent = self.inner.store.get_post(&pu)?.and_then(|p| p.reply_parent_uri);
                steps += 1;
            }
            let mut queue = vec![anchor.uri.clone()];
            let mut visited = HashSet::new();
            visited.insert(anchor.uri.clone());
            while let Some(next_uri) = queue.pop() {
                if visited.len() > 256 {
                    break;
                }
                for child in self.inner.store.get_direct_replies(&next_uri)? {
                    if visited.insert(child.uri.clone()) {
                        related_uris.push(child.uri.clone());
                        queue.push(child.uri);
                    }
                }
            }
        }

        let subjects = self.collect_post_label_subjects(&related_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        ctx.hydrate_thread(uri, depth, parent_height)
    }

    /// `app.bsky.feed.getPosts` (`1..=25` URIs).
    pub async fn get_posts(
        &self,
        uris: &[AtUri],
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetPostsOutput> {
        if uris.is_empty() || uris.len() > 25 {
            return Err(AppViewError::InvalidRequest(format!(
                "uris count {} must be in 1..=25",
                uris.len()
            )));
        }
        let uri_strs: Vec<String> = uris.iter().map(ToString::to_string).collect();
        let subjects = self.collect_post_label_subjects(&uri_strs)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut posts: Vec<PostView> = Vec::new();
        for u in &uri_strs {
            if let Some(row) = self.inner.store.get_post(u)? {
                if let Some(v) = viewer
                    && resolve_block_status(&self.inner.store, v, &row.author_did)?.is_blocked()
                {
                    continue;
                }
                if let Some(pv) = ctx.hydrate_post(&row, 0)? {
                    posts.push(pv);
                }
            }
        }
        Ok(GetPostsOutput { posts })
    }

    /// `app.bsky.feed.getLikes`.
    pub async fn get_likes(
        &self,
        uri: &AtUri,
        cid: Option<CidV1>,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetLikesOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (rows, next_cursor) =
            self.inner
                .store
                .get_likes_for_uri(uri.as_str(), limit, cursor)?;
        let subject_dids: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        let label_ctx = self
            .build_label_context(accepted_labelers, &subject_dids)
            .await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut likes = Vec::with_capacity(rows.len());
        for (author_did, created_iso, indexed_iso, _, _) in rows {
            let actor = ctx.hydrate_profile_or_stub(&author_did)?;
            let created_at = Datetime::parse(&created_iso).unwrap_or_else(|_| Datetime::now());
            let indexed_at = Datetime::parse(&indexed_iso).unwrap_or_else(|_| Datetime::now());
            likes.push(LikeView {
                actor,
                created_at,
                indexed_at,
            });
        }
        Ok(GetLikesOutput {
            uri: uri.clone(),
            cid,
            cursor: next_cursor,
            likes,
        })
    }

    /// `app.bsky.feed.getRepostedBy`.
    pub async fn get_reposted_by(
        &self,
        uri: &AtUri,
        cid: Option<CidV1>,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetRepostedByOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (dids, next_cursor) =
            self.inner
                .store
                .get_reposted_by_uri(uri.as_str(), limit, cursor)?;
        let label_ctx = self.build_label_context(accepted_labelers, &dids).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut reposted_by = Vec::with_capacity(dids.len());
        for d in dids {
            reposted_by.push(ctx.hydrate_profile_or_stub(&d)?);
        }
        Ok(GetRepostedByOutput {
            uri: uri.clone(),
            cid,
            cursor: next_cursor,
            reposted_by,
        })
    }

    /// `app.bsky.feed.getQuotes`.
    pub async fn get_quotes(
        &self,
        uri: &AtUri,
        cid: Option<CidV1>,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetQuotesOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (rows, next_cursor) =
            self.inner
                .store
                .get_quotes_for_uri(uri.as_str(), limit, cursor)?;
        let postgate = self.inner.store.get_postgate(uri.as_str())?;
        let target_author_did = self
            .inner
            .store
            .get_post(uri.as_str())?
            .map(|p| p.author_did)
            .unwrap_or_else(|| uri.authority().as_str().to_owned());
        let post_uris: Vec<String> = rows.iter().map(|r| r.uri.clone()).collect();
        let subjects = self.collect_post_label_subjects(&post_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut posts = Vec::new();
        for row in rows {
            if let Some(ref pg) = postgate {
                if crate::safety::is_quote_detached_by_postgate(pg, &row.uri) {
                    continue;
                }
                if let Ok(q_author) = Did::parse(&row.author_did)
                    && crate::safety::is_embedding_disabled_by_postgate(
                        pg,
                        &target_author_did,
                        Some(&q_author),
                    )
                {
                    continue;
                }
            }
            if let Ok(q_author) = Did::parse(&row.author_did)
                && resolve_block_status(&self.inner.store, &q_author, &target_author_did)?
                    .is_blocked()
            {
                continue;
            }
            if let Some(v) = viewer
                && resolve_block_status(&self.inner.store, v, &row.author_did)?.is_blocked()
            {
                continue;
            }
            if let Some(pv) = ctx.hydrate_post(&row, 0)? {
                posts.push(pv);
            }
        }
        Ok(GetQuotesOutput {
            uri: uri.clone(),
            cid,
            cursor: next_cursor,
            posts,
        })
    }

    /// `app.bsky.feed.getActorLikes`.
    pub async fn get_actor_likes(
        &self,
        actor: &AtIdentifier,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<(GetActorLikesOutput, Did)> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let actor_did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        if let Some(v) = viewer
            && resolve_block_status(&self.inner.store, v, actor_did.as_str())?.is_blocked()
        {
            return Ok((
                GetActorLikesOutput {
                    cursor: None,
                    feed: Vec::new(),
                },
                actor_did,
            ));
        }
        let candidates = self
            .inner
            .store
            .get_actor_likes(actor_did.as_str(), limit, cursor)?;
        let post_uris: Vec<String> = candidates.iter().map(|c| c.post_uri.clone()).collect();
        let subjects = self.collect_post_label_subjects(&post_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut feed = Vec::new();
        let mut last_cursor_source = None;
        let mut has_more = false;
        for cand in &candidates {
            if let Some(item) = ctx.hydrate_feed_view_post(cand, false)? {
                if feed.len() == limit {
                    has_more = true;
                    break;
                }
                last_cursor_source = Some((cand.sort_ts_ms, cand.sort_key.clone()));
                feed.push(item);
            }
        }
        Ok((
            GetActorLikesOutput {
                cursor: if has_more {
                    last_cursor_source.map(|(ts, k)| format_time_cursor(ts, &k))
                } else {
                    None
                },
                feed,
            },
            actor_did,
        ))
    }

    /// `app.bsky.feed.searchPosts` powered by Tantivy 0.22 BM25 + inline operators + safety filters.
    pub async fn search_posts(
        &self,
        params: SearchPostsParams,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<SearchPostsOutput> {
        if params.q.trim().is_empty() {
            return Err(AppViewError::InvalidRequest(
                "search query 'q' must not be empty".to_owned(),
            ));
        }
        let limit = Self::validate_limit(params.limit, 25, 100)?;
        let offset = parse_offset_cursor(params.cursor.as_deref())?;
        let sort = PostSearchSort::parse(params.sort.as_deref())?;

        let ops = parse_inline_search_operators(&params.q);

        let author_raw = params.author.or(ops.from_actor);
        let author_did = match author_raw {
            Some(ref raw) => {
                let ident = AtIdentifier::parse(raw.trim().trim_start_matches('@'))?;
                match self.inner.store.resolve_actor_did(&ident)? {
                    Some(d) => Some(d.to_string()),
                    None => {
                        return Ok(SearchPostsOutput {
                            cursor: None,
                            hits_total: Some(0),
                            posts: Vec::new(),
                        });
                    }
                }
            }
            None => None,
        };

        let mentions_raw = params.mentions.or(ops.mentions);
        let mentions_did = match mentions_raw {
            Some(ref raw) => {
                let ident = AtIdentifier::parse(raw.trim().trim_start_matches('@'))?;
                self.inner
                    .store
                    .resolve_actor_did(&ident)?
                    .map(|d| d.to_string())
            }
            None => None,
        };

        let since_ms = match params.since {
            Some(ref s) => parse_search_timestamp_ms(s, false)
                .ok_or_else(|| AppViewError::InvalidRequest(format!("invalid since '{s}'")))
                .map(Some)?,
            None => ops.since_ms,
        };
        let until_ms = match params.until {
            Some(ref u) => parse_search_timestamp_ms(u, true)
                .ok_or_else(|| AppViewError::InvalidRequest(format!("invalid until '{u}'")))
                .map(Some)?,
            None => ops.until_ms,
        };

        let mut tags = params.tag;
        tags.extend(ops.tags);

        let filter = PostSearchFilter {
            free_text: ops.free_text,
            author_did,
            mentions_did,
            lang: params.lang.or(ops.lang),
            domain: params.domain.or(ops.domain),
            url: params.url.or(ops.url),
            tags,
            has_media: ops.has_media,
            kind_bot: ops.kind_bot,
            since_ms,
            until_ms,
            sort: Some(sort),
            limit: limit.saturating_mul(2),
            offset,
        };

        let (matched_uris, hits_total) = self.inner.search.search_posts(&filter)?;
        let subjects = self.collect_post_label_subjects(&matched_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut posts = Vec::new();
        for uri in &matched_uris {
            if let Some(row) = self.inner.store.get_post(uri)? {
                if let Some(v) = viewer
                    && resolve_block_status(&self.inner.store, v, &row.author_did)?.is_blocked()
                {
                    continue;
                }
                if let Some(pv) = ctx.hydrate_post(&row, 0)? {
                    posts.push(pv);
                    if posts.len() == limit {
                        break;
                    }
                }
            }
        }
        let next_cursor = if (offset + posts.len()) < (hits_total as usize) && posts.len() == limit
        {
            Some((offset + posts.len()).to_string())
        } else {
            None
        };
        Ok(SearchPostsOutput {
            cursor: next_cursor,
            hits_total: Some(hits_total),
            posts,
        })
    }

    /// `app.bsky.feed.getFeed` — fetches skeleton from in-process `FeedGenService` OR external
    /// HTTP `#bsky_fg` endpoint, then hydrates every post with full safety gates!
    pub async fn get_feed(
        &self,
        feed_uri: &AtUri,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        inbound_auth: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetFeedOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        if feed_uri.collection().map(|c| c.as_str()) != Some("app.bsky.feed.generator") {
            return Err(AppViewError::UnknownFeed(format!(
                "invalid feed URI '{feed_uri}'"
            )));
        }

        let service_did = self.resolve_feedgen_service_did(feed_uri)?;
        let skeleton = self
            .fetch_feed_skeleton(&service_did, feed_uri, limit, cursor, viewer, inbound_auth)
            .await?;

        let post_uris: Vec<String> = skeleton
            .feed
            .iter()
            .map(|s| s.post.to_string())
            .collect();
        let subjects = self.collect_post_label_subjects(&post_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut hydrated_feed = Vec::new();
        for skel in skeleton.feed {
            let cand = FeedItemCandidate {
                post_uri: skel.post.to_string(),
                sort_ts_ms: 0,
                sort_key: skel.post.to_string(),
                repost_uri: None,
                repost_cid: None,
                repost_by_did: None,
                repost_indexed_at: None,
                is_pin: matches!(skel.reason, Some(SkeletonReason::Pin {})),
            };
            if let Some(mut item) = ctx.hydrate_feed_view_post(&cand, true)? {
                if let Some(SkeletonReason::Repost { repost }) = skel.reason
                    && let Some(reposter_did) = repost.authority().as_did()
                {
                    let by = ctx.hydrate_profile_basic_or_stub(reposter_did.as_str())?;
                    item.reason = Some(FeedReason::ReasonRepost {
                        by,
                        uri: Some(repost),
                        cid: None,
                        indexed_at: Datetime::now(),
                    });
                }
                item.feed_context = skel.feed_context;
                item.req_id = skeleton.req_id.clone();
                hydrated_feed.push(item);
            }
        }

        Ok(GetFeedOutput {
            cursor: skeleton.cursor,
            feed: hydrated_feed,
            req_id: skeleton.req_id,
        })
    }

    /// `app.bsky.feed.getFeedGenerator`.
    pub async fn get_feed_generator(
        &self,
        feed_uri: &AtUri,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetFeedGeneratorOutput> {
        let row = self
            .inner
            .store
            .get_feed_generator(feed_uri.as_str())?
            .or_else(|| {
                self.fallback_builtin_generators()
                    .into_iter()
                    .find(|fg| fg.uri == feed_uri.as_str())
            })
            .ok_or_else(|| AppViewError::UnknownFeed(format!("feed '{feed_uri}' not found")))?;

        let subjects = vec![row.uri.clone(), row.creator_did.clone()];
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let view = ctx.hydrate_generator(&row)?;
        Ok(GetFeedGeneratorOutput {
            view,
            is_online: true,
            is_valid: true,
        })
    }

    /// `app.bsky.feed.getFeedGenerators`.
    pub async fn get_feed_generators(
        &self,
        feed_uris: &[AtUri],
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetFeedGeneratorsOutput> {
        if feed_uris.is_empty() || feed_uris.len() > 25 {
            return Err(AppViewError::InvalidRequest(format!(
                "feeds count {} must be in 1..=25",
                feed_uris.len()
            )));
        }
        let builtins = self.fallback_builtin_generators();
        let mut rows = Vec::new();
        for uri in feed_uris {
            if let Some(row) = self
                .inner
                .store
                .get_feed_generator(uri.as_str())?
                .or_else(|| builtins.iter().find(|b| b.uri == uri.as_str()).cloned())
            {
                rows.push(row);
            }
        }
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| [r.uri.clone(), r.creator_did.clone()])
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut feeds: Vec<GeneratorView> = Vec::with_capacity(rows.len());
        for r in &rows {
            feeds.push(ctx.hydrate_generator(r)?);
        }
        Ok(GetFeedGeneratorsOutput { feeds })
    }

    /// `app.bsky.feed.getActorFeeds`.
    pub async fn get_actor_feeds(
        &self,
        actor: &AtIdentifier,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetActorFeedsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let actor_did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        let (rows, next_cursor) = self
            .inner
            .store
            .get_actor_feeds(actor_did.as_str(), limit, cursor)?;
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| [r.uri.clone(), r.creator_did.clone()])
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut feeds = Vec::with_capacity(rows.len());
        for r in &rows {
            feeds.push(ctx.hydrate_generator(r)?);
        }
        Ok(GetActorFeedsOutput {
            cursor: next_cursor,
            feeds,
        })
    }

    /// `app.bsky.feed.getSuggestedFeeds`.
    pub async fn get_suggested_feeds(
        &self,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetSuggestedFeedsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let offset = parse_offset_cursor(cursor)?;
        let mut rows = self.inner.store.list_popular_feed_generators(limit + 1, offset)?;
        if offset == 0 {
            let existing: HashSet<String> = rows.iter().map(|r| r.uri.clone()).collect();
            for b in self.fallback_builtin_generators() {
                if !existing.contains(&b.uri) {
                    rows.push(b);
                }
            }
        }
        let next_cursor = if rows.len() > limit {
            rows.truncate(limit);
            Some((offset + rows.len()).to_string())
        } else {
            None
        };
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| [r.uri.clone(), r.creator_did.clone()])
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut feeds = Vec::with_capacity(rows.len());
        for r in &rows {
            feeds.push(ctx.hydrate_generator(r)?);
        }
        Ok(GetSuggestedFeedsOutput {
            cursor: next_cursor,
            feeds,
        })
    }

    /// `app.bsky.feed.getListFeed`.
    pub async fn get_list_feed(
        &self,
        list_uri: &AtUri,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetListFeedOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        if self.inner.store.get_list(list_uri.as_str())?.is_none() {
            return Err(AppViewError::UnknownList(format!(
                "list '{list_uri}' not found"
            )));
        }
        let candidates = self
            .inner
            .store
            .get_list_feed_candidates(list_uri.as_str(), limit, cursor)?;
        let post_uris: Vec<String> = candidates.iter().map(|c| c.post_uri.clone()).collect();
        let subjects = self.collect_post_label_subjects(&post_uris)?;
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut feed = Vec::new();
        let mut last_cursor_source = None;
        let mut has_more = false;
        for cand in &candidates {
            if let Some(item) = ctx.hydrate_feed_view_post(cand, false)? {
                if feed.len() == limit {
                    has_more = true;
                    break;
                }
                last_cursor_source = Some((cand.sort_ts_ms, cand.sort_key.clone()));
                feed.push(item);
            }
        }
        Ok(GetListFeedOutput {
            cursor: if has_more {
                last_cursor_source.map(|(ts, k)| format_time_cursor(ts, &k))
            } else {
                None
            },
            feed,
        })
    }

    /// `POST app.bsky.feed.sendInteractions` — forwards telemetry to attached/remote FeedGens.
    pub async fn send_interactions(
        &self,
        viewer: &Did,
        input: &SendInteractionsInput,
        target_feedgen_did: Option<&Did>,
    ) -> AppViewResult<()> {
        let mut delivered = false;
        if let Some(did) = target_feedgen_did {
            if let Some(fg) = self.find_in_process_feedgen(did) {
                fg.send_interactions_direct(viewer, input)
                    .map_err(|e| AppViewError::InvalidRequest(e.to_string()))?;
                delivered = true;
            } else if let Some(endpoint) = self
                .inner
                .auth
                .get_did_document(did)
                .and_then(|d| d.feedgen_endpoint().map(str::to_owned))
            {
                self.forward_interactions_http(&endpoint, did, viewer, input)
                    .await?;
                delivered = true;
            }
        }
        if !delivered {
            let fgs = self
                .inner
                .feedgen_services
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for fg in fgs {
                if let Err(err) = fg.send_interactions_direct(viewer, input) {
                    tracing::warn!(
                        viewer = %viewer,
                        feedgen_did = %fg.config().service_did,
                        error = %err,
                        "failed to deliver viewer interactions to in-process feedgen"
                    );
                }
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal FeedGen resolution & HTTP client fallback
    // -----------------------------------------------------------------------

    fn resolve_feedgen_service_did(&self, feed_uri: &AtUri) -> AppViewResult<Did> {
        if let Some(row) = self.inner.store.get_feed_generator(feed_uri.as_str())? {
            return Did::parse(&row.service_did).map_err(AppViewError::from);
        }
        for fg in self
            .inner
            .feedgen_services
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            let desc = fg.describe_feed_generator();
            if desc.feeds.iter().any(|f| f.uri == *feed_uri) {
                return Ok(desc.did);
            }
        }
        Err(AppViewError::UnknownFeed(format!(
            "unknown feed generator '{feed_uri}'"
        )))
    }

    async fn fetch_feed_skeleton(
        &self,
        service_did: &Did,
        feed_uri: &AtUri,
        limit: usize,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        inbound_auth: Option<&str>,
    ) -> AppViewResult<GetFeedSkeletonOutput> {
        if let Some(fg) = self.find_in_process_feedgen(service_did) {
            return fg
                .get_feed_skeleton_direct(feed_uri, viewer, limit, cursor)
                .map_err(|e| match e {
                    bsky_feedgen::FeedGenError::UnknownFeed(m)
                    | bsky_feedgen::FeedGenError::UnsupportedAlgorithm(m) => {
                        AppViewError::UnknownFeed(m)
                    }
                    bsky_feedgen::FeedGenError::AuthRequired(m) => AppViewError::AuthRequired(m),
                    bsky_feedgen::FeedGenError::InvalidToken(m) => AppViewError::InvalidToken(m),
                    bsky_feedgen::FeedGenError::ExpiredToken(m) => AppViewError::ExpiredToken(m),
                    other => AppViewError::InvalidRequest(other.to_string()),
                });
        }

        let endpoint = self
            .inner
            .auth
            .get_did_document(service_did)
            .and_then(|d| d.feedgen_endpoint().map(str::to_owned))
            .ok_or_else(|| {
                AppViewError::UnknownFeed(format!(
                    "no #bsky_fg endpoint resolved for '{service_did}'"
                ))
            })?;

        let allow_dev_http = self.allow_dev_http();
        let validated_ep = atproto_pds::proxy::validate_outbound_url(&endpoint, allow_dev_http)
            .map_err(|e| AppViewError::InvalidRequest(format!("SSRF blocked feedgen endpoint: {e}")))?;
        atproto_pds::proxy::validate_resolved_host_ssrf(&validated_ep, allow_dev_http)
            .await
            .map_err(|e| AppViewError::InvalidRequest(format!("SSRF blocked feedgen host: {e}")))?;

        let mut url = url::Url::parse(&format!(
            "{}/xrpc/app.bsky.feed.getFeedSkeleton",
            validated_ep.as_str().trim_end_matches('/')
        ))
        .map_err(|e| AppViewError::Internal(format!("invalid feedgen url: {e}")))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("feed", feed_uri.as_str());
            qp.append_pair("limit", &limit.to_string());
            if let Some(c) = cursor {
                qp.append_pair("cursor", c);
            }
        }
        let _ = inbound_auth;
        let mut req = self.inner.http_client.get(url);
        if viewer.is_some() {
            let exp = Utc::now().timestamp() + 60;
            if let Ok(jwt) = issue_service_auth_jwt(
                &self.inner.config.service_did,
                service_did.as_str(),
                Some("app.bsky.feed.getFeedSkeleton"),
                Some(exp),
                &self.inner.config.signing_key,
            ) {
                req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {jwt}"));
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| AppViewError::Internal(format!("remote getFeedSkeleton failed: {e}")))?;
        if resp.status().as_u16() == 400 || resp.status().as_u16() == 404 {
            return Err(AppViewError::UnknownFeed(format!(
                "remote feedgen rejected '{feed_uri}' with HTTP {}",
                resp.status()
            )));
        }
        if resp.status().as_u16() == 401 {
            return Err(AppViewError::AuthRequired(
                "remote feedgen requires authentication".to_owned(),
            ));
        }
        if !resp.status().is_success() {
            return Err(AppViewError::Internal(format!(
                "remote feedgen returned HTTP {}",
                resp.status()
            )));
        }
        resp.json::<GetFeedSkeletonOutput>()
            .await
            .map_err(|e| AppViewError::Internal(format!("invalid getFeedSkeleton JSON: {e}")))
    }

    async fn forward_interactions_http(
        &self,
        endpoint: &str,
        service_did: &Did,
        _viewer: &Did,
        input: &SendInteractionsInput,
    ) -> AppViewResult<()> {
        let allow_dev_http = self.allow_dev_http();
        let validated_ep = atproto_pds::proxy::validate_outbound_url(endpoint, allow_dev_http)
            .map_err(|e| AppViewError::InvalidRequest(format!("SSRF blocked feedgen endpoint: {e}")))?;
        atproto_pds::proxy::validate_resolved_host_ssrf(&validated_ep, allow_dev_http)
            .await
            .map_err(|e| AppViewError::InvalidRequest(format!("SSRF blocked feedgen host: {e}")))?;

        let url = format!(
            "{}/xrpc/app.bsky.feed.sendInteractions",
            validated_ep.as_str().trim_end_matches('/')
        );
        let exp = Utc::now().timestamp() + 60;
        let jwt = issue_service_auth_jwt(
            &self.inner.config.service_did,
            service_did.as_str(),
            Some("app.bsky.feed.sendInteractions"),
            Some(exp),
            &self.inner.config.signing_key,
        )
        .map_err(|e| AppViewError::Internal(format!("service auth signing failed: {e}")))?;
        let resp = self
            .inner
            .http_client
            .post(url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {jwt}"))
            .json(input)
            .send()
            .await
            .map_err(|e| AppViewError::Internal(format!("remote sendInteractions failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppViewError::InvalidRequest(format!(
                "remote sendInteractions returned HTTP {}",
                resp.status()
            )));
        }
        Ok(())
    }
}

/// Parses an optional CID string into `Option<CidV1>`.
pub fn parse_opt_cid(raw: Option<&str>) -> AppViewResult<Option<CidV1>> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| CidV1::from_str(s).map_err(|_| AppViewError::InvalidRequest(format!("invalid cid '{s}'"))))
        .transpose()
}
