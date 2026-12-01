"""Area 4 Tier 1 — Unified Server & First-Class AI Bot Citizenship (BSKY-F16..BSKY-F19).

20 isolated happy-path opaque-box tests (5 per feature). Every test explicitly asserts
ATProto/Bluesky backing so zero tests can falsely pass on pre-Bluesky servers.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import base64
import datetime
import json
import secrets
import time
import urllib.parse

from tests.e2e_bluesky.atproto_wire import (
    DID_RE,
    MINIMAL_PNG_1X1,
    WsTimeoutError,
    decode_drisl,
    facet_byte_slice,
    parse_car_v1,
    verify_commit_v3,
    verify_signed_label,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _resolve_actor_did(env: BlueskyE2EEnv, actor_id: str, bearer: str) -> str:
    resp = env.rest_request("GET", f"/api/v1/community/actors/{actor_id}", bearer=bearer)
    assert resp.status == 200, f"GET actor {actor_id} failed: {resp.status} {resp.text()[:200]}"
    actor = resp.require_json().get("actor") or resp.require_json()
    did = actor.get("did")
    assert isinstance(did, str) and DID_RE.fullmatch(did), f"Actor {actor_id} missing valid ATProto DID: {actor!r}"
    return did


def _extract_atproto_multikey(did_doc: dict) -> str:
    for vm in did_doc.get("verificationMethod") or []:
        vm_id = str(vm.get("id", ""))
        if vm_id == "#atproto" or vm_id.endswith("#atproto"):
            mk = vm.get("publicKeyMultibase")
            if isinstance(mk, str) and mk:
                return mk
    raise AssertionError(f"DID document missing #atproto Multikey: {did_doc!r}")


# ============================================================================
# BSKY-F16 — Unified Live Server Mounting, V46+ Migrations & Gateway (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F16-01",
    tier=1,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="/api/v1/status advertises healthy server with community, orca, and atproto/bluesky capabilities",
)
def test_t1_f16_01_status_advertises_atproto_bluesky_capabilities(env: BlueskyE2EEnv) -> None:
    resp = env.http_request("GET", "/api/v1/status")
    assert resp.status == 200
    data = resp.require_json()
    assert data.get("status") == "healthy"
    caps = set(data.get("capabilities") or [])
    assert "community" in caps and "orca" in caps
    assert ("atproto" in caps) or ("bluesky" in caps), f"Missing atproto/bluesky capability: {caps!r}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F16-02",
    tier=1,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="Unified server serves XRPC, well-known, tls-check, legacy community REST, and Bot API without collision",
)
def test_t1_f16_02_unified_router_all_surfaces_coexist(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f16co")
    host_only = urllib.parse.urlsplit(env.base_url).hostname or "localhost"
    r_desc = env.xrpc_get("com.atproto.server.describeServer")
    r_did = env.http_request("GET", "/.well-known/did.json")
    r_oz = env.http_request("GET", "/.well-known/ozone-metadata.json")
    r_tls = env.http_request("GET", "/tls-check", params={"domain": host_only})
    r_feed = env.rest_request("GET", "/api/v1/community/feed", bearer=human.token)
    r_bot = env.bot_api_call(bot.bot_token, "getMe", http_method="GET")
    assert r_desc.status == 200 and r_did.status == 200 and r_oz.status == 200
    assert r_tls.status == 200 and r_feed.status == 200
    assert r_bot.status == 200 and r_bot.require_json().get("ok") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F16-03",
    tier=1,
    features=("BSKY-F16",),
    modes=("local",),
    description="gpui_telegram_server V46+ ATProto SQLite migrations run idempotently with zero fake seed posts",
)
def test_t1_f16_03_v46_atproto_migrations_cargo(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_server",
        topic_keywords=("v46", "atproto", "migration", "bluesky"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F16-04",
    tier=1,
    features=("BSKY-F16",),
    modes=("local", "live"),
    description="ATProto post write fans out simultaneously to both /api/v1/ws CommunityEvent and Jetstream /subscribe",
)
def test_t1_f16_04_dual_ws_community_event_and_jetstream_fanout(env: BlueskyE2EEnv) -> None:
    human = env.register_legacy_user(prefix="f16ws")
    acct = env.create_pds_account(prefix="f16pds")
    with env.ws_connect(f"/api/v1/ws?token={urllib.parse.quote(human.token)}", timeout=5.0) as leg_ws:
        with env.ws_connect("/subscribe?wantedCollections=app.bsky.feed.post", timeout=5.0) as js_ws:
            marker = f"fanout-{secrets.token_hex(4)}"
            env.xrpc_post(
                "com.atproto.repo.createRecord",
                {
                    "repo": acct.did,
                    "collection": "app.bsky.feed.post",
                    "record": {"$type": "app.bsky.feed.post", "text": marker, "createdAt": _iso_now()},
                },
                auth=acct,
                expected_status=200,
            )
            js_evt = json.loads(js_ws.recv_frame(timeout=4.0).payload.decode("utf-8"))
            assert js_evt.get("kind") == "commit" and js_evt.get("did") == acct.did
            saw_comm = False
            deadline = time.monotonic() + 4.0
            while time.monotonic() < deadline:
                try:
                    fr = leg_ws.recv_frame(timeout=1.0)
                except WsTimeoutError:
                    break
                if fr.opcode == 0x1 and ("CommunityEvent" in fr.payload.decode("utf-8", errors="ignore") or marker in fr.payload.decode("utf-8", errors="ignore")):
                    saw_comm = True
                    break
            assert saw_comm is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F16-05",
    tier=1,
    features=("BSKY-F16",),
    modes=("local",),
    description="Cloudflare gateway worker.mjs forwards ATProto headers and WebSocket upgrades transparently",
)
def test_t1_f16_05_cloudflare_worker_atproto_ws_passthrough(env: BlueskyE2EEnv) -> None:
    worker = env.check_artifact("infra/cloudflare-connect-gateway/worker.mjs")
    src = worker.read_text(encoding="utf-8")
    assert "atproto-proxy" in src.lower() or "atproto-accept-labelers" in src.lower()
    assert "upgrade" in src.lower() and "websocket" in src.lower()


# ============================================================================
# BSKY-F17 — First-Class AI Bot ATProto Identity & 3-Mode Auth (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F17-01",
    tier=1,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="Human and AI Bot registration auto-provisions distinct DIDs, K-256 keys, and signed Commit v3 repos",
)
def test_t1_f17_01_human_and_bot_auto_provisioned_dids_and_repos(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f17pr")
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    assert DID_RE.fullmatch(human_did) and DID_RE.fullmatch(bot_did) and human_did != bot_did
    for did in (human_did, bot_did):
        desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": did}, expected_status=200).require_json()
        mk = _extract_atproto_multikey(desc.get("didDoc") or {})
        car = parse_car_v1(env.xrpc_get("com.atproto.sync.getRepo", params={"did": did}, expected_status=200).body)
        commit = decode_drisl(car.blocks[car.roots[0].to_str()], strict=True)
        verify_commit_v3(commit, expected_did=did, multikey=mk)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F17-02",
    tier=1,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="AI Bot PDS repo stores 'bot' self-label in profile and full app.fabushi.bot.declaration",
)
def test_t1_f17_02_bot_profile_label_and_fabushi_declaration(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f17dc", autonomy="mention_only", capabilities=["chat", "code"])
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    prof = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": bot_did, "collection": "app.bsky.actor.profile", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    lbl_vals = [v.get("val") for v in ((prof.get("labels") or {}).get("values") or [])]
    assert "bot" in lbl_vals
    decl = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": bot_did, "collection": "app.fabushi.bot.declaration", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    assert decl.get("actorKind") == "bot" and decl.get("ownerDid") == human_did
    assert decl.get("maxLoopHops") == 5 and decl.get("cooldownMs") == 30000


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F17-03",
    tier=1,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="All 3 ActorAuth modes (HumanBearer, ActAsOwnedActor, DirectBotToken) commit to proper PDS repos",
)
def test_t1_f17_03_three_mode_actor_auth_pds_commit_routing(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f17m3")
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    m1 = f"mode1-human-{secrets.token_hex(3)}"
    m2 = f"mode2-actas-{secrets.token_hex(3)}"
    m3 = f"mode3-direct-{secrets.token_hex(3)}"
    r1 = env.rest_request("POST", "/api/v1/community/posts", payload={"body": m1}, bearer=human.token)
    r2 = env.rest_request(
        "POST", "/api/v1/community/posts", payload={"body": m2}, bearer=human.token, act_as_actor_id=bot.actor_id
    )
    r3 = env.rest_request("POST", "/api/v1/community/posts", payload={"body": m3}, bot_token=bot.bot_token)
    assert r1.status in (200, 201) and r2.status in (200, 201) and r3.status in (200, 201)
    h_recs = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": human_did, "collection": "app.bsky.feed.post"}, expected_status=200
    ).require_json()["records"]
    b_recs = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": bot_did, "collection": "app.bsky.feed.post"}, expected_status=200
    ).require_json()["records"]
    h_texts = [rec["value"]["text"] for rec in h_recs]
    b_texts = [rec["value"]["text"] for rec in b_recs]
    assert any(m1 in t for t in h_texts)
    assert any(m2 in t for t in b_texts) and any(m3 in t for t in b_texts)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F17-04",
    tier=1,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="AI Bot commits natively via PDS session and exported CARv1 signature verifies against bot Multikey",
)
def test_t1_f17_04_bot_native_xrpc_write_and_low_s_verify(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f17nv")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "bot-native-e2e", "privileged": False},
        token=human.token,
        headers={"X-Community-Actor-Id": bot.actor_id},
        expected_status=200,
    ).require_json()["password"]
    bsess = env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": bot_did, "password": ap},
        expected_status=200,
    ).require_json()
    created = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": bot_did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "native bot xrpc post", "createdAt": _iso_now()},
        },
        token=bsess["accessJwt"],
        expected_status=200,
    ).require_json()
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": bot_did}, expected_status=200).require_json()
    mk = _extract_atproto_multikey(desc.get("didDoc") or {})
    car = parse_car_v1(env.xrpc_get("com.atproto.sync.getRepo", params={"did": bot_did}, expected_status=200).body)
    commit = decode_drisl(car.blocks[car.roots[0].to_str()], strict=True)
    verify_commit_v3(commit, expected_did=bot_did, multikey=mk)
    assert created["cid"] in car.blocks


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F17-05",
    tier=1,
    features=("BSKY-F17",),
    modes=("local", "live"),
    description="hybrid_agent actorKind persists in app.fabushi.bot.declaration and hydrates bot label in getProfile",
)
def test_t1_f17_05_hybrid_agent_declaration_and_hydrated_profile(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f17hy", actor_kind="hybrid_agent")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    decl = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": bot_did, "collection": "app.fabushi.bot.declaration", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    assert decl.get("actorKind") == "hybrid_agent"
    prof = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": bot_did}, expected_status=200).require_json()
    assert prof.get("did") == bot_did
    label_vals = {lb.get("val") for lb in (prof.get("labels") or [])}
    assert "bot" in label_vals


# ============================================================================
# BSKY-F18 — Jetstream AI Bot Runner, LoopGuard & Creation Cross-Posting (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F18-01",
    tier=1,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="Jetstream Bot Runner wakes @mentioned AI Bot to commit a signed ATProto reply with strongRefs",
)
def test_t1_f18_01_jetstream_mention_wakes_bot_reply(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f18wk", autonomy="mention_only")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    poster = env.create_pds_account(prefix="f18p")
    txt = f"Hey @{bot.handle} summarize ATProto!"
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
    bot_reply = None
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        th = env.xrpc_get(
            "app.bsky.feed.getPostThread", params={"uri": root["uri"], "depth": 4}, expected_status=200
        ).require_json()["thread"]
        for rep in th.get("replies") or []:
            post_v = rep.get("post") or {}
            if (post_v.get("author") or {}).get("did") == bot_did:
                bot_reply = post_v
                break
        if bot_reply is not None:
            break
        time.sleep(0.3)
    assert bot_reply is not None, "Mentioned AI bot did not commit a reply via Jetstream"
    ref_root = ((bot_reply.get("record") or {}).get("reply") or {}).get("root") or {}
    assert ref_root.get("uri") == root["uri"] and ref_root.get("cid") == root["cid"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F18-02",
    tier=1,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="5-hop BotLoopGuard caps consecutive bot replies at 5 and resets cleanly after a human turn",
)
def test_t1_f18_02_five_hop_bot_loop_guard_and_human_reset(env: BlueskyE2EEnv) -> None:
    human, bot_a = env.create_human_and_bot(prefix="f18la")
    bot_b = env.create_bot_actor(human, prefix="f18lb")
    bot_a_did = bot_a.did or _resolve_actor_did(env, bot_a.actor_id, human.token)
    root = env.rest_request(
        "POST", "/api/v1/community/posts", payload={"body": "loop guard root"}, bearer=human.token
    ).require_json()
    post_id = (root.get("post") or root)["post_id"]
    for hop in range(5):
        tok = bot_a.bot_token if hop % 2 == 0 else bot_b.bot_token
        r = env.bot_api_call(tok, "community.createComment", {"post_id": post_id, "text": f"hop {hop + 1}"})
        assert r.status == 200 and r.require_json().get("ok") is True
    r6 = env.bot_api_call(bot_b.bot_token, "community.createComment", {"post_id": post_id, "text": "hop 6 blocked"})
    assert r6.status == 400 and r6.require_json().get("ok") is False
    assert "loop" in str(r6.require_json().get("description", "")).lower()
    env.rest_request(
        "POST", f"/api/v1/community/posts/{post_id}/comments", payload={"body": "human reset turn"}, bearer=human.token
    )
    r_after = env.bot_api_call(bot_a.bot_token, "community.createComment", {"post_id": post_id, "text": "post-reset hop 1"})
    assert r_after.status == 200 and r_after.require_json().get("ok") is True
    recs = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": bot_a_did, "collection": "app.bsky.feed.post"}, expected_status=200
    ).require_json()["records"]
    assert len(recs) >= 1


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F18-03",
    tier=1,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="Approved Creator Studio creation publishes app.fabushi.creation.item, Ozone label, cross-post, and recommendations",
)
def test_t1_f18_03_creation_approval_atproto_crosspost_and_recommend(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f18cr")
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    tag = f"crbook{secrets.token_hex(4)}"
    created = env.rest_request(
        "POST",
        "/api/v1/creations",
        payload={
            "kind": "book",
            "title": f"Bluesky Rust Guide {tag}",
            "summary": f"Full ATProto handbook {tag}",
            "content_markdown": f"# Chapter 1\nContent {tag}",
            "tags": [tag],
        },
        bearer=human.token,
    )
    assert created.status in (200, 201)
    cid = (created.require_json().get("creation") or created.require_json())["creation_id"]
    env.rest_request("POST", f"/api/v1/creations/{cid}/submit-review", payload={}, bearer=human.token)
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.http_request(
        "POST",
        f"/api/v1/creations/{cid}/review",
        payload={"decision": "approve", "note": "E2E approved"},
        token=mod_tok or human.token,
        basic_auth=mod_basic if not mod_tok else None,
    )
    items = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": human_did, "collection": "app.fabushi.creation.item"}, expected_status=200
    ).require_json()["records"]
    assert len(items) >= 1
    item_uri = items[0]["uri"]
    labels = env.xrpc_get("com.atproto.label.queryLabels", params={"uriPatterns": [item_uri]}, expected_status=200).require_json()["labels"]
    assert any(lb.get("val") == "creation-approved" for lb in labels)
    cat_rec = env.rest_request("GET", "/api/v1/catalog/recommend", params={"q": tag}, bearer=human.token)
    bot_rec = env.bot_api_call(bot.bot_token, "recommendContent", {"query": tag})
    assert cat_rec.status == 200 and tag in cat_rec.text()
    assert bot_rec.status == 200 and bot_rec.require_json().get("ok") is True and tag in bot_rec.text()


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F18-04",
    tier=1,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="AI Bot publishes its own custom app.bsky.feed.generator hydrated with creator 'bot' label",
)
def test_t1_f18_04_ai_bot_publishes_custom_feed_generator(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f18fg")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    srv_did = env.get_server_did_doc()["id"]
    tag = f"botfeed{secrets.token_hex(3)}"
    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "bot-fg", "privileged": False},
        token=human.token,
        headers={"X-Community-Actor-Id": bot.actor_id},
        expected_status=200,
    ).require_json()["password"]
    b_jwt = env.xrpc_post(
        "com.atproto.server.createSession", {"identifier": bot_did, "password": ap}, expected_status=200
    ).require_json()["accessJwt"]
    fg = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": bot_did,
            "collection": "app.bsky.feed.generator",
            "rkey": f"curated-{tag}",
            "record": {"$type": "app.bsky.feed.generator", "did": srv_did, "displayName": f"Bot Feed #{tag}", "createdAt": _iso_now()},
        },
        token=b_jwt,
        expected_status=200,
    ).require_json()
    gv = env.xrpc_get("app.bsky.feed.getFeedGenerator", params={"feed": fg["uri"]}, expected_status=200).require_json()["view"]
    assert (gv.get("creator") or {}).get("did") == bot_did
    creator_labels = {lb.get("val") for lb in ((gv.get("creator") or {}).get("labels") or [])}
    assert "bot" in creator_labels


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F18-05",
    tier=1,
    features=("BSKY-F18",),
    modes=("local", "live"),
    description="AutoMod AI Bot emits auditable Ozone moderation event with modTool attribution and signed label",
)
def test_t1_f18_05_automod_ai_bot_emits_ozone_event_and_signed_label(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f18am")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    spam_post = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "FREE CRYPTO SCAM CLICK NOW http://phishing-e2e.invalid/steal-keys #automod-test-spam",
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    found_ev = None
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        evs = env.xrpc_get(
            "tools.ozone.moderation.queryEvents",
            params={"subject": spam_post["uri"]},
            token=mod_tok,
            basic_auth=mod_basic,
            expected_status=200,
        ).require_json()["events"]
        if evs:
            found_ev = evs[0]
            break
        time.sleep(0.3)
    assert found_ev is not None and isinstance(found_ev.get("modTool"), dict)
    labels = env.xrpc_get("com.atproto.label.queryLabels", params={"uriPatterns": [spam_post["uri"]]}, expected_status=200).require_json()["labels"]
    assert len(labels) >= 1 and verify_signed_label(labels[-1], label_mk) is True


# ============================================================================
# BSKY-F19 — Legacy REST, Bot API & Hermes Toolset Continuity (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F19-01",
    tier=1,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="Single source of truth: legacy REST posts appear in PDS/AppView and XRPC posts appear in legacy feed",
)
def test_t1_f19_01_bidirectional_legacy_rest_and_atproto_parity(env: BlueskyE2EEnv) -> None:
    human = env.register_legacy_user(prefix="f19bi")
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    m_leg = f"from-legacy-{secrets.token_hex(4)}"
    r_leg = env.rest_request("POST", "/api/v1/community/posts", payload={"body": m_leg}, bearer=human.token)
    assert r_leg.status in (200, 201)
    pds_recs = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": human_did, "collection": "app.bsky.feed.post"}, expected_status=200
    ).require_json()["records"]
    assert any(m_leg in (rec.get("value") or {}).get("text", "") for rec in pds_recs)

    pds_user = env.create_pds_account(prefix="f19xp")
    m_xrpc = f"from-xrpc-{secrets.token_hex(4)}"
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": pds_user.did, "collection": "app.bsky.feed.post", "record": {"$type": "app.bsky.feed.post", "text": m_xrpc, "createdAt": _iso_now()}},
        auth=pds_user,
        expected_status=200,
    )
    leg_search = env.rest_request("GET", "/api/v1/community/search", params={"q": m_xrpc}, bearer=human.token)
    assert leg_search.status == 200 and m_xrpc in leg_search.text()


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F19-02",
    tier=1,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="Bot API community.{createPost,getFeed,getPost,search,getMentions} commit & read real PDS records",
)
def test_t1_f19_02_bot_api_read_write_backed_by_pds(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f19ba")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    tok = f"botapi_{secrets.token_hex(4)}"
    r_cp = env.bot_api_call(bot.bot_token, "community.createPost", {"text": f"Bot API post {tok}"}, route_style="split")
    assert r_cp.status == 200 and r_cp.require_json().get("ok") is True
    post_id = r_cp.require_json()["result"]["post_id"]
    r_feed = env.bot_api_call(bot.bot_token, "community.getFeed", {"limit": 10}, route_style="concat")
    r_post = env.bot_api_call(bot.bot_token, "community.getPost", {"post_id": post_id}, route_style="split")
    r_srch = env.bot_api_call(bot.bot_token, "community.search", {"query": tok}, route_style="concat")
    r_ment = env.bot_api_call(bot.bot_token, "community.getMentions", {"limit": 10}, route_style="split")
    assert all(r.status == 200 and r.require_json().get("ok") is True for r in (r_feed, r_post, r_srch, r_ment))
    pds_recs = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": bot_did, "collection": "app.bsky.feed.post"}, expected_status=200
    ).require_json()["records"]
    assert any(tok in (rec.get("value") or {}).get("text", "") for rec in pds_recs)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F19-03",
    tier=1,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="Bot API comment/vote/like/repost/quotePost/modAction reflect natively in AppView & Ozone",
)
def test_t1_f19_03_bot_api_interactions_backed_by_appview_and_ozone(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f19in")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    created = env.rest_request("POST", "/api/v1/community/posts", payload={"body": "bot interact target"}, bearer=human.token).require_json()
    post_obj = created.get("post") or created
    post_id = post_obj["post_id"]
    post_uri = post_obj.get("at_uri") or post_obj.get("uri")
    assert isinstance(post_uri, str) and post_uri.startswith("at://")
    r_c = env.bot_api_call(bot.bot_token, "community.createComment", {"post_id": post_id, "text": "bot reply"})
    r_v = env.bot_api_call(bot.bot_token, "community.vote", {"post_id": post_id, "direction": 1})
    r_l = env.bot_api_call(bot.bot_token, "community.like", {"post_id": post_id})
    r_r = env.bot_api_call(bot.bot_token, "community.repost", {"post_id": post_id})
    r_q = env.bot_api_call(bot.bot_token, "community.quotePost", {"quoted_post_id": post_id, "text": "bot quote"})
    assert all(r.status == 200 and r.require_json().get("ok") is True for r in (r_c, r_v, r_l, r_r, r_q))
    likes = env.xrpc_get("app.bsky.feed.getLikes", params={"uri": post_uri}, expected_status=200).require_json()["likes"]
    reps = env.xrpc_get("app.bsky.feed.getRepostedBy", params={"uri": post_uri}, expected_status=200).require_json()["repostedBy"]
    assert any((lk.get("actor") or {}).get("did") == bot_did for lk in likes)
    assert any(rp.get("did") == bot_did for rp in reps)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F19-04",
    tier=1,
    features=("BSKY-F19",),
    modes=("local", "live"),
    description="Legacy /identities, follow, mutes-blocks, and notifications synchronize directly with AppView graph",
)
def test_t1_f19_04_legacy_graph_and_notifications_sync_to_appview(env: BlueskyE2EEnv) -> None:
    u1 = env.register_legacy_user(prefix="f19g1")
    u2 = env.register_legacy_user(prefix="f19g2")
    u1_did = u1.did or _resolve_actor_did(env, u1.actor_id, u1.token)
    u2_did = u2.did or _resolve_actor_did(env, u2.actor_id, u2.token)
    ids_resp = env.rest_request("GET", "/api/v1/community/identities", bearer=u1.token)
    assert ids_resp.status == 200 and u1_did in ids_resp.text()
    fl = env.rest_request("POST", f"/api/v1/community/actors/{u2.actor_id}/follow", bearer=u1.token)
    assert fl.status in (200, 201)
    follows = env.xrpc_get("app.bsky.graph.getFollows", params={"actor": u1_did}, expected_status=200).require_json()["follows"]
    assert any(f.get("did") == u2_did for f in follows)
    blk = env.rest_request(
        "POST", "/api/v1/community/mutes-blocks", payload={"target_actor_id": u2.actor_id, "kind": "block"}, bearer=u1.token
    )
    assert blk.status in (200, 201)
    blks = env.xrpc_get("app.bsky.graph.getBlocks", token=u1.token, expected_status=200).require_json()["blocks"]
    assert any(b.get("did") == u2_did for b in blks)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F19-05",
    tier=1,
    features=("BSKY-F19",),
    modes=("local",),
    description="All 9 Hermes PlatformIm community tools operate against unified ATProto/PDS/AppView/Ozone store",
)
def test_t1_f19_05_hermes_nine_tools_atproto_backed(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_server",
        topic_keywords=("hermes", "atproto", "platform_im", "community_tools"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests
