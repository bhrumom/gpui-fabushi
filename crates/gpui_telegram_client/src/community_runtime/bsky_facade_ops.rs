//! Dual online-first + local-SQLite-fallback Bluesky / ATProto facade methods on
//! `CommunityClientFacade` (`BSKY-F20`), including 3-mode Act-As-Bot bridge and
//! `Atproto-Repo-Rev` Read-After-Write tracking.

use super::bsky_local_store::{next_local_tid, now_datetime, CreateBskyPostOptions};
use super::{CommunityClientFacade, CommunityRuntimeMode, LocalCommunityRuntime, TIMEOUT_BACKOFF_SECS};
use crate::net::api_atproto::{
    extract_bsky_facets, resolve_atproto_base_url, AcceptLabelerSpec, AtProtoApiError,
    AtProtoAuth, AtProtoClient, AtProtoRequestOptions, AtProtoSessionState, CreateDraftInput,
    CreateDraftOutput, DeleteDraftInput, DraftWithId, GetActorLikesOutput, GetActorStarterPacksOutput,
    GetAuthorFeedOutput, GetBlocksOutput, GetBotDeclarationOutput, GetFeedGeneratorsOutput,
    GetFeedOutput, GetFollowersOutput, GetFollowsOutput, GetGroupedNotificationsOutput,
    GetKnownFollowersOutput, GetLabelerServicesOutput, GetLikesOutput, GetListFeedOutput,
    GetListOutput, GetListsOutput, GetMutesOutput, GetPopularFeedGeneratorsOutput,
    GetPostThreadOutput, GetPostsOutput, GetProfilesOutput, GetQuotesOutput,
    GetRelationshipsOutput, GetRepostedByOutput, GetStarterPacksOutput, GetSuggestedFeedsOutput,
    GetSuggestionsOutput, GetTimelineOutput, GetTrendingTopicsOutput, JetstreamStream,
    JetstreamSubscribeOptions, MuteActorInput, MuteThreadInput, OzoneQueryEventsParams,
    OzoneQueryStatusesParams, SearchActorsOutput, SearchActorsTypeaheadOutput, SearchPostsOutput,
    SearchPostsParams, UpdateDraftInput, XrpcResponse,
};
use crate::net::api_community::validate_and_normalize_actor_id;
use atproto_core::cid::CidV1;
use atproto_core::lexicon::app_bsky::actor::{
    GetPreferencesOutput, Preferences, ProfileRecord, ProfileViewDetailed, PutPreferencesInput,
};
use atproto_core::lexicon::app_bsky::bookmark::{
    CreateBookmarkInput, DeleteBookmarkInput, GetBookmarksOutput,
};
use atproto_core::lexicon::app_bsky::draft::{Draft, GetDraftsOutput};
use atproto_core::lexicon::app_bsky::feed::{
    LikeRecord, PostRecord, PostView, PostgateRecord, ReplyRef, RepostRecord,
    SendInteractionsInput, ThreadgateRecord,
};
use atproto_core::lexicon::app_bsky::graph::{BlockRecord, FollowRecord};
use atproto_core::lexicon::app_bsky::notification::{
    GetUnreadCountOutput, ListNotificationsOutput, UpdateSeenInput,
};
use atproto_core::lexicon::app_bsky::unspecced::GetTrendsOutput;
use atproto_core::lexicon::com_atproto::label::QueryLabelsOutput;
use atproto_core::lexicon::com_atproto::moderation::{CreateReportInput, CreateReportOutput};
use atproto_core::lexicon::com_atproto::repo::{
    ApplyWriteOp, ApplyWritesInput, CreateRecordInput, DeleteRecordInput, PutRecordInput,
    StrongRef, UploadBlobOutput,
};
use atproto_core::lexicon::com_atproto::server::{
    AppPassword, CreateAccountInput, CreateAccountOutput, CreateAppPasswordInput,
    CreateSessionInput, CreateSessionOutput, GetServiceAuthOutput, GetSessionOutput,
    ListAppPasswordsOutput, RefreshSessionOutput, RevokeAppPasswordInput,
};
use atproto_core::lexicon::tools_ozone::moderation::{
    EmitEventInput, ModEventView, QueryEventsOutput, QueryStatusesOutput,
};
use atproto_core::lexicon::tools_ozone::server::GetCapabilitiesOutput;
use atproto_core::lexicon::tools_ozone::team::ListMembersOutput;
use atproto_core::syntax::{AtIdentifier, AtUri, Did, Nsid, RecordKey, Tid};
use gpui_telegram_core::error::{Result, TelegramError};
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl CommunityClientFacade {
    /// Returns an `AtProtoClient` bound to this facade's `HttpClient`, optional base URL override,
    /// shared managed PDS session, refresh mutex, and default `atproto-accept-labelers` header.
    pub fn atproto_client(&self) -> AtProtoClient {
        let base_override = self.inner.atproto_base_url.read().clone();
        let labelers = self.inner.accepted_labelers.read().clone();
        let default_opts = AtProtoRequestOptions {
            atproto_proxy: None,
            accept_labelers: (!labelers.is_empty()).then_some(labelers),
            act_as_actor_id: None,
        };
        AtProtoClient::with_shared_state(
            self.inner.http_client.clone(),
            base_override,
            Arc::clone(&self.inner.atproto_session),
            Arc::clone(&self.inner.atproto_refresh_lock),
            default_opts,
        )
    }

    pub fn atproto_service_url(&self) -> String {
        let over = self.inner.atproto_base_url.read().clone();
        resolve_atproto_base_url(over.as_deref(), &self.inner.http_client.base_url)
    }

    pub fn set_atproto_service_url(&self, url: Option<String>) {
        let cleaned = url
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .map(|u| crate::config::ClientConfig::normalize_url(&u));
        *self.inner.atproto_base_url.write() = cleaned;
        self.inner
            .remote_atproto_verified
            .store(false, Ordering::SeqCst);
    }

    pub fn atproto_session(&self) -> Option<AtProtoSessionState> {
        self.inner.atproto_session.read().clone()
    }

    pub fn set_atproto_session(&self, session: Option<AtProtoSessionState>) {
        if let Some(ref s) = session {
            if let Some(ref rev) = s.last_repo_rev {
                *self.inner.last_repo_rev.write() = Some(rev.clone());
            }
            let _ = self.inner.local.bsky_save_session_local(s);
        } else {
            *self.inner.last_repo_rev.write() = None;
            let _ = self.inner.local.bsky_clear_sessions_local();
        }
        *self.inner.atproto_session.write() = session;
    }

    pub fn accepted_labelers(&self) -> Vec<AcceptLabelerSpec> {
        self.inner.accepted_labelers.read().clone()
    }

    pub fn set_accepted_labelers(&self, labelers: Vec<AcceptLabelerSpec>) -> Result<()> {
        if labelers.len() > crate::net::api_atproto::MAX_ACCEPT_LABELERS {
            return Err(TelegramError::Validation(format!(
                "Maximum {} subscribed labelers allowed",
                crate::net::api_atproto::MAX_ACCEPT_LABELERS
            )));
        }
        *self.inner.accepted_labelers.write() = labelers;
        Ok(())
    }

    pub fn last_repo_rev(&self) -> Option<String> {
        self.inner.last_repo_rev.read().clone().or_else(|| {
            self.inner
                .atproto_session
                .read()
                .as_ref()
                .and_then(|s| s.last_repo_rev.clone())
        })
    }

    fn record_last_repo_rev(&self, rev: Option<&str>) {
        let Some(r) = rev.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        *self.inner.last_repo_rev.write() = Some(r.to_string());
        if let Some(sess) = self.inner.atproto_session.write().as_mut() {
            sess.last_repo_rev = Some(r.to_string());
        }
    }

    /// Resolves effective 3-mode + native ATProto authentication for an outgoing XRPC call.
    /// Does NOT mutate shared `active_actor_id`.
    pub fn bsky_resolve_auth(&self, explicit_act_as: Option<&str>) -> AtProtoAuth {
        let effective_actor = self.effective_act_as(explicit_act_as);
        let trimmed_actor = effective_actor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let human_token = self.current_token();

        if let Some(actor_id) = trimmed_actor {
            if actor_id.starts_with("b:") {
                if let Some(tok) = human_token {
                    return AtProtoAuth::ActAsOwnedActor {
                        human_token: tok,
                        actor_id: actor_id.to_string(),
                    };
                }
                // Never silently degrade an explicit bot actor `b:*` to the Human's AccessJwt
                // when no human_token is present; fail closed as Anonymous.
                return AtProtoAuth::Anonymous;
            }
        }
        if let Some(sess) = self.inner.atproto_session.read().as_ref() {
            return AtProtoAuth::AccessJwt(sess.access_jwt.clone());
        }
        if let Some(tok) = human_token {
            if let Some(actor_id) = explicit_act_as.map(str::trim).filter(|s| !s.is_empty()) {
                return AtProtoAuth::ActAsOwnedActor {
                    human_token: tok,
                    actor_id: actor_id.to_string(),
                };
            }
            return AtProtoAuth::HumanBearer(tok);
        }
        AtProtoAuth::Anonymous
    }

    /// Constructs Mode 3 direct `Authorization: Bot <bot_token>` authentication.
    pub fn bsky_direct_bot_call_auth(bot_token: &str, actor_id: Option<&str>) -> AtProtoAuth {
        AtProtoAuth::DirectBotToken {
            bot_token: bot_token.to_string(),
            actor_id: actor_id.map(str::to_string),
        }
    }
}

