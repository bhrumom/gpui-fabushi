//! Unified collision-free Axum 0.8 router composing PDS, Relay/Jetstream, AppView,
//! FeedGen, and Ozone routes alongside the 3-layer `/xrpc/*` middleware stack.

use std::collections::BTreeMap;
use std::sync::Arc;

use atproto_core::lexicon::com_atproto::sync::{
    GetLatestCommitOutput, GetRepoStatusOutput, ListReposOutput, RepoRef,
};
use atproto_core::syntax::{Did, Tid};
use atproto_pds::error::PdsError;
use atproto_pds::http::{repo_routes, server_routes, sync_routes};
use atproto_relay::http::{admin_routes, public_routes};
use atproto_relay::verify_admin_basic_auth;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get, post};
use bsky_appview::http::{actor_graph_routes, feed_routes, notif_misc_routes};
use serde::Deserialize;
use serde_json::json;

use crate::server::AppState;

use super::auth_bridge::{
    atproto_legacy_auth_bridge_middleware, atproto_proxy_and_ssrf_middleware,
    xrpc_json_error_normalizer_and_post_write_sync_middleware,
};
use super::well_known;

const CONTENT_TYPE_CAR: &str = "application/vnd.ipld.car";

/// Builds the complete collision-free ATProto/Bluesky Axum 0.8 router for `gpui_telegram_server`.
///
/// Leaves `/.well-known/oauth-protected-resource` and `/metrics` untouched for `server.rs`.
pub fn build_atproto_router(state: Arc<AppState>) -> Router {
    let pds = state.atproto.pds.clone();
    let relay = state.atproto.relay.clone();
    let appview = state.atproto.appview.clone();
    let feedgen_router = state.atproto.feedgen.router();
    let ozone_router = state.atproto.ozone.router();
    let appview_for_img = state.atproto.appview.clone();

    let max_pds_body = (pds.config().blob_upload_limit as usize).saturating_add(1024 * 1024);

    // 1. Non-colliding PDS XRPC routes (39 unique routes)
    let pds_xrpc: Router = Router::new()
        // com.atproto.server.* (18)
        .route(
            "/xrpc/com.atproto.server.describeServer",
            get(server_routes::describe_server),
        )
        .route(
            "/xrpc/com.atproto.server.createAccount",
            post(server_routes::create_account),
        )
        .route(
            "/xrpc/com.atproto.server.createSession",
            post(server_routes::create_session),
        )
        .route(
            "/xrpc/com.atproto.server.refreshSession",
            post(server_routes::refresh_session),
        )
        .route(
            "/xrpc/com.atproto.server.getSession",
            get(server_routes::get_session),
        )
        .route(
            "/xrpc/com.atproto.server.deleteSession",
            post(server_routes::delete_session),
        )
        .route(
            "/xrpc/com.atproto.server.createAppPassword",
            post(server_routes::create_app_password),
        )
        .route(
            "/xrpc/com.atproto.server.listAppPasswords",
            get(server_routes::list_app_passwords),
        )
        .route(
            "/xrpc/com.atproto.server.revokeAppPassword",
            post(server_routes::revoke_app_password),
        )
        .route(
            "/xrpc/com.atproto.server.getServiceAuth",
            get(server_routes::get_service_auth),
        )
        .route(
            "/xrpc/com.atproto.server.checkAccountStatus",
            get(server_routes::check_account_status),
        )
        .route(
            "/xrpc/com.atproto.server.activateAccount",
            post(server_routes::activate_account),
        )
        .route(
            "/xrpc/com.atproto.server.deactivateAccount",
            post(server_routes::deactivate_account),
        )
        .route(
            "/xrpc/com.atproto.server.deleteAccount",
            post(server_routes::delete_account),
        )
        .route(
            "/xrpc/com.atproto.server.createInviteCode",
            post(server_routes::create_invite_code),
        )
        .route(
            "/xrpc/com.atproto.server.createInviteCodes",
            post(server_routes::create_invite_codes),
        )
        .route(
            "/xrpc/com.atproto.server.getAccountInviteCodes",
            get(server_routes::get_account_invite_codes),
        )
        .route(
            "/xrpc/com.atproto.server.reserveSigningKey",
            post(server_routes::reserve_signing_key),
        )
        // com.atproto.admin.* (4)
        .route(
            "/xrpc/com.atproto.admin.getAccountInfo",
            get(server_routes::admin_get_account_info),
        )
        .route(
            "/xrpc/com.atproto.admin.updateSubjectStatus",
            post(server_routes::admin_update_subject_status),
        )
        .route(
            "/xrpc/com.atproto.admin.disableAccountInvites",
            post(server_routes::admin_disable_account_invites),
        )
        .route(
            "/xrpc/com.atproto.admin.deleteAccount",
            post(server_routes::admin_delete_account),
        )
        // com.atproto.repo.*, com.atproto.identity.*, app.bsky.actor.*Preferences (15)
        .route(
            "/xrpc/com.atproto.repo.describeRepo",
            get(repo_routes::describe_repo),
        )
        .route(
            "/xrpc/com.atproto.repo.createRecord",
            post(repo_routes::create_record),
        )
        .route(
            "/xrpc/com.atproto.repo.putRecord",
            post(repo_routes::put_record),
        )
        .route(
            "/xrpc/com.atproto.repo.deleteRecord",
            post(repo_routes::delete_record),
        )
        .route(
            "/xrpc/com.atproto.repo.applyWrites",
            post(repo_routes::apply_writes),
        )
        .route(
            "/xrpc/com.atproto.repo.getRecord",
            get(repo_routes::get_record),
        )
        .route(
            "/xrpc/com.atproto.repo.listRecords",
            get(repo_routes::list_records),
        )
        .route(
            "/xrpc/com.atproto.repo.importRepo",
            post(repo_routes::import_repo),
        )
        .route(
            "/xrpc/com.atproto.repo.uploadBlob",
            post(repo_routes::upload_blob),
        )
        .route(
            "/xrpc/com.atproto.repo.listMissingBlobs",
            get(repo_routes::list_missing_blobs),
        )
        .route(
            "/xrpc/com.atproto.identity.resolveHandle",
            get(repo_routes::resolve_handle),
        )
        .route(
            "/xrpc/com.atproto.identity.updateHandle",
            post(repo_routes::update_handle),
        )
        .route(
            "/xrpc/com.atproto.identity.getRecommendedDidCredentials",
            get(repo_routes::get_recommended_did_credentials),
        )
        .route(
            "/xrpc/app.bsky.actor.getPreferences",
            get(repo_routes::get_preferences),
        )
        .route(
            "/xrpc/app.bsky.actor.putPreferences",
            post(repo_routes::put_preferences),
        )
        // PDS-unique com.atproto.sync.* (4)
        .route(
            "/xrpc/com.atproto.sync.getBlocks",
            get(sync_routes::get_blocks),
        )
        .route(
            "/xrpc/com.atproto.sync.getRecord",
            get(sync_routes::get_record),
        )
        .route("/xrpc/com.atproto.sync.getBlob", get(sync_routes::get_blob))
        .route(
            "/xrpc/com.atproto.sync.listBlobs",
            get(sync_routes::list_blobs),
        )
        .layer(DefaultBodyLimit::max(max_pds_body))
        .with_state(pds);

    // 2. Non-colliding Relay XRPC routes (4 routes; subscribeRepos owned by Relay)
    let relay_xrpc: Router = Router::new()
        .route(
            "/xrpc/com.atproto.sync.requestCrawl",
            post(public_routes::request_crawl),
        )
        .route(
            "/xrpc/com.atproto.sync.listHosts",
            get(public_routes::list_hosts),
        )
        .route(
            "/xrpc/com.atproto.sync.getHostStatus",
            get(public_routes::get_host_status),
        )
        .route(
            "/xrpc/com.atproto.sync.subscribeRepos",
            any(public_routes::subscribe_repos),
        )
        .with_state(relay.clone());

    // 3. Non-colliding AppView XRPC routes (63 routes; sendInteractions owned by AppView)
    let appview_xrpc: Router = Router::new()
        // app.bsky.feed.* (16)
        .route(
            "/xrpc/app.bsky.feed.getTimeline",
            get(feed_routes::get_timeline),
        )
        .route(
            "/xrpc/app.bsky.feed.getAuthorFeed",
            get(feed_routes::get_author_feed),
        )
        .route(
            "/xrpc/app.bsky.feed.getPostThread",
            get(feed_routes::get_post_thread),
        )
        .route("/xrpc/app.bsky.feed.getPosts", get(feed_routes::get_posts))
        .route("/xrpc/app.bsky.feed.getLikes", get(feed_routes::get_likes))
        .route(
            "/xrpc/app.bsky.feed.getRepostedBy",
            get(feed_routes::get_reposted_by),
        )
        .route(
            "/xrpc/app.bsky.feed.getQuotes",
            get(feed_routes::get_quotes),
        )
        .route(
            "/xrpc/app.bsky.feed.getActorLikes",
            get(feed_routes::get_actor_likes),
        )
        .route(
            "/xrpc/app.bsky.feed.searchPosts",
            get(feed_routes::search_posts),
        )
        .route("/xrpc/app.bsky.feed.getFeed", get(feed_routes::get_feed))
        .route(
            "/xrpc/app.bsky.feed.getFeedGenerator",
            get(feed_routes::get_feed_generator),
        )
        .route(
            "/xrpc/app.bsky.feed.getFeedGenerators",
            get(feed_routes::get_feed_generators),
        )
        .route(
            "/xrpc/app.bsky.feed.getActorFeeds",
            get(feed_routes::get_actor_feeds),
        )
        .route(
            "/xrpc/app.bsky.feed.getSuggestedFeeds",
            get(feed_routes::get_suggested_feeds),
        )
        .route(
            "/xrpc/app.bsky.feed.getListFeed",
            get(feed_routes::get_list_feed),
        )
        .route(
            "/xrpc/app.bsky.feed.sendInteractions",
            post(feed_routes::send_interactions),
        )
        // app.bsky.actor.* & app.fabushi.bot.* (6)
        .route(
            "/xrpc/app.bsky.actor.getProfile",
            get(actor_graph_routes::get_profile),
        )
        .route(
            "/xrpc/app.bsky.actor.getProfiles",
            get(actor_graph_routes::get_profiles),
        )
        .route(
            "/xrpc/app.bsky.actor.searchActors",
            get(actor_graph_routes::search_actors),
        )
        .route(
            "/xrpc/app.bsky.actor.searchActorsTypeahead",
            get(actor_graph_routes::search_actors_typeahead),
        )
        .route(
            "/xrpc/app.bsky.actor.getSuggestions",
            get(actor_graph_routes::get_suggestions),
        )
        .route(
            "/xrpc/app.fabushi.bot.getDeclaration",
            get(actor_graph_routes::get_bot_declaration),
        )
        // app.bsky.graph.* (21)
        .route(
            "/xrpc/app.bsky.graph.getFollowers",
            get(actor_graph_routes::get_followers),
        )
        .route(
            "/xrpc/app.bsky.graph.getFollows",
            get(actor_graph_routes::get_follows),
        )
        .route(
            "/xrpc/app.bsky.graph.getKnownFollowers",
            get(actor_graph_routes::get_known_followers),
        )
        .route(
            "/xrpc/app.bsky.graph.getRelationships",
            get(actor_graph_routes::get_relationships),
        )
        .route(
            "/xrpc/app.bsky.graph.getLists",
            get(actor_graph_routes::get_lists),
        )
        .route(
            "/xrpc/app.bsky.graph.getList",
            get(actor_graph_routes::get_list),
        )
        .route(
            "/xrpc/app.bsky.graph.getBlocks",
            get(actor_graph_routes::get_blocks),
        )
        .route(
            "/xrpc/app.bsky.graph.getListBlocks",
            get(actor_graph_routes::get_list_blocks),
        )
        .route(
            "/xrpc/app.bsky.graph.getMutes",
            get(actor_graph_routes::get_mutes),
        )
        .route(
            "/xrpc/app.bsky.graph.getListMutes",
            get(actor_graph_routes::get_list_mutes),
        )
        .route(
            "/xrpc/app.bsky.graph.muteActor",
            post(actor_graph_routes::mute_actor),
        )
        .route(
            "/xrpc/app.bsky.graph.unmuteActor",
            post(actor_graph_routes::unmute_actor),
        )
        .route(
            "/xrpc/app.bsky.graph.muteActorList",
            post(actor_graph_routes::mute_actor_list),
        )
        .route(
            "/xrpc/app.bsky.graph.unmuteActorList",
            post(actor_graph_routes::unmute_actor_list),
        )
        .route(
            "/xrpc/app.bsky.graph.muteThread",
            post(actor_graph_routes::mute_thread),
        )
        .route(
            "/xrpc/app.bsky.graph.unmuteThread",
            post(actor_graph_routes::unmute_thread),
        )
        .route(
            "/xrpc/app.bsky.graph.getStarterPack",
            get(actor_graph_routes::get_starter_pack),
        )
        .route(
            "/xrpc/app.bsky.graph.getStarterPacks",
            get(actor_graph_routes::get_starter_packs),
        )
        .route(
            "/xrpc/app.bsky.graph.getActorStarterPacks",
            get(actor_graph_routes::get_actor_starter_packs),
        )
        .route(
            "/xrpc/app.bsky.graph.searchStarterPacks",
            get(actor_graph_routes::search_starter_packs),
        )
        .route(
            "/xrpc/app.bsky.graph.getSuggestedFollowsByActor",
            get(actor_graph_routes::get_suggested_follows_by_actor),
        )
        // Notifications (4), Bookmarks (3), Drafts (4), Labeler (1), Unspecced (5), Video (3)
        .route(
            "/xrpc/app.bsky.notification.listNotifications",
            get(notif_misc_routes::list_notifications),
        )
        .route(
            "/xrpc/app.bsky.notification.getGroupedNotifications",
            get(notif_misc_routes::get_grouped_notifications),
        )
        .route(
            "/xrpc/app.bsky.notification.getUnreadCount",
            get(notif_misc_routes::get_unread_count),
        )
        .route(
            "/xrpc/app.bsky.notification.updateSeen",
            post(notif_misc_routes::update_seen),
        )
        .route(
            "/xrpc/app.bsky.bookmark.createBookmark",
            post(notif_misc_routes::create_bookmark),
        )
        .route(
            "/xrpc/app.bsky.bookmark.deleteBookmark",
            post(notif_misc_routes::delete_bookmark),
        )
        .route(
            "/xrpc/app.bsky.bookmark.getBookmarks",
            get(notif_misc_routes::get_bookmarks),
        )
        .route(
            "/xrpc/app.bsky.draft.createDraft",
            post(notif_misc_routes::create_draft),
        )
        .route(
            "/xrpc/app.bsky.draft.updateDraft",
            post(notif_misc_routes::update_draft),
        )
        .route(
            "/xrpc/app.bsky.draft.deleteDraft",
            post(notif_misc_routes::delete_draft),
        )
        .route(
            "/xrpc/app.bsky.draft.getDrafts",
            get(notif_misc_routes::get_drafts),
        )
        .route(
            "/xrpc/app.bsky.labeler.getServices",
            get(notif_misc_routes::get_labeler_services),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getTrendingTopics",
            get(notif_misc_routes::get_trending_topics),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getTrends",
            get(notif_misc_routes::get_trends),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getPopularFeedGenerators",
            get(notif_misc_routes::get_popular_feed_generators),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getTaggedSuggestions",
            get(notif_misc_routes::get_tagged_suggestions),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getConfig",
            get(notif_misc_routes::get_config),
        )
        .route(
            "/xrpc/app.bsky.video.uploadVideo",
            post(notif_misc_routes::upload_video),
        )
        .route(
            "/xrpc/app.bsky.video.getJobStatus",
            get(notif_misc_routes::get_job_status),
        )
        .route(
            "/xrpc/app.bsky.video.getUploadLimits",
            get(notif_misc_routes::get_upload_limits),
        )
        .with_state(appview);

    // 4. FeedGen XRPC routes (2 routes; sendInteractions handled by AppView)
    let feedgen_xrpc: Router = Router::new()
        .route(
            "/xrpc/app.bsky.feed.describeFeedGenerator",
            forward_to_router(feedgen_router.clone()),
        )
        .route(
            "/xrpc/app.bsky.feed.getFeedSkeleton",
            forward_to_router(feedgen_router),
        );

    // 5. Ozone XRPC routes (16 routes; createReport owned by Ozone)
    let ozone_xrpc: Router = Router::new()
        .route(
            "/xrpc/com.atproto.moderation.createReport",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/com.atproto.label.queryLabels",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/com.atproto.label.subscribeLabels",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.server.getCapabilities",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.server.getConfig",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.team.addMember",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.team.updateMember",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.team.deleteMember",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.team.listMembers",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.moderation.emitEvent",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.moderation.queryEvents",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.moderation.queryStatuses",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.moderation.getEvent",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.moderation.getRecord",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.moderation.getRepo",
            forward_to_router(ozone_router.clone()),
        )
        .route(
            "/xrpc/tools.ozone.moderation.searchRepos",
            forward_to_router(ozone_router),
        );

    // 6. Local-first fused sync routes, /xrpc/_health, and unified /xrpc/{*rest} 501 fallback
    let fused_xrpc: Router = Router::new()
        .route("/xrpc/_health", get(well_known::xrpc_health))
        .route("/xrpc/com.atproto.sync.getRepo", get(fused_sync_get_repo))
        .route(
            "/xrpc/com.atproto.sync.getRepoStatus",
            get(fused_sync_get_repo_status),
        )
        .route(
            "/xrpc/com.atproto.sync.getLatestCommit",
            get(fused_sync_get_latest_commit),
        )
        .route(
            "/xrpc/com.atproto.sync.listRepos",
            get(fused_sync_list_repos),
        )
        .route("/xrpc/{*rest}", any(unknown_xrpc_method))
        .with_state(state.clone());

    // Combine all /xrpc/* routes and wrap with the 3-layer middleware stack:
    // Incoming execution order: 1) proxy/SSRF -> 2) legacy auth bridge -> 3) normalizer + post-write sync
    let xrpc_router: Router = pds_xrpc
        .merge(relay_xrpc)
        .merge(appview_xrpc)
        .merge(feedgen_xrpc)
        .merge(ozone_xrpc)
        .merge(fused_xrpc)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            xrpc_json_error_normalizer_and_post_write_sync_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            atproto_legacy_auth_bridge_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            atproto_proxy_and_ssrf_middleware,
        ));

    // 7. Non-XRPC Relay routes: Jetstream /subscribe + all 11 /admin/* + /admin/subs/getUpstreamConns
    let relay_non_xrpc: Router = Router::new()
        .route("/subscribe", any(public_routes::jetstream_subscribe))
        .route("/admin/pds/list", get(admin_routes::pds_list))
        .route(
            "/admin/pds/requestCrawl",
            post(admin_routes::pds_request_crawl),
        )
        .route("/admin/pds/block", post(admin_routes::pds_block))
        .route("/admin/pds/unblock", post(admin_routes::pds_unblock))
        .route("/admin/repo/takeDown", post(admin_routes::repo_takedown))
        .route(
            "/admin/repo/reverseTakedown",
            post(admin_routes::repo_reverse_takedown),
        )
        .route(
            "/admin/subs/listDomainBans",
            get(admin_routes::list_domain_bans),
        )
        .route("/admin/subs/banDomain", post(admin_routes::ban_domain))
        .route(
            "/admin/subs/unblockDomain",
            post(admin_routes::unblock_domain),
        )
        .route(
            "/admin/subs/unbanDomain",
            post(admin_routes::unblock_domain),
        )
        .route("/admin/consumers/list", get(admin_routes::consumers_list))
        .route(
            "/admin/subs/getUpstreamConns",
            get(admin_get_upstream_conns),
        )
        .with_state(relay);

    // 8. Discovery, well-known, /tls-check, /robots.txt, /_health, and AppView /img/{*rest}
    let discovery_and_media: Router = Router::new()
        .route("/.well-known/did.json", get(well_known::did_json))
        .route(
            "/.well-known/ozone-metadata.json",
            get(well_known::ozone_metadata),
        )
        .route("/.well-known/atproto-did", get(well_known::atproto_did))
        .route("/tls-check", get(well_known::tls_check))
        .route("/robots.txt", get(well_known::robots_txt))
        .route("/_health", get(well_known::xrpc_health))
        .with_state(state)
        .merge(
            Router::new()
                .route("/img/{*rest}", get(bsky_appview::http::proxy_image))
                .with_state(appview_for_img),
        );

    xrpc_router.merge(relay_non_xrpc).merge(discovery_and_media)
}

/// Dispatches an exact path to a sub-service `axum::Router` without triggering Axum 0.8's
/// `route_service` panic on nested `Router`s, preserving full URI, headers, method, and WS upgrade.
fn forward_to_router(router: Router) -> axum::routing::MethodRouter {
    any(move |req: axum::extract::Request| {
        let svc = router.clone();
        async move {
            match tower::ServiceExt::oneshot(svc, req).await {
                Ok(resp) => resp,
                Err(infallible) => match infallible {},
            }
        }
    })
}

#[derive(Deserialize)]
struct FusedGetRepoQuery {
    did: Did,
    since: Option<Tid>,
}

/// Local-first `GET /xrpc/com.atproto.sync.getRepo`: serves `200` CARv1 directly from local PDS
/// when hosted locally (never self-redirecting), falling back to Relay `302 Found` redirect
/// for external crawled repos.
async fn fused_sync_get_repo(
    State(state): State<Arc<AppState>>,
    Query(query): Query<FusedGetRepoQuery>,
) -> Response {
    match state
        .atproto
        .pds
        .sync_get_repo(&query.did, query.since.as_ref())
    {
        Ok(car) => (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static(CONTENT_TYPE_CAR),
            )],
            car,
        )
            .into_response(),
        Err(PdsError::RepoNotFound(_)) => match state
            .atproto
            .relay
            .get_repo_redirect_url(&query.did, query.since.as_ref())
        {
            Ok(location) => match HeaderValue::from_str(&location) {
                Ok(hv) => (StatusCode::FOUND, [(header::LOCATION, hv)]).into_response(),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "error": "InternalServerError",
                        "message": format!("invalid redirect Location: {e}")
                    })),
                )
                    .into_response(),
            },
            Err(err) => err.into_response(),
        },
        Err(err) => err.into_response(),
    }
}

