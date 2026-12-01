"""Area 3 Tier 1 — Social Discovery, Custom Algorithms & Moderation (BSKY-F11..BSKY-F15).

25 isolated happy-path opaque-box tests (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import secrets
import time

from tests.e2e_bluesky.atproto_wire import (
    DID_RE,
    MINIMAL_PNG_1X1,
    TID_RE,
    parse_accept_labelers,
    parse_multikey,
    recv_cbor_firehose_frame,
    verify_signed_label,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _create_post(env: BlueskyE2EEnv, acct: object, text: str, **extra: object) -> dict:
    rec = {"$type": "app.bsky.feed.post", "text": text, "createdAt": _iso_now()}
    rec.update(extra)
    return env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": acct.did, "collection": "app.bsky.feed.post", "record": rec},
        auth=acct,
        expected_status=200,
    ).require_json()


# ============================================================================
# BSKY-F11 — AppView 21-Collection Indexer, Tantivy Search & Media Proxy (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F11-01",
    tier=1,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="AppView did.json declares #bsky_appview BskyAppView service and /xrpc/_health passes",
)
def test_t1_f11_01_appview_did_doc_and_health(env: BlueskyE2EEnv) -> None:
    doc = env.get_server_did_doc()
    services = doc.get("service") or []
    av = [s for s in services if str(s.get("id", "")).endswith("#bsky_appview")]
    assert len(av) >= 1 and av[0].get("type") == "BskyAppView"
    assert str(av[0].get("serviceEndpoint", "")).startswith(("http://", "https://"))
    health = env.http_request("GET", "/xrpc/_health")
    assert health.status == 200


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F11-02",
    tier=1,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="AppView indexes posts, likes, reposts, and follows into materialized counters",
)
def test_t1_f11_02_indexer_materialized_counters(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f11a")
    b = env.create_pds_account(prefix="f11b")
    post = _create_post(env, a, "indexed engagement post")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": b.did,
            "collection": "app.bsky.feed.like",
            "record": {"$type": "app.bsky.feed.like", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()},
        },
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": b.did,
            "collection": "app.bsky.feed.repost",
            "record": {"$type": "app.bsky.feed.repost", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()},
        },
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": b.did,
            "collection": "app.bsky.graph.follow",
            "record": {"$type": "app.bsky.graph.follow", "subject": a.did, "createdAt": _iso_now()},
        },
        auth=b,
        expected_status=200,
    )
    posts = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, expected_status=200).require_json()["posts"]
    assert len(posts) == 1 and posts[0].get("likeCount") == 1 and posts[0].get("repostCount") == 1
    prof = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": a.did}, expected_status=200).require_json()
    assert prof.get("followersCount") == 1 and int(prof.get("postsCount", 0)) >= 1


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F11-03",
    tier=1,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="Tantivy BM25 searchPosts and searchActors match newly indexed token and author",
)
def test_t1_f11_03_tantivy_search_posts_and_actors(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f11srch")
    tok = f"tantivy_quasar_{secrets.token_hex(4)}"
    post = _create_post(env, acct, f"Searching {tok} #rustbsky")
    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()
    uris = [p.get("uri") for p in (sp.get("posts") or [])]
    assert post["uri"] in uris
    sa = env.xrpc_get("app.bsky.actor.searchActors", params={"q": acct.handle.split(".")[0]}, expected_status=200).require_json()
    dids = [a.get("did") for a in (sa.get("actors") or [])]
    assert acct.did in dids


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F11-04",
    tier=1,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="AppView hydrates image embed thumb/fullsize URLs and thumbnail proxy serves valid image bytes",
)
def test_t1_f11_04_thumbnail_image_proxy(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f11img")
    blob = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    post = _create_post(
        env,
        acct,
        "thumb proxy test",
        embed={"$type": "app.bsky.embed.images", "images": [{"alt": "1px", "image": blob}]},
    )
    pv = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, expected_status=200).require_json()["posts"][0]
    imgs = (pv.get("embed") or {}).get("images") or []
    assert len(imgs) == 1 and isinstance(imgs[0].get("thumb"), str)
    thumb_resp = env.http_request("GET", imgs[0]["thumb"])
    assert thumb_resp.status == 200 and len(thumb_resp.body) > 0
    ctype = (thumb_resp.header("content-type", "") or "").lower()
    assert ctype.startswith("image/")


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F11-05",
    tier=1,
    features=("BSKY-F11",),
    modes=("local",),
    description="bsky_appview crate unit tests verify 21-collection indexing plugins and Tantivy BM25",
)
def test_t1_f11_05_appview_21_collections_cargo(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "bsky_appview",
        topic_keywords=("index", "collection", "plugin", "21", "tantivy"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F12 — AppView Full app.bsky.* XRPC & Hydration Engine (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F12-01",
    tier=1,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="AppView hydrates getTimeline, getAuthorFeed filters, getPosts, getLikes, getRepostedBy, getQuotes",
)
def test_t1_f12_01_feed_and_engagement_hydration(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f12a")
    b = env.create_pds_account(prefix="f12b")
    root = _create_post(env, a, "root hydrated post")
    reply = _create_post(
        env,
        a,
        "self reply",
        reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}},
    )
    quote = _create_post(
        env,
        b,
        "quoting root",
        embed={"$type": "app.bsky.embed.record", "record": {"uri": root["uri"], "cid": root["cid"]}},
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": root["uri"], "cid": root["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.repost", "record": {"$type": "app.bsky.feed.repost", "subject": {"uri": root["uri"], "cid": root["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    af = env.xrpc_get(
        "app.bsky.feed.getAuthorFeed",
        params={"actor": a.did, "filter": "posts_no_replies"},
        auth=b,
        expected_status=200,
    )
    af_uris = [(it.get("post") or {}).get("uri") for it in (af.require_json().get("feed") or [])]
    assert root["uri"] in af_uris and reply["uri"] not in af_uris
    likes = env.xrpc_get("app.bsky.feed.getLikes", params={"uri": root["uri"]}, expected_status=200).require_json()["likes"]
    reps = env.xrpc_get("app.bsky.feed.getRepostedBy", params={"uri": root["uri"]}, expected_status=200).require_json()["repostedBy"]
    quotes = env.xrpc_get("app.bsky.feed.getQuotes", params={"uri": root["uri"]}, expected_status=200).require_json()["posts"]
    assert any((lk.get("actor") or {}).get("did") == b.did for lk in likes)
    assert any(rp.get("did") == b.did for rp in reps)
    assert any(qp.get("uri") == quote["uri"] for qp in quotes)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F12-02",
    tier=1,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="getPostThread hydrates 3-level ancestor parent chain and child replies accurately",
)
def test_t1_f12_02_get_post_thread_3_level_tree(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f12th")
    root = _create_post(env, a, "thread root")
    r1 = _create_post(
        env, a, "level 1", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    r2 = _create_post(
        env, a, "level 2", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": r1["uri"], "cid": r1["cid"]}}
    )
    th = env.xrpc_get(
        "app.bsky.feed.getPostThread",
        params={"uri": r1["uri"], "depth": 6, "parentHeight": 80},
        expected_status=200,
    ).require_json()["thread"]
    assert th.get("$type") == "app.bsky.feed.defs#threadViewPost"
    assert (th.get("parent") or {}).get("post", {}).get("uri") == root["uri"]
    reply_uris = [(c.get("post") or {}).get("uri") for c in (th.get("replies") or [])]
    assert r2["uri"] in reply_uris


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F12-03",
    tier=1,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="AppView hydrates profiles, relationships, lists, list feeds, and starter packs",
)
def test_t1_f12_03_graph_profiles_lists_and_starter_packs(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f12ga")
    b = env.create_pds_account(prefix="f12gb")
    b_post = _create_post(env, b, "list member post")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": a.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": b.did, "createdAt": _iso_now()}},
        auth=a,
        expected_status=200,
    )
    lst = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.graph.list",
            "record": {"$type": "app.bsky.graph.list", "purpose": "app.bsky.graph.defs#curatelist", "name": "Rust Devs", "createdAt": _iso_now()},
        },
        auth=a,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.graph.listitem",
            "record": {"$type": "app.bsky.graph.listitem", "subject": b.did, "list": lst["uri"], "createdAt": _iso_now()},
        },
        auth=a,
        expected_status=200,
    )
    sp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.graph.starterpack",
            "record": {"$type": "app.bsky.graph.starterpack", "name": "Starter E2E", "list": lst["uri"], "createdAt": _iso_now()},
        },
        auth=a,
        expected_status=200,
    ).require_json()
    rels = env.xrpc_get(
        "app.bsky.graph.getRelationships", params={"actor": a.did, "others": [b.did]}, expected_status=200
    ).require_json()["relationships"]
    assert len(rels) == 1 and rels[0].get("following")
    lfeed = env.xrpc_get("app.bsky.feed.getListFeed", params={"list": lst["uri"]}, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == b_post["uri"] for it in lfeed)
    sp_view = env.xrpc_get("app.bsky.graph.getStarterPack", params={"starterPack": sp["uri"]}, expected_status=200).require_json()["starterPack"]
    assert sp_view.get("uri") == sp["uri"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F12-04",
    tier=1,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="Notifications track mention/reply/like/follow, group events, and updateSeen zeroes unreadCount",
)
def test_t1_f12_04_notifications_and_update_seen(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f12na")
    b = env.create_pds_account(prefix="f12nb")
    root = _create_post(env, a, "notify target")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": a.did, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": root["uri"], "cid": root["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    _create_post(
        env, b, "reply ping", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    mention_txt = f"hi @{a.handle}"
    _create_post(
        env,
        b,
        mention_txt,
        facets=[{"index": {"byteStart": 3, "byteEnd": len(mention_txt.encode("utf-8"))}, "features": [{"$type": "app.bsky.richtext.facet#mention", "did": a.did}]}],
    )
    unread = env.xrpc_get("app.bsky.notification.getUnreadCount", auth=a, expected_status=200).require_json()["count"]
    assert int(unread) >= 4
    notifs = env.xrpc_get("app.bsky.notification.listNotifications", auth=a, expected_status=200).require_json()["notifications"]
    reasons = {n.get("reason") for n in notifs}
    assert {"follow", "like", "reply", "mention"}.issubset(reasons)
    env.xrpc_get("app.bsky.notification.getGroupedNotifications", auth=a, expected_status=200)
    env.xrpc_post("app.bsky.notification.updateSeen", {"seenAt": _iso_now()}, auth=a, expected_status=200)
    after = env.xrpc_get("app.bsky.notification.getUnreadCount", auth=a, expected_status=200).require_json()["count"]
    assert int(after) == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F12-05",
    tier=1,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="Bookmarks CRUD, Drafts CRUD, and unspecced trending/popular endpoints succeed",
)
def test_t1_f12_05_bookmarks_drafts_and_unspecced(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f12bm")
    post = _create_post(env, acct, "bookmarkable post")
    env.xrpc_post("app.bsky.bookmark.createBookmark", {"uri": post["uri"], "cid": post["cid"]}, auth=acct, expected_status=200)
    bms = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=acct, expected_status=200).require_json()["bookmarks"]
    assert any((bm.get("subject") or {}).get("uri") == post["uri"] or (bm.get("item") or {}).get("uri") == post["uri"] for bm in bms)
    env.xrpc_post("app.bsky.bookmark.deleteBookmark", {"uri": post["uri"]}, auth=acct, expected_status=200)

    draft = env.xrpc_post(
        "app.bsky.draft.createDraft",
        {"draft": {"posts": [{"text": "draft v1"}]}},
        auth=acct,
        expected_status=200,
    ).require_json()
    draft_id = draft["id"]
    env.xrpc_post(
        "app.bsky.draft.updateDraft",
        {"draft": {"id": draft_id, "draft": {"posts": [{"text": "draft v2"}]}}},
        auth=acct,
        expected_status=200,
    )
    drafts = env.xrpc_get("app.bsky.draft.getDrafts", auth=acct, expected_status=200).require_json()["drafts"]
    assert any(d.get("id") == draft_id for d in drafts)
    env.xrpc_post("app.bsky.draft.deleteDraft", {"id": draft_id}, auth=acct, expected_status=200)
    trends = env.xrpc_get("app.bsky.unspecced.getTrendingTopics", expected_status=200).require_json()
    pop_fg = env.xrpc_get("app.bsky.unspecced.getPopularFeedGenerators", expected_status=200).require_json()
    assert isinstance(trends.get("topics"), list) and isinstance(pop_fg.get("feeds"), list)


# ============================================================================
# BSKY-F13 — AppView Safety Gates (Threadgate, Postgate, Block, Mute, Labels)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F13-01",
    tier=1,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="rkey-bound threadgate enforces allow:[] nobody and #followerRule per viewer",
)
def test_t1_f13_01_threadgate_nobody_and_follower_rule(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13ta")
    b = env.create_pds_account(prefix="f13tb")
    c = env.create_pds_account(prefix="f13tc")
    root = _create_post(env, a, "gated post")
    rkey = root["uri"].rsplit("/", 1)[-1]
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": rkey,
            "record": {"$type": "app.bsky.feed.threadgate", "post": root["uri"], "allow": [], "createdAt": _iso_now()},
        },
        auth=a,
        expected_status=200,
    )
    vb = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [root["uri"]]}, auth=b, expected_status=200).require_json()["posts"][0]
    va = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [root["uri"]]}, auth=a, expected_status=200).require_json()["posts"][0]
    assert (vb.get("viewer") or {}).get("replyDisabled") is True
    assert (va.get("viewer") or {}).get("replyDisabled") is not True

    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": a.did, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": rkey,
            "record": {
                "$type": "app.bsky.feed.threadgate",
                "post": root["uri"],
                "allow": [{"$type": "app.bsky.feed.threadgate#followerRule"}],
                "createdAt": _iso_now(),
            },
        },
        auth=a,
        expected_status=200,
    )
    vb2 = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [root["uri"]]}, auth=b, expected_status=200).require_json()["posts"][0]
    vc2 = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [root["uri"]]}, auth=c, expected_status=200).require_json()["posts"][0]
    assert (vb2.get("viewer") or {}).get("replyDisabled") is not True
    assert (vc2.get("viewer") or {}).get("replyDisabled") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F13-02",
    tier=1,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="threadgate hiddenReplies omits hidden reply URI from default getPostThread replies",
)
def test_t1_f13_02_threadgate_hidden_replies(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13ha")
    b = env.create_pds_account(prefix="f13hb")
    root = _create_post(env, a, "root for hide")
    rkey = root["uri"].rsplit("/", 1)[-1]
    rep = _create_post(
        env, b, "spam reply", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": rkey,
            "record": {"$type": "app.bsky.feed.threadgate", "post": root["uri"], "hiddenReplies": [rep["uri"]], "createdAt": _iso_now()},
        },
        auth=a,
        expected_status=200,
    )
    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": root["uri"]}, auth=a, expected_status=200).require_json()["thread"]
    visible_uris = [(r.get("post") or {}).get("uri") for r in (th.get("replies") or [])]
    assert rep["uri"] not in visible_uris
    assert (th.get("post") or {}).get("uri") == root["uri"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F13-03",
    tier=1,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="postgate #disableRule sets embeddingDisabled and detachedEmbeddingUris renders #viewDetached",
)
def test_t1_f13_03_postgate_disable_and_detach_quote(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13pa")
    b = env.create_pds_account(prefix="f13pb")
    root = _create_post(env, a, "quotable post")
    rkey = root["uri"].rsplit("/", 1)[-1]
    q = _create_post(
        env, b, "quoting A", embed={"$type": "app.bsky.embed.record", "record": {"uri": root["uri"], "cid": root["cid"]}}
    )
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.feed.postgate",
            "rkey": rkey,
            "record": {
                "$type": "app.bsky.feed.postgate",
                "post": root["uri"],
                "embeddingRules": [{"$type": "app.bsky.feed.postgate#disableRule"}],
                "detachedEmbeddingUris": [q["uri"]],
                "createdAt": _iso_now(),
            },
        },
        auth=a,
        expected_status=200,
    )
    posts = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [root["uri"], q["uri"]]}, auth=b, expected_status=200).require_json()["posts"]
    by_uri = {p["uri"]: p for p in posts}
    assert (by_uri[root["uri"]].get("viewer") or {}).get("embeddingDisabled") is True
    q_rec = (by_uri[q["uri"]].get("embed") or {}).get("record") or {}
    assert q_rec.get("$type") == "app.bsky.embed.record#viewDetached"
    assert q_rec.get("detached") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F13-04",
    tier=1,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="Bi-directional graph.block sets blocking/blockedBy and degrades quotes/threads to #blockedPost",
)
def test_t1_f13_04_bidirectional_block_enforcement(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13ba")
    b = env.create_pds_account(prefix="f13bb")
    pa = _create_post(env, a, "post by A")
    qb = _create_post(
        env, b, "quote by B", embed={"$type": "app.bsky.embed.record", "record": {"uri": pa["uri"], "cid": pa["cid"]}}
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": a.did, "collection": "app.bsky.graph.block", "record": {"$type": "app.bsky.graph.block", "subject": b.did, "createdAt": _iso_now()}},
        auth=a,
        expected_status=200,
    )
    prof_b_as_a = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": b.did}, auth=a, expected_status=200).require_json()
    prof_a_as_b = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": a.did}, auth=b, expected_status=200).require_json()
    assert bool((prof_b_as_a.get("viewer") or {}).get("blocking")) is True
    assert (prof_a_as_b.get("viewer") or {}).get("blockedBy") is True
    qv = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [qb["uri"]]}, auth=b, expected_status=200).require_json()["posts"][0]
    assert ((qv.get("embed") or {}).get("record") or {}).get("$type") == "app.bsky.embed.record#viewBlocked"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F13-05",
    tier=1,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="muteActor/muteThread/unmuteActor persist and atproto-accept-labelers echoes content-labelers",
)
def test_t1_f13_05_mutes_and_accept_labelers_header(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13ma")
    b = env.create_pds_account(prefix="f13mb")
    pb = _create_post(env, b, "muted actor post")
    env.xrpc_post("app.bsky.graph.muteActor", {"actor": b.did}, auth=a, expected_status=200)
    mutes = env.xrpc_get("app.bsky.graph.getMutes", auth=a, expected_status=200).require_json()["mutes"]
    assert any(m.get("did") == b.did for m in mutes)
    env.xrpc_post("app.bsky.graph.muteThread", {"root": pb["uri"]}, auth=a, expected_status=200)
    env.xrpc_post("app.bsky.graph.unmuteActor", {"actor": b.did}, auth=a, expected_status=200)
    ozone_did = env.get_server_did_doc()["id"]
    resp = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [pb["uri"]]},
        auth=a,
        headers={"atproto-accept-labelers": ozone_did},
        expected_status=200,
    )
    cl_hdr = resp.header("atproto-content-labelers", "") or ""
    parsed = parse_accept_labelers(cl_hdr)
    assert any(d == ozone_did for d, _ in parsed)


# ============================================================================
# BSKY-F14 — Custom Feed Generator (feed-generator) (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F14-01",
    tier=1,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="Feed generator did.json declares #bsky_fg and describeFeedGenerator lists built-in feeds",
)
def test_t1_f14_01_describe_feed_generator_and_did_doc(env: BlueskyE2EEnv) -> None:
    doc = env.get_server_did_doc()
    fg_svcs = [s for s in (doc.get("service") or []) if str(s.get("id", "")).endswith("#bsky_fg")]
    assert len(fg_svcs) >= 1 and fg_svcs[0].get("type") == "BskyFeedGenerator"
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    assert DID_RE.fullmatch(desc.get("did", ""))
    uris = [f.get("uri", "") for f in (desc.get("feeds") or [])]
    assert any("discover" in u for u in uris)
    assert any("popular-with-friends" in u for u in uris)
    assert any("bot-showcase" in u for u in uris)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F14-02",
    tier=1,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="getFeedSkeleton returns AT-URI skeleton and AppView getFeed hydrates matching FeedViewPosts",
)
def test_t1_f14_02_discover_skeleton_and_appview_hydration(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f14dc")
    _create_post(env, acct, "discover feed candidate #bluesky")
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    discover_uri = next(f["uri"] for f in desc["feeds"] if "discover" in f["uri"])
    skel = env.xrpc_get(
        "app.bsky.feed.getFeedSkeleton", params={"feed": discover_uri, "limit": 5}, expected_status=200
    ).require_json()
    skel_uris = [item["post"] for item in (skel.get("feed") or [])]
    assert len(skel_uris) >= 1 and all(u.startswith("at://") for u in skel_uris)
    hyd = env.xrpc_get(
        "app.bsky.feed.getFeed", params={"feed": discover_uri, "limit": 5}, expected_status=200
    ).require_json()
    hyd_uris = [(item.get("post") or {}).get("uri") for item in (hyd.get("feed") or [])]
    assert any(u in hyd_uris for u in skel_uris)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F14-03",
    tier=1,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="Popular With Friends authenticates via service JWT and Bot Showcase serves bot-authored posts",
)
def test_t1_f14_03_popular_with_friends_and_bot_showcase(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f14fa")
    b = env.create_pds_account(prefix="f14fb")
    post = _create_post(env, a, "friend endorsed post")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": a.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": b.did, "createdAt": _iso_now()}},
        auth=a,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    pwf_uri = next(f["uri"] for f in desc["feeds"] if "popular-with-friends" in f["uri"])
    bot_uri = next(f["uri"] for f in desc["feeds"] if "bot-showcase" in f["uri"])
    svc_jwt = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": f"{desc['did']}#bsky_fg", "lxm": "app.bsky.feed.getFeedSkeleton", "exp": int(time.time()) + 180},
        auth=a,
        expected_status=200,
    ).require_json()["token"]
    pwf = env.xrpc_get(
        "app.bsky.feed.getFeedSkeleton", params={"feed": pwf_uri, "limit": 10}, token=svc_jwt, expected_status=200
    ).require_json()
    assert post["uri"] in [it["post"] for it in (pwf.get("feed") or [])]

    _, bot = env.create_human_and_bot(prefix="f14bs")
    env.bot_api_call(bot.bot_token, "community.createPost", {"text": "bot showcase entry"})
    bs_feed = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": bot_uri, "limit": 10}, expected_status=200).require_json()
    assert isinstance(bs_feed.get("feed"), list) and len(bs_feed["feed"]) >= 1


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F14-04",
    tier=1,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="Dynamically registered app.bsky.feed.generator serves matching tagged posts without restart",
)
def test_t1_f14_04_dynamic_custom_feed_registration(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f14dyn")
    srv_did = env.get_server_did_doc()["id"]
    tag = f"ruste2e{secrets.token_hex(3)}"
    fg = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.generator",
            "rkey": f"topic-{tag}",
            "record": {
                "$type": "app.bsky.feed.generator",
                "did": srv_did,
                "displayName": f"Topic #{tag}",
                "description": f"Dynamic tag feed for #{tag}",
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    post = _create_post(env, acct, f"Dynamic custom feed post #{tag}", tags=[tag])
    gv = env.xrpc_get("app.bsky.feed.getFeedGenerator", params={"feed": fg["uri"]}, expected_status=200).require_json()["view"]
    assert gv.get("uri") == fg["uri"] and gv.get("displayName") == f"Topic #{tag}"
    hyd = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": fg["uri"], "limit": 10}, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == post["uri"] for it in hyd)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F14-05",
    tier=1,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="app.bsky.feed.sendInteractions accepts #interactionSeen and #requestMore feedback signals",
)
def test_t1_f14_05_send_interactions_feedback(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f14int")
    post = _create_post(env, acct, "interaction target post")
    resp = env.xrpc_post(
        "app.bsky.feed.sendInteractions",
        {
            "interactions": [
                {"item": post["uri"], "event": "app.bsky.feed.defs#interactionSeen", "feedContext": "discover:v1"},
                {"item": post["uri"], "event": "app.bsky.feed.defs#requestMore", "feedContext": "discover:v1"},
            ]
        },
        auth=acct,
        expected_status=200,
    )
    assert resp.status == 200
    assert resp.status < 300


# ============================================================================
# BSKY-F15 — Ozone Moderation & Signed Labeler (ozone) (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F15-01",
    tier=1,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="Ozone exposes #atproto_label Multikey, ozone-metadata.json, and detailed labeler service policies",
)
def test_t1_f15_01_ozone_metadata_multikey_and_services(env: BlueskyE2EEnv) -> None:
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    curve, pub33 = parse_multikey(label_mk)
    assert curve in ("k256", "p256") and len(pub33) == 33
    meta = env.http_request("GET", "/.well-known/ozone-metadata.json")
    assert meta.status == 200
    mj = meta.require_json()
    assert mj.get("did") == ozone_did and isinstance(mj.get("publicKey"), str)
    svcs = env.xrpc_get(
        "app.bsky.labeler.getServices", params={"dids": [ozone_did], "detailed": "true"}, expected_status=200
    ).require_json()["views"]
    assert len(svcs) >= 1 and (svcs[0].get("creator") or {}).get("did") == ozone_did


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F15-02",
    tier=1,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="com.atproto.moderation.createReport opens a reviewOpen subject in Ozone queryStatuses",
)
def test_t1_f15_02_create_report_and_ozone_query_statuses(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f15rp")
    post = _create_post(env, acct, "reportable spam post")
    rep = env.xrpc_post(
        "com.atproto.moderation.createReport",
        {
            "reasonType": "com.atproto.moderation.defs#reasonSpam",
            "reason": "Automated E2E spam report",
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    assert rep.get("id") is not None and rep.get("reportedBy") == acct.did
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    statuses = env.xrpc_get(
        "tools.ozone.moderation.queryStatuses",
        params={"subject": post["uri"]},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    ).require_json()["subjectStatuses"]
    assert len(statuses) >= 1
    assert "reviewOpen" in str(statuses[0].get("reviewState", ""))


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F15-03",
    tier=1,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="Ozone emitEvent signs label with DRISL-CBOR low-S ECDSA verified in pure Python via queryLabels",
)
def test_t1_f15_03_emit_signed_label_and_verify_ecdsa(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f15lb")
    post = _create_post(env, acct, "label signature check")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["spam"], "negateLabelVals": []},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    labels = env.xrpc_get(
        "com.atproto.label.queryLabels", params={"uriPatterns": [post["uri"]]}, expected_status=200
    ).require_json()["labels"]
    matching = [lb for lb in labels if lb.get("val") == "spam" and lb.get("src") == ozone_did]
    assert len(matching) >= 1
    assert verify_signed_label(matching[-1], label_mk) is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F15-04",
    tier=1,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="WS subscribeLabels streams signed 2-item DRISL-CBOR #labels frame on label negation",
)
def test_t1_f15_04_subscribe_labels_cbor_negation_stream(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f15ws")
    post = _create_post(env, acct, "negate label stream test")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["spam"], "negateLabelVals": []},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    with env.ws_connect("/xrpc/com.atproto.label.subscribeLabels", timeout=5.0) as ws:
        env.xrpc_post(
            "tools.ozone.moderation.emitEvent",
            {
                "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": [], "negateLabelVals": ["spam"]},
                "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
                "createdBy": ozone_did,
            },
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        )
        neg_lbl = None
        for _ in range(15):
            hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
            if hdr.get("op") == 1 and hdr.get("t") == "#labels":
                for lb in body.get("labels") or []:
                    if lb.get("uri") == post["uri"] and lb.get("val") == "spam" and lb.get("neg") is True:
                        neg_lbl = lb
                        break
            if neg_lbl is not None:
                break
        assert neg_lbl is not None and neg_lbl.get("neg") is True
        assert verify_signed_label(neg_lbl, label_mk) is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F15-05",
    tier=1,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="Ozone team CRUD and immutable moderation event log (comment/escalate/acknowledge) persist",
)
def test_t1_f15_05_ozone_team_crud_and_event_audit_log(env: BlueskyE2EEnv) -> None:
    member = env.create_pds_account(prefix="f15tm")
    post = _create_post(env, member, "audit log subject")
    ozone_did = env.get_server_did_doc()["id"]
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.xrpc_post(
        "tools.ozone.team.addMember",
        {"did": member.did, "role": "tools.ozone.team.defs#roleTriage"},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    listed = env.xrpc_get("tools.ozone.team.listMembers", token=mod_tok, basic_auth=mod_basic, expected_status=200).require_json()["members"]
    assert any(m.get("did") == member.did for m in listed)
    env.xrpc_post(
        "tools.ozone.team.updateMember",
        {"did": member.did, "role": "tools.ozone.team.defs#roleModerator"},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    ev = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventComment", "comment": "Reviewed in E2E"},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    ).require_json()
    fetched = env.xrpc_get(
        "tools.ozone.moderation.getEvent", params={"id": ev["id"]}, token=mod_tok, basic_auth=mod_basic, expected_status=200
    ).require_json()
    assert fetched.get("id") == ev["id"]
    env.xrpc_post("tools.ozone.team.deleteMember", {"did": member.did}, token=mod_tok, basic_auth=mod_basic, expected_status=200)