impl CommunityClientFacade {
    pub(crate) async fn execute_atproto_with_fallback<T, RemoteFut, LocalFn>(
        &self,
        allow_downgrade_on_404: bool,
        explicit_act_as: Option<&str>,
        remote_call: impl FnOnce(AtProtoClient, AtProtoAuth) -> RemoteFut,
        local_call: LocalFn,
    ) -> Result<T>
    where
        T: Send + 'static,
        RemoteFut: Future<Output = std::result::Result<XrpcResponse<T>, AtProtoApiError>> + Send,
        LocalFn: FnOnce(Arc<LocalCommunityRuntime>, Option<String>) -> Result<T> + Send + 'static,
    {
        self.execute_atproto_with_fallback_tagged(
            allow_downgrade_on_404,
            explicit_act_as,
            remote_call,
            local_call,
        )
        .await
        .map(|(val, _was_online, _epoch)| val)
    }

    pub(crate) async fn execute_atproto_with_fallback_tagged<T, RemoteFut, LocalFn>(
        &self,
        allow_downgrade_on_404: bool,
        explicit_act_as: Option<&str>,
        remote_call: impl FnOnce(AtProtoClient, AtProtoAuth) -> RemoteFut,
        local_call: LocalFn,
    ) -> Result<(T, bool, u64)>
    where
        T: Send + 'static,
        RemoteFut: Future<Output = std::result::Result<XrpcResponse<T>, AtProtoApiError>> + Send,
        LocalFn: FnOnce(Arc<LocalCommunityRuntime>, Option<String>) -> Result<T> + Send + 'static,
    {
        let start_epoch = self.inner.session_epoch.load(Ordering::SeqCst);
        let act_as = self.effective_act_as(explicit_act_as);
        let force_local = self.inner.force_local.load(Ordering::SeqCst);
        let in_timeout_backoff = self
            .inner
            .timeout_backoff_until
            .read()
            .is_some_and(|until| until > Instant::now());

        if !force_local && !in_timeout_backoff {
            let client = self.atproto_client();
            let auth = self.bsky_resolve_auth(explicit_act_as);
            match remote_call(client, auth).await {
                Ok(resp) => {
                    if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
                        *self.inner.mode.write() = CommunityRuntimeMode::Online;
                        self.inner
                            .remote_atproto_verified
                            .store(true, Ordering::SeqCst);
                        *self.inner.timeout_backoff_until.write() = None;
                        self.record_last_repo_rev(resp.repo_rev.as_deref());
                    }
                    return Ok((resp.data, true, start_epoch));
                }
                Err(api_err) => {
                    let should_fallback = match &api_err {
                        AtProtoApiError::Transport { is_timeout, .. } => {
                            if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
                                *self.inner.mode.write() = CommunityRuntimeMode::LocalFallback;
                                self.inner
                                    .remote_atproto_verified
                                    .store(false, Ordering::SeqCst);
                                if *is_timeout {
                                    *self.inner.timeout_backoff_until.write() = Some(
                                        Instant::now() + Duration::from_secs(TIMEOUT_BACKOFF_SECS),
                                    );
                                }
                            }
                            true
                        }
                        AtProtoApiError::UnmountedXrpcFallback { .. } => {
                            let verified = self
                                .inner
                                .remote_atproto_verified
                                .load(Ordering::SeqCst);
                            if verified && !allow_downgrade_on_404 {
                                false
                            } else {
                                if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
                                    self.inner
                                        .remote_atproto_verified
                                        .store(false, Ordering::SeqCst);
                                    *self.inner.mode.write() = CommunityRuntimeMode::LocalFallback;
                                }
                                true
                            }
                        }
                        AtProtoApiError::Xrpc { status: 404, .. } => {
                            if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
                                self.inner
                                    .remote_atproto_verified
                                    .store(true, Ordering::SeqCst);
                            }
                            false
                        }
                        AtProtoApiError::Xrpc { .. }
                        | AtProtoApiError::Proxy(_)
                        | AtProtoApiError::InvalidInput(_)
                        | AtProtoApiError::Serialization(_)
                        | AtProtoApiError::WebSocket(_) => false,
                    };
                    if !should_fallback {
                        return Err(TelegramError::from(api_err));
                    }
                }
            }
        } else if force_local {
            *self.inner.mode.write() = CommunityRuntimeMode::LocalFallback;
        }

        if self.inner.session_epoch.load(Ordering::SeqCst) != start_epoch {
            return Err(TelegramError::Auth(
                "Session changed before Bluesky local fallback".to_string(),
            ));
        }

        let local = Arc::clone(&self.inner.local);
        let session_epoch = Arc::clone(&self.inner.session_epoch);
        let handle = self.inner.runtime_handle.clone();
        let val = handle
            .spawn_blocking(move || {
                if session_epoch.load(Ordering::SeqCst) != start_epoch {
                    return Err(TelegramError::Auth(
                        "Session changed before Bluesky local fallback".to_string(),
                    ));
                }
                local_call(local, act_as)
            })
            .await
            .map_err(|e| TelegramError::Internal(format!("Bluesky local task panicked: {e}")))??;
        Ok((val, false, start_epoch))
    }

    pub(crate) async fn mirror_bsky_posts_local(&self, start_epoch: u64, posts: Vec<PostView>) {
        if posts.is_empty() || self.inner.session_epoch.load(Ordering::SeqCst) != start_epoch {
            return;
        }
        let local = Arc::clone(&self.inner.local);
        let session_epoch = Arc::clone(&self.inner.session_epoch);
        let _ = self
            .inner
            .runtime_handle
            .spawn_blocking(move || {
                let _ = local.bsky_mirror_posts_local_if_epoch(&posts, &session_epoch, start_epoch);
            })
            .await;
    }

    pub(crate) async fn mirror_bsky_profile_local(
        &self,
        start_epoch: u64,
        profile: ProfileViewDetailed,
    ) {
        if self.inner.session_epoch.load(Ordering::SeqCst) != start_epoch {
            return;
        }
        let local = Arc::clone(&self.inner.local);
        let session_epoch = Arc::clone(&self.inner.session_epoch);
        let _ = self
            .inner
            .runtime_handle
            .spawn_blocking(move || {
                let _ =
                    local.bsky_upsert_profile_local_if_epoch(&profile, &session_epoch, start_epoch);
            })
            .await;
    }

    pub(crate) async fn mirror_bsky_session_local(
        &self,
        start_epoch: u64,
        session: AtProtoSessionState,
    ) {
        if self.inner.session_epoch.load(Ordering::SeqCst) != start_epoch {
            return;
        }
        let local = Arc::clone(&self.inner.local);
        let session_epoch = Arc::clone(&self.inner.session_epoch);
        let _ = self
            .inner
            .runtime_handle
            .spawn_blocking(move || {
                let _ =
                    local.bsky_save_session_local_if_epoch(&session, &session_epoch, start_epoch);
            })
            .await;
    }

    // -----------------------------------------------------------------------
    // Account, Session, App Passwords & Service Auth
    // -----------------------------------------------------------------------

    pub async fn bsky_create_account(
        &self,
        input: &CreateAccountInput,
    ) -> Result<CreateAccountOutput> {
        let start_epoch = self.inner.session_epoch.load(Ordering::SeqCst);
        let client = self.atproto_client();
        let (resp, sess) = client
            .create_account_detached(input)
            .await
            .map_err(TelegramError::from)?;
        let committed = {
            let mut guard = self.inner.atproto_session.write();
            if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
                *guard = Some(sess.clone());
                true
            } else {
                false
            }
        };
        if committed {
            self.mirror_bsky_session_local(start_epoch, sess).await;
            self.record_last_repo_rev(resp.repo_rev.as_deref());
        }
        Ok(resp.data)
    }

    pub async fn bsky_create_session(
        &self,
        input: &CreateSessionInput,
    ) -> Result<CreateSessionOutput> {
        let start_epoch = self.inner.session_epoch.load(Ordering::SeqCst);
        let client = self.atproto_client();
        let (resp, sess) = client
            .create_session_detached(input)
            .await
            .map_err(TelegramError::from)?;
        let committed = {
            let mut guard = self.inner.atproto_session.write();
            if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
                *guard = Some(sess.clone());
                true
            } else {
                false
            }
        };
        if committed {
            self.mirror_bsky_session_local(start_epoch, sess).await;
            self.record_last_repo_rev(resp.repo_rev.as_deref());
        }
        Ok(resp.data)
    }

    pub async fn bsky_refresh_session(&self) -> Result<RefreshSessionOutput> {
        let start_epoch = self.inner.session_epoch.load(Ordering::SeqCst);
        let refresh_jwt = self
            .atproto_session()
            .map(|s| s.refresh_jwt)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                TelegramError::Auth("No active ATProto refreshJwt available".to_string())
            })?;
        let client = self.atproto_client();
        let resp = client
            .refresh_session(&refresh_jwt)
            .await
            .map_err(TelegramError::from)?;
        if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
            if let Some(sess) = client.session() {
                if sess.did == resp.data.did {
                    self.mirror_bsky_session_local(start_epoch, sess).await;
                }
            }
        }
        Ok(resp.data)
    }

    pub async fn bsky_get_session(&self) -> Result<GetSessionOutput> {
        let client = self.atproto_client();
        let auth = self.bsky_resolve_auth(None);
        client
            .get_session(Some(&auth))
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_delete_session(&self) -> Result<()> {
        let start_epoch = self.inner.session_epoch.load(Ordering::SeqCst);
        let refresh_jwt = self
            .atproto_session()
            .map(|s| s.refresh_jwt)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                TelegramError::Auth("No active ATProto session to delete".to_string())
            })?;
        let client = self.atproto_client();
        client
            .delete_session(&refresh_jwt)
            .await
            .map_err(TelegramError::from)?;
        if self.inner.session_epoch.load(Ordering::SeqCst) == start_epoch {
            let _ = self.inner.local.bsky_clear_sessions_local();
            *self.inner.last_repo_rev.write() = None;
        }
        Ok(())
    }

    pub async fn bsky_create_app_password(
        &self,
        name: &str,
        privileged: Option<bool>,
    ) -> Result<AppPassword> {
        let client = self.atproto_client();
        let auth = self.bsky_resolve_auth(None);
        let input = CreateAppPasswordInput {
            name: name.to_string(),
            privileged,
        };
        client
            .create_app_password(&input, Some(&auth))
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    /// Mode 2 Act-As-Bot App Password creation: validates `bot_actor_id`, sends `ActAsOwnedActor`
    /// (`Authorization: Bearer <human_token>` + `X-Community-Actor-Id: <bot_actor_id>`), and
    /// NEVER falls back on `403` (non-owner rejection propagates as `PermissionDenied`).
    pub async fn bsky_act_as_bot_create_app_password(
        &self,
        bot_actor_id: &str,
        name: &str,
        privileged: Option<bool>,
    ) -> Result<AppPassword> {
        let clean_actor = validate_and_normalize_actor_id(bot_actor_id)
            .map_err(|m| TelegramError::Validation(m.to_string()))?;
        let human_token = self.current_token().ok_or_else(|| {
            TelegramError::Auth("Human auth token required for Act-As-Bot App Password".to_string())
        })?;
        let auth = AtProtoAuth::ActAsOwnedActor {
            human_token,
            actor_id: clean_actor.to_string(),
        };
        let input = CreateAppPasswordInput {
            name: name.to_string(),
            privileged,
        };
        self.atproto_client()
            .create_app_password(&input, Some(&auth))
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_list_app_passwords(&self) -> Result<ListAppPasswordsOutput> {
        let client = self.atproto_client();
        let auth = self.bsky_resolve_auth(None);
        client
            .list_app_passwords(Some(&auth))
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_revoke_app_password(&self, name: &str) -> Result<()> {
        let client = self.atproto_client();
        let auth = self.bsky_resolve_auth(None);
        let input = RevokeAppPasswordInput {
            name: name.to_string(),
        };
        client
            .revoke_app_password(&input, Some(&auth))
            .await
            .map(|_| ())
            .map_err(TelegramError::from)
    }

    pub async fn bsky_get_service_auth(
        &self,
        aud: &Did,
        exp: Option<i64>,
        lxm: Option<&str>,
        explicit_act_as: Option<&str>,
    ) -> Result<GetServiceAuthOutput> {
        let client = self.atproto_client();
        let auth = self.bsky_resolve_auth(explicit_act_as);
        client
            .get_service_auth(aud, exp, lxm, Some(&auth))
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }
}

impl CommunityClientFacade {
    // -----------------------------------------------------------------------
    // Feeds & Posts (Dual Online/Offline + RAW Rev Tracking)
    // -----------------------------------------------------------------------

    pub async fn bsky_get_timeline(
        &self,
        algorithm: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetTimelineOutput> {
        let alg = algorithm.map(str::to_string);
        let cur = cursor.map(str::to_string);
        let (out, was_online, start_epoch) = self
            .execute_atproto_with_fallback_tagged(
                true,
                None,
                move |client, auth| async move {
                    client
                        .get_timeline(alg.as_deref(), limit, cur.as_deref(), Some(&auth), None)
                        .await
                },
                move |local, act_as| local.bsky_get_timeline_local(limit, act_as.as_deref()),
            )
            .await?;
        if was_online {
            let posts: Vec<PostView> = out.feed.iter().map(|item| item.post.clone()).collect();
            self.mirror_bsky_posts_local(start_epoch, posts).await;
        }
        Ok(out)
    }

    pub async fn bsky_get_feed(
        &self,
        feed: &AtUri,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetFeedOutput> {
        let feed_owned = feed.clone();
        let cur = cursor.map(str::to_string);
        let (out, was_online, start_epoch) = self
            .execute_atproto_with_fallback_tagged(
                true,
                None,
                move |client, auth| async move {
                    client
                        .get_feed(&feed_owned, limit, cur.as_deref(), Some(&auth), None)
                        .await
                },
                move |local, act_as| {
                    let tl = local.bsky_get_timeline_local(limit, act_as.as_deref())?;
                    Ok(GetFeedOutput {
                        cursor: tl.cursor,
                        feed: tl.feed,
                        req_id: None,
                    })
                },
            )
            .await?;
        if was_online {
            let posts: Vec<PostView> = out.feed.iter().map(|item| item.post.clone()).collect();
            self.mirror_bsky_posts_local(start_epoch, posts).await;
        }
        Ok(out)
    }

    pub async fn bsky_get_author_feed(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
        filter: Option<&str>,
        include_pins: Option<bool>,
    ) -> Result<GetAuthorFeedOutput> {
        let actor_s = actor.to_string();
        let actor_local = actor.to_string();
        let cur = cursor.map(str::to_string);
        let flt = filter.map(str::to_string);
        let (out, was_online, start_epoch) = self
            .execute_atproto_with_fallback_tagged(
                true,
                None,
                move |client, auth| async move {
                    client
                        .get_author_feed(
                            &actor_s,
                            limit,
                            cur.as_deref(),
                            flt.as_deref(),
                            include_pins,
                            Some(&auth),
                            None,
                        )
                        .await
                },
                move |local, act_as| {
                    local.bsky_get_author_feed_local(&actor_local, limit, act_as.as_deref())
                },
            )
            .await?;
        if was_online {
            let posts: Vec<PostView> = out.feed.iter().map(|item| item.post.clone()).collect();
            self.mirror_bsky_posts_local(start_epoch, posts).await;
        }
        Ok(out)
    }

    pub async fn bsky_get_list_feed(
        &self,
        list: &AtUri,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetListFeedOutput> {
        let list_owned = list.clone();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_list_feed(&list_owned, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| {
                let tl = local.bsky_get_timeline_local(limit, act_as.as_deref())?;
                Ok(GetListFeedOutput {
                    cursor: tl.cursor,
                    feed: tl.feed,
                })
            },
        )
        .await
    }

    pub async fn bsky_get_post_thread(
        &self,
        uri: &AtUri,
        depth: Option<u32>,
        parent_height: Option<u32>,
    ) -> Result<GetPostThreadOutput> {
        let uri_owned = uri.clone();
        let uri_local = uri.clone();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_post_thread(&uri_owned, depth, parent_height, Some(&auth), None)
                    .await
            },
            move |local, act_as| {
                local.bsky_get_post_thread_local(&uri_local, depth, act_as.as_deref())
            },
        )
        .await
    }

    pub async fn bsky_get_posts(&self, uris: &[AtUri]) -> Result<GetPostsOutput> {
        let uris_remote = uris.to_vec();
        let uris_local = uris.to_vec();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client.get_posts(&uris_remote, Some(&auth), None).await
            },
            move |local, act_as| local.bsky_get_posts_local(&uris_local, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_likes(
        &self,
        uri: &AtUri,
        cid: Option<&CidV1>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetLikesOutput> {
        let uri_r = uri.clone();
        let uri_l = uri.clone();
        let cid_opt = cid.copied();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_likes(
                        &uri_r,
                        cid_opt.as_ref(),
                        limit,
                        cur.as_deref(),
                        Some(&auth),
                        None,
                    )
                    .await
            },
            move |local, _| local.bsky_get_likes_local(&uri_l),
        )
        .await
    }

    pub async fn bsky_get_reposted_by(
        &self,
        uri: &AtUri,
        cid: Option<&CidV1>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetRepostedByOutput> {
        let uri_r = uri.clone();
        let uri_l = uri.clone();
        let cid_opt = cid.copied();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_reposted_by(
                        &uri_r,
                        cid_opt.as_ref(),
                        limit,
                        cur.as_deref(),
                        Some(&auth),
                        None,
                    )
                    .await
            },
            move |local, _| local.bsky_get_reposted_by_local(&uri_l),
        )
        .await
    }

    pub async fn bsky_get_quotes(
        &self,
        uri: &AtUri,
        cid: Option<&CidV1>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetQuotesOutput> {
        let uri_r = uri.clone();
        let uri_l = uri.clone();
        let cid_opt = cid.copied();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_quotes(
                        &uri_r,
                        cid_opt.as_ref(),
                        limit,
                        cur.as_deref(),
                        Some(&auth),
                        None,
                    )
                    .await
            },
            move |local, act_as| local.bsky_get_quotes_local(&uri_l, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_actor_likes(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetActorLikesOutput> {
        let actor_r = actor.to_string();
        let actor_l = actor.to_string();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_actor_likes(&actor_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_get_actor_likes_local(&actor_l, act_as.as_deref()),
        )
        .await
    }
}

impl CommunityClientFacade {
    async fn resolve_remote_repo_did(
        client: &AtProtoClient,
        auth: &AtProtoAuth,
    ) -> std::result::Result<Did, AtProtoApiError> {
        if let Some(sess) = client.session() {
            if matches!(auth, AtProtoAuth::AccessJwt(_)) {
                return Ok(sess.did);
            }
        }
        let sess = client.get_session(Some(auth)).await?;
        Ok(sess.data.did)
    }

    async fn bsky_create_post_inner(
        &self,
        text: &str,
        opts: CreateBskyPostOptions,
        explicit_act_as: Option<&str>,
    ) -> Result<PostView> {
        let text_r = text.to_string();
        let text_l = text.to_string();
        let opts_r = opts.clone();
        let opts_l = opts;
        let (out, was_online, start_epoch) = self
            .execute_atproto_with_fallback_tagged(
                false,
                explicit_act_as,
                move |client, auth| async move {
                    let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                    let facets = extract_bsky_facets(&text_r);
                    let created_at = now_datetime();
                    let record = PostRecord {
                        text: text_r,
                        facets: (!facets.is_empty()).then_some(facets),
                        reply: opts_r.reply.clone(),
                        embed: opts_r.embed.clone(),
                        langs: opts_r.langs.clone(),
                        labels: opts_r.labels.clone(),
                        tags: opts_r.tags.clone(),
                        created_at: created_at.clone(),
                    };
                    record.validate().map_err(|e| {
                        AtProtoApiError::InvalidInput(format!("Invalid PostRecord: {e}"))
                    })?;
                    let record_json = record.to_record_json().map_err(|e| {
                        AtProtoApiError::Serialization(format!("Serialize PostRecord: {e}"))
                    })?;
                    let post_nsid = Nsid::parse(PostRecord::COLLECTION).expect("static nsid");
                    let rkey = RecordKey::parse(next_local_tid().as_str()).expect("tid rkey");
                    let post_uri = AtUri::parse(&format!(
                        "at://{}/{}/{}",
                        repo_did.as_str(),
                        PostRecord::COLLECTION,
                        rkey.as_str()
                    ))
                    .map_err(|e| AtProtoApiError::InvalidInput(e.to_string()))?;

                    let (created_uri, created_cid, repo_rev) = if opts_r.threadgate_allow.is_some()
                        || opts_r.postgate_embedding_rules.is_some()
                    {
                        let mut writes = vec![ApplyWriteOp::Create {
                            collection: post_nsid,
                            rkey: Some(rkey.clone()),
                            value: record_json.clone(),
                        }];
                        if let Some(allow) = opts_r.threadgate_allow.clone() {
                            let tg = ThreadgateRecord {
                                post: post_uri.clone(),
                                allow: Some(allow),
                                created_at: created_at.clone(),
                                hidden_replies: None,
                            };
                            let tg_json = tg.to_record_json().map_err(|e| {
                                AtProtoApiError::Serialization(e.to_string())
                            })?;
                            writes.push(ApplyWriteOp::Create {
                                collection: Nsid::parse(ThreadgateRecord::COLLECTION)
                                    .expect("static nsid"),
                                rkey: Some(rkey.clone()),
                                value: tg_json,
                            });
                        }
                        if let Some(rules) = opts_r.postgate_embedding_rules.clone() {
                            let pg = PostgateRecord {
                                created_at: created_at.clone(),
                                post: post_uri.clone(),
                                detached_embedding_uris: None,
                                embedding_rules: Some(rules),
                            };
                            let pg_json = pg.to_record_json().map_err(|e| {
                                AtProtoApiError::Serialization(e.to_string())
                            })?;
                            writes.push(ApplyWriteOp::Create {
                                collection: Nsid::parse(PostgateRecord::COLLECTION)
                                    .expect("static nsid"),
                                rkey: Some(rkey.clone()),
                                value: pg_json,
                            });
                        }
                        let input = ApplyWritesInput {
                            repo: AtIdentifier::Did(repo_did.clone()),
                            validate: Some(true),
                            writes,
                            swap_commit: None,
                        };
                        let resp = client.apply_writes(&input, Some(&auth)).await?;
                        let rev = resp
                            .data
                            .commit
                            .as_ref()
                            .map(|c| c.rev.as_str().to_string())
                            .or(resp.repo_rev);
                        let (u, c) = match resp
                            .data
                            .results
                            .as_deref()
                            .and_then(|r| r.first())
                        {
                            Some(
                                atproto_core::lexicon::com_atproto::repo::ApplyWriteResult::CreateResult {
                                    uri,
                                    cid,
                                    ..
                                },
                            ) => (uri.clone(), *cid),
                            _ => (
                                post_uri.clone(),
                                CidV1::cid_for_dag_cbor(
                                    &serde_json::to_vec(&record_json).unwrap_or_default(),
                                ),
                            ),
                        };
                        (u, c, rev)
                    } else {
                        let input = CreateRecordInput {
                            repo: AtIdentifier::Did(repo_did.clone()),
                            collection: post_nsid,
                            rkey: Some(rkey),
                            validate: Some(true),
                            record: record_json.clone(),
                            swap_commit: None,
                        };
                        let resp = client.create_record(&input, Some(&auth)).await?;
                        let rev = resp
                            .data
                            .commit
                            .as_ref()
                            .map(|c| c.rev.as_str().to_string())
                            .or(resp.repo_rev);
                        (resp.data.uri, resp.data.cid, rev)
                    };

                    // Hydrate newly created post via AppView getPosts (best-effort fallback to local view).
                    if let Ok(posts_resp) = client
                        .get_posts(std::slice::from_ref(&created_uri), Some(&auth), None)
                        .await
                    {
                        if let Some(pv) = posts_resp.data.posts.into_iter().next() {
                            return Ok(XrpcResponse {
                                data: pv,
                                repo_rev: repo_rev.or(posts_resp.repo_rev),
                                content_labelers: posts_resp.content_labelers,
                            });
                        }
                    }

                    let handle = client
                        .session()
                        .map(|s| s.handle)
                        .unwrap_or_else(|| {
                            atproto_core::syntax::Handle::parse("handle.invalid").expect("handle")
                        });
                    let pv = PostView {
                        uri: created_uri,
                        cid: created_cid,
                        author: atproto_core::lexicon::app_bsky::actor::ProfileViewBasic {
                            did: repo_did,
                            handle,
                            display_name: None,
                            pronouns: None,
                            avatar: None,
                            associated: None,
                            viewer: None,
                            labels: None,
                            created_at: None,
                            verification: None,
                            status: None,
                        },
                        record: record_json,
                        embed: None,
                        bookmark_count: Some(0),
                        reply_count: Some(0),
                        repost_count: Some(0),
                        like_count: Some(0),
                        quote_count: Some(0),
                        indexed_at: created_at,
                        viewer: None,
                        labels: None,
                        threadgate: None,
                    };
                    Ok(XrpcResponse {
                        data: pv,
                        repo_rev,
                        content_labelers: Vec::new(),
                    })
                },
                move |local, act_as| local.bsky_create_post_local(&text_l, &opts_l, act_as.as_deref()),
            )
            .await?;
        if was_online {
            self.mirror_bsky_posts_local(start_epoch, vec![out.clone()])
                .await;
        }
        Ok(out)
    }

    pub async fn bsky_create_post(
        &self,
        text: &str,
        opts: CreateBskyPostOptions,
    ) -> Result<PostView> {
        self.bsky_create_post_inner(text, opts, None).await
    }

    /// Creates a Bluesky post explicitly acting as `actor_id` (e.g. an owned AI Bot `b:<id>`)
    /// without mutating this facade's shared `active_actor_id`.
    pub async fn bsky_create_post_as(
        &self,
        actor_id: &str,
        text: &str,
        opts: CreateBskyPostOptions,
    ) -> Result<PostView> {
        let clean = validate_and_normalize_actor_id(actor_id)
            .map_err(|m| TelegramError::Validation(m.to_string()))?;
        self.bsky_create_post_inner(text, opts, Some(clean)).await
    }

    /// Creates a multi-post Bluesky thread (linking each part's `ReplyRef` to root + previous part),
    /// attaching any `Threadgate` / `Postgate` options onto the root post.
    pub async fn bsky_create_thread(
        &self,
        parts: Vec<(String, CreateBskyPostOptions)>,
        explicit_act_as: Option<&str>,
    ) -> Result<Vec<PostView>> {
        if parts.is_empty() {
            return Err(TelegramError::Validation(
                "Thread must contain at least one post".to_string(),
            ));
        }
        let mut created = Vec::with_capacity(parts.len());
        let mut root_ref: Option<StrongRef> = None;
        let mut prev_ref: Option<StrongRef> = None;

        for (text, mut opts) in parts {
            if let (Some(root), Some(parent)) = (root_ref.clone(), prev_ref.clone()) {
                opts.reply = Some(ReplyRef { root, parent });
            }
            let pv = self
                .bsky_create_post_inner(&text, opts, explicit_act_as)
                .await?;
            let sr = StrongRef {
                uri: pv.uri.clone(),
                cid: pv.cid,
            };
            if root_ref.is_none() {
                root_ref = Some(sr.clone());
            }
            prev_ref = Some(sr);
            created.push(pv);
        }
        Ok(created)
    }

    pub async fn bsky_delete_post(&self, uri: &AtUri) -> Result<()> {
        let uri_r = uri.clone();
        let uri_l = uri.clone();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rkey_str = uri_r.rkey().ok_or_else(|| {
                    AtProtoApiError::InvalidInput("Post AT-URI missing rkey".to_string())
                })?;
                let input = DeleteRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(PostRecord::COLLECTION).expect("static nsid"),
                    rkey: RecordKey::parse(rkey_str.as_str())
                        .map_err(|e| AtProtoApiError::InvalidInput(e.to_string()))?,
                    swap_record: None,
                    swap_commit: None,
                };
                let resp = client.delete_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: (),
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| local.bsky_delete_post_local(&uri_l, act_as.as_deref()),
        )
        .await
    }
}

impl CommunityClientFacade {
    pub async fn bsky_like_post(&self, subject: StrongRef) -> Result<AtUri> {
        let subj_r = subject.clone();
        let subj_l = subject;
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rec = LikeRecord {
                    subject: subj_r,
                    created_at: now_datetime(),
                    via: None,
                };
                let input = CreateRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(LikeRecord::COLLECTION).expect("nsid"),
                    rkey: None,
                    validate: Some(true),
                    record: rec
                        .to_record_json()
                        .map_err(|e| AtProtoApiError::Serialization(e.to_string()))?,
                    swap_commit: None,
                };
                let resp = client.create_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: resp.data.uri,
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                let uri_s = local.bsky_set_interaction_local(
                    "like",
                    subj_l.uri.as_str(),
                    None,
                    Some(&subj_l.cid.to_string()),
                    act_as.as_deref(),
                )?;
                AtUri::parse(&uri_s).map_err(|e| TelegramError::Internal(e.to_string()))
            },
        )
        .await
    }

    pub async fn bsky_unlike_post(&self, like_record_uri: &AtUri, post_uri: &AtUri) -> Result<()> {
        let rec_uri = like_record_uri.clone();
        let target = post_uri.as_str().to_string();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rkey = rec_uri.rkey().ok_or_else(|| {
                    AtProtoApiError::InvalidInput("Like record AT-URI missing rkey".to_string())
                })?;
                let input = DeleteRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(LikeRecord::COLLECTION).expect("nsid"),
                    rkey: RecordKey::parse(rkey.as_str())
                        .map_err(|e| AtProtoApiError::InvalidInput(e.to_string()))?,
                    swap_record: None,
                    swap_commit: None,
                };
                let resp = client.delete_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: (),
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                local.bsky_remove_interaction_local("like", &target, act_as.as_deref())
            },
        )
        .await
    }

    pub async fn bsky_repost(&self, subject: StrongRef) -> Result<AtUri> {
        let subj_r = subject.clone();
        let subj_l = subject;
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rec = RepostRecord {
                    subject: subj_r,
                    created_at: now_datetime(),
                    via: None,
                };
                let input = CreateRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(RepostRecord::COLLECTION).expect("nsid"),
                    rkey: None,
                    validate: Some(true),
                    record: rec
                        .to_record_json()
                        .map_err(|e| AtProtoApiError::Serialization(e.to_string()))?,
                    swap_commit: None,
                };
                let resp = client.create_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: resp.data.uri,
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                let uri_s = local.bsky_set_interaction_local(
                    "repost",
                    subj_l.uri.as_str(),
                    None,
                    Some(&subj_l.cid.to_string()),
                    act_as.as_deref(),
                )?;
                AtUri::parse(&uri_s).map_err(|e| TelegramError::Internal(e.to_string()))
            },
        )
        .await
    }

    pub async fn bsky_unrepost(&self, repost_record_uri: &AtUri, post_uri: &AtUri) -> Result<()> {
        let rec_uri = repost_record_uri.clone();
        let target = post_uri.as_str().to_string();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rkey = rec_uri.rkey().ok_or_else(|| {
                    AtProtoApiError::InvalidInput("Repost record AT-URI missing rkey".to_string())
                })?;
                let input = DeleteRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(RepostRecord::COLLECTION).expect("nsid"),
                    rkey: RecordKey::parse(rkey.as_str())
                        .map_err(|e| AtProtoApiError::InvalidInput(e.to_string()))?,
                    swap_record: None,
                    swap_commit: None,
                };
                let resp = client.delete_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: (),
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                local.bsky_remove_interaction_local("repost", &target, act_as.as_deref())
            },
        )
        .await
    }

    pub async fn bsky_upload_blob(
        &self,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> Result<UploadBlobOutput> {
        let client = self.atproto_client();
        let auth = self.bsky_resolve_auth(None);
        client
            .upload_blob(mime_type, bytes, Some(&auth))
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_send_interactions(&self, input: &SendInteractionsInput) -> Result<()> {
        let body = input.clone();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client.send_interactions(&body, Some(&auth), None).await
            },
            move |_, _| Ok(()),
        )
        .await
    }

    // -----------------------------------------------------------------------
    // Profiles, Graph & AI Bots
    // -----------------------------------------------------------------------

    pub async fn bsky_get_profile(&self, actor: &str) -> Result<ProfileViewDetailed> {
        let actor_r = actor.to_string();
        let actor_l = actor.to_string();
        let (prof, was_online, start_epoch) = self
            .execute_atproto_with_fallback_tagged(
                true,
                None,
                move |client, auth| async move {
                    client.get_profile(&actor_r, Some(&auth), None).await
                },
                move |local, act_as| local.bsky_get_profile_local(&actor_l, act_as.as_deref()),
            )
            .await?;
        if was_online {
            self.mirror_bsky_profile_local(start_epoch, prof.clone())
                .await;
        }
        Ok(prof)
    }

    pub async fn bsky_get_profiles(&self, actors: &[String]) -> Result<GetProfilesOutput> {
        let actors_r = actors.to_vec();
        let actors_l = actors.to_vec();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client.get_profiles(&actors_r, Some(&auth), None).await
            },
            move |local, act_as| {
                let mut profiles = Vec::new();
                for a in &actors_l {
                    if let Ok(p) = local.bsky_get_profile_local(a, act_as.as_deref()) {
                        profiles.push(p);
                    }
                }
                Ok(GetProfilesOutput { profiles })
            },
        )
        .await
    }

    pub async fn bsky_update_profile(&self, record: &ProfileRecord) -> Result<ProfileViewDetailed> {
        let rec_r = record.clone();
        let rec_l = record.clone();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let input = PutRecordInput {
                    repo: AtIdentifier::Did(repo_did.clone()),
                    collection: Nsid::parse(ProfileRecord::COLLECTION).expect("nsid"),
                    rkey: RecordKey::parse(ProfileRecord::RKEY).expect("self rkey"),
                    validate: Some(true),
                    record: rec_r
                        .to_record_json()
                        .map_err(|e| AtProtoApiError::Serialization(e.to_string()))?,
                    swap_record: None,
                    swap_commit: None,
                };
                let put_resp = client.put_record(&input, Some(&auth)).await?;
                let mut prof = client
                    .get_profile(repo_did.as_str(), Some(&auth), None)
                    .await?;
                if prof.repo_rev.is_none() {
                    prof.repo_rev = put_resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(put_resp.repo_rev);
                }
                Ok(prof)
            },
            move |local, act_as| local.bsky_update_profile_local(&rec_l, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_bot_declaration(&self, actor: &str) -> Result<GetBotDeclarationOutput> {
        let client = self.atproto_client();
        let auth = self.bsky_resolve_auth(None);
        client
            .get_bot_declaration(actor, Some(&auth), None)
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_follow(&self, subject: Did) -> Result<AtUri> {
        let subj_r = subject.clone();
        let subj_l = subject;
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rec = FollowRecord {
                    subject: subj_r,
                    created_at: now_datetime(),
                    via: None,
                };
                let input = CreateRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(FollowRecord::COLLECTION).expect("nsid"),
                    rkey: None,
                    validate: Some(true),
                    record: rec
                        .to_record_json()
                        .map_err(|e| AtProtoApiError::Serialization(e.to_string()))?,
                    swap_commit: None,
                };
                let resp = client.create_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: resp.data.uri,
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                let uri_s = local.bsky_set_interaction_local(
                    "follow",
                    subj_l.as_str(),
                    None,
                    None,
                    act_as.as_deref(),
                )?;
                AtUri::parse(&uri_s).map_err(|e| TelegramError::Internal(e.to_string()))
            },
        )
        .await
    }

    pub async fn bsky_unfollow(&self, follow_record_uri: &AtUri, subject: &Did) -> Result<()> {
        let rec_uri = follow_record_uri.clone();
        let target = subject.as_str().to_string();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rkey = rec_uri.rkey().ok_or_else(|| {
                    AtProtoApiError::InvalidInput("Follow record AT-URI missing rkey".to_string())
                })?;
                let input = DeleteRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(FollowRecord::COLLECTION).expect("nsid"),
                    rkey: RecordKey::parse(rkey.as_str())
                        .map_err(|e| AtProtoApiError::InvalidInput(e.to_string()))?,
                    swap_record: None,
                    swap_commit: None,
                };
                let resp = client.delete_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: (),
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                local.bsky_remove_interaction_local("follow", &target, act_as.as_deref())
            },
        )
        .await
    }

    pub async fn bsky_block(&self, subject: Did) -> Result<AtUri> {
        let subj_r = subject.clone();
        let subj_l = subject;
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rec = BlockRecord {
                    subject: subj_r,
                    created_at: now_datetime(),
                };
                let input = CreateRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(BlockRecord::COLLECTION).expect("nsid"),
                    rkey: None,
                    validate: Some(true),
                    record: rec
                        .to_record_json()
                        .map_err(|e| AtProtoApiError::Serialization(e.to_string()))?,
                    swap_commit: None,
                };
                let resp = client.create_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: resp.data.uri,
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                let uri_s = local.bsky_set_interaction_local(
                    "block",
                    subj_l.as_str(),
                    None,
                    None,
                    act_as.as_deref(),
                )?;
                AtUri::parse(&uri_s).map_err(|e| TelegramError::Internal(e.to_string()))
            },
        )
        .await
    }

    pub async fn bsky_unblock(&self, block_record_uri: &AtUri, subject: &Did) -> Result<()> {
        let rec_uri = block_record_uri.clone();
        let target = subject.as_str().to_string();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move {
                let repo_did = Self::resolve_remote_repo_did(&client, &auth).await?;
                let rkey = rec_uri.rkey().ok_or_else(|| {
                    AtProtoApiError::InvalidInput("Block record AT-URI missing rkey".to_string())
                })?;
                let input = DeleteRecordInput {
                    repo: AtIdentifier::Did(repo_did),
                    collection: Nsid::parse(BlockRecord::COLLECTION).expect("nsid"),
                    rkey: RecordKey::parse(rkey.as_str())
                        .map_err(|e| AtProtoApiError::InvalidInput(e.to_string()))?,
                    swap_record: None,
                    swap_commit: None,
                };
                let resp = client.delete_record(&input, Some(&auth)).await?;
                Ok(XrpcResponse {
                    data: (),
                    repo_rev: resp
                        .data
                        .commit
                        .map(|c| c.rev.as_str().to_string())
                        .or(resp.repo_rev),
                    content_labelers: resp.content_labelers,
                })
            },
            move |local, act_as| {
                local.bsky_remove_interaction_local("block", &target, act_as.as_deref())
            },
        )
        .await
    }
}

impl CommunityClientFacade {
    pub async fn bsky_get_followers(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetFollowersOutput> {
        let a_r = actor.to_string();
        let a_l = actor.to_string();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_followers(&a_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_get_followers_local(&a_l, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_follows(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetFollowsOutput> {
        let a_r = actor.to_string();
        let a_l = actor.to_string();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_follows(&a_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_get_follows_local(&a_l, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_known_followers(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetKnownFollowersOutput> {
        let a_r = actor.to_string();
        let a_l = actor.to_string();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_known_followers(&a_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| {
                let fl = local.bsky_get_followers_local(&a_l, act_as.as_deref())?;
                Ok(GetKnownFollowersOutput {
                    subject: fl.subject,
                    cursor: None,
                    followers: fl.followers,
                })
            },
        )
        .await
    }

    pub async fn bsky_get_relationships(
        &self,
        actor: &str,
        others: &[String],
    ) -> Result<GetRelationshipsOutput> {
        let a_r = actor.to_string();
        let a_l = actor.to_string();
        let o_r = others.to_vec();
        let o_l = others.to_vec();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_relationships(&a_r, &o_r, Some(&auth), None)
                    .await
            },
            move |local, _| local.bsky_get_relationships_local(&a_l, &o_l),
        )
        .await
    }

    pub async fn bsky_get_blocks(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetBlocksOutput> {
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_blocks(limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_get_blocks_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_mutes(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetMutesOutput> {
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_mutes(limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_get_mutes_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_mute_actor(&self, actor: AtIdentifier) -> Result<()> {
        let target = actor.to_string();
        let input = MuteActorInput {
            actor,
            only_reposts: None,
            only_quoteposts: None,
        };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.mute_actor(&input, Some(&auth)).await },
            move |local, act_as| {
                local
                    .bsky_set_interaction_local("mute", &target, None, None, act_as.as_deref())
                    .map(|_| ())
            },
        )
        .await
    }

    pub async fn bsky_unmute_actor(&self, actor: AtIdentifier) -> Result<()> {
        let target = actor.to_string();
        let input = MuteActorInput {
            actor,
            only_reposts: None,
            only_quoteposts: None,
        };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.unmute_actor(&input, Some(&auth)).await },
            move |local, act_as| {
                local.bsky_remove_interaction_local("mute", &target, act_as.as_deref())
            },
        )
        .await
    }

    pub async fn bsky_mute_thread(&self, root: AtUri) -> Result<()> {
        let target = root.as_str().to_string();
        let input = MuteThreadInput { root };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.mute_thread(&input, Some(&auth)).await },
            move |local, act_as| {
                local
                    .bsky_set_interaction_local(
                        "mute_thread",
                        &target,
                        None,
                        None,
                        act_as.as_deref(),
                    )
                    .map(|_| ())
            },
        )
        .await
    }

    pub async fn bsky_unmute_thread(&self, root: AtUri) -> Result<()> {
        let target = root.as_str().to_string();
        let input = MuteThreadInput { root };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.unmute_thread(&input, Some(&auth)).await },
            move |local, act_as| {
                local.bsky_remove_interaction_local("mute_thread", &target, act_as.as_deref())
            },
        )
        .await
    }

    pub async fn bsky_get_lists(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetListsOutput> {
        let a_r = actor.to_string();
        let a_l = actor.to_string();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_lists(&a_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, _| local.bsky_get_lists_local(&a_l),
        )
        .await
    }

    pub async fn bsky_get_list(
        &self,
        list: &AtUri,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetListOutput> {
        let l_r = list.clone();
        let l_l = list.clone();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_list(&l_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, _| local.bsky_get_list_local(&l_l),
        )
        .await
    }

    pub async fn bsky_get_starter_packs(&self, uris: &[AtUri]) -> Result<GetStarterPacksOutput> {
        let uris_r = uris.to_vec();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client.get_starter_packs(&uris_r, Some(&auth), None).await
            },
            move |_, _| {
                Ok(GetStarterPacksOutput {
                    starter_packs: Vec::new(),
                })
            },
        )
        .await
    }

    pub async fn bsky_get_actor_starter_packs(
        &self,
        actor: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetActorStarterPacksOutput> {
        let a_r = actor.to_string();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_actor_starter_packs(&a_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |_, _| {
                Ok(GetActorStarterPacksOutput {
                    cursor: None,
                    starter_packs: Vec::new(),
                })
            },
        )
        .await
    }

    pub async fn bsky_get_suggested_feeds(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetSuggestedFeedsOutput> {
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_suggested_feeds(limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |_, _| {
                Ok(GetSuggestedFeedsOutput {
                    cursor: None,
                    feeds: Vec::new(),
                })
            },
        )
        .await
    }

    pub async fn bsky_get_popular_feeds(
        &self,
        query: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetPopularFeedGeneratorsOutput> {
        let q = query.map(str::to_string);
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_popular_feed_generators(
                        q.as_deref(),
                        limit,
                        cur.as_deref(),
                        Some(&auth),
                        None,
                    )
                    .await
            },
            move |_, _| {
                Ok(GetPopularFeedGeneratorsOutput {
                    cursor: None,
                    feeds: Vec::new(),
                })
            },
        )
        .await
    }

    pub async fn bsky_get_feed_generators(
        &self,
        feeds: &[AtUri],
    ) -> Result<GetFeedGeneratorsOutput> {
        let feeds_r = feeds.to_vec();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client.get_feed_generators(&feeds_r, Some(&auth), None).await
            },
            move |_, _| Ok(GetFeedGeneratorsOutput { feeds: Vec::new() }),
        )
        .await
    }
}

impl CommunityClientFacade {
    // -----------------------------------------------------------------------
    // Search, Explore, Notifications, Bookmarks, Drafts & Preferences
    // -----------------------------------------------------------------------

    pub async fn bsky_search_posts(
        &self,
        params: &SearchPostsParams,
    ) -> Result<SearchPostsOutput> {
        let p_r = params.clone();
        let q_l = params.q.clone();
        let lim = params.limit;
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move { client.search_posts(&p_r, Some(&auth), None).await },
            move |local, act_as| local.bsky_search_posts_local(&q_l, lim, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_search_actors(
        &self,
        q: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<SearchActorsOutput> {
        let q_r = q.to_string();
        let q_l = q.to_string();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .search_actors(&q_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, _| local.bsky_search_actors_local(&q_l, limit),
        )
        .await
    }

    pub async fn bsky_search_actors_typeahead(
        &self,
        q: &str,
        limit: Option<u32>,
    ) -> Result<SearchActorsTypeaheadOutput> {
        let q_r = q.to_string();
        let q_l = q.to_string();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .search_actors_typeahead(&q_r, limit, Some(&auth), None)
                    .await
            },
            move |local, _| {
                let res = local.bsky_search_actors_local(&q_l, limit)?;
                let actors = res
                    .actors
                    .into_iter()
                    .map(|p| atproto_core::lexicon::app_bsky::actor::ProfileViewBasic {
                        did: p.did,
                        handle: p.handle,
                        display_name: p.display_name,
                        pronouns: p.pronouns,
                        avatar: p.avatar,
                        associated: p.associated,
                        viewer: p.viewer,
                        labels: p.labels,
                        created_at: p.created_at,
                        verification: p.verification,
                        status: p.status,
                    })
                    .collect();
                Ok(SearchActorsTypeaheadOutput { actors })
            },
        )
        .await
    }

    pub async fn bsky_get_suggestions(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetSuggestionsOutput> {
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_suggestions(limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, _| {
                let res = local.bsky_search_actors_local("", limit)?;
                Ok(GetSuggestionsOutput {
                    cursor: None,
                    actors: res.actors,
                    rec_id: None,
                })
            },
        )
        .await
    }

    pub async fn bsky_get_trends(&self, limit: Option<u32>) -> Result<GetTrendsOutput> {
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move { client.get_trends(limit, Some(&auth), None).await },
            move |local, _| local.bsky_get_trends_local(limit),
        )
        .await
    }

    pub async fn bsky_get_trending_topics(
        &self,
        limit: Option<u32>,
    ) -> Result<GetTrendingTopicsOutput> {
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, _| async move { client.get_trending_topics(limit).await },
            move |local, _| {
                let tr = local.bsky_get_trends_local(limit)?;
                let topics = tr
                    .trends
                    .into_iter()
                    .map(|t| atproto_core::lexicon::app_bsky::unspecced::TrendingTopic {
                        topic: t.topic,
                        display_name: Some(t.display_name),
                        description: None,
                        link: t.link,
                    })
                    .collect();
                Ok(GetTrendingTopicsOutput {
                    topics,
                    suggested: None,
                })
            },
        )
        .await
    }

    pub async fn bsky_list_notifications(
        &self,
        reasons: &[String],
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<ListNotificationsOutput> {
        let r_r = reasons.to_vec();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .list_notifications(&r_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_list_notifications_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_grouped_notifications(
        &self,
        reasons: &[String],
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetGroupedNotificationsOutput> {
        let r_r = reasons.to_vec();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_grouped_notifications(&r_r, limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_get_grouped_notifications_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_unread_count(
        &self,
        seen_at: Option<&str>,
    ) -> Result<GetUnreadCountOutput> {
        let seen = seen_at.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client.get_unread_count(seen.as_deref(), Some(&auth)).await
            },
            move |local, act_as| local.bsky_get_unread_count_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_update_seen(&self, seen_at: Option<atproto_core::syntax::Datetime>) -> Result<()> {
        let input = UpdateSeenInput {
            seen_at: seen_at.unwrap_or_else(now_datetime),
        };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.update_seen(&input, Some(&auth)).await },
            move |local, act_as| local.bsky_update_seen_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_create_bookmark(&self, uri: AtUri, cid: CidV1) -> Result<()> {
        let uri_l = uri.as_str().to_string();
        let cid_l = cid.to_string();
        let input = CreateBookmarkInput { uri, cid };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.create_bookmark(&input, Some(&auth)).await },
            move |local, act_as| {
                local
                    .bsky_set_interaction_local(
                        "bookmark",
                        &uri_l,
                        None,
                        Some(&cid_l),
                        act_as.as_deref(),
                    )
                    .map(|_| ())
            },
        )
        .await
    }

    pub async fn bsky_delete_bookmark(&self, uri: AtUri) -> Result<()> {
        let uri_l = uri.as_str().to_string();
        let input = DeleteBookmarkInput { uri };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.delete_bookmark(&input, Some(&auth)).await },
            move |local, act_as| {
                local.bsky_remove_interaction_local("bookmark", &uri_l, act_as.as_deref())
            },
        )
        .await
    }

    pub async fn bsky_get_bookmarks(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetBookmarksOutput> {
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_bookmarks(limit, cur.as_deref(), Some(&auth), None)
                    .await
            },
            move |local, act_as| local.bsky_get_bookmarks_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_create_draft(&self, draft: Draft) -> Result<CreateDraftOutput> {
        let d_l = draft.clone();
        let input = CreateDraftInput { draft };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.create_draft(&input, Some(&auth)).await },
            move |local, act_as| {
                let id = local.bsky_create_draft_local(&d_l, act_as.as_deref())?;
                Ok(CreateDraftOutput { id })
            },
        )
        .await
    }

    pub async fn bsky_update_draft(&self, id: String, draft: Draft) -> Result<()> {
        let id_l = id.clone();
        let d_l = draft.clone();
        let input = UpdateDraftInput {
            draft: DraftWithId { id, draft },
        };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.update_draft(&input, Some(&auth)).await },
            move |local, act_as| local.bsky_update_draft_local(&id_l, &d_l, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_delete_draft(&self, id: String) -> Result<()> {
        let id_l = id.clone();
        let input = DeleteDraftInput { id };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.delete_draft(&input, Some(&auth)).await },
            move |local, act_as| local.bsky_delete_draft_local(&id_l, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_drafts(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<GetDraftsOutput> {
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_drafts(limit, cur.as_deref(), Some(&auth))
                    .await
            },
            move |local, act_as| local.bsky_get_drafts_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_get_preferences(&self) -> Result<GetPreferencesOutput> {
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move { client.get_preferences(Some(&auth)).await },
            move |local, act_as| local.bsky_get_preferences_local(act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_put_preferences(&self, preferences: Vec<Preferences>) -> Result<()> {
        let p_l = preferences.clone();
        let input = PutPreferencesInput { preferences };
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.put_preferences(&input, Some(&auth)).await },
            move |local, act_as| local.bsky_put_preferences_local(&p_l, act_as.as_deref()),
        )
        .await
    }

    /// Read-modify-write upsert for a single ATProto `Preferences` entry.
    /// Serialized under `atproto_prefs_lock`, reads current `bsky_get_preferences()`, updates
    /// ONLY the matching logical preference entry (`$type`, plus `(label, labeler_did)` for
    /// `ContentLabelPref` and `feed` for `FeedViewPref`), and persists the full merged array
    /// via `bsky_put_preferences()` so sibling preference entries are never wiped.
    pub async fn bsky_upsert_preference_entry(&self, entry: Preferences) -> Result<Vec<Preferences>> {
        entry
            .validate()
            .map_err(|e| TelegramError::Validation(format!("Invalid preference: {e}")))?;
        let _guard = self.inner.atproto_prefs_lock.lock().await;
        let current = self.bsky_get_preferences().await?.preferences;
        let merged = merge_bsky_preference_entry(current, entry);
        self.bsky_put_preferences(merged.clone()).await?;
        Ok(merged)
    }

    // -----------------------------------------------------------------------
    // Moderation, Labelers, Ozone, Repo CAR Export & Jetstream WS
    // -----------------------------------------------------------------------

    pub async fn bsky_get_labeler_services(
        &self,
        dids: &[Did],
        detailed: Option<bool>,
    ) -> Result<GetLabelerServicesOutput> {
        let dids_r = dids.to_vec();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, auth| async move {
                client
                    .get_labeler_services(&dids_r, detailed, Some(&auth), None)
                    .await
            },
            move |_, _| Ok(GetLabelerServicesOutput { views: Vec::new() }),
        )
        .await
    }

    pub async fn bsky_query_labels(
        &self,
        uri_patterns: &[String],
        sources: &[Did],
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<QueryLabelsOutput> {
        let pats_r = uri_patterns.to_vec();
        let pats_l = uri_patterns.to_vec();
        let srcs_r = sources.to_vec();
        let cur = cursor.map(str::to_string);
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, _| async move {
                client
                    .query_labels(&pats_r, &srcs_r, limit, cur.as_deref())
                    .await
            },
            move |local, _| local.bsky_query_labels_local(&pats_l),
        )
        .await
    }

    pub async fn bsky_create_report(
        &self,
        input: &CreateReportInput,
    ) -> Result<CreateReportOutput> {
        let in_r = input.clone();
        let in_l = input.clone();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, auth| async move { client.create_report(&in_r, Some(&auth), None).await },
            move |local, act_as| local.bsky_create_report_local(&in_l, act_as.as_deref()),
        )
        .await
    }

    pub async fn bsky_ozone_get_capabilities(
        &self,
        auth: Option<&AtProtoAuth>,
    ) -> Result<GetCapabilitiesOutput> {
        let client = self.atproto_client();
        let resolved = auth
            .cloned()
            .unwrap_or_else(|| self.bsky_resolve_auth(None));
        client
            .ozone_get_capabilities(Some(&resolved), None)
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_ozone_query_statuses(
        &self,
        params: &OzoneQueryStatusesParams,
        auth: Option<&AtProtoAuth>,
    ) -> Result<QueryStatusesOutput> {
        let p_r = params.clone();
        let explicit = auth.cloned();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, default_auth| async move {
                let a = explicit.unwrap_or(default_auth);
                client.ozone_query_statuses(&p_r, Some(&a), None).await
            },
            move |local, _| local.bsky_ozone_query_statuses_local(),
        )
        .await
    }

    pub async fn bsky_ozone_query_events(
        &self,
        params: &OzoneQueryEventsParams,
        auth: Option<&AtProtoAuth>,
    ) -> Result<QueryEventsOutput> {
        let p_r = params.clone();
        let explicit = auth.cloned();
        self.execute_atproto_with_fallback(
            true,
            None,
            move |client, default_auth| async move {
                let a = explicit.unwrap_or(default_auth);
                client.ozone_query_events(&p_r, Some(&a), None).await
            },
            move |local, _| local.bsky_ozone_query_events_local(),
        )
        .await
    }

    pub async fn bsky_ozone_emit_event(
        &self,
        input: &EmitEventInput,
        auth: Option<&AtProtoAuth>,
    ) -> Result<ModEventView> {
        let in_r = input.clone();
        let in_l = input.clone();
        let explicit = auth.cloned();
        self.execute_atproto_with_fallback(
            false,
            None,
            move |client, default_auth| async move {
                let a = explicit.unwrap_or(default_auth);
                client.ozone_emit_event(&in_r, Some(&a), None).await
            },
            move |local, _| local.bsky_ozone_emit_event_local(&in_l),
        )
        .await
    }

    pub async fn bsky_ozone_list_members(
        &self,
        limit: Option<u32>,
        cursor: Option<&str>,
        auth: Option<&AtProtoAuth>,
    ) -> Result<ListMembersOutput> {
        let client = self.atproto_client();
        let resolved = auth
            .cloned()
            .unwrap_or_else(|| self.bsky_resolve_auth(None));
        client
            .ozone_list_members(limit, cursor, Some(&resolved), None)
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_export_repo_car(&self, did: &Did, since: Option<&Tid>) -> Result<Vec<u8>> {
        self.atproto_client()
            .sync_get_repo(did, since)
            .await
            .map(|r| r.data)
            .map_err(TelegramError::from)
    }

    pub async fn bsky_connect_jetstream(
        &self,
        opts: &JetstreamSubscribeOptions,
    ) -> Result<JetstreamStream> {
        self.atproto_client()
            .jetstream()
            .connect(opts)
            .await
            .map_err(TelegramError::from)
    }
}

fn preference_entry_matches(existing: &Preferences, incoming: &Preferences) -> bool {
    match (existing, incoming) {
        (Preferences::ContentLabelPref(a), Preferences::ContentLabelPref(b)) => {
            a.label.eq_ignore_ascii_case(&b.label) && a.labeler_did == b.labeler_did
        }
        (Preferences::FeedViewPref(a), Preferences::FeedViewPref(b)) => a.feed == b.feed,
        _ => std::mem::discriminant(existing) == std::mem::discriminant(incoming),
    }
}

/// Pure read-modify-write merger for ATProto `app.bsky.actor.defs#preferences`.
/// Replaces only the matching logical entry (preserving all sibling preference variants
/// and distinct `ContentLabelPref` / `FeedViewPref` keys) or appends if absent.
pub fn merge_bsky_preference_entry(
    current: Vec<Preferences>,
    entry: Preferences,
) -> Vec<Preferences> {
    let mut out = Vec::with_capacity(current.len() + 1);
    let mut replaced = false;
    for existing in current {
        if preference_entry_matches(&existing, &entry) {
            if !replaced {
                out.push(entry.clone());
                replaced = true;
            }
        } else {
            out.push(existing);
        }
    }
    if !replaced {
        out.push(entry);
    }
    out
}
