//! SQLite read queries backing hydration, timelines, threads, graph views, and safety gates.

use std::collections::HashSet;

use rusqlite::{OptionalExtension, params};

use atproto_core::syntax::Did;

use crate::error::{AppViewError, AppViewResult};
use crate::store::{
    ActorRow, ActorStatusRow, AppViewStore, BotDeclarationRow, FeedGenRow, FeedItemCandidate,
    LabelerServiceRow, ListItemRow, ListRow, PostRow, PostgateRow, StarterPackRow, ThreadgateRow,
    VerificationRow, format_time_cursor, parse_time_cursor,
};
use crate::trending::TrendingPostSample;

impl AppViewStore {
    pub fn get_actor(&self, did: &str) -> AppViewResult<Option<ActorRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT did, handle, active, status, latest_rev, display_name, description, pronouns, website,
                        avatar_cid, banner_cid, pinned_post_uri, pinned_post_cid,
                        joined_via_starter_pack_uri, joined_via_starter_pack_cid,
                        self_labels_json, profile_created_at, profile_indexed_at,
                        followers_count, follows_count, posts_count, lists_count, feedgens_count, starter_packs_count,
                        is_labeler, chat_allow_incoming, notif_allow_subscriptions, is_bot, indexed_at
                 FROM actors WHERE did = ?1",
                params![did],
                map_actor_row,
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn list_actors_by_popularity(&self, limit: usize, offset: usize) -> AppViewResult<Vec<ActorRow>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT did, handle, active, status, latest_rev, display_name, description, pronouns, website,
                        avatar_cid, banner_cid, pinned_post_uri, pinned_post_cid,
                        joined_via_starter_pack_uri, joined_via_starter_pack_cid,
                        self_labels_json, profile_created_at, profile_indexed_at,
                        followers_count, follows_count, posts_count, lists_count, feedgens_count, starter_packs_count,
                        is_labeler, chat_allow_incoming, notif_allow_subscriptions, is_bot, indexed_at
                 FROM actors WHERE active = 1
                 ORDER BY followers_count DESC, posts_count DESC, did ASC
                 LIMIT ?1 OFFSET ?2",
            )?;
            let rows = stmt
                .query_map(params![limit as i64, offset as i64], map_actor_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn search_actors_prefix(&self, prefix: &str, limit: usize) -> AppViewResult<Vec<String>> {
        let trimmed = prefix.trim().trim_start_matches('@').to_ascii_lowercase();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let like_pat = format!("{trimmed}%");
        let sub_pat = format!("%{trimmed}%");
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT did FROM actors
                 WHERE active = 1
                   AND (LOWER(handle) LIKE ?1 OR LOWER(COALESCE(display_name, '')) LIKE ?2)
                 ORDER BY
                   CASE WHEN LOWER(handle) LIKE ?1 THEN 0 ELSE 1 END,
                   followers_count DESC,
                   handle ASC
                 LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![like_pat, sub_pat, limit as i64], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok(rows)
        })
    }

    pub fn get_actor_status(&self, did: &str) -> AppViewResult<Option<ActorStatusRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT did, status, record_json, duration_minutes, created_at, indexed_at
                 FROM actor_statuses WHERE did = ?1",
                params![did],
                |r| {
                    Ok(ActorStatusRow {
                        did: r.get(0)?,
                        status: r.get(1)?,
                        record_json: r.get(2)?,
                        duration_minutes: r.get::<_, Option<i64>>(3)?.map(|v| v.max(0) as u32),
                        created_at: r.get(4)?,
                        indexed_at: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_verifications_for_subject(&self, did: &str) -> AppViewResult<Vec<VerificationRow>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, issuer_did, subject_did, handle, display_name, created_at
                 FROM verifications WHERE subject_did = ?1 ORDER BY created_at DESC",
            )?;
            let rows = stmt
                .query_map(params![did], |r| {
                    Ok(VerificationRow {
                        uri: r.get(0)?,
                        issuer_did: r.get(1)?,
                        subject_did: r.get(2)?,
                        handle: r.get(3)?,
                        display_name: r.get(4)?,
                        created_at: r.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn get_bot_declaration(&self, did: &str) -> AppViewResult<Option<BotDeclarationRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT did, uri, cid, record_json, created_at, indexed_at
                 FROM bot_declarations WHERE did = ?1",
                params![did],
                |r| {
                    Ok(BotDeclarationRow {
                        did: r.get(0)?,
                        uri: r.get(1)?,
                        cid: r.get(2)?,
                        record_json: r.get(3)?,
                        created_at: r.get(4)?,
                        indexed_at: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_post(&self, uri: &str) -> AppViewResult<Option<PostRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri, cid, author_did, rkey, text, record_json,
                        reply_root_uri, reply_root_cid, reply_parent_uri, reply_parent_cid,
                        quote_uri, quote_cid, has_media, has_video,
                        langs_json, tags_json, mentions_json, self_labels_json,
                        created_at, created_at_ms, indexed_at, indexed_at_ms,
                        reply_count, repost_count, like_count, quote_count, bookmark_count
                 FROM posts WHERE uri = ?1",
                params![uri],
                map_post_row,
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_direct_replies(&self, parent_uri: &str) -> AppViewResult<Vec<PostRow>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, cid, author_did, rkey, text, record_json,
                        reply_root_uri, reply_root_cid, reply_parent_uri, reply_parent_cid,
                        quote_uri, quote_cid, has_media, has_video,
                        langs_json, tags_json, mentions_json, self_labels_json,
                        created_at, created_at_ms, indexed_at, indexed_at_ms,
                        reply_count, repost_count, like_count, quote_count, bookmark_count
                 FROM posts WHERE reply_parent_uri = ?1
                 ORDER BY created_at_ms ASC, uri ASC",
            )?;
            let rows = stmt
                .query_map(params![parent_uri], map_post_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn get_threadgate(&self, post_uri: &str) -> AppViewResult<Option<ThreadgateRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT post_uri, uri, cid, author_did, rkey, record_json, created_at, indexed_at
                 FROM threadgates WHERE post_uri = ?1",
                params![post_uri],
                |r| {
                    Ok(ThreadgateRow {
                        post_uri: r.get(0)?,
                        uri: r.get(1)?,
                        cid: r.get(2)?,
                        author_did: r.get(3)?,
                        rkey: r.get(4)?,
                        record_json: r.get(5)?,
                        created_at: r.get(6)?,
                        indexed_at: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_postgate(&self, post_uri: &str) -> AppViewResult<Option<PostgateRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT post_uri, uri, cid, author_did, rkey, record_json, created_at, indexed_at
                 FROM postgates WHERE post_uri = ?1",
                params![post_uri],
                |r| {
                    Ok(PostgateRow {
                        post_uri: r.get(0)?,
                        uri: r.get(1)?,
                        cid: r.get(2)?,
                        author_did: r.get(3)?,
                        rkey: r.get(4)?,
                        record_json: r.get(5)?,
                        created_at: r.get(6)?,
                        indexed_at: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_timeline_candidates(
        &self,
        viewer_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<Vec<FeedItemCandidate>> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut followed: HashSet<String> = HashSet::new();
            followed.insert(viewer_did.to_owned());
            {
                let mut stmt = conn.prepare("SELECT subject_did FROM follows WHERE author_did = ?1")?;
                let rows = stmt.query_map(params![viewer_did], |r| r.get::<_, String>(0))?;
                for r in rows {
                    followed.insert(r?);
                }
            }

            let mut candidates: Vec<FeedItemCandidate> = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT uri, author_did, created_at_ms FROM posts ORDER BY created_at_ms DESC, uri DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
                })?;
                for row in rows {
                    let (uri, author, ts) = row?;
                    if followed.contains(&author) {
                        candidates.push(FeedItemCandidate {
                            post_uri: uri.clone(),
                            sort_ts_ms: ts,
                            sort_key: uri,
                            repost_uri: None,
                            repost_cid: None,
                            repost_by_did: None,
                            repost_indexed_at: None,
                            is_pin: false,
                        });
                    }
                }
            }
            {
                let mut stmt = conn.prepare(
                    "SELECT uri, cid, author_did, subject_uri, indexed_at, indexed_at_ms FROM reposts
                     ORDER BY indexed_at_ms DESC, uri DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })?;
                for row in rows {
                    let (rp_uri, rp_cid, by_did, subj_uri, idx_iso, idx_ms) = row?;
                    if followed.contains(&by_did) {
                        candidates.push(FeedItemCandidate {
                            post_uri: subj_uri,
                            sort_ts_ms: idx_ms,
                            sort_key: rp_uri.clone(),
                            repost_uri: Some(rp_uri),
                            repost_cid: Some(rp_cid),
                            repost_by_did: Some(by_did),
                            repost_indexed_at: Some(idx_iso),
                            is_pin: false,
                        });
                    }
                }
            }

            candidates.sort_by(|a, b| {
                b.sort_ts_ms
                    .cmp(&a.sort_ts_ms)
                    .then_with(|| b.sort_key.cmp(&a.sort_key))
            });
            let mut seen_posts: HashSet<String> = HashSet::new();
            candidates.retain(|c| seen_posts.insert(c.post_uri.clone()));
            if let Some((c_ms, c_key)) = parsed {
                candidates.retain(|c| {
                    c.sort_ts_ms < c_ms
                        || (c.sort_ts_ms == c_ms && c.sort_key.as_str() < c_key.as_str())
                });
            }
            candidates.truncate(limit.saturating_mul(3).max(100));
            Ok(candidates)
        })
    }

    pub fn get_author_feed_candidates(
        &self,
        author_did: &str,
        filter: &str,
        include_pins: bool,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<Vec<FeedItemCandidate>> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut candidates: Vec<FeedItemCandidate> = Vec::new();
            let pinned_uri: Option<String> = if include_pins && parsed.is_none() {
                conn.query_row(
                    "SELECT pinned_post_uri FROM actors WHERE did = ?1",
                    params![author_did],
                    |r| r.get(0),
                )
                .optional()?
                .flatten()
            } else {
                None
            };

            let mut stmt = conn.prepare(
                "SELECT uri, reply_parent_uri, reply_root_uri, has_media, has_video, created_at_ms
                 FROM posts WHERE author_did = ?1
                 ORDER BY created_at_ms DESC, uri DESC",
            )?;
            let post_rows = stmt
                .query_map(params![author_did], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, i64>(4)? != 0,
                        r.get::<_, i64>(5)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            for (uri, parent_uri, root_uri, has_media, has_video, ts) in post_rows {
                let keep = match filter {
                    "posts_no_replies" => parent_uri.is_none(),
                    "posts_with_media" => has_media,
                    "posts_with_video" => has_video,
                    "posts_and_author_threads" => match (&parent_uri, &root_uri) {
                        (None, _) => true,
                        (Some(_), Some(r)) => r.starts_with(&format!("at://{author_did}/")),
                        _ => false,
                    },
                    _ => true,
                };
                if keep {
                    let is_pin = pinned_uri.as_deref() == Some(uri.as_str());
                    candidates.push(FeedItemCandidate {
                        post_uri: uri.clone(),
                        sort_ts_ms: ts,
                        sort_key: uri,
                        repost_uri: None,
                        repost_cid: None,
                        repost_by_did: None,
                        repost_indexed_at: None,
                        is_pin,
                    });
                }
            }

            if matches!(
                filter,
                "posts_with_replies"
                    | "posts_no_replies"
                    | "posts_and_author_threads"
                    | "posts_with_replies_and_reposts"
            ) {
                let mut rstmt = conn.prepare(
                    "SELECT uri, cid, subject_uri, indexed_at, indexed_at_ms
                     FROM reposts WHERE author_did = ?1
                     ORDER BY indexed_at_ms DESC, uri DESC",
                )?;
                let rrows = rstmt
                    .query_map(params![author_did], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (rp_uri, rp_cid, subj, idx_iso, idx_ms) in rrows {
                    candidates.push(FeedItemCandidate {
                        post_uri: subj,
                        sort_ts_ms: idx_ms,
                        sort_key: rp_uri.clone(),
                        repost_uri: Some(rp_uri),
                        repost_cid: Some(rp_cid),
                        repost_by_did: Some(author_did.to_owned()),
                        repost_indexed_at: Some(idx_iso),
                        is_pin: false,
                    });
                }
            }

            candidates.sort_by(|a, b| {
                b.is_pin
                    .cmp(&a.is_pin)
                    .then_with(|| b.sort_ts_ms.cmp(&a.sort_ts_ms))
                    .then_with(|| b.sort_key.cmp(&a.sort_key))
            });
            if let Some((c_ms, c_key)) = parsed {
                candidates.retain(|c| {
                    c.sort_ts_ms < c_ms
                        || (c.sort_ts_ms == c_ms && c.sort_key.as_str() < c_key.as_str())
                });
            }
            candidates.truncate(limit.saturating_mul(3).max(100));
            Ok(candidates)
        })
    }

    pub fn get_list_feed_candidates(
        &self,
        list_uri: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<Vec<FeedItemCandidate>> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT p.uri, p.created_at_ms
                 FROM posts p
                 INNER JOIN list_items li ON li.subject_did = p.author_did
                 WHERE li.list_uri = ?1
                 ORDER BY p.created_at_ms DESC, p.uri DESC",
            )?;
            let mut items: Vec<FeedItemCandidate> = stmt
                .query_map(params![list_uri], |r| {
                    let uri: String = r.get(0)?;
                    let ts: i64 = r.get(1)?;
                    Ok(FeedItemCandidate {
                        post_uri: uri.clone(),
                        sort_ts_ms: ts,
                        sort_key: uri,
                        repost_uri: None,
                        repost_cid: None,
                        repost_by_did: None,
                        repost_indexed_at: None,
                        is_pin: false,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                items.retain(|c| {
                    c.sort_ts_ms < c_ms
                        || (c.sort_ts_ms == c_ms && c.sort_key.as_str() < c_key.as_str())
                });
            }
            items.truncate(limit.saturating_mul(3).max(100));
            Ok(items)
        })
    }

    pub fn get_actor_likes(
        &self,
        actor_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<Vec<FeedItemCandidate>> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, subject_uri, indexed_at_ms FROM likes
                 WHERE author_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut items: Vec<FeedItemCandidate> = stmt
                .query_map(params![actor_did], |r| {
                    Ok(FeedItemCandidate {
                        post_uri: r.get(1)?,
                        sort_ts_ms: r.get(2)?,
                        sort_key: r.get(0)?,
                        repost_uri: None,
                        repost_cid: None,
                        repost_by_did: None,
                        repost_indexed_at: None,
                        is_pin: false,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                items.retain(|c| {
                    c.sort_ts_ms < c_ms
                        || (c.sort_ts_ms == c_ms && c.sort_key.as_str() < c_key.as_str())
                });
            }
            items.truncate(limit.saturating_mul(3).max(100));
            Ok(items)
        })
    }

    pub fn get_likes_for_uri(
        &self,
        subject_uri: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<(String, String, String, i64, String)>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT author_did, created_at, indexed_at, indexed_at_ms, uri
                 FROM likes WHERE subject_uri = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![subject_uri], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<Vec<(String, String, String, i64, String)>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| r.3 < c_ms || (r.3 == c_ms && r.4.as_str() < c_key.as_str()));
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.3, &r.4))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    pub fn get_reposted_by_uri(
        &self,
        subject_uri: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT author_did, indexed_at_ms, uri FROM reposts
                 WHERE subject_uri = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![subject_uri], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| r.1 < c_ms || (r.1 == c_ms && r.2.as_str() < c_key.as_str()));
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.1, &r.2))
            } else {
                None
            };
            Ok((rows.into_iter().map(|r| r.0).collect(), next_cursor))
        })
    }

    pub fn get_quotes_for_uri(
        &self,
        quote_uri: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<PostRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, cid, author_did, rkey, text, record_json,
                        reply_root_uri, reply_root_cid, reply_parent_uri, reply_parent_cid,
                        quote_uri, quote_cid, has_media, has_video,
                        langs_json, tags_json, mentions_json, self_labels_json,
                        created_at, created_at_ms, indexed_at, indexed_at_ms,
                        reply_count, repost_count, like_count, quote_count, bookmark_count
                 FROM posts WHERE quote_uri = ?1
                 ORDER BY created_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![quote_uri], map_post_row)?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| {
                    r.created_at_ms < c_ms
                        || (r.created_at_ms == c_ms && r.uri.as_str() < c_key.as_str())
                });
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.created_at_ms, &r.uri))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    pub fn find_like_uri(&self, viewer: &str, subject_uri: &str) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri FROM likes WHERE author_did = ?1 AND subject_uri = ?2 LIMIT 1",
                params![viewer, subject_uri],
                |r| r.get(0),
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn find_repost_uri(&self, viewer: &str, subject_uri: &str) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri FROM reposts WHERE author_did = ?1 AND subject_uri = ?2 LIMIT 1",
                params![viewer, subject_uri],
                |r| r.get(0),
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn find_follow_uri(&self, author: &str, subject: &str) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri FROM follows WHERE author_did = ?1 AND subject_did = ?2 LIMIT 1",
                params![author, subject],
                |r| r.get(0),
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn find_direct_block_uri(&self, author: &str, subject: &str) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri FROM blocks WHERE author_did = ?1 AND subject_did = ?2 LIMIT 1",
                params![author, subject],
                |r| r.get(0),
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    /// Returns `(listblock_uri, list_uri)` if `blocker` subscribes to a `#modlist` containing `target`.
    pub fn find_modlist_block(
        &self,
        blocker: &str,
        target: &str,
    ) -> AppViewResult<Option<(String, String)>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT lb.uri, lb.list_uri
                 FROM list_blocks lb
                 INNER JOIN lists l ON l.uri = lb.list_uri
                 INNER JOIN list_items li ON li.list_uri = lb.list_uri
                 WHERE lb.author_did = ?1
                   AND li.subject_did = ?2
                   AND l.purpose = 'app.bsky.graph.defs#modlist'
                 LIMIT 1",
                params![blocker, target],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn find_listblock_uri(&self, viewer: &str, list_uri: &str) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri FROM list_blocks WHERE author_did = ?1 AND list_uri = ?2 LIMIT 1",
                params![viewer, list_uri],
                |r| r.get(0),
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn is_member_of_list(&self, list_uri: &str, subject_did: &str) -> AppViewResult<bool> {
        self.with_conn(|conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM list_items WHERE list_uri = ?1 AND subject_did = ?2 LIMIT 1",
                    params![list_uri, subject_did],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
    }

    pub fn get_follows(
        &self,
        actor_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT subject_did, indexed_at_ms, uri FROM follows
                 WHERE author_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![actor_did], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| r.1 < c_ms || (r.1 == c_ms && r.2.as_str() < c_key.as_str()));
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.1, &r.2))
            } else {
                None
            };
            Ok((rows.into_iter().map(|r| r.0).collect(), next_cursor))
        })
    }

    pub fn get_followers(
        &self,
        actor_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT author_did, indexed_at_ms, uri FROM follows
                 WHERE subject_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![actor_did], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| r.1 < c_ms || (r.1 == c_ms && r.2.as_str() < c_key.as_str()));
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.1, &r.2))
            } else {
                None
            };
            Ok((rows.into_iter().map(|r| r.0).collect(), next_cursor))
        })
    }

    pub fn get_known_followers(
        &self,
        viewer_did: &str,
        subject_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, u64, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT f_sub.author_did, f_sub.indexed_at_ms, f_sub.uri
                 FROM follows f_sub
                 INNER JOIN follows f_view ON f_view.subject_did = f_sub.author_did
                 WHERE f_sub.subject_did = ?1 AND f_view.author_did = ?2
                 ORDER BY f_sub.indexed_at_ms DESC, f_sub.uri DESC",
            )?;
            let all = stmt
                .query_map(params![subject_did, viewer_did], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let total = all.len() as u64;
            let mut rows = all;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| r.1 < c_ms || (r.1 == c_ms && r.2.as_str() < c_key.as_str()));
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.1, &r.2))
            } else {
                None
            };
            Ok((rows.into_iter().map(|r| r.0).collect(), total, next_cursor))
        })
    }

    pub fn list_direct_blocks(
        &self,
        viewer_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT subject_did, indexed_at_ms, uri FROM blocks
                 WHERE author_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![viewer_did], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| r.1 < c_ms || (r.1 == c_ms && r.2.as_str() < c_key.as_str()));
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.1, &r.2))
            } else {
                None
            };
            Ok((rows.into_iter().map(|r| r.0).collect(), next_cursor))
        })
    }

    pub fn list_blocked_lists(
        &self,
        viewer_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<String>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT list_uri, indexed_at_ms, uri FROM list_blocks
                 WHERE author_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![viewer_did], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| r.1 < c_ms || (r.1 == c_ms && r.2.as_str() < c_key.as_str()));
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.1, &r.2))
            } else {
                None
            };
            Ok((rows.into_iter().map(|r| r.0).collect(), next_cursor))
        })
    }

    pub fn get_list(&self, uri: &str) -> AppViewResult<Option<ListRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri, cid, creator_did, rkey, purpose, name, description, description_facets_json,
                        avatar_cid, self_labels_json, record_json, list_item_count, created_at, indexed_at, indexed_at_ms
                 FROM lists WHERE uri = ?1",
                params![uri],
                map_list_row,
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_lists_by_actor(
        &self,
        creator_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<ListRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, cid, creator_did, rkey, purpose, name, description, description_facets_json,
                        avatar_cid, self_labels_json, record_json, list_item_count, created_at, indexed_at, indexed_at_ms
                 FROM lists WHERE creator_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![creator_did], map_list_row)?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| {
                    r.indexed_at_ms < c_ms
                        || (r.indexed_at_ms == c_ms && r.uri.as_str() < c_key.as_str())
                });
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.indexed_at_ms, &r.uri))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    pub fn get_list_items(
        &self,
        list_uri: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<ListItemRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, list_uri, subject_did, indexed_at_ms FROM list_items
                 WHERE list_uri = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![list_uri], |r| {
                    Ok(ListItemRow {
                        uri: r.get(0)?,
                        list_uri: r.get(1)?,
                        subject_did: r.get(2)?,
                        indexed_at_ms: r.get(3)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| {
                    r.indexed_at_ms < c_ms
                        || (r.indexed_at_ms == c_ms && r.uri.as_str() < c_key.as_str())
                });
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.indexed_at_ms, &r.uri))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    pub fn get_feed_generator(&self, uri: &str) -> AppViewResult<Option<FeedGenRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri, cid, creator_did, rkey, service_did, display_name, description, description_facets_json,
                        avatar_cid, accepts_interactions, content_mode, self_labels_json, record_json,
                        like_count, created_at, indexed_at, indexed_at_ms
                 FROM feed_generators WHERE uri = ?1",
                params![uri],
                map_feedgen_row,
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_actor_feeds(
        &self,
        creator_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<FeedGenRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, cid, creator_did, rkey, service_did, display_name, description, description_facets_json,
                        avatar_cid, accepts_interactions, content_mode, self_labels_json, record_json,
                        like_count, created_at, indexed_at, indexed_at_ms
                 FROM feed_generators WHERE creator_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![creator_did], map_feedgen_row)?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| {
                    r.indexed_at_ms < c_ms
                        || (r.indexed_at_ms == c_ms && r.uri.as_str() < c_key.as_str())
                });
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.indexed_at_ms, &r.uri))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    pub fn list_popular_feed_generators(
        &self,
        limit: usize,
        offset: usize,
    ) -> AppViewResult<Vec<FeedGenRow>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, cid, creator_did, rkey, service_did, display_name, description, description_facets_json,
                        avatar_cid, accepts_interactions, content_mode, self_labels_json, record_json,
                        like_count, created_at, indexed_at, indexed_at_ms
                 FROM feed_generators
                 ORDER BY like_count DESC, indexed_at_ms DESC, uri ASC
                 LIMIT ?1 OFFSET ?2",
            )?;
            let rows = stmt
                .query_map(params![limit as i64, offset as i64], map_feedgen_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn get_starter_pack(&self, uri: &str) -> AppViewResult<Option<StarterPackRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT uri, cid, creator_did, rkey, name, description, list_uri, feeds_json,
                        record_json, joined_all_time_count, created_at, indexed_at, indexed_at_ms
                 FROM starter_packs WHERE uri = ?1",
                params![uri],
                map_starter_pack_row,
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn get_actor_starter_packs(
        &self,
        creator_did: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> AppViewResult<(Vec<StarterPackRow>, Option<String>)> {
        let parsed = parse_time_cursor(cursor)?;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uri, cid, creator_did, rkey, name, description, list_uri, feeds_json,
                        record_json, joined_all_time_count, created_at, indexed_at, indexed_at_ms
                 FROM starter_packs WHERE creator_did = ?1
                 ORDER BY indexed_at_ms DESC, uri DESC",
            )?;
            let mut rows = stmt
                .query_map(params![creator_did], map_starter_pack_row)?
                .collect::<Result<Vec<_>, _>>()?;
            if let Some((c_ms, c_key)) = parsed {
                rows.retain(|r| {
                    r.indexed_at_ms < c_ms
                        || (r.indexed_at_ms == c_ms && r.uri.as_str() < c_key.as_str())
                });
            }
            let next_cursor = if rows.len() > limit {
                rows.truncate(limit);
                rows.last().map(|r| format_time_cursor(r.indexed_at_ms, &r.uri))
            } else {
                None
            };
            Ok((rows, next_cursor))
        })
    }

    pub fn get_labeler_service(&self, did: &str) -> AppViewResult<Option<LabelerServiceRow>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT did, uri, cid, policies_json, self_labels_json, reason_types_json,
                        subject_types_json, subject_collections_json, record_json, like_count, created_at, indexed_at
                 FROM labeler_services WHERE did = ?1",
                params![did],
                |r| {
                    Ok(LabelerServiceRow {
                        did: r.get(0)?,
                        uri: r.get(1)?,
                        cid: r.get(2)?,
                        policies_json: r.get(3)?,
                        self_labels_json: r.get(4)?,
                        reason_types_json: r.get(5)?,
                        subject_types_json: r.get(6)?,
                        subject_collections_json: r.get(7)?,
                        record_json: r.get(8)?,
                        like_count: r.get(9)?,
                        created_at: r.get(10)?,
                        indexed_at: r.get(11)?,
                    })
                },
            )
            .optional()
            .map_err(AppViewError::from)
        })
    }

    pub fn load_trending_samples(&self, since_ms: i64) -> AppViewResult<Vec<TrendingPostSample>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT author_did, tags_json, like_count + repost_count * 2 + reply_count + quote_count, created_at_ms
                 FROM posts WHERE created_at_ms >= ?1
                 ORDER BY created_at_ms DESC LIMIT 5000",
            )?;
            let rows = stmt
                .query_map(params![since_ms], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut samples = Vec::with_capacity(rows.len());
            for (did_s, tags_json, eng, ts_ms) in rows {
                let Ok(author_did) = Did::parse(&did_s) else {
                    continue;
                };
                let tags: Vec<String> = tags_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok())
                    .unwrap_or_default();
                if !tags.is_empty() {
                    samples.push(TrendingPostSample {
                        author_did,
                        tags,
                        engagement: eng.max(0) as u64,
                        created_at_ms: ts_ms,
                    });
                }
            }
            Ok(samples)
        })
    }

    pub fn count_table_rows(&self, table: &str) -> AppViewResult<i64> {
        let sql = match table {
            "posts" => "SELECT COUNT(*) FROM posts",
            "reposts" => "SELECT COUNT(*) FROM reposts",
            "likes" => "SELECT COUNT(*) FROM likes",
            "feed_generators" => "SELECT COUNT(*) FROM feed_generators",
            "threadgates" => "SELECT COUNT(*) FROM threadgates",
            "postgates" => "SELECT COUNT(*) FROM postgates",
            "actors" => "SELECT COUNT(*) FROM actors",
            "actor_statuses" => "SELECT COUNT(*) FROM actor_statuses",
            "follows" => "SELECT COUNT(*) FROM follows",
            "blocks" => "SELECT COUNT(*) FROM blocks",
            "lists" => "SELECT COUNT(*) FROM lists",
            "list_items" => "SELECT COUNT(*) FROM list_items",
            "list_blocks" => "SELECT COUNT(*) FROM list_blocks",
            "starter_packs" => "SELECT COUNT(*) FROM starter_packs",
            "verifications" => "SELECT COUNT(*) FROM verifications",
            "labeler_services" => "SELECT COUNT(*) FROM labeler_services",
            "bot_declarations" => "SELECT COUNT(*) FROM bot_declarations",
            "creation_items" => "SELECT COUNT(*) FROM creation_items",
            "actor_links" => "SELECT COUNT(*) FROM actor_links",
            _ => return Err(AppViewError::InvalidRequest(format!("unknown table '{table}'"))),
        };
        self.with_conn(|conn| {
            let count: i64 = conn.query_row(sql, [], |r| r.get(0))?;
            Ok(count)
        })
    }
}