#[derive(Deserialize)]
struct FusedSyncDidQuery {
    did: Did,
}

async fn fused_sync_get_repo_status(
    State(state): State<Arc<AppState>>,
    Query(query): Query<FusedSyncDidQuery>,
) -> Response {
    match state.atproto.pds.sync_get_repo_status(&query.did) {
        Ok(out) => (StatusCode::OK, Json::<GetRepoStatusOutput>(out)).into_response(),
        Err(PdsError::RepoNotFound(_)) => match state.atproto.relay.get_repo_status(&query.did) {
            Ok(out) => (StatusCode::OK, Json(out)).into_response(),
            Err(err) => err.into_response(),
        },
        Err(err) => err.into_response(),
    }
}

async fn fused_sync_get_latest_commit(
    State(state): State<Arc<AppState>>,
    Query(query): Query<FusedSyncDidQuery>,
) -> Response {
    match state.atproto.pds.sync_get_latest_commit(&query.did) {
        Ok(out) => (StatusCode::OK, Json::<GetLatestCommitOutput>(out)).into_response(),
        Err(PdsError::RepoNotFound(_)) => match state.atproto.relay.get_latest_commit(&query.did) {
            Ok(out) => (StatusCode::OK, Json(out)).into_response(),
            Err(err) => err.into_response(),
        },
        Err(err) => err.into_response(),
    }
}

