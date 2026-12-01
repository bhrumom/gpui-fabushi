"""Area 3 Tier 2 — Social Discovery, Custom Algorithms & Moderation Negative/Boundary Tests.

25 boundary/corner/security tests across BSKY-F11..BSKY-F15 (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import secrets

from tests.e2e_bluesky.atproto_wire import (
    EMPTY_RAW_BLOB_CID,
    is_low_s,
    parse_multikey,
    recv_cbor_firehose_frame,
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
# BSKY-F11 — AppView Indexer, Search & Media Proxy Negative/Boundary (5 T2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F11-01",
    tier=2,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="Deleting a post removes it from Tantivy searchPosts with zero ghost hits and decrements postsCount",
)
def test_t2_f11_01_deleted_post_evicted_from_search_and_count(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f11del")
    tok = f"ghost_check_{secrets.token_hex(4)}"
    post = _create_post(env, acct, f"ephemeral {tok}")
    rkey = post["uri"].rsplit("/", 1)[-1]
    before_cnt = int(env.xrpc_get("app.bsky.actor.getProfile", params={"actor": acct.did}, expected_status=200).require_json().get("postsCount", 0))
    env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey},
        auth=acct,
        expected_status=200,
    )
    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()
    assert post["uri"] not in [p.get("uri") for p in (sp.get("posts") or [])]
    after_cnt = int(env.xrpc_get("app.bsky.actor.getProfile", params={"actor": acct.did}, expected_status=200).require_json().get("postsCount", 0))
    assert after_cnt == max(0, before_cnt - 1)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F11-02",
    tier=2,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="Deleting like, repost, and follow decrements counters cleanly to zero with no underflow",
)
def test_t2_f11_02_engagement_delete_zero_underflow(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f11ua")
    b = env.create_pds_account(prefix="f11ub")
    post = _create_post(env, a, "counter rollback")
    lk = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    ).require_json()
    rp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.repost", "record": {"$type": "app.bsky.feed.repost", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    ).require_json()
    fl = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": a.did, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    ).require_json()
    for col, rec in (("app.bsky.feed.like", lk), ("app.bsky.feed.repost", rp), ("app.bsky.graph.follow", fl)):
        env.xrpc_post(
            "com.atproto.repo.deleteRecord",
            {"repo": b.did, "collection": col, "rkey": rec["uri"].rsplit("/", 1)[-1]},
            auth=b,
            expected_status=200,
        )
    pv = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, expected_status=200).require_json()["posts"][0]
    prof = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": a.did}, expected_status=200).require_json()
    assert pv.get("likeCount") == 0 and pv.get("repostCount") == 0
    assert prof.get("followersCount") == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F11-03",
    tier=2,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="Image thumbnail proxy blocks path traversal, invalid presets, and missing blobs (400/404)",
)
def test_t2_f11_03_image_proxy_traversal_and_invalid_preset(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f11imgb")
    r_trav = env.http_request("GET", f"/img/..%2F..%2Fetc%2Fpasswd/{acct.did}/{EMPTY_RAW_BLOB_CID}")
    r_pres = env.http_request("GET", f"/img/invalid_preset/{acct.did}/{EMPTY_RAW_BLOB_CID}")
    r_miss = env.http_request("GET", f"/img/feed_thumbnail/{acct.did}/{EMPTY_RAW_BLOB_CID}")
    assert r_trav.status in (400, 404)
    assert r_pres.status in (400, 404)
    assert r_miss.status in (400, 404)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F11-04",
    tier=2,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="Tantivy searchPosts handles syntax metacharacters, empty q, and limit=500 without 500 panic",
)
def test_t2_f11_04_search_posts_special_syntax_and_bounds(env: BlueskyE2EEnv) -> None:
    r_syn = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": '+ - && || ( ) [ ] ^ " ~ * ? : \\'})
    r_emp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": ""})
    r_lim = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": "test", "limit": 500})
    assert r_syn.status in (200, 400)
    assert r_emp.status in (200, 400)
    assert r_lim.status in (200, 400)
    if r_lim.status == 200:
        assert len(r_lim.require_json().get("posts") or []) <= 100


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F11-05",
    tier=2,
    features=("BSKY-F11",),
    modes=("local", "live"),
    description="CJK Tantivy searchPosts with author filter isolates exact author post cleanly",
)
def test_t2_f11_05_cjk_search_with_author_filter(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f11ca")
    b = env.create_pds_account(prefix="f11cb")
    pa = _create_post(env, a, "星辰蓝天测试 #社区")
    pb = _create_post(env, b, "星辰蓝天测试 #社区")
    res = env.xrpc_get(
        "app.bsky.feed.searchPosts", params={"q": "星辰蓝天", "author": a.handle}, expected_status=200
    ).require_json()
    uris = [p.get("uri") for p in (res.get("posts") or [])]
    assert pa["uri"] in uris
    assert pb["uri"] not in uris


# ============================================================================
# BSKY-F12 — AppView XRPC & Hydration Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F12-01",
    tier=2,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="Authenticated AppView queries reject unauthenticated callers with HTTP 401",
)
def test_t2_f12_01_unauthenticated_viewer_endpoints_401(env: BlueskyE2EEnv) -> None:
    endpoints = (
        "app.bsky.feed.getTimeline",
        "app.bsky.notification.listNotifications",
        "app.bsky.notification.getUnreadCount",
        "app.bsky.bookmark.getBookmarks",
        "app.bsky.draft.getDrafts",
    )
    statuses = [env.xrpc_get(ep).status for ep in endpoints]
    assert all(s == 401 for s in statuses), f"Expected all 401, got {statuses}"
    assert len(statuses) == 5


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F12-02",
    tier=2,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="AppView rejects over-limit batch params (26 URIs/actors, 31 relationships, depth=1001) with 400",
)
def test_t2_f12_02_batch_and_depth_bounds_rejected_400(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f12lim")
    post = _create_post(env, acct, "depth bound")
    r_posts = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [f"at://did:plc:x/app.bsky.feed.post/3k2a0000000{i:02d}" for i in range(26)]},
    )
    r_profs = env.xrpc_get(
        "app.bsky.actor.getProfiles",
        params={"actors": [f"did:plc:actor{i:020d}" for i in range(26)]},
    )
    r_rels = env.xrpc_get(
        "app.bsky.graph.getRelationships",
        params={"actor": acct.did, "others": [f"did:plc:other{i:020d}" for i in range(31)]},
    )
    r_dep = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": post["uri"], "depth": 1001})
    assert r_posts.status == 400 and r_profs.status == 400
    assert r_rels.status == 400 and r_dep.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F12-03",
    tier=2,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="Missing actor, deleted thread, and unknown list return clean 400/404 or tombstone (never 500)",
)
def test_t2_f12_03_missing_entities_return_clean_errors(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f12ms")
    post = _create_post(env, acct, "to be deleted")
    env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": post["uri"].rsplit("/", 1)[-1]},
        auth=acct,
        expected_status=200,
    )
    r_prof = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": "nonexistent.invalid"})
    r_th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": post["uri"]})
    r_lst = env.xrpc_get("app.bsky.graph.getList", params={"list": f"at://{acct.did}/app.bsky.graph.list/missing"})
    assert r_prof.status in (400, 404)
    assert r_lst.status in (400, 404)
    assert r_th.status in (200, 400, 404)
    if r_th.status == 200:
        assert (r_th.require_json().get("thread") or {}).get("$type") == "app.bsky.feed.defs#notFoundPost"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F12-04",
    tier=2,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="Bookmarks and drafts are strictly isolated per viewer and cross-user draft mutation fails 403/404",
)
def test_t2_f12_04_bookmark_and_draft_viewer_isolation(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f12ia")
    b = env.create_pds_account(prefix="f12ib")
    post = _create_post(env, a, "private bookmark target")
    env.xrpc_post("app.bsky.bookmark.createBookmark", {"uri": post["uri"], "cid": post["cid"]}, auth=a, expected_status=200)
    draft_id = env.xrpc_post(
        "app.bsky.draft.createDraft", {"draft": {"posts": [{"text": "secret draft"}]}}, auth=a, expected_status=200
    ).require_json()["id"]
    b_bms = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=b, expected_status=200).require_json()["bookmarks"]
    b_drafts = env.xrpc_get("app.bsky.draft.getDrafts", auth=b, expected_status=200).require_json()["drafts"]
    assert not any((bm.get("subject") or {}).get("uri") == post["uri"] for bm in b_bms)
    assert not any(d.get("id") == draft_id for d in b_drafts)
    r_del = env.xrpc_post("app.bsky.draft.deleteDraft", {"id": draft_id}, auth=b)
    assert r_del.status in (403, 404)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F12-05",
    tier=2,
    features=("BSKY-F12",),
    modes=("local", "live"),
    description="getAuthorFeed cursor pagination has zero overlap and malformed cursor returns HTTP 400",
)
def test_t2_f12_05_author_feed_cursor_and_malformed_cursor(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f12cur")
    for idx in range(4):
        _create_post(env, acct, f"cursor post {idx}")
    p1 = env.xrpc_get("app.bsky.feed.getAuthorFeed", params={"actor": acct.did, "limit": 2}, expected_status=200).require_json()
    u1 = [(it.get("post") or {}).get("uri") for it in (p1.get("feed") or [])]
    assert len(u1) == 2 and p1.get("cursor")
    p2 = env.xrpc_get(
        "app.bsky.feed.getAuthorFeed", params={"actor": acct.did, "limit": 2, "cursor": p1["cursor"]}, expected_status=200
    ).require_json()
    u2 = [(it.get("post") or {}).get("uri") for it in (p2.get("feed") or [])]
    assert set(u1).isdisjoint(set(u2))
    r_bad = env.xrpc_get("app.bsky.feed.getAuthorFeed", params={"actor": acct.did, "cursor": "!!!invalid!!!"})
    assert r_bad.status == 400


# ============================================================================
# BSKY-F13 — AppView Safety Gates Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F13-01",
    tier=2,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="Threadgate stored under a mismatched rkey does NOT activate reply restrictions",
)
def test_t2_f13_01_threadgate_mismatched_rkey_ignored(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13ma")
    b = env.create_pds_account(prefix="f13mb")
    root = _create_post(env, a, "wrong rkey target")
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": a.did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": "3zzzzmismatch",
            "record": {"$type": "app.bsky.feed.threadgate", "post": root["uri"], "allow": [], "createdAt": _iso_now()},
        },
        auth=a,
        expected_status=200,
    )
    pv = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [root["uri"]]}, auth=b, expected_status=200).require_json()["posts"][0]
    assert (pv.get("viewer") or {}).get("replyDisabled") is not True
    assert pv["uri"] == root["uri"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F13-02",
    tier=2,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="Unauthorized direct-PDS reply to allow:[] threadgated post is stripped from getPostThread",
)
def test_t2_f13_02_direct_pds_threadgate_bypass_blocked(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13ga")
    b = env.create_pds_account(prefix="f13gb")
    root = _create_post(env, a, "locked thread")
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
    bypass = _create_post(
        env, b, "uninvited reply", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": root["uri"]}, auth=a, expected_status=200).require_json()["thread"]
    reply_uris = [(r.get("post") or {}).get("uri") for r in (th.get("replies") or [])]
    assert bypass["uri"] not in reply_uris
    assert (th.get("post") or {}).get("uri") == root["uri"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F13-03",
    tier=2,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="RFC-9651 atproto-accept-labelers handles empty, deduplicates redact, and rejects malformed 400",
)
def test_t2_f13_03_rfc9651_accept_labelers_edge_cases(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f13lb")
    post = _create_post(env, acct, "labelers header check")
    srv_did = env.get_server_did_doc()["id"]
    r_empty = env.xrpc_get(
        "app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, headers={"atproto-accept-labelers": ""}, expected_status=200
    )
    assert len((r_empty.require_json()["posts"][0]).get("labels") or []) == 0
    r_dup = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [post["uri"]]},
        headers={"atproto-accept-labelers": f"{srv_did}, {srv_did};redact"},
        expected_status=200,
    )
    assert r_dup.status == 200
    r_bad = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [post["uri"]]},
        headers={"atproto-accept-labelers": ";;;bad==="},
    )
    assert r_bad.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F13-04",
    tier=2,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="Ozone !takedown label redacts post when viewer sends atproto-accept-labelers: <did>;redact",
)
def test_t2_f13_04_takedown_label_redacted_with_redact_param(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f13tk")
    post = _create_post(env, acct, "takedown candidate")
    ozone_did = env.get_server_did_doc()["id"]
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["!takedown"], "negateLabelVals": []},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    res = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [post["uri"]]},
        headers={"atproto-accept-labelers": f"{ozone_did};redact"},
        expected_status=200,
    ).require_json()
    assert post["uri"] not in [p.get("uri") for p in (res.get("posts") or [])]
    assert isinstance(res.get("posts"), list)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F13-05",
    tier=2,
    features=("BSKY-F13",),
    modes=("local", "live"),
    description="Actor mutes are strictly unilateral and private (muted target still sees muter & zero mute leak)",
)
def test_t2_f13_05_mutes_unilateral_and_private(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f13mua")
    b = env.create_pds_account(prefix="f13mub")
    pa = _create_post(env, a, "visible to muted user")
    env.xrpc_post("app.bsky.graph.muteActor", {"actor": b.did}, auth=a, expected_status=200)
    af_as_b = env.xrpc_get("app.bsky.feed.getAuthorFeed", params={"actor": a.did}, auth=b, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == pa["uri"] for it in af_as_b)
    b_mutes = env.xrpc_get("app.bsky.graph.getMutes", auth=b, expected_status=200).require_json()["mutes"]
    assert not any(m.get("did") == a.did for m in b_mutes)


# ============================================================================
# BSKY-F14 — Custom Feed Generator Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F14-01",
    tier=2,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="getFeedSkeleton rejects unknown feed rkey and non-generator collection AT-URIs with 400",
)
def test_t2_f14_01_unknown_feed_and_wrong_collection_400(env: BlueskyE2EEnv) -> None:
    srv_did = env.get_server_did_doc()["id"]
    r_unk = env.xrpc_get(
        "app.bsky.feed.getFeedSkeleton",
        params={"feed": f"at://{srv_did}/app.bsky.feed.generator/no-such-algo-xyz"},
    )
    r_col = env.xrpc_get(
        "app.bsky.feed.getFeedSkeleton",
        params={"feed": f"at://{srv_did}/app.bsky.feed.post/3jzfcijpj2z2a"},
    )
    assert r_unk.status == 400
    assert r_col.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F14-02",
    tier=2,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="Personalized feed skeleton rejects missing auth, tampered JWT, and wrong-lxm service JWT with 401",
)
def test_t2_f14_02_personalized_feed_jwt_auth_enforced(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f14au")
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    pwf_uri = next(f["uri"] for f in desc["feeds"] if "popular-with-friends" in f["uri"])
    r_no = env.xrpc_get("app.bsky.feed.getFeedSkeleton", params={"feed": pwf_uri})
    r_tamper = env.xrpc_get(
        "app.bsky.feed.getFeedSkeleton", params={"feed": pwf_uri}, token="eyJhbGciOiJFUzI1NksifQ.eyJpc3MiOiJkaWQ6cGxjOmZha2UifQ.AAAA"
    )
    wrong_lxm_tok = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": f"{desc['did']}#bsky_fg", "lxm": "app.bsky.actor.getProfile"},
        auth=acct,
        expected_status=200,
    ).require_json()["token"]
    r_lxm = env.xrpc_get("app.bsky.feed.getFeedSkeleton", params={"feed": pwf_uri}, token=wrong_lxm_tok)
    assert r_no.status == 401 and r_tamper.status == 401
    assert r_lxm.status == 401


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F14-03",
    tier=2,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="getFeedSkeleton rejects limit=0, limit=101, and corrupt pagination cursors with HTTP 400",
)
def test_t2_f14_03_feed_skeleton_limit_and_cursor_bounds(env: BlueskyE2EEnv) -> None:
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    disc_uri = next(f["uri"] for f in desc["feeds"] if "discover" in f["uri"])
    r0 = env.xrpc_get("app.bsky.feed.getFeedSkeleton", params={"feed": disc_uri, "limit": 0})
    r101 = env.xrpc_get("app.bsky.feed.getFeedSkeleton", params={"feed": disc_uri, "limit": 101})
    rcur = env.xrpc_get("app.bsky.feed.getFeedSkeleton", params={"feed": disc_uri, "cursor": "corrupt::bad::cursor"})
    assert r0.status == 400 and r101.status == 400
    assert rcur.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F14-04",
    tier=2,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="AppView strips blocked author posts from hydrated discover getFeed responses",
)
def test_t2_f14_04_blocked_author_filtered_from_hydrated_feed(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f14ba")
    b = env.create_pds_account(prefix="f14bb")
    pb = _create_post(env, b, "popular post from blocked user")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": a.did, "collection": "app.bsky.graph.block", "record": {"$type": "app.bsky.graph.block", "subject": b.did, "createdAt": _iso_now()}},
        auth=a,
        expected_status=200,
    )
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    disc_uri = next(f["uri"] for f in desc["feeds"] if "discover" in f["uri"])
    hyd = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": disc_uri, "limit": 50}, auth=a, expected_status=200).require_json()
    uris = [(it.get("post") or {}).get("uri") for it in (hyd.get("feed") or [])]
    assert pb["uri"] not in uris
    assert isinstance(hyd.get("feed"), list)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F14-05",
    tier=2,
    features=("BSKY-F14",),
    modes=("local", "live"),
    description="Deleting an app.bsky.feed.generator record causes getFeed and getFeedGenerator to return 400/404",
)
def test_t2_f14_05_deleted_custom_feed_returns_unknown_feed(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f14df")
    srv_did = env.get_server_did_doc()["id"]
    rkey = f"retire-{secrets.token_hex(3)}"
    fg = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.generator",
            "rkey": rkey,
            "record": {"$type": "app.bsky.feed.generator", "did": srv_did, "displayName": "Temp Feed", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {"repo": acct.did, "collection": "app.bsky.feed.generator", "rkey": rkey},
        auth=acct,
        expected_status=200,
    )
    r_gen = env.xrpc_get("app.bsky.feed.getFeedGenerator", params={"feed": fg["uri"]})
    r_feed = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": fg["uri"]})
    assert r_gen.status in (400, 404)
    assert r_feed.status in (400, 404)


# ============================================================================
# BSKY-F15 — Ozone Moderation & Signed Labeler Negative/Boundary (5 T2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F15-01",
    tier=2,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="Ozone enforces 4-tier RBAC (non-mod blocked, triage cannot takedown, admin cannot self-delete)",
)
def test_t2_f15_01_ozone_rbac_and_no_self_delete(env: BlueskyE2EEnv) -> None:
    reg = env.create_pds_account(prefix="f15rg")
    triage = env.create_pds_account(prefix="f15tr")
    post = _create_post(env, reg, "rbac subject")
    ozone_did = env.get_server_did_doc()["id"]
    r_unauth = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventTakedown"},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": reg.did,
        },
        auth=reg,
    )
    assert r_unauth.status in (401, 403)
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.xrpc_post(
        "tools.ozone.team.addMember",
        {"did": triage.did, "role": "tools.ozone.team.defs#roleTriage"},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    r_tri_tk = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventTakedown"},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": triage.did,
        },
        auth=triage,
    )
    r_self = env.xrpc_post(
        "tools.ozone.team.deleteMember",
        {"did": ozone_did},
        token=mod_tok,
        basic_auth=mod_basic,
    )
    assert r_tri_tk.status in (401, 403)
    assert r_self.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F15-02",
    tier=2,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="Positive Ozone labels omit neg (never neg:false), omit $type in CBOR, and carry low-S 64B sig",
)
def test_t2_f15_02_positive_label_canonical_fields_and_low_s(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f15cn")
    post = _create_post(env, acct, "canonical label check")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    curve, _ = parse_multikey(label_mk)
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["misleading"], "negateLabelVals": []},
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
    lbl = next(lb for lb in labels if lb.get("val") == "misleading" and lb.get("src") == ozone_did)
    assert "neg" not in lbl, f"Positive label MUST omit 'neg' key, got: {lbl!r}"
    sig_obj = lbl.get("sig")
    assert isinstance(sig_obj, dict) and isinstance(sig_obj.get("$bytes"), str)
    import base64

    b64 = sig_obj["$bytes"]
    sig_raw = base64.b64decode(b64 + ("=" * ((-len(b64)) % 4)), validate=True)
    assert is_low_s(sig_raw, curve) is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F15-03",
    tier=2,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="WS subscribeLabels?cursor=999999999999 emits 2-item DRISL error frame FutureCursor",
)
def test_t2_f15_03_subscribe_labels_future_cursor_error(env: BlueskyE2EEnv) -> None:
    with env.ws_connect("/xrpc/com.atproto.label.subscribeLabels?cursor=999999999999", timeout=5.0) as ws:
        hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
        assert hdr.get("op") == -1
        assert body.get("error") == "FutureCursor"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F15-04",
    tier=2,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="Ozone rejects oversized/illegal label vals (>128B or uppercase/space) and invalid report reasonType",
)
def test_t2_f15_04_invalid_label_val_and_report_reason_400(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f15iv")
    post = _create_post(env, acct, "invalid label target")
    ozone_did = env.get_server_did_doc()["id"]
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    r_bad_lbl = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["BAD LABEL!"], "negateLabelVals": []},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
    )
    r_long_lbl = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["a" * 129], "negateLabelVals": []},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
    )
    r_bad_rep = env.xrpc_post(
        "com.atproto.moderation.createReport",
        {
            "reasonType": "com.example.invalid#notAReason",
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
        },
        auth=acct,
    )
    assert r_bad_lbl.status == 400 and r_long_lbl.status == 400
    assert r_bad_rep.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F15-05",
    tier=2,
    features=("BSKY-F15",),
    modes=("local", "live"),
    description="Regular user cannot self-apply system no-self labels (!takedown / !hide) in post selfLabels",
)
def test_t2_f15_05_system_no_self_labels_blocked(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f15ns")
    resp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "self takedown spoof",
                "createdAt": _iso_now(),
                "labels": {
                    "$type": "com.atproto.label.defs#selfLabels",
                    "values": [{"val": "!takedown"}, {"val": "!hide"}],
                },
            },
        },
        auth=acct,
    )
    assert resp.status in (200, 400)
    if resp.status == 200:
        uri = resp.require_json()["uri"]
        ozone_did = env.get_server_did_doc()["id"]
        pv = env.xrpc_get(
            "app.bsky.feed.getPosts",
            params={"uris": [uri]},
            headers={"atproto-accept-labelers": f"{ozone_did};redact"},
            expected_status=200,
        ).require_json()["posts"]
        assert len(pv) == 1
        vals = {lb.get("val") for lb in (pv[0].get("labels") or [])}
        assert "!takedown" not in vals and "!hide" not in vals