fn map_actor_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ActorRow> {
    Ok(ActorRow {
        did: r.get(0)?,
        handle: r.get(1)?,
        active: r.get::<_, i64>(2)? != 0,
        status: r.get(3)?,
        latest_rev: r.get(4)?,
        display_name: r.get(5)?,
        description: r.get(6)?,
        pronouns: r.get(7)?,
        website: r.get(8)?,
        avatar_cid: r.get(9)?,
        banner_cid: r.get(10)?,
        pinned_post_uri: r.get(11)?,
        pinned_post_cid: r.get(12)?,
        joined_via_starter_pack_uri: r.get(13)?,
        joined_via_starter_pack_cid: r.get(14)?,
        self_labels_json: r.get(15)?,
        profile_created_at: r.get(16)?,
        profile_indexed_at: r.get(17)?,
        followers_count: r.get(18)?,
        follows_count: r.get(19)?,
        posts_count: r.get(20)?,
        lists_count: r.get(21)?,
        feedgens_count: r.get(22)?,
        starter_packs_count: r.get(23)?,
        is_labeler: r.get::<_, i64>(24)? != 0,
        chat_allow_incoming: r.get(25)?,
        notif_allow_subscriptions: r.get(26)?,
        is_bot: r.get::<_, i64>(27)? != 0,
        indexed_at: r.get(28)?,
    })
}

fn map_post_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PostRow> {
    Ok(PostRow {
        uri: r.get(0)?,
        cid: r.get(1)?,
        author_did: r.get(2)?,
        rkey: r.get(3)?,
        text: r.get(4)?,
        record_json: r.get(5)?,
        reply_root_uri: r.get(6)?,
        reply_root_cid: r.get(7)?,
        reply_parent_uri: r.get(8)?,
        reply_parent_cid: r.get(9)?,
        quote_uri: r.get(10)?,
        quote_cid: r.get(11)?,
        has_media: r.get::<_, i64>(12)? != 0,
        has_video: r.get::<_, i64>(13)? != 0,
        langs_json: r.get(14)?,
        tags_json: r.get(15)?,
        mentions_json: r.get(16)?,
        self_labels_json: r.get(17)?,
        created_at: r.get(18)?,
        created_at_ms: r.get(19)?,
        indexed_at: r.get(20)?,
        indexed_at_ms: r.get(21)?,
        reply_count: r.get(22)?,
        repost_count: r.get(23)?,
        like_count: r.get(24)?,
        quote_count: r.get(25)?,
        bookmark_count: r.get(26)?,
    })
}

fn map_list_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ListRow> {
    Ok(ListRow {
        uri: r.get(0)?,
        cid: r.get(1)?,
        creator_did: r.get(2)?,
        rkey: r.get(3)?,
        purpose: r.get(4)?,
        name: r.get(5)?,
        description: r.get(6)?,
        description_facets_json: r.get(7)?,
        avatar_cid: r.get(8)?,
        self_labels_json: r.get(9)?,
        record_json: r.get(10)?,
        list_item_count: r.get(11)?,
        created_at: r.get(12)?,
        indexed_at: r.get(13)?,
        indexed_at_ms: r.get(14)?,
    })
}

fn map_feedgen_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<FeedGenRow> {
    Ok(FeedGenRow {
        uri: r.get(0)?,
        cid: r.get(1)?,
        creator_did: r.get(2)?,
        rkey: r.get(3)?,
        service_did: r.get(4)?,
        display_name: r.get(5)?,
        description: r.get(6)?,
        description_facets_json: r.get(7)?,
        avatar_cid: r.get(8)?,
        accepts_interactions: r.get::<_, i64>(9)? != 0,
        content_mode: r.get(10)?,
        self_labels_json: r.get(11)?,
        record_json: r.get(12)?,
        like_count: r.get(13)?,
        created_at: r.get(14)?,
        indexed_at: r.get(15)?,
        indexed_at_ms: r.get(16)?,
    })
}

fn map_starter_pack_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StarterPackRow> {
    Ok(StarterPackRow {
        uri: r.get(0)?,
        cid: r.get(1)?,
        creator_did: r.get(2)?,
        rkey: r.get(3)?,
        name: r.get(4)?,
        description: r.get(5)?,
        list_uri: r.get(6)?,
        feeds_json: r.get(7)?,
        record_json: r.get(8)?,
        joined_all_time_count: r.get(9)?,
        created_at: r.get(10)?,
        indexed_at: r.get(11)?,
        indexed_at_ms: r.get(12)?,
    })
}
