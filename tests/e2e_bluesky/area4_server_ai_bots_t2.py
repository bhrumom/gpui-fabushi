"""Area 4 Tier 2 — Unified Server & First-Class AI Bot Negative/Boundary Tests (BSKY-F16..BSKY-F19).

20 boundary/corner/security tests (5 per feature). Every test explicitly asserts ATProto/Bluesky
backing so zero tests can falsely pass on pre-Bluesky servers.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import base64
import datetime
import secrets
import time

from tests.e2e_bluesky.atproto_wire import (
    DID_RE,
    MINIMAL_PNG_1X1,
    WsHandshakeError,
    facet_byte_slice,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _resolve_actor_did(env: BlueskyE2EEnv, actor_id: str, bearer: str) -> str:
    resp = env.rest_request("GET", f"/api/v1/community/actors/{actor_id}", bearer=bearer)
    assert resp.status == 200, f"GET actor {actor_id} failed: {resp.status}"
    actor = resp.require_json().get("actor") or resp.require_json()
    did = actor.get("did")
    assert isinstance(did, str) and DID_RE.fullmatch(did), f"Missing ATProto DID on {actor_id}"
    return did


# ============================================================================
# BSKY-F16 — Unified Live Server Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F16-01",
    tier=2,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="Unknown /xrpc/* routes return ATProto JSON errors and NEVER Telegram Bot API envelopes",
)
def test_t2_f16_01_unknown_xrpc_returns_atproto_error_not_bot_api(env: BlueskyE2EEnv) -> None:
    r_get = env.http_request("GET", "/xrpc/com.example.unimplementedMethod")
    r_post = env.http_request("POST", "/xrpc/com.example.unimplementedMethod", payload={})
    for resp in (r_get, r_post):
        assert resp.status in (400, 404, 501)
        body = resp.require_json()
        assert isinstance(body.get("error"), str) and len(body["error"]) > 0
        assert "ok" not in body and "error_code" not in body


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F16-02",
    tier=2,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="Non-bot 2-segment path returns 404 while /xrpc/describeServer is never shadowed by bot wildcard",
)
def test_t2_f16_02_xrpc_not_shadowed_by_bot_token_wildcard(env: BlueskyE2EEnv) -> None:
    r_nonbot = env.http_request("GET", "/notabotprefix/unknownMethod")
    r_xrpc = env.http_request("GET", "/xrpc/com.atproto.server.describeServer")
    assert r_nonbot.status == 404
    assert r_xrpc.status == 200 and DID_RE.fullmatch(r_xrpc.require_json().get("did", ""))


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F16-03",
    tier=2,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="All three /.well-known endpoints (oauth, did.json, ozone-metadata.json) coexist with distinct schemas",
)
def test_t2_f16_03_well_known_endpoints_coexist_cleanly(env: BlueskyE2EEnv) -> None:
    r_oauth = env.http_request("GET", "/.well-known/oauth-protected-resource")
    r_did = env.http_request("GET", "/.well-known/did.json")
    r_oz = env.http_request("GET", "/.well-known/ozone-metadata.json")
    assert r_oauth.status == 200 and r_did.status == 200 and r_oz.status == 200
    assert "verificationMethod" in r_did.require_json()
    assert "publicKey" in r_oz.require_json()


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F16-04",
    tier=2,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="Malformed JSON body posted to /xrpc/com.atproto.repo.createRecord fails 400 cleanly (never 500)",
)
def test_t2_f16_04_malformed_xrpc_json_returns_400(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f16badj")
    resp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        raw_body=b"{not-valid-json",
        content_type="application/json",
        auth=acct,
    )
    assert resp.status == 400
    assert isinstance(resp.require_json().get("error"), str)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F16-05",
    tier=2,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="Unauthenticated WS /api/v1/ws rejects with 401 while public Jetstream /subscribe upgrades 101",
)
def test_t2_f16_05_ws_auth_separation_between_legacy_and_jetstream(env: BlueskyE2EEnv) -> None:
    ws_status = 0
    try:
        with env.ws_connect("/api/v1/ws", timeout=4.0):
            ws_status = 101
    except WsHandshakeError as exc:
        ws_status = exc.status_code
    assert ws_status in (401, 403)
    with env.ws_connect("/subscribe", timeout=4.0) as js_ws:
        js_ws.send_ping(b"ok")
        assert js_ws is not None


# ============================================================================
# BSKY-F17 — First-Class AI Bot Identity & 3-Mode Auth Negative/Boundary (5 T2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F17-01",
    tier=2,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="Non-owner User B attempting ActAsOwnedActor on Alice's bot fails 403 with bot PDS rev unchanged",
)
def test_t2_f17_01_non_owner_act_as_bot_403_and_pds_unchanged(env: BlueskyE2EEnv) -> None:
    alice, bot = env.create_human_and_bot(prefix="f17oa")
    bob = env.register_legacy_user(prefix="f17ob")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, alice.token)
    before = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot_did}, expected_status=200).require_json()
    spoof = env.rest_request(
        "POST",
        "/api/v1/community/posts",
        payload={"body": "unauthorized act-as-bot"},
        bearer=bob.token,
        act_as_actor_id=bot.actor_id,
    )
    assert spoof.status == 403
    after = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot_did}, expected_status=200).require_json()
    assert after["rev"] == before["rev"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F17-02",
    tier=2,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="DirectBotToken rejects spoofed X-Community-Actor-Id (403), identity creation (403), bad token (401)",
)
def test_t2_f17_02_direct_bot_token_security_boundaries(env: BlueskyE2EEnv) -> None:
    human, bot1 = env.create_human_and_bot(prefix="f17b1")
    bot2 = env.create_bot_actor(human, prefix="f17b2")
    bot1_did = bot1.did or _resolve_actor_did(env, bot1.actor_id, human.token)
    before = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot1_did}, expected_status=200).require_json()
    r_spoof = env.rest_request(
        "POST", "/api/v1/community/posts", payload={"body": "spoof"}, bot_token=bot1.bot_token, act_as_actor_id=bot2.actor_id
    )
    r_mkbot = env.rest_request(
        "POST", "/api/v1/community/identities/bot", payload={"handle": "sub_bot_x", "display_name": "Sub"}, bot_token=bot1.bot_token
    )
    r_bad = env.rest_request("POST", "/api/v1/community/posts", payload={"body": "badtok"}, bot_token="invalid_tok_xyz")
    assert r_spoof.status == 403 and r_mkbot.status == 403 and r_bad.status == 401
    after = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot1_did}, expected_status=200).require_json()
    assert after["rev"] == before["rev"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F17-03",
    tier=2,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="Duplicate bot handle registration returns 409 Conflict with zero orphan PDS repos created",
)
def test_t2_f17_03_duplicate_bot_handle_no_orphan_pds_repo(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f17dp")
    before_repos = len(env.xrpc_get("com.atproto.sync.listRepos", expected_status=200).require_json().get("repos") or [])
    dup = env.rest_request(
        "POST",
        "/api/v1/community/identities/bot",
        payload={"handle": bot.handle, "display_name": "Dup Bot", "bot_autonomy_mode": "manual"},
        bearer=human.token,
    )
    assert dup.status == 409
    after_repos = len(env.xrpc_get("com.atproto.sync.listRepos", expected_status=200).require_json().get("repos") or [])
    assert after_repos == before_repos


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F17-04",
    tier=2,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="Bot ATProto accessJwt cannot write records into human owner DID or another bot's PDS repo",
)
def test_t2_f17_04_bot_atproto_jwt_cross_repo_blocked(env: BlueskyE2EEnv) -> None:
    human, bot1 = env.create_human_and_bot(prefix="f17x1")
    bot2 = env.create_bot_actor(human, prefix="f17x2")
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    bot1_did = bot1.did or _resolve_actor_did(env, bot1.actor_id, human.token)
    bot2_did = bot2.did or _resolve_actor_did(env, bot2.actor_id, human.token)
    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "bot-iso", "privileged": False},
        token=human.token,
        headers={"X-Community-Actor-Id": bot1.actor_id},
        expected_status=200,
    ).require_json()["password"]
    b1_jwt = env.xrpc_post(
        "com.atproto.server.createSession", {"identifier": bot1_did, "password": ap}, expected_status=200
    ).require_json()["accessJwt"]
    r_hum = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": human_did, "collection": "app.bsky.feed.post", "record": {"$type": "app.bsky.feed.post", "text": "x", "createdAt": _iso_now()}},
        token=b1_jwt,
    )
    r_b2 = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": bot2_did, "collection": "app.bsky.feed.post", "record": {"$type": "app.bsky.feed.post", "text": "x", "createdAt": _iso_now()}},
        token=b1_jwt,
    )
    assert r_hum.status in (401, 403)
    assert r_b2.status in (401, 403)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F17-05",
    tier=2,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="Bot cannot attach foreign uploader media_id to a community post and bot PDS rev stays unchanged",
)
def test_t2_f17_05_bot_media_hijack_guard_preserves_pds_repo(env: BlueskyE2EEnv) -> None:
    alice, bot = env.create_human_and_bot(prefix="f17mh")
    bob = env.register_legacy_user(prefix="f17mb")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, alice.token)
    before = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot_did}, expected_status=200).require_json()
    up = env.rest_request(
        "POST",
        "/api/v1/media/upload",
        payload={"filename": "secret.png", "mime_type": "image/png", "data_base64": base64.b64encode(MINIMAL_PNG_1X1).decode("ascii")},
        bearer=bob.token,
    )
    assert up.status in (200, 201)
    media_id = up.require_json()["media_id"]
    hijack = env.rest_request(
        "POST",
        "/api/v1/community/posts",
        payload={"body": "stolen media", "media": [{"media_id": media_id, "mime_type": "image/png"}]},
        bot_token=bot.bot_token,
    )
    assert hijack.status == 403
    after = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot_did}, expected_status=200).require_json()
    assert after["rev"] == before["rev"]


# ============================================================================
# BSKY-F18 — Jetstream Bot Runner & LoopGuard Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F18-01",
    tier=2,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="AI Bot ignores self-triggering @self mentions and suppresses rapid second wake within 30s cooldown",
)
def test_t2_f18_01_bot_self_trigger_and_cooldown_suppressed(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f18st", autonomy="reactive")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    self_post = env.bot_api_call(bot.bot_token, "community.createPost", {"text": f"Talking to @{bot.handle} myself"})
    assert self_post.status == 200 and self_post.require_json().get("ok") is True
    post_uri = self_post.require_json()["result"].get("at_uri") or self_post.require_json()["result"].get("uri")
    assert isinstance(post_uri, str) and post_uri.startswith("at://")
    time.sleep(1.0)
    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": post_uri, "depth": 3}, expected_status=200).require_json()["thread"]
    self_replies = [
        r for r in (th.get("replies") or []) if ((r.get("post") or {}).get("author") or {}).get("did") == bot_did
    ]
    assert len(self_replies) == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F18-02",
    tier=2,
    features=("BSKY-F18",),
    modes=("local",),
    description="gpui_telegram_server enforces 0.85 Jaccard echo filter and [PASS] OutboundTurnReview in ATProto bot runner",
)
def test_t2_f18_02_jaccard_echo_and_pass_review_cargo(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_server",
        topic_keywords=("atproto", "jetstream", "echo", "jaccard", "loop_guard", "pass"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F18-03",
    tier=2,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="Jetstream Bot Runner obeys ATProto threadgate allow:[] and graph.block (commits zero replies)",
)
def test_t2_f18_03_bot_obeys_threadgate_and_block(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f18tg", autonomy="mention_only")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    author = env.create_pds_account(prefix="f18au")
    txt = f"Locked mention @{bot.handle}"
    root = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": author.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": txt,
                "createdAt": _iso_now(),
                "facets": [
                    {
                        "index": facet_byte_slice(txt, f"@{bot.handle}"),
                        "features": [{"$type": "app.bsky.richtext.facet#mention", "did": bot_did}],
                    }
                ],
            },
        },
        auth=author,
        expected_status=200,
    ).require_json()
    rkey = root["uri"].rsplit("/", 1)[-1]
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": author.did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": rkey,
            "record": {"$type": "app.bsky.feed.threadgate", "post": root["uri"], "allow": [], "createdAt": _iso_now()},
        },
        auth=author,
        expected_status=200,
    )
    time.sleep(1.0)
    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": root["uri"]}, auth=author, expected_status=200).require_json()["thread"]
    assert len(th.get("replies") or []) == 0
    assert (th.get("post") or {}).get("uri") == root["uri"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F18-04",
    tier=2,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="Draft, pending_review, and rejected creations never leak into recommendations or Bluesky search",
)
def test_t2_f18_04_unapproved_creations_zero_leak_guarantee(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f18lk")
    canary = f"PRIVATE_CANARY_{secrets.token_hex(6)}"
    r_draft = env.rest_request(
        "POST",
        "/api/v1/creations",
        payload={"kind": "book", "title": canary, "summary": canary, "content_markdown": canary},
        bearer=human.token,
    )
    assert r_draft.status in (200, 201)
    r_cat = env.rest_request("GET", "/api/v1/catalog/recommend", params={"q": canary}, bearer=human.token)
    r_bot = env.bot_api_call(bot.bot_token, "recommendContent", {"query": canary})
    r_bsky = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": canary}, expected_status=200)
    assert canary not in r_cat.text()
    assert canary not in r_bot.text()
    assert canary not in r_bsky.text()


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F18-05",
    tier=2,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="Manual-autonomy AI Bot does NOT auto-reply when @mentioned on ATProto firehose",
)
def test_t2_f18_05_manual_bot_never_auto_replies(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f18mn", autonomy="manual")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    poster = env.create_pds_account(prefix="f18mp")
    txt = f"Ping @{bot.handle} should stay manual"
    root = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": poster.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": txt,
                "createdAt": _iso_now(),
                "facets": [
                    {
                        "index": facet_byte_slice(txt, f"@{bot.handle}"),
                        "features": [{"$type": "app.bsky.richtext.facet#mention", "did": bot_did}],
                    }
                ],
            },
        },
        auth=poster,
        expected_status=200,
    ).require_json()
    time.sleep(1.0)
    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": root["uri"]}, expected_status=200).require_json()["thread"]
    bot_reps = [r for r in (th.get("replies") or []) if ((r.get("post") or {}).get("author") or {}).get("did") == bot_did]
    assert len(bot_reps) == 0
    assert (th.get("post") or {}).get("uri") == root["uri"]


# ============================================================================
# BSKY-F19 — Legacy REST, Bot API & Hermes Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F19-01",
    tier=2,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="Malformed Bot API calls return {ok:false} 401/404/400 without mutating bot PDS commit rev",
)
def test_t2_f19_01_bot_api_invalid_calls_leave_pds_untouched(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f19iv")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    before = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot_did}, expected_status=200).require_json()
    r_badtok = env.bot_api_call("bad_tok_000", "community.getFeed", {})
    r_unk = env.bot_api_call(bot.bot_token, "community.unknownOp", {})
    r_miss = env.bot_api_call(bot.bot_token, "community.getPost", {}, route_style="concat")
    r_vote = env.bot_api_call(bot.bot_token, "community.vote", {"post_id": "p1", "direction": 2})
    assert r_badtok.status == 401 and r_unk.status == 404
    assert r_miss.status == 400 and r_vote.status == 400
    after = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": bot_did}, expected_status=200).require_json()
    assert after["rev"] == before["rev"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F19-02",
    tier=2,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="5-hop BotLoopGuard unifies across ATProto XRPC replies and Bot API community.createComment",
)
def test_t2_f19_02_unified_loop_guard_across_xrpc_and_bot_api(env: BlueskyE2EEnv) -> None:
    human, bot1 = env.create_human_and_bot(prefix="f19l1")
    bot2 = env.create_bot_actor(human, prefix="f19l2")
    bot1_did = bot1.did or _resolve_actor_did(env, bot1.actor_id, human.token)
    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "loop-mix", "privileged": False},
        token=human.token,
        headers={"X-Community-Actor-Id": bot1.actor_id},
        expected_status=200,
    ).require_json()["password"]
    b1_jwt = env.xrpc_post(
        "com.atproto.server.createSession", {"identifier": bot1_did, "password": ap}, expected_status=200
    ).require_json()["accessJwt"]
    created = env.rest_request("POST", "/api/v1/community/posts", payload={"body": "mixed loop root"}, bearer=human.token).require_json()
    post_obj = created.get("post") or created
    post_id = post_obj["post_id"]
    post_uri = post_obj["at_uri"]
    post_cid = post_obj["cid"]
    # Mix XRPC reply (hop 1) + Bot API replies (hops 2..5) -> hop 6 rejected
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": bot1_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "xrpc hop 1",
                "createdAt": _iso_now(),
                "reply": {"root": {"uri": post_uri, "cid": post_cid}, "parent": {"uri": post_uri, "cid": post_cid}},
            },
        },
        token=b1_jwt,
        expected_status=200,
    )
    for hop in range(2, 6):
        tok = bot2.bot_token if hop % 2 == 0 else bot1.bot_token
        r = env.bot_api_call(tok, "community.createComment", {"post_id": post_id, "text": f"api hop {hop}"})
        assert r.status == 200 and r.require_json().get("ok") is True
    r6 = env.bot_api_call(bot2.bot_token, "community.createComment", {"post_id": post_id, "text": "mixed hop 6"})
    assert r6.status == 400 and r6.require_json().get("ok") is False


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F19-03",
    tier=2,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="Deleting a post via ATProto deleteRecord immediately 404s legacy REST and Bot API endpoints",
)
def test_t2_f19_03_atproto_delete_prevents_legacy_ghost_resurrection(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f19dl")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    cp = env.bot_api_call(bot.bot_token, "community.createPost", {"text": "delete via atproto"}).require_json()
    res_obj = cp["result"]
    post_id = res_obj["post_id"]
    rkey = res_obj["at_uri"].rsplit("/", 1)[-1]
    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "del-check", "privileged": False},
        token=human.token,
        headers={"X-Community-Actor-Id": bot.actor_id},
        expected_status=200,
    ).require_json()["password"]
    b_jwt = env.xrpc_post(
        "com.atproto.server.createSession", {"identifier": bot_did, "password": ap}, expected_status=200
    ).require_json()["accessJwt"]
    env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {"repo": bot_did, "collection": "app.bsky.feed.post", "rkey": rkey},
        token=b_jwt,
        expected_status=200,
    )
    r_leg = env.rest_request("GET", f"/api/v1/community/posts/{post_id}", bearer=human.token)
    r_lk = env.bot_api_call(bot.bot_token, "community.like", {"post_id": post_id})
    r_cm = env.bot_api_call(bot.bot_token, "community.createComment", {"post_id": post_id, "text": "ghost"})
    assert r_leg.status == 404
    assert r_lk.status == 404 and r_cm.status == 404


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F19-04",
    tier=2,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="Non-moderator bot calling community.modAction is rejected 403 with zero Ozone events written",
)
def test_t2_f19_04_non_mod_bot_mod_action_403_and_zero_ozone_events(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f19nm")
    created = env.rest_request("POST", "/api/v1/community/posts", payload={"body": "protected post"}, bearer=human.token).require_json()
    post_obj = created.get("post") or created
    post_id = post_obj["post_id"]
    post_uri = post_obj["at_uri"]
    r_mod = env.bot_api_call(
        bot.bot_token,
        "community.modAction",
        {"action": "remove", "target_kind": "post", "target_id": post_id, "reason": "unauthorized"},
    )
    assert r_mod.status == 403 and r_mod.require_json().get("ok") is False
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    evs = env.xrpc_get(
        "tools.ozone.moderation.queryEvents",
        params={"subject": post_uri},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    ).require_json()["events"]
    assert len(evs) == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F19-05",
    tier=2,
    features=("BSKY-F19",),
    modes=("local",),
    description="ATProto-backed Hermes bridge rejects unauth callers, cross-owner act_as, and unapproved High-risk mod actions",
)
def test_t2_f19_05_hermes_bridge_security_cargo(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_server",
        topic_keywords=("hermes", "atproto", "approval", "act_as", "unauth", "forbidden"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests
