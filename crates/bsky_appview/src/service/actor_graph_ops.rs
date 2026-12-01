//! All `app.bsky.actor.*`, `app.fabushi.bot.*`, and `app.bsky.graph.*` operations on [`AppViewService`].

use std::collections::HashSet;
use std::str::FromStr;

use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::actor::{ProfileView, ProfileViewBasic, ProfileViewDetailed};
use atproto_core::lexicon::app_bsky::graph::{
    ListItemView, NotFoundActor, Relationship, RelationshipResult, StarterPackViewBasic,
};
use atproto_core::lexicon::fabushi_bot::BotDeclaration;
use atproto_core::syntax::{AtIdentifier, AtUri, Datetime, Did};

use crate::error::{AppViewError, AppViewResult};
use crate::labelers::AcceptedLabeler;
use crate::safety::resolve_block_status;
use crate::service::AppViewService;
use crate::store::parse_offset_cursor;
use crate::types::{
    BotDeclarationView, GetActorStarterPacksOutput, GetBlocksOutput, GetBotDeclarationOutput,
    GetFollowersOutput, GetFollowsOutput, GetKnownFollowersOutput, GetListBlocksOutput,
    GetListMutesOutput, GetListOutput, GetListsOutput, GetMutesOutput, GetProfilesOutput,
    GetRelationshipsOutput, GetStarterPackOutput, GetStarterPacksOutput,
    GetSuggestedFollowsByActorOutput, GetSuggestionsOutput, MuteActorInput, SearchActorsOutput,
    SearchActorsTypeaheadOutput, SearchStarterPacksOutput,
};

impl AppViewService {
    // -----------------------------------------------------------------------
    // app.bsky.actor.* & app.fabushi.bot.* (6 endpoints)
    // -----------------------------------------------------------------------

    /// `app.bsky.actor.getProfile`.
    pub async fn get_profile(
        &self,
        actor: &AtIdentifier,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<(ProfileViewDetailed, Did)> {
        let did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        if self.inner.store.get_actor(did.as_str())?.is_none() {
            return Err(AppViewError::ActorNotFound(format!(
                "actor '{actor}' not found"
            )));
        }
        let subjects = vec![did.to_string()];
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        if label_ctx.is_redacted(did.as_str()) {
            return Err(AppViewError::ActorNotFound(format!(
                "actor '{actor}' is unavailable"
            )));
        }
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let profile = ctx
            .hydrate_profile_detailed(did.as_str())?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        Ok((profile, did))
    }

    /// `app.bsky.actor.getProfiles` (`1..=25` actors).
    pub async fn get_profiles(
        &self,
        actors: &[AtIdentifier],
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetProfilesOutput> {
        if actors.is_empty() || actors.len() > 25 {
            return Err(AppViewError::InvalidRequest(format!(
                "actors count {} must be in 1..=25",
                actors.len()
            )));
        }
        let mut dids = Vec::new();
        for ident in actors {
            if let Some(did) = self.inner.store.resolve_actor_did(ident)? {
                dids.push(did.to_string());
            }
        }
        let label_ctx = self.build_label_context(accepted_labelers, &dids).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut profiles = Vec::new();
        for did in dids {
            if !label_ctx.is_redacted(&did)
                && let Some(p) = ctx.hydrate_profile_detailed(&did)?
            {
                profiles.push(p);
            }
        }
        Ok(GetProfilesOutput { profiles })
    }

    /// `app.bsky.actor.searchActors`.
    pub async fn search_actors(
        &self,
        q: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<SearchActorsOutput> {
        let limit = Self::validate_limit(limit, 25, 100)?;
        let offset = parse_offset_cursor(cursor)?;
        let trimmed = q.trim();
        let has_bot_op = trimmed
            .split_whitespace()
            .any(|t| t.eq_ignore_ascii_case("kind:bot") || t.eq_ignore_ascii_case("is:bot"));
        let (only_bots, clean_q) = if has_bot_op {
            let cleaned: String = trimmed
                .split_whitespace()
                .filter(|t| !t.eq_ignore_ascii_case("kind:bot") && !t.eq_ignore_ascii_case("is:bot"))
                .collect::<Vec<_>>()
                .join(" ");
            (true, cleaned)
        } else {
            (false, trimmed.to_owned())
        };

        let mut candidate_dids =
            self.inner
                .search
                .search_actors(&clean_q, only_bots, limit + 1, offset)?;
        if offset == 0 && !only_bots && !clean_q.is_empty() {
            let prefix_hits = self.inner.store.search_actors_prefix(&clean_q, limit + 1)?;
            let mut seen: HashSet<String> = candidate_dids.iter().cloned().collect();
            for d in prefix_hits {
                if seen.insert(d.clone()) {
                    candidate_dids.push(d);
                }
            }
        }

        let has_more = candidate_dids.len() > limit;
        candidate_dids.truncate(limit);

        let label_ctx = self
            .build_label_context(accepted_labelers, &candidate_dids)
            .await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut actors: Vec<ProfileView> = Vec::new();
        for d in &candidate_dids {
            if !label_ctx.is_redacted(d)
                && let Some(p) = ctx.hydrate_profile(d)?
            {
                actors.push(p);
            }
        }
        let next_cursor = if has_more {
            Some((offset + actors.len()).to_string())
        } else {
            None
        };
        Ok(SearchActorsOutput {
            cursor: next_cursor,
            actors,
        })
    }

    /// `app.bsky.actor.searchActorsTypeahead` (clamps positive limit to `<= 100`).
    pub async fn search_actors_typeahead(
        &self,
        q: &str,
        limit: Option<i64>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<SearchActorsTypeaheadOutput> {
        let limit = match limit {
            None => 10usize,
            Some(v) if v <= 0 => {
                return Err(AppViewError::InvalidRequest(format!(
                    "limit {v} must be positive"
                )));
            }
            Some(v) => (v as usize).min(100),
        };
        let mut dids = self.inner.store.search_actors_prefix(q, limit)?;
        if dids.len() < limit && !q.trim().is_empty() {
            let mut seen: HashSet<String> = dids.iter().cloned().collect();
            for d in self.inner.search.search_actors(q, false, limit, 0)? {
                if seen.insert(d.clone()) {
                    dids.push(d);
                    if dids.len() == limit {
                        break;
                    }
                }
            }
        }
        let label_ctx = self.build_label_context(accepted_labelers, &dids).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut actors: Vec<ProfileViewBasic> = Vec::new();
        for d in &dids {
            if !label_ctx.is_redacted(d)
                && let Some(p) = ctx.hydrate_profile_basic(d)?
            {
                actors.push(p);
            }
        }
        Ok(SearchActorsTypeaheadOutput { actors })
    }

    /// `app.bsky.actor.getSuggestions`.
    pub async fn get_suggestions(
        &self,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetSuggestionsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let offset = parse_offset_cursor(cursor)?;
        let rows = self
            .inner
            .store
            .list_actors_by_popularity(limit + 25, offset)?;
        let dids: Vec<String> = rows.iter().map(|r| r.did.clone()).collect();
        let label_ctx = self.build_label_context(accepted_labelers, &dids).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);

        let mut actors = Vec::new();
        for row in &rows {
            if let Some(v) = viewer {
                if v.as_str() == row.did {
                    continue;
                }
                if resolve_block_status(&self.inner.store, v, &row.did)?.is_blocked() {
                    continue;
                }
                if self
                    .inner
                    .store
                    .find_follow_uri(v.as_str(), &row.did)?
                    .is_some()
                {
                    continue;
                }
            }
            if !label_ctx.is_redacted(&row.did) {
                actors.push(ctx.actor_to_profile_view(row)?);
                if actors.len() == limit {
                    break;
                }
            }
        }
        let next_cursor = if rows.len() > limit && actors.len() == limit {
            Some((offset + actors.len()).to_string())
        } else {
            None
        };
        Ok(GetSuggestionsOutput {
            cursor: next_cursor,
            actors,
            rec_id: None,
        })
    }

    /// `app.fabushi.bot.getDeclaration` — retrieves an AI Bot's ATProto declaration record.
    pub fn get_bot_declaration(
        &self,
        actor: &AtIdentifier,
    ) -> AppViewResult<GetBotDeclarationOutput> {
        let did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        let row = self
            .inner
            .store
            .get_bot_declaration(did.as_str())?
            .ok_or_else(|| {
                AppViewError::NotFound(format!("bot declaration not found for '{did}'"))
            })?;
        let uri = AtUri::parse(&row.uri)?;
        let cid = CidV1::from_str(&row.cid)?;
        let declaration: BotDeclaration = serde_json::from_str(&row.record_json)?;
        let indexed_at = Datetime::parse(&row.indexed_at).unwrap_or_else(|_| Datetime::now());
        Ok(GetBotDeclarationOutput {
            declaration: BotDeclarationView {
                uri,
                cid,
                did,
                declaration,
                indexed_at,
            },
        })
    }

    // -----------------------------------------------------------------------
    // app.bsky.graph.* (21 endpoints)
    // -----------------------------------------------------------------------

    pub async fn get_followers(
        &self,
        actor: &AtIdentifier,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetFollowersOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        let (follower_dids, next_cursor) =
            self.inner.store.get_followers(did.as_str(), limit, cursor)?;
        let mut subjects = follower_dids.clone();
        subjects.push(did.to_string());
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let subject = ctx.hydrate_profile_or_stub(did.as_str())?;
        let mut followers = Vec::with_capacity(follower_dids.len());
        for f in follower_dids {
            followers.push(ctx.hydrate_profile_or_stub(&f)?);
        }
        Ok(GetFollowersOutput {
            subject,
            cursor: next_cursor,
            followers,
        })
    }

    pub async fn get_follows(
        &self,
        actor: &AtIdentifier,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetFollowsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        let (follow_dids, next_cursor) =
            self.inner.store.get_follows(did.as_str(), limit, cursor)?;
        let mut subjects = follow_dids.clone();
        subjects.push(did.to_string());
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let subject = ctx.hydrate_profile_or_stub(did.as_str())?;
        let mut follows = Vec::with_capacity(follow_dids.len());
        for f in follow_dids {
            follows.push(ctx.hydrate_profile_or_stub(&f)?);
        }
        Ok(GetFollowsOutput {
            subject,
            cursor: next_cursor,
            follows,
        })
    }

    pub async fn get_known_followers(
        &self,
        actor: &AtIdentifier,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetKnownFollowersOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        let (known_dids, _total, next_cursor) =
            self.inner
                .store
                .get_known_followers(viewer.as_str(), did.as_str(), limit, cursor)?;
        let mut subjects = known_dids.clone();
        subjects.push(did.to_string());
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);
        let subject = ctx.hydrate_profile_or_stub(did.as_str())?;
        let mut followers = Vec::with_capacity(known_dids.len());
        for f in known_dids {
            followers.push(ctx.hydrate_profile_or_stub(&f)?);
        }
        Ok(GetKnownFollowersOutput {
            subject,
            cursor: next_cursor,
            followers,
        })
    }

    /// `app.bsky.graph.getRelationships` (`others.len() <= 30`).
    pub fn get_relationships(
        &self,
        actor: &AtIdentifier,
        others: &[AtIdentifier],
    ) -> AppViewResult<GetRelationshipsOutput> {
        if others.len() > 30 {
            return Err(AppViewError::InvalidRequest(format!(
                "others count {} exceeds maximum 30",
                others.len()
            )));
        }
        let actor_did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;

        let mut relationships = Vec::with_capacity(others.len());
        for other in others {
            let Some(other_did) = self.inner.store.resolve_actor_did(other)? else {
                relationships.push(RelationshipResult::NotFoundActor(NotFoundActor {
                    actor: other.clone(),
                    not_found: true,
                }));
                continue;
            };
            if self.inner.store.get_actor(other_did.as_str())?.is_none() {
                relationships.push(RelationshipResult::NotFoundActor(NotFoundActor {
                    actor: other.clone(),
                    not_found: true,
                }));
                continue;
            }
            let following = self
                .inner
                .store
                .find_follow_uri(actor_did.as_str(), other_did.as_str())?
                .and_then(|u| AtUri::parse(&u).ok());
            let followed_by = self
                .inner
                .store
                .find_follow_uri(other_did.as_str(), actor_did.as_str())?
                .and_then(|u| AtUri::parse(&u).ok());
            let blocking = self
                .inner
                .store
                .find_direct_block_uri(actor_did.as_str(), other_did.as_str())?
                .and_then(|u| AtUri::parse(&u).ok());
            let blocked_by = self
                .inner
                .store
                .find_direct_block_uri(other_did.as_str(), actor_did.as_str())?
                .and_then(|u| AtUri::parse(&u).ok());
            let blocking_by_list = self
                .inner
                .store
                .find_modlist_block(actor_did.as_str(), other_did.as_str())?
                .and_then(|(_, lu)| AtUri::parse(&lu).ok());
            let blocked_by_list = self
                .inner
                .store
                .find_modlist_block(other_did.as_str(), actor_did.as_str())?
                .and_then(|(_, lu)| AtUri::parse(&lu).ok());

            relationships.push(RelationshipResult::Relationship(Relationship {
                did: other_did,
                following,
                followed_by,
                blocking,
                blocked_by,
                blocking_by_list,
                blocked_by_list,
            }));
        }

        Ok(GetRelationshipsOutput {
            actor: Some(actor_did),
            relationships,
        })
    }

    pub async fn get_lists(
        &self,
        actor: &AtIdentifier,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetListsOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        let (rows, next_cursor) =
            self.inner
                .store
                .get_lists_by_actor(did.as_str(), limit, cursor)?;
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| [r.uri.clone(), r.creator_did.clone()])
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut lists = Vec::with_capacity(rows.len());
        for r in &rows {
            lists.push(ctx.hydrate_list(r)?);
        }
        Ok(GetListsOutput {
            cursor: next_cursor,
            lists,
        })
    }

    pub async fn get_list(
        &self,
        list_uri: &AtUri,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetListOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let row = self
            .inner
            .store
            .get_list(list_uri.as_str())?
            .ok_or_else(|| AppViewError::UnknownList(format!("list '{list_uri}' not found")))?;
        let (item_rows, next_cursor) =
            self.inner
                .store
                .get_list_items(list_uri.as_str(), limit, cursor)?;
        let mut subjects: Vec<String> = item_rows.iter().map(|i| i.subject_did.clone()).collect();
        subjects.push(row.uri.clone());
        subjects.push(row.creator_did.clone());
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let list = ctx.hydrate_list(&row)?;
        let mut items = Vec::with_capacity(item_rows.len());
        for item in item_rows {
            if let Ok(item_uri) = AtUri::parse(&item.uri) {
                let subject = ctx.hydrate_profile_or_stub(&item.subject_did)?;
                items.push(ListItemView {
                    uri: item_uri,
                    subject,
                });
            }
        }
        Ok(GetListOutput {
            cursor: next_cursor,
            list,
            items,
        })
    }

    pub async fn get_blocks(
        &self,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetBlocksOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (dids, next_cursor) =
            self.inner
                .store
                .list_direct_blocks(viewer.as_str(), limit, cursor)?;
        let label_ctx = self.build_label_context(accepted_labelers, &dids).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);
        let mut blocks = Vec::with_capacity(dids.len());
        for d in dids {
            blocks.push(ctx.hydrate_profile_or_stub(&d)?);
        }
        Ok(GetBlocksOutput {
            cursor: next_cursor,
            blocks,
        })
    }

    pub async fn get_list_blocks(
        &self,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetListBlocksOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (list_uris, next_cursor) =
            self.inner
                .store
                .list_blocked_lists(viewer.as_str(), limit, cursor)?;
        let label_ctx = self.build_label_context(accepted_labelers, &list_uris).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);
        let mut lists = Vec::new();
        for lu in list_uris {
            if let Some(row) = self.inner.store.get_list(&lu)? {
                lists.push(ctx.hydrate_list(&row)?);
            }
        }
        Ok(GetListBlocksOutput {
            cursor: next_cursor,
            lists,
        })
    }

    pub async fn get_mutes(
        &self,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetMutesOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (dids, next_cursor) = self.inner.store.list_muted_actors(viewer, limit, cursor)?;
        let label_ctx = self.build_label_context(accepted_labelers, &dids).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);
        let mut mutes = Vec::with_capacity(dids.len());
        for d in dids {
            mutes.push(ctx.hydrate_profile_or_stub(&d)?);
        }
        Ok(GetMutesOutput {
            cursor: next_cursor,
            mutes,
        })
    }

    pub async fn get_list_mutes(
        &self,
        viewer: &Did,
        limit: Option<i64>,
        cursor: Option<&str>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetListMutesOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let (list_uris, next_cursor) = self.inner.store.list_muted_lists(viewer, limit, cursor)?;
        let label_ctx = self.build_label_context(accepted_labelers, &list_uris).await?;
        let ctx = self.hydration_ctx(Some(viewer), &label_ctx);
        let mut lists = Vec::new();
        for lu in list_uris {
            if let Some(row) = self.inner.store.get_list(&lu)? {
                lists.push(ctx.hydrate_list(&row)?);
            }
        }
        Ok(GetListMutesOutput {
            cursor: next_cursor,
            lists,
        })
    }

    pub fn mute_actor(&self, viewer: &Did, input: &MuteActorInput) -> AppViewResult<()> {
        let target = self
            .inner
            .store
            .resolve_actor_did(&input.actor)?
            .ok_or_else(|| {
                AppViewError::ActorNotFound(format!("actor '{}' not found", input.actor))
            })?;
        self.inner.store.mute_actor(
            viewer,
            &target,
            input.only_reposts.unwrap_or(false),
            input.only_quoteposts.unwrap_or(false),
        )
    }

    pub fn unmute_actor(&self, viewer: &Did, actor: &AtIdentifier) -> AppViewResult<()> {
        let target = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        self.inner.store.unmute_actor(viewer, &target)
    }

    pub fn mute_actor_list(&self, viewer: &Did, list_uri: &AtUri) -> AppViewResult<()> {
        self.inner.store.mute_list(viewer, list_uri)
    }

    pub fn unmute_actor_list(&self, viewer: &Did, list_uri: &AtUri) -> AppViewResult<()> {
        self.inner.store.unmute_list(viewer, list_uri)
    }

    pub fn mute_thread(&self, viewer: &Did, root_uri: &AtUri) -> AppViewResult<()> {
        self.inner.store.mute_thread(viewer, root_uri)
    }

    pub fn unmute_thread(&self, viewer: &Did, root_uri: &AtUri) -> AppViewResult<()> {
        self.inner.store.unmute_thread(viewer, root_uri)
    }

    pub async fn get_starter_pack(
        &self,
        uri: &AtUri,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetStarterPackOutput> {
        let row = self
            .inner
            .store
            .get_starter_pack(uri.as_str())?
            .ok_or_else(|| AppViewError::NotFound(format!("starter pack '{uri}' not found")))?;
        let subjects = vec![row.uri.clone(), row.creator_did.clone()];
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let starter_pack = ctx.hydrate_starter_pack(&row)?;
        Ok(GetStarterPackOutput { starter_pack })
    }

    pub async fn get_starter_packs(
        &self,
        uris: &[AtUri],
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetStarterPacksOutput> {
        if uris.is_empty() || uris.len() > 25 {
            return Err(AppViewError::InvalidRequest(format!(
                "uris count {} must be in 1..=25",
                uris.len()
            )));
        }
        let mut rows = Vec::new();
        for u in uris {
            if let Some(row) = self.inner.store.get_starter_pack(u.as_str())? {
                rows.push(row);
            }
        }
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| [r.uri.clone(), r.creator_did.clone()])
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut starter_packs: Vec<StarterPackViewBasic> = Vec::with_capacity(rows.len());
        for r in &rows {
            starter_packs.push(ctx.hydrate_starter_pack_basic(r)?);
        }
        Ok(GetStarterPacksOutput { starter_packs })
    }

    pub async fn get_actor_starter_packs(
        &self,
        actor: &AtIdentifier,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetActorStarterPacksOutput> {
        let limit = Self::validate_limit(limit, 50, 100)?;
        let did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        let (rows, next_cursor) =
            self.inner
                .store
                .get_actor_starter_packs(did.as_str(), limit, cursor)?;
        let subjects: Vec<String> = rows
            .iter()
            .flat_map(|r| [r.uri.clone(), r.creator_did.clone()])
            .collect();
        let label_ctx = self.build_label_context(accepted_labelers, &subjects).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut starter_packs = Vec::with_capacity(rows.len());
        for r in &rows {
            starter_packs.push(ctx.hydrate_starter_pack_basic(r)?);
        }
        Ok(GetActorStarterPacksOutput {
            cursor: next_cursor,
            starter_packs,
        })
    }

    pub async fn search_starter_packs(
        &self,
        q: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<SearchStarterPacksOutput> {
        let limit = Self::validate_limit(limit, 25, 100)?;
        let offset = parse_offset_cursor(cursor)?;
        let mut uris = self.inner.search.search_starter_packs(q, limit + 1, offset)?;
        let has_more = uris.len() > limit;
        uris.truncate(limit);
        let label_ctx = self.build_label_context(accepted_labelers, &uris).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut starter_packs = Vec::new();
        for u in &uris {
            if let Some(row) = self.inner.store.get_starter_pack(u)? {
                starter_packs.push(ctx.hydrate_starter_pack_basic(&row)?);
            }
        }
        Ok(SearchStarterPacksOutput {
            cursor: if has_more {
                Some((offset + starter_packs.len()).to_string())
            } else {
                None
            },
            starter_packs,
        })
    }

    pub async fn get_suggested_follows_by_actor(
        &self,
        actor: &AtIdentifier,
        viewer: Option<&Did>,
        accepted_labelers: Vec<AcceptedLabeler>,
    ) -> AppViewResult<GetSuggestedFollowsByActorOutput> {
        let seed_did = self
            .inner
            .store
            .resolve_actor_did(actor)?
            .ok_or_else(|| AppViewError::ActorNotFound(format!("actor '{actor}' not found")))?;
        // 1-hop follows of the seed actor + popularity fallback.
        let (mut cand_dids, _) = self.inner.store.get_follows(seed_did.as_str(), 20, None)?;
        let mut is_fallback = false;
        if cand_dids.is_empty() {
            is_fallback = true;
            for row in self.inner.store.list_actors_by_popularity(20, 0)? {
                if row.did != seed_did.as_str() {
                    cand_dids.push(row.did);
                }
            }
        }
        let label_ctx = self.build_label_context(accepted_labelers, &cand_dids).await?;
        let ctx = self.hydration_ctx(viewer, &label_ctx);
        let mut suggestions = Vec::new();
        for d in cand_dids {
            if viewer.is_some_and(|v| v.as_str() == d) {
                continue;
            }
            if !label_ctx.is_redacted(&d)
                && let Some(p) = ctx.hydrate_profile(&d)?
            {
                suggestions.push(p);
            }
        }
        Ok(GetSuggestedFollowsByActorOutput {
            suggestions,
            is_fallback: Some(is_fallback),
            rec_id: None,
        })
    }
}