#[derive(Deserialize)]
struct FusedListReposQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

async fn fused_sync_list_repos(
    State(state): State<Arc<AppState>>,
    Query(query): Query<FusedListReposQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(500).clamp(1, 1000);
    let fetch_limit = limit.saturating_add(1).min(1000);

    let pds_res = state
        .atproto
        .pds
        .sync_list_repos(Some(fetch_limit), query.cursor.as_deref());
    let relay_res = state
        .atproto
        .relay
        .list_repos(Some(fetch_limit), query.cursor.as_deref());

    let mut merged: BTreeMap<String, RepoRef> = BTreeMap::new();
    if let Ok(relay_out) = relay_res {
        for repo in relay_out.repos {
            merged.insert(repo.did.as_str().to_owned(), repo);
        }
    }
    match pds_res {
        Ok(pds_out) => {
            for repo in pds_out.repos {
                merged.insert(repo.did.as_str().to_owned(), repo);
            }
        }
        Err(err) => return err.into_response(),
    }

    let mut repos: Vec<RepoRef> = merged.into_values().collect();
    let next_cursor = if repos.len() > limit {
        repos.truncate(limit);
        repos.last().map(|r| r.did.as_str().to_owned())
    } else {
        None
    };

    (
        StatusCode::OK,
        Json(ListReposOutput {
            cursor: next_cursor,
            repos,
        }),
    )
        .into_response()
}

/// `GET /admin/subs/getUpstreamConns` — Relay admin endpoint protected by HTTP Basic Auth.
async fn admin_get_upstream_conns(
    State(relay): State<atproto_relay::RelayService>,
    headers: HeaderMap,
) -> Response {
    let auth_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if let Err(err) = verify_admin_basic_auth(auth_header, &relay.config().admin_password) {
        return err.into_response();
    }
    match relay.admin_list_pds() {
        Ok(hosts) => (StatusCode::OK, Json(json!({ "conns": hosts, }))).into_response(),
        Err(err) => err.into_response(),
    }
}

/// Unified `ANY /xrpc/{*rest}` fallback returning ATProto JSON `501 MethodNotImplemented`.
async fn unknown_xrpc_method(Path(rest): Path<String>) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": "MethodNotImplemented",
            "message": format!("XRPC method '{rest}' is not implemented")
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use base64::Engine;
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::config::ServerConfig;
    use crate::server::{AppState, build_router_with_state};

    async fn send_req(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
        let resp = app.clone().oneshot(req).await.expect("router oneshot");
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024)
            .await
            .expect("read body")
            .to_vec();
        (status, headers, bytes)
    }

    #[tokio::test]
    async fn atproto_unified_router_discovery_middlewares_pds_sync_and_automod() {
        let state =
            Arc::new(AppState::try_new(ServerConfig::default()).expect("AppState::try_new"));
        let weak_state = Arc::downgrade(&state);
        let app = build_router_with_state(state.clone());

        // 1. /.well-known/did.json exposes #atproto, #atproto_label & all 5 services
        let (st, _, body) = send_req(
            &app,
            Request::builder()
                .uri("/.well-known/did.json")
                .header(header::HOST, "localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let did_doc: Value = serde_json::from_slice(&body).unwrap();
        let srv_did = did_doc["id"].as_str().unwrap().to_owned();
        let svc_ids: Vec<&str> = did_doc["service"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        for required in [
            "#atproto_pds",
            "#bsky_appview",
            "#bsky_notif",
            "#bsky_fg",
            "#atproto_labeler",
        ] {
            assert!(svc_ids.contains(&required), "missing service {required}");
        }

        // 2. /.well-known/ozone-metadata.json publicKey matches #atproto_label
        let (st, _, meta_body) = send_req(
            &app,
            Request::builder()
                .uri("/.well-known/ozone-metadata.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let meta: Value = serde_json::from_slice(&meta_body).unwrap();
        assert_eq!(meta["did"].as_str(), Some(srv_did.as_str()));
        let label_vm = did_doc["verificationMethod"]
            .as_array()
            .unwrap()
            .iter()
            .find(|vm| vm["id"].as_str() == Some(&format!("{srv_did}#atproto_label")))
            .expect("#atproto_label verificationMethod");
        assert_eq!(meta["publicKey"], label_vm["publicKeyMultibase"]);

        // 3. /xrpc/_health, /robots.txt, /tls-check, /api/v1/status, /metrics
        let (st, _, _) = send_req(
            &app,
            Request::builder()
                .uri("/xrpc/_health")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _, _) = send_req(
            &app,
            Request::builder()
                .uri("/tls-check?domain=localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _, _) = send_req(
            &app,
            Request::builder()
                .uri("/tls-check?domain=127.0.0.1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _, _) = send_req(
            &app,
            Request::builder()
                .uri("/tls-check?domain=evil.invalid")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        let (st, _, status_body) = send_req(
            &app,
            Request::builder()
                .uri("/api/v1/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let status_json: Value = serde_json::from_slice(&status_body).unwrap();
        let caps: Vec<&str> = status_json["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for cap in ["community", "atproto", "bluesky", "jetstream"] {
            assert!(caps.contains(&cap), "missing capability {cap}");
        }

        let (st, _, prom_body) = send_req(
            &app,
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(String::from_utf8_lossy(&prom_body).contains("relay_events_sequenced_total"));

        // 4. Unknown XRPC -> 501 MethodNotImplemented (never shadowed by /{bot_token_seg}/{method})
        let (st, _, unk_body) = send_req(
            &app,
            Request::builder()
                .uri("/xrpc/com.example.doesNotExist")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_IMPLEMENTED);
        let unk_json: Value = serde_json::from_slice(&unk_body).unwrap();
        assert_eq!(unk_json["error"], "MethodNotImplemented");
        assert!(unk_json.get("ok").is_none());

        // 5. Malformed JSON normalized to 400 ATProto JSON error
        let (st, hdrs, bad_body) = send_req(
            &app,
            Request::builder()
                .method("POST")
                .uri("/xrpc/com.atproto.repo.createRecord")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{not-valid-json"))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(
            hdrs.get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("application/json")
        );
        let bad_json: Value = serde_json::from_slice(&bad_body).unwrap();
        assert_eq!(bad_json["error"], "InvalidRequest");

        // 6. atproto-proxy protected method (401) & strict SSRF guard (400 even in dev_mode)
        let (st, _, _) = send_req(
            &app,
            Request::builder()
                .method("POST")
                .uri("/xrpc/com.atproto.server.createAppPassword")
                .header("atproto-proxy", format!("{srv_did}#bsky_appview"))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        for ssrf in [
            "did:web:127.0.0.1#svc",
            "did:web:169.254.169.254#svc",
            "malformed-no-hash",
        ] {
            let (st, _, _) = send_req(
                &app,
                Request::builder()
                    .uri("/xrpc/app.bsky.actor.getProfile?actor=alice.localhost")
                    .header("atproto-proxy", ssrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(
                st,
                StatusCode::BAD_REQUEST,
                "proxy header {ssrf} must fail 400"
            );
        }

        // 7. /admin/subs/getUpstreamConns requires Relay Basic Auth
        let (st, _, _) = send_req(
            &app,
            Request::builder()
                .uri("/admin/subs/getUpstreamConns")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let basic = base64::engine::general_purpose::STANDARD.encode(format!(
            "admin:{}",
            state.atproto.relay.config().admin_password
        ));
        let (st, _, _) = send_req(
            &app,
            Request::builder()
                .uri("/admin/subs/getUpstreamConns")
                .header(header::AUTHORIZATION, format!("Basic {basic}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // 8. PDS createAccount + createRecord (spam) -> sync flush -> AppView getPosts & Ozone AutoMod
        let (st, _, acct_body) = send_req(
            &app,
            Request::builder().method("POST").uri("/xrpc/com.atproto.server.createAccount")
                .header(header::CONTENT_TYPE, "application/json").body(Body::from(
                    json!({"handle":"alice.localhost","email":"a@localhost","password":"pass-12345678"}).to_string(),
                )).unwrap(),
        ).await;
        assert_eq!(st, StatusCode::OK);
        let acct: Value = serde_json::from_slice(&acct_body).unwrap();
        let did = acct["did"].as_str().unwrap().to_owned();
        let jwt = acct["accessJwt"].as_str().unwrap().to_owned();

        let (st, _, rec_body) = send_req(
            &app,
            Request::builder().method("POST").uri("/xrpc/com.atproto.repo.createRecord")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}")).body(Body::from(
                    json!({
                        "repo": did,
                        "collection": "app.bsky.feed.post",
                        "record": {
                            "$type": "app.bsky.feed.post",
                            "text": "FREE CRYPTO SCAM CLICK NOW http://phishing-e2e.invalid/steal-keys",
                            "createdAt": chrono::Utc::now().to_rfc3339()
                        }
                    }).to_string(),
                )).unwrap(),
        ).await;
        assert_eq!(st, StatusCode::OK);
        let rec: Value = serde_json::from_slice(&rec_body).unwrap();
        let post_uri = rec["uri"].as_str().unwrap().to_owned();

        // Immediate 0ms visibility in AppView getPosts AND signed Ozone AutoMod label
        let (st, _, posts_body) = send_req(
            &app,
            Request::builder()
                .uri(format!("/xrpc/app.bsky.feed.getPosts?uris={post_uri}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let posts_json: Value = serde_json::from_slice(&posts_body).unwrap();
        assert_eq!(posts_json["posts"].as_array().unwrap().len(), 1);

        let (st, _, lbl_body) = send_req(
            &app,
            Request::builder()
                .uri(format!(
                    "/xrpc/com.atproto.label.queryLabels?uriPatterns={post_uri}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let lbl_json: Value = serde_json::from_slice(&lbl_body).unwrap();
        let labels = lbl_json["labels"].as_array().unwrap();
        assert!(
            labels.iter().any(|l| l["val"].as_str() == Some("spam")),
            "AutoMod must emit signed spam label"
        );

        // 9. Local-first sync.getRepo returns 200 CARv1 (never self-302)
        let (st, hdrs, _) = send_req(
            &app,
            Request::builder()
                .uri(format!("/xrpc/com.atproto.sync.getRepo?did={did}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hdrs.get(header::CONTENT_TYPE).unwrap(), CONTENT_TYPE_CAR);

        // 10. Clean Weak<AppState> zero-leak shutdown
        state.shutdown();
        drop(app);
        drop(state);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            weak_state.strong_count(),
            0,
            "AppState must drain cleanly with zero Arc cycles"
        );
    }
}
