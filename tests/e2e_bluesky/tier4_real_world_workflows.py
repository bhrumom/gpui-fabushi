"""Tier 4 — Real-World Multi-Feature Application Workflows (16 Scenarios: TEST-BSKY-T4-WF-01..16).

Realistic end-to-end Bluesky (AT Protocol) + First-Class AI Bot user & operator journeys
spanning the full stack. Every feature BSKY-F01..BSKY-F31 appears in >= 1 workflow.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import json
import re
import secrets
import time
import urllib.parse
from typing import Any, Dict, Tuple

from tests.e2e_bluesky.atproto_wire import (
    APP_PASSWORD_RE,
    AT_URI_RE,
    DID_RE,
    HANDLE_RE,
    MINIMAL_PNG_1X1,
    TID_RE,
    CidV1,
    WsTimeoutError,
    decode_drisl,
    encode_drisl,
    facet_byte_slice,
    is_low_s,
    parse_multikey,
    recv_cbor_firehose_frame,
    verify_commit_v3,
    walk_car_mst,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test

_REQUIRED_LEDGER_MARKERS: Tuple[str, ...] = (
    "PASS [Gate 1]:",
    "PASS [Gate 2]:",
    "PASS [Gate 3]:",
    "PASS [Gate 4]:",
    "PASS [Gate 5]:",
    "[PASS] Gate 6.1 (Inherited Paths):",
    "[PASS] Gate 6.1 (Target Files):",
    "[PASS] Gate 6.2 (Target Symbols):",
    "[PASS] Gate 6.2 (Boilerplate Burndown):",
    "[PASS] Gate 6.2 (Forensic Claim Closure):",
    "[PASS] Gate 6.3 (Workspace Compilation):",
    "[PASS] Gate 6.4 (Cargo Dependencies):",
    "[PASS] Gate 6.5 (Authentic Imports):",
    "[PASS] Gate 6.6 (Module Source Coverage):",
)


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _create_post(env: BlueskyE2EEnv, acct: Any, text: str, **extra: Any) -> Dict[str, Any]:
    record: Dict[str, Any] = {
        "$type": "app.bsky.feed.post",
        "text": text,
        "createdAt": _iso_now(),
    }
    record.update(extra)
    return env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": acct.did, "collection": "app.bsky.feed.post", "record": record},
        auth=acct,
        expected_status=200,
    ).require_json()


def _extract_atproto_multikey(did_doc: Dict[str, Any]) -> str:
    for vm in did_doc.get("verificationMethod") or []:
        vm_id = str(vm.get("id", ""))
        if vm_id == "#atproto" or vm_id.endswith("#atproto"):
            mk = vm.get("publicKeyMultibase")
            if isinstance(mk, str) and mk:
                return mk
    raise AssertionError(f"DID document missing #atproto Multikey: {did_doc!r}")


def _resolve_actor_did(env: BlueskyE2EEnv, actor_id: str, bearer: str) -> str:
    resp = env.rest_request("GET", f"/api/v1/community/actors/{actor_id}", bearer=bearer)
    assert resp.status == 200, f"GET actor {actor_id} failed ({resp.status}): {resp.text()[:200]}"
    raw = resp.require_json()
    actor = raw.get("actor") if isinstance(raw.get("actor"), dict) else raw
    did = actor.get("did")
    assert isinstance(did, str) and DID_RE.fullmatch(did), f"Missing DID for {actor_id}: {actor!r}"
    return did


def _parse_semver(ver: str) -> Tuple[int, int, int]:
    m = re.match(r"^(\d+)\.(\d+)\.(\d+)", ver.strip())
    assert m is not None, f"Invalid semver string: {ver!r}"
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def _parse_workspace_version(cargo_toml: str) -> Tuple[int, int, int]:
    m = re.search(
        r"\[workspace\.package\][^\[]*?version\s*=\s*\"(\d+\.\d+\.\d+)\"",
        cargo_toml,
        re.DOTALL,
    )
    assert m is not None, "Could not locate [workspace.package] version in Cargo.toml"
    return _parse_semver(m.group(1))


# ============================================================================
# WF-01 .. WF-04: Onboarding, Federation Crawl, Viral Gates & AI Bot Debate
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-01",
    tier=4,
    features=(
        "BSKY-F01",
        "BSKY-F02",
        "BSKY-F03",
        "BSKY-F04",
        "BSKY-F05",
        "BSKY-F06",
        "BSKY-F07",
        "BSKY-F08",
    ),
    modes=("local", "live"),
    description="Workflow 01: New human onboarding -> 2-image CJK/ZWJ faceted post -> RAW feed -> CARv1 Commit v3 + subscribeRepos verify",
)
def test_t4_wf_01_human_onboarding_media_post_and_crypto_firehose(env: BlueskyE2EEnv) -> None:
    srv = env.xrpc_get("com.atproto.server.describeServer", expected_status=200).require_json()
    assert DID_RE.fullmatch(srv.get("did", "")) and len(srv.get("availableUserDomains") or []) >= 1

    acct = env.create_pds_account(prefix="wf01u")
    peer = env.create_pds_account(prefix="wf01p")
    assert DID_RE.fullmatch(acct.did) and HANDLE_RE.fullmatch(acct.handle)
    env.verify_jwt(acct.access_jwt, expected_typ="at+jwt", expected_sub=acct.did)
    env.verify_jwt(acct.refresh_jwt, expected_typ="refresh+jwt", expected_sub=acct.did)

    res_h = env.xrpc_get("com.atproto.identity.resolveHandle", params={"handle": acct.handle}, expected_status=200).require_json()
    assert res_h.get("did") == acct.did
    wk = env.http_request("GET", "/.well-known/atproto-did", headers={"Host": acct.handle})
    assert wk.status == 200 and wk.text().strip() == acct.did

    blob1 = env.xrpc_post(
        "com.atproto.repo.uploadBlob", raw_body=MINIMAL_PNG_1X1, content_type="image/png", auth=acct, expected_status=200
    ).require_json()["blob"]
    blob2_bytes = MINIMAL_PNG_1X1 + b"\x00"
    blob2 = env.xrpc_post(
        "com.atproto.repo.uploadBlob", raw_body=blob2_bytes, content_type="application/octet-stream", auth=acct, expected_status=200
    ).require_json()["blob"]
    assert blob1["ref"]["$link"] == CidV1.from_raw(MINIMAL_PNG_1X1).to_str()
    assert blob2["ref"]["$link"] == CidV1.from_raw(blob2_bytes).to_str()

    text = f"欢迎来到蓝天👨‍👩‍👧‍👦 @{peer.handle} #rustbsky"
    facets = [
        {"index": facet_byte_slice(text, f"@{peer.handle}"), "features": [{"$type": "app.bsky.richtext.facet#mention", "did": peer.did}]},
        {"index": facet_byte_slice(text, "#rustbsky"), "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": "rustbsky"}]},
    ]
    with env.ws_connect("/xrpc/com.atproto.sync.subscribeRepos", timeout=5.0) as ws:
        post = _create_post(
            env,
            acct,
            text,
            facets=facets,
            embed={
                "$type": "app.bsky.embed.images",
                "images": [
                    {"alt": "First onboarding image", "image": blob1},
                    {"alt": "Second onboarding image", "image": blob2},
                ],
            },
        )
        matched_commit = None
        for _ in range(25):
            hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
            if hdr.get("op") == 1 and hdr.get("t") == "#commit" and body.get("repo") == acct.did:
                matched_commit = body
                break
        assert matched_commit is not None
        frame_car = env.verify_car_v1(matched_commit["blocks"], verify_cids=True, strict_cbor=True)
        assert post["cid"] in frame_car.blocks

    # Read-After-Write author feed + strict sandboxed blob serving
    af = env.xrpc_get("app.bsky.feed.getAuthorFeed", params={"actor": acct.did, "limit": 10}, auth=acct, expected_status=200)
    assert any((it.get("post") or {}).get("uri") == post["uri"] for it in (af.require_json().get("feed") or []))
    assert TID_RE.fullmatch(af.header("atproto-repo-rev", "") or "")
    got_blob = env.xrpc_get("com.atproto.sync.getBlob", params={"did": acct.did, "cid": blob1["ref"]["$link"]}, expected_status=200)
    assert got_blob.body == MINIMAL_PNG_1X1
    csp = got_blob.header("content-security-policy", "") or ""
    assert "default-src 'none'" in csp and "sandbox" in csp
    assert (got_blob.header("x-content-type-options", "") or "").lower() == "nosniff"

    # Independent offline CARv1 + DRISL-CBOR + low-S ECDSA + MST root verification
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": acct.did}, expected_status=200).require_json()
    mk = _extract_atproto_multikey(desc.get("didDoc") or acct.did_doc or {})
    curve, _ = parse_multikey(mk)
    repo_car = env.verify_car_v1(
        env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200).body,
        verify_cids=True,
        strict_cbor=True,
    )
    root_bytes = repo_car.blocks[repo_car.roots[0].to_str()]
    commit = env.verify_drisl_cbor(root_bytes, strict=True)
    assert encode_drisl(commit) == root_bytes
    verify_commit_v3(commit, expected_did=acct.did, multikey=mk)
    assert is_low_s(commit["sig"], curve) is True
    mst_map = walk_car_mst(repo_car, commit["data"])
    rkey = post["uri"].rsplit("/", 1)[-1]
    assert mst_map.get(f"app.bsky.feed.post/{rkey}") == CidV1.from_str(post["cid"])


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-02",
    tier=4,
    features=("BSKY-F04", "BSKY-F08", "BSKY-F09", "BSKY-F10", "BSKY-F11", "BSKY-F12"),
    modes=("local",),
    description="Workflow 02: Self-hosted PDS kit + /tls-check -> Relay requestCrawl & Sync 1.1 -> Jetstream -> AppView search & /img/ proxy",
)
def test_t4_wf_02_federation_crawl_relay_jetstream_to_appview_search(env: BlueskyE2EEnv) -> None:
    kit_dir = env.check_artifact("infra/bluesky-pds")
    df = env.check_artifact("infra/bluesky-pds/Dockerfile").read_text(encoding="utf-8")
    comp = env.check_artifact("infra/bluesky-pds/compose.yaml").read_text(encoding="utf-8")
    s_env = env.check_artifact("infra/bluesky-pds/sample.env").read_text(encoding="utf-8")
    assert "cargo build" in df and "PDS_HOSTNAME=" in s_env and ("/tls-check" in comp or (kit_dir / "Caddyfile").is_file())
    for sh_script in sorted(kit_dir.rglob("*.sh")):
        assert env.run_script(["bash", "-n", str(sh_script)]).returncode == 0

    host_only = urllib.parse.urlsplit(env.base_url).hostname or "localhost"
    assert env.http_request("GET", "/tls-check", params={"domain": host_only}).status == 200
    assert env.http_request("GET", "/xrpc/_health").status == 200

    acct = env.create_pds_account(prefix="wf02f")
    env.xrpc_post("com.atproto.sync.requestCrawl", {"hostname": host_only}, expected_status=200)
    hosts = env.xrpc_get("com.atproto.sync.listHosts", expected_status=200).require_json()["hosts"]
    assert any(h.get("hostname") == host_only for h in hosts)
    hst = env.xrpc_get("com.atproto.sync.getHostStatus", params={"hostname": host_only}, expected_status=200).require_json()
    assert hst.get("hostname") == host_only

    blob = env.xrpc_post(
        "com.atproto.repo.uploadBlob", raw_body=MINIMAL_PNG_1X1, content_type="image/png", auth=acct, expected_status=200
    ).require_json()["blob"]
    tok = f"fedcrawl_{secrets.token_hex(4)}"
    with env.ws_connect("/subscribe?wantedCollections=app.bsky.feed.*", timeout=5.0) as ws:
        ws.send_text(
            json.dumps(
                {
                    "type": "options_update",
                    "payload": {"wantedCollections": ["app.bsky.feed.post"], "wantedDids": [acct.did]},
                }
            )
        )
        post = _create_post(
            env,
            acct,
            f"Federated relay indexed {tok}",
            embed={"$type": "app.bsky.embed.images", "images": [{"alt": "relay-img", "image": blob}]},
        )
        evt = json.loads(ws.recv_frame(timeout=4.0).payload.decode("utf-8"))
        assert evt.get("kind") == "commit" and evt.get("did") == acct.did
        assert (evt.get("commit") or {}).get("collection") == "app.bsky.feed.post"

    relay_res = env.run_cargo_test("atproto_relay", topic_keywords=("verify", "commit", "mst", "invert"), min_passed=1)
    assert relay_res.total_passed >= 1 and not relay_res.failed_tests

    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()["posts"]
    hit = next((p for p in sp if p.get("uri") == post["uri"]), None)
    assert hit is not None
    thumb_url = ((hit.get("embed") or {}).get("images") or [{}])[0].get("thumb", "")
    assert isinstance(thumb_url, str) and thumb_url
    thumb = env.http_request("GET", thumb_url)
    assert thumb.status == 200 and (thumb.header("content-type", "") or "").lower().startswith("image/")


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-03",
    tier=4,
    features=("BSKY-F05", "BSKY-F07", "BSKY-F12", "BSKY-F13", "BSKY-F24"),
    modes=("local", "live"),
    description="Workflow 03: Viral thread with 3-level replies, rkey-bound threadgate + hiddenReplies, postgate detach, block & PostThread UI",
)
def test_t4_wf_03_viral_thread_gates_quote_detach_and_mutual_block(env: BlueskyE2EEnv) -> None:
    author = env.create_pds_account(prefix="wf03a")
    follower = env.create_pds_account(prefix="wf03f")
    outsider = env.create_pds_account(prefix="wf03o")
    troll = env.create_pds_account(prefix="wf03t")

    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": follower.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": author.did, "createdAt": _iso_now()}},
        auth=follower,
        expected_status=200,
    )
    root = _create_post(env, author, "Viral announcement #bluesky")
    rkey = root["uri"].rsplit("/", 1)[-1]
    l1 = _create_post(
        env, follower, "Level 1 follower reply", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    l2 = _create_post(
        env, author, "Level 2 author reply", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": l1["uri"], "cid": l1["cid"]}}
    )
    hidden_r = _create_post(
        env, outsider, "Off-topic hidden reply", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    troll_r = _create_post(
        env, troll, "Troll reply", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    quote = _create_post(
        env, outsider, "Hostile quote", embed={"$type": "app.bsky.embed.record", "record": {"uri": root["uri"], "cid": root["cid"]}}
    )

    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": author.did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": rkey,
            "record": {
                "$type": "app.bsky.feed.threadgate",
                "post": root["uri"],
                "allow": [{"$type": "app.bsky.feed.threadgate#followerRule"}],
                "hiddenReplies": [hidden_r["uri"]],
                "createdAt": _iso_now(),
            },
        },
        auth=author,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": author.did,
            "collection": "app.bsky.feed.postgate",
            "rkey": rkey,
            "record": {
                "$type": "app.bsky.feed.postgate",
                "post": root["uri"],
                "embeddingRules": [{"$type": "app.bsky.feed.postgate#disableRule"}],
                "detachedEmbeddingUris": [quote["uri"]],
                "createdAt": _iso_now(),
            },
        },
        auth=author,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": author.did, "collection": "app.bsky.graph.block", "record": {"$type": "app.bsky.graph.block", "subject": troll.did, "createdAt": _iso_now()}},
        auth=author,
        expected_status=200,
    )

    th_f = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": l2["uri"], "parentHeight": 10}, auth=follower, expected_status=200).require_json()["thread"]
    assert ((th_f.get("parent") or {}).get("parent") or {}).get("post", {}).get("uri") == root["uri"]
    th_o = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": root["uri"], "depth": 4}, auth=outsider, expected_status=200).require_json()["thread"]
    assert ((th_o.get("post") or {}).get("viewer") or {}).get("replyDisabled") is True
    assert hidden_r["uri"] not in [(r.get("post") or {}).get("uri") for r in (th_o.get("replies") or [])]
    qv = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [quote["uri"]]}, auth=outsider, expected_status=200).require_json()["posts"][0]
    assert ((qv.get("embed") or {}).get("record") or {}).get("$type") == "app.bsky.embed.record#viewDetached"
    tb = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": troll_r["uri"]}, auth=author, expected_status=200).require_json()["thread"]
    assert tb.get("$type") == "app.bsky.feed.defs#blockedPost"

    pt_ui = env.probe_ui_section("post_thread")
    pt_nobody = env.probe_ui_scenario("f24_threadgate_nobody", "post_thread")
    assert pt_ui["who_can_reply_badge_visible"] is True and pt_ui["show_other_replies_reveals_hidden"] is True
    assert pt_nobody["quotes_hidden_when_embedding_disabled"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-04",
    tier=4,
    features=("BSKY-F01", "BSKY-F03", "BSKY-F16", "BSKY-F17", "BSKY-F18", "BSKY-F25"),
    modes=("local", "live"),
    description="Workflow 04: Managed AI Bots auto-provision DID/K-256/bot label, wake on @mention, halt at 5-hop BotLoopGuard & reset on human turn",
)
def test_t4_wf_04_first_class_ai_bot_summon_and_anti_loop_debate(env: BlueskyE2EEnv) -> None:
    human, bot_a = env.create_human_and_bot(prefix="wf04a", autonomy="mention_only", capabilities=["chat", "reply"])
    bot_b = env.create_bot_actor(human, prefix="wf04b", autonomy="mention_only", capabilities=["chat", "reply"])
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    bot_a_did = bot_a.did or _resolve_actor_did(env, bot_a.actor_id, human.token)
    bot_b_did = bot_b.did or _resolve_actor_did(env, bot_b.actor_id, human.token)
    assert DID_RE.fullmatch(bot_a_did) and DID_RE.fullmatch(bot_b_did) and bot_a_did != bot_b_did

    for b_did in (bot_a_did, bot_b_did):
        desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": b_did}, expected_status=200).require_json()
        mk = _extract_atproto_multikey(desc.get("didDoc") or {})
        car = env.verify_car_v1(env.xrpc_get("com.atproto.sync.getRepo", params={"did": b_did}, expected_status=200).body)
        verify_commit_v3(decode_drisl(car.blocks[car.roots[0].to_str()], strict=True), expected_did=b_did, multikey=mk)
        decl = env.xrpc_get(
            "com.atproto.repo.getRecord",
            params={"repo": b_did, "collection": "app.fabushi.bot.declaration", "rkey": "self"},
            expected_status=200,
        ).require_json()["value"]
        assert decl.get("ownerDid") == human_did and decl.get("maxLoopHops") == 5 and decl.get("cooldownMs") == 30000

    # Summon @bot_a via native ATProto mention facet
    summoner = env.create_pds_account(prefix="wf04s")
    txt = f"Summoning @{bot_a.handle} for Bluesky analysis"
    summon = _create_post(
        env,
        summoner,
        txt,
        facets=[{"index": facet_byte_slice(txt, f"@{bot_a.handle}"), "features": [{"$type": "app.bsky.richtext.facet#mention", "did": bot_a_did}]}],
    )
    bot_reply = None
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": summon["uri"], "depth": 3}, expected_status=200).require_json()["thread"]
        for rep in th.get("replies") or []:
            pv = rep.get("post") or {}
            if (pv.get("author") or {}).get("did") == bot_a_did:
                bot_reply = pv
                break
        if bot_reply is not None:
            break
        time.sleep(0.3)
    assert bot_reply is not None and ((bot_reply.get("record") or {}).get("reply") or {}).get("root", {}).get("uri") == summon["uri"]

    # 5-hop BotLoopGuard halt on hop 6 + human reset
    root_post = env.rest_request("POST", "/api/v1/community/posts", payload={"body": "Bot debate arena"}, bearer=human.token).require_json()
    post_id = (root_post.get("post") or root_post)["post_id"]
    for hop in range(5):
        tok = bot_a.bot_token if hop % 2 == 0 else bot_b.bot_token
        r = env.bot_api_call(tok, "community.createComment", {"post_id": post_id, "text": f"Debate hop {hop + 1} {secrets.token_hex(2)}"})
        assert r.status == 200 and r.require_json().get("ok") is True
    r6 = env.bot_api_call(bot_b.bot_token, "community.createComment", {"post_id": post_id, "text": "Sixth hop must be halted"})
    assert r6.status == 400 and r6.require_json().get("ok") is False
    env.rest_request("POST", f"/api/v1/community/posts/{post_id}/comments", payload={"body": "Human resets loop"}, bearer=human.token)
    r_reset = env.bot_api_call(bot_a.bot_token, "community.createComment", {"post_id": post_id, "text": "Fresh turn after human reset"})
    assert r_reset.status == 200 and r_reset.require_json().get("ok") is True

    comp = env.probe_ui_section("composer")
    assert comp["bot_tools"]["summon_bot"] is True and comp["bot_tools"]["act_as_bot"] is True
    assert env.probe_ui_scenario("f25_non_owner_bot_403", "composer")["bot_tools"]["non_owner_403_blocked"] is True


# ============================================================================
# WF-05 .. WF-08: Creator Cross-Post, Zero-Split-Brain, Custom Feed & Ozone Appeal
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-05",
    tier=4,
    features=("BSKY-F14", "BSKY-F15", "BSKY-F17", "BSKY-F18", "BSKY-F28"),
    modes=("local", "live"),
    description="Workflow 05: Creator Studio creation -> Ozone signed approval -> Bluesky rich-card cross-post -> Bot Showcase & SavedFeeds pin",
)
def test_t4_wf_05_creator_studio_bot_ozone_approval_and_bot_showcase_feed(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="wf05")
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    tag = f"wf05book{secrets.token_hex(4)}"

    created = env.rest_request(
        "POST",
        "/api/v1/creations",
        payload={
            "kind": "book",
            "title": f"ATProto Rust Architecture {tag}",
            "summary": f"Deep guide to decentralized social protocols {tag}",
            "content_markdown": f"# Chapter 1\nDecentralized Rust stack {tag}",
            "tags": [tag],
        },
        bearer=human.token,
    )
    assert created.status in (200, 201)
    cid = (created.require_json().get("creation") or created.require_json())["creation_id"]
    env.rest_request("POST", f"/api/v1/creations/{cid}/submit-review", payload={}, bearer=human.token)
    env.http_request(
        "POST",
        f"/api/v1/creations/{cid}/review",
        payload={"decision": "approve", "note": "WF05 approved"},
        token=mod_tok or human.token,
        basic_auth=mod_basic if not mod_tok else None,
    )

    items = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": human_did, "collection": "app.fabushi.creation.item"}, expected_status=200
    ).require_json()["records"]
    assert len(items) >= 1
    item_uri = items[0]["uri"]
    labels = env.xrpc_get("com.atproto.label.queryLabels", params={"uriPatterns": [item_uri]}, expected_status=200).require_json()["labels"]
    approved_lbs = [lb for lb in labels if lb.get("val") == "creation-approved" and lb.get("src") == ozone_did]
    assert len(approved_lbs) >= 1 and env.verify_signed_label(approved_lbs[-1], label_mk) is True

    # Bot cross-posts approved creation card and surfaces in Bot Showcase
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "wf05-bot", "privileged": False},
        token=human.token,
        headers={"X-Community-Actor-Id": bot.actor_id},
        expected_status=200,
    ).require_json()["password"]
    b_jwt = env.xrpc_post("com.atproto.server.createSession", {"identifier": bot_did, "password": ap}, expected_status=200).require_json()["accessJwt"]
    xpost = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": bot_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": f"Published creation #{tag}",
                "tags": [tag],
                "embed": {
                    "$type": "app.bsky.embed.external",
                    "external": {"uri": f"https://connect.ombhrum.com/creations/{cid}", "title": f"ATProto Rust Architecture {tag}", "description": "Approved Book"},
                },
                "createdAt": _iso_now(),
            },
        },
        token=b_jwt,
        expected_status=200,
    ).require_json()

    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    bot_showcase_uri = next(f["uri"] for f in desc["feeds"] if "bot-showcase" in f["uri"])
    bs_feed = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": bot_showcase_uri, "limit": 20}, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == xpost["uri"] for it in bs_feed)

    viewer = env.create_pds_account(prefix="wf05v")
    env.xrpc_post(
        "app.bsky.actor.putPreferences",
        {
            "preferences": [
                {
                    "$type": "app.bsky.actor.defs#savedFeedsPrefV2",
                    "items": [
                        {"id": "following", "type": "timeline", "value": "following", "pinned": True},
                        {"id": "bot-showcase", "type": "feed", "value": bot_showcase_uri, "pinned": True},
                    ],
                }
            ]
        },
        auth=viewer,
        expected_status=200,
    )
    prefs = env.xrpc_get("app.bsky.actor.getPreferences", auth=viewer, expected_status=200).require_json()["preferences"]
    sf = next(p for p in prefs if p.get("$type") == "app.bsky.actor.defs#savedFeedsPrefV2")
    assert any(it.get("value") == bot_showcase_uri and it.get("pinned") is True for it in (sf.get("items") or []))

    flpb = env.probe_ui_section("feeds_lists_packs_bookmarks")
    assert flpb["feeds_dir_has_ai_bot_feeds"] is True and flpb["saved_feeds_reorder_dirty_save"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-06",
    tier=4,
    features=("BSKY-F11", "BSKY-F12", "BSKY-F16", "BSKY-F17", "BSKY-F19"),
    modes=("local", "live"),
    description="Workflow 06: Zero-split-brain continuity across Bot API, XRPC, legacy REST, Tantivy search, Hermes tools & WS CommunityEvent",
)
def test_t4_wf_06_zero_split_brain_xrpc_legacy_bot_api_and_hermes(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="wf06")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    tok = f"ssotwf06_{secrets.token_hex(4)}"

    with env.ws_connect(f"/api/v1/ws?token={urllib.parse.quote(human.token)}", timeout=5.0) as leg_ws:
        cp = env.bot_api_call(bot.bot_token, "community.createPost", {"text": f"Unified origin {tok}"})
        assert cp.status == 200 and cp.require_json().get("ok") is True
        post_id = cp.require_json()["result"]["post_id"]
        saw_ws = False
        deadline = time.monotonic() + 4.0
        while time.monotonic() < deadline:
            try:
                fr = leg_ws.recv_frame(timeout=0.8)
            except WsTimeoutError:
                break
            if fr.opcode == 0x1:
                txt = fr.payload.decode("utf-8", errors="ignore")
                if "CommunityEvent" in txt or tok in txt:
                    saw_ws = True
                    break
        assert saw_ws is True

    qp = env.bot_api_call(bot.bot_token, "community.quotePost", {"quoted_post_id": post_id, "text": f"Unified quote {tok}"})
    assert qp.status == 200 and qp.require_json().get("ok") is True

    pds_recs = env.xrpc_get(
        "com.atproto.repo.listRecords", params={"repo": bot_did, "collection": "app.bsky.feed.post"}, expected_status=200
    ).require_json()["records"]
    origin_rec = next((r for r in pds_recs if f"Unified origin {tok}" in (r.get("value") or {}).get("text", "")), None)
    assert origin_rec is not None and AT_URI_RE.fullmatch(origin_rec["uri"])

    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": origin_rec["uri"], "depth": 2}, expected_status=200).require_json()["thread"]
    assert (th.get("post") or {}).get("uri") == origin_rec["uri"]
    quotes = env.xrpc_get("app.bsky.feed.getQuotes", params={"uri": origin_rec["uri"]}, expected_status=200).require_json()["posts"]
    assert any(f"Unified quote {tok}" in ((q.get("record") or {}).get("text", "")) for q in quotes)
    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()["posts"]
    assert len(sp) >= 2
    leg_feed = env.rest_request("GET", "/api/v1/community/feed", bearer=human.token)
    assert leg_feed.status == 200 and tok in leg_feed.text()
    if env.mode != "live":
        hermes_res = env.run_cargo_test(
            "gpui_telegram_server",
            topic_keywords=("hermes", "atproto", "platform_im", "community_tools"),
            min_passed=1,
        )
        assert hermes_res.total_passed >= 1 and not hermes_res.failed_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-07",
    tier=4,
    features=("BSKY-F06", "BSKY-F12", "BSKY-F14", "BSKY-F22", "BSKY-F28"),
    modes=("local", "live"),
    description="Workflow 07: Custom algorithmic feed authoring -> service-JWT personalization -> sendInteractions -> Home TabBar",
)
def test_t4_wf_07_custom_algorithmic_feed_service_jwt_and_interactions(env: BlueskyE2EEnv) -> None:
    curator = env.create_pds_account(prefix="wf07c")
    friend = env.create_pds_account(prefix="wf07f")
    srv_did = env.get_server_did_doc()["id"]
    tag = f"algowf07{secrets.token_hex(3)}"

    fg = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": curator.did,
            "collection": "app.bsky.feed.generator",
            "rkey": f"algo-{tag}",
            "record": {"$type": "app.bsky.feed.generator", "did": srv_did, "displayName": f"Algo #{tag}", "createdAt": _iso_now()},
        },
        auth=curator,
        expected_status=200,
    ).require_json()
    post = _create_post(env, friend, f"Algorithmic signal post #{tag}", tags=[tag])
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": curator.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": friend.did, "createdAt": _iso_now()}},
        auth=curator,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": friend.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=friend,
        expected_status=200,
    )

    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    pwf_uri = next(f["uri"] for f in desc["feeds"] if "popular-with-friends" in f["uri"])
    aud = f"{desc['did']}#bsky_fg"
    svc_jwt = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": aud, "lxm": "app.bsky.feed.getFeedSkeleton", "exp": int(time.time()) + 300},
        auth=curator,
        expected_status=200,
    ).require_json()["token"]
    env.verify_jwt(svc_jwt, expected_alg=("ES256K", "ES256"), expected_iss=curator.did, expected_aud=aud, expected_lxm="app.bsky.feed.getFeedSkeleton")

    skel_pwf = env.xrpc_get("app.bsky.feed.getFeedSkeleton", params={"feed": pwf_uri, "limit": 10}, token=svc_jwt, expected_status=200).require_json()
    assert post["uri"] in [it["post"] for it in (skel_pwf.get("feed") or [])]
    hyd_custom = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": fg["uri"], "limit": 10}, auth=curator, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == post["uri"] for it in hyd_custom)

    env.xrpc_post(
        "app.bsky.actor.putPreferences",
        {
            "preferences": [
                {
                    "$type": "app.bsky.actor.defs#savedFeedsPrefV2",
                    "items": [
                        {"id": "following", "type": "timeline", "value": "following", "pinned": True},
                        {"id": "pwf", "type": "feed", "value": pwf_uri, "pinned": True},
                        {"id": "custom", "type": "feed", "value": fg["uri"], "pinned": True},
                    ],
                }
            ]
        },
        auth=curator,
        expected_status=200,
    )
    inter = env.xrpc_post(
        "app.bsky.feed.sendInteractions",
        {
            "interactions": [
                {"item": post["uri"], "event": "app.bsky.feed.defs#interactionLike", "feedContext": "wf07"},
                {"item": post["uri"], "event": "app.bsky.feed.defs#requestLess", "feedContext": "wf07"},
            ]
        },
        auth=curator,
        expected_status=200,
    )
    assert inter.status == 200

    home = env.probe_ui_section("home_feeds")
    flpb = env.probe_ui_section("feeds_lists_packs_bookmarks")
    assert home["tab_bar_width_px"] == 600 and home["load_latest_btn_px"] == 42
    assert flpb["custom_feed_reg_form_validates"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-08",
    tier=4,
    features=("BSKY-F03", "BSKY-F13", "BSKY-F15", "BSKY-F18", "BSKY-F23", "BSKY-F29"),
    modes=("local", "live"),
    description="Workflow 08: Full Ozone moderation & appeal lifecycle (report -> !warn -> !takedown/;redact -> reverseTakedown + neg:true)",
)
def test_t4_wf_08_full_ozone_moderation_and_appeal_restoration_lifecycle(env: BlueskyE2EEnv) -> None:
    author = env.create_pds_account(prefix="wf08a")
    reporter = env.create_pds_account(prefix="wf08r")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()

    post = _create_post(env, author, "Disputed post for moderation and appeal lifecycle")
    rep = env.xrpc_post(
        "com.atproto.moderation.createReport",
        {
            "reasonType": "com.atproto.moderation.defs#reasonViolation",
            "reason": "WF08 policy review",
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
        },
        auth=reporter,
        expected_status=200,
    ).require_json()
    assert rep.get("id") is not None

    # Step 1: Warn then takedown
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["!warn"], "negateLabelVals": []},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    warn_post = env.xrpc_get(
        "app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, headers={"atproto-accept-labelers": ozone_did}, expected_status=200
    ).require_json()["posts"][0]
    assert any(lb.get("val") == "!warn" and env.verify_signed_label(lb, label_mk) for lb in (warn_post.get("labels") or []))

    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventTakedown", "comment": "WF08 takedown"},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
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
    redacted = env.xrpc_get(
        "app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, headers={"atproto-accept-labelers": f"{ozone_did};redact"}, expected_status=200
    ).require_json()["posts"]
    assert all(p.get("uri") != post["uri"] for p in redacted)

    # Step 2: Appeal approved -> reverse takedown & negate labels -> post restored
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventReverseTakedown", "comment": "WF08 appeal upheld"},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": [], "negateLabelVals": ["!warn", "!takedown"]},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    restored = env.xrpc_get(
        "app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, headers={"atproto-accept-labelers": f"{ozone_did};redact"}, expected_status=200
    ).require_json()["posts"]
    assert any(p.get("uri") == post["uri"] for p in restored)
    lbs_all = env.xrpc_get("com.atproto.label.queryLabels", params={"uriPatterns": [post["uri"]]}, expected_status=200).require_json()["labels"]
    assert any(lb.get("val") == "!takedown" and lb.get("neg") is True and env.verify_signed_label(lb, label_mk) for lb in lbs_all)
    audit_evs = env.xrpc_get(
        "tools.ozone.moderation.queryEvents", params={"subject": post["uri"]}, token=mod_tok, basic_auth=mod_basic, expected_status=200
    ).require_json()["events"]
    assert len(audit_evs) >= 4

    no_ov = env.probe_ui_scenario("f23_no_override_label", "post_card")
    mod_ui = env.probe_ui_section("moderation_ozone")
    assert no_ov["content_hider"]["no_override_hides_show_and_opens_details"] is True
    assert mod_ui["ozone_ai_bot_audit_visible"] is True
    assert {"Open", "Escalated", "Queued", "Assigned", "Closed"}.issubset(set(mod_ui["ozone_queue_tabs"]))


# ============================================================================
# WF-09 .. WF-12: Desktop Core, Offline Resilience, Profiles/DM & Discovery
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-09",
    tier=4,
    features=("BSKY-F20", "BSKY-F21", "BSKY-F22", "BSKY-F23", "BSKY-F25"),
    modes=("local",),
    description="Workflow 09: Desktop Bluesky 3-col core journey (Light/Dim/Dark ALF, Act-As-Bot, 2-post faceted thread, 10 embeds, zero hangs)",
)
def test_t4_wf_09_desktop_bluesky_three_col_core_and_bot_compose_journey(env: BlueskyE2EEnv) -> None:
    c1 = env.run_cargo_test("gpui_telegram_client", "bluesky_atproto_client_e2e", "bsky_f20_xrpc_session_refresh_and_app_password", min_passed=1)
    c2 = env.run_cargo_test("gpui_telegram_client", "bluesky_atproto_client_e2e", "bsky_f20_pds_repo_crud_blob_and_raw_overlay", min_passed=1)
    d1 = env.run_cargo_test("gpui_telegram_desktop", "bluesky_desktop_ui_e2e", "bsky_f21_alf_themes_breakpoints_and_inset_card_shell", min_passed=1)
    d2 = env.run_cargo_test("gpui_telegram_desktop", "bluesky_desktop_ui_e2e", "bsky_f23_post_feed_item_10_embeds_shields_and_controls", min_passed=1)
    d3 = env.run_cargo_test("gpui_telegram_desktop", "bluesky_desktop_ui_e2e", "bsky_f25_composer_graphemes_facets_gates_and_bot_tools", min_passed=1)
    assert all(r.total_passed >= 1 and not r.failed_tests for r in (c1, c2, d1, d2, d3))

    full = env.probe_ui_full()
    assert full["replay_deterministic"] is True and full["panics"] == 0
    shell = env.probe_ui_section("theme_shell")
    home = env.probe_ui_section("home_feeds")
    card = env.probe_ui_section("post_card")
    comp = env.probe_ui_section("composer")

    assert shell["light"]["bg"].upper() == "#FFFFFF" and shell["dim"]["bg"].upper() == "#151D28" and shell["dark"]["bg"].upper() == "#000000"
    assert shell["light"]["primary"].upper() == "#006AFF" and shell["dim"]["primary"].upper() == "#0F73FF"
    assert shell["host_shell"]["page_rail_width_px"] == 52 and shell["host_shell"]["legacy_blue_pill_count"] == 0
    assert shell["left_nav"]["has_human_bot_switcher"] is True and shell["left_nav"]["compose_cta_text"] == "New post"
    assert home["butterfly_size_px"] == 28 and home["tab_bar_width_px"] == 600
    assert len(set(card["supported_embed_types"])) >= 10 and card["has_verified_and_bot_badge"] is True
    assert card["controls"]["post_menu_item_count"] >= 14 and card["cjk_emoji_facet_utf8_bytes_ok"] is True
    assert comp["max_graphemes"] == 300 and comp["max_gallery_images"] == 4
    assert "sexual" in comp["self_label_values"] and comp["bot_tools"]["act_as_bot"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-10",
    tier=4,
    features=("BSKY-F06", "BSKY-F07", "BSKY-F20", "BSKY-F22", "BSKY-F30"),
    modes=("local",),
    description="Workflow 10: Client SDK offline SQLite resilience, strict 401/404 non-fallback, Alice->Bob DB wipe & DEFAULT_SERVER_URL compat",
)
def test_t4_wf_10_offline_resilience_account_switch_and_online_resync(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="wf10")
    post = _create_post(env, acct, "online baseline before offline fallback")
    assert AT_URI_RE.fullmatch(post["uri"])

    r_off = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_offline_sqlite_fallback_and_connect_base_url",
        min_passed=1,
    )
    r_404 = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_auth_401_domain_404_never_fallback",
        min_passed=1,
    )
    r_iso = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_account_switch_isolation_and_bot_403",
        min_passed=1,
    )
    r_url = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_default_server_url_compat_and_offline_loop_guard",
        min_passed=1,
    )
    r_leg = env.run_cargo_test(
        "gpui_telegram_client",
        "community_client_tests",
        "",
        min_passed=15,
    )
    assert all(r.total_passed >= 1 and not r.failed_tests for r in (r_off, r_404, r_iso, r_url))
    assert r_leg.total_passed >= 15 and not r_leg.failed_tests

    home = env.probe_ui_section("home_feeds")
    compat = env.probe_ui_section("settings_bot_studio_compat")
    assert home["error_retry_visible"] is True and home["soft_reset_triggered"] is True
    assert compat["logout_tears_down_workspace"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-11",
    tier=4,
    features=("BSKY-F12", "BSKY-F15", "BSKY-F17", "BSKY-F23", "BSKY-F26", "BSKY-F30"),
    modes=("local", "live"),
    description="Workflow 11: Standard, Labeler (20-cap), and AI Bot ProfileScreens + Chat with Bot DM & Share via chat bridges",
)
def test_t4_wf_11_standard_labeler_ai_bot_profiles_and_telegram_dm_bridges(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="wf11", capabilities=["chat", "book_creation"])
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    acct = env.create_pds_account(prefix="wf11h")
    ozone_did, _ = env.get_service_did_and_multikey("#atproto_label")

    # Standard profile edit via PDS putRecord -> hydrated getProfile
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {"$type": "app.bsky.actor.profile", "displayName": "Alice Bluesky", "description": "Rust & ATProto engineer"},
        },
        auth=acct,
        expected_status=200,
    )
    h_prof = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": acct.did}, expected_status=200).require_json()
    assert h_prof.get("displayName") == "Alice Bluesky"

    # Labeler service profile & policies
    lbl_svcs = env.xrpc_get(
        "app.bsky.labeler.getServices", params={"dids": [ozone_did], "detailed": "true"}, expected_status=200
    ).require_json()["views"]
    assert len(lbl_svcs) >= 1 and (lbl_svcs[0].get("creator") or {}).get("did") == ozone_did

    # AI Bot profile with 'bot' label and app.fabushi.bot.declaration
    b_prof = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": bot_did}, expected_status=200).require_json()
    assert "bot" in {lb.get("val") for lb in (b_prof.get("labels") or [])}
    b_decl = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": bot_did, "collection": "app.fabushi.bot.declaration", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    assert b_decl.get("actorKind") == "bot"

    prof_ui = env.probe_ui_section("profile")
    card_ui = env.probe_ui_section("post_card")
    compat = env.probe_ui_section("settings_bot_studio_compat")
    assert prof_ui["banner_height_px"] == 150 and prof_ui["avatar_px"] == 90 and prof_ui["avatar_top_px"] == 104
    assert prof_ui["labeler_sub_cap"] == 20 and prof_ui["labeler_21st_shows_cant_subscribe"] is True
    assert "Bot Capabilities & Creations" in prof_ui["bot_tabs"] and prof_ui["chat_with_bot_emits_open_dm"] is True
    assert prof_ui["invalid_handle_badge"] == "⚠Invalid Handle" and prof_ui["blocked_profile_hides_bio_and_tabs"] is True
    assert card_ui["controls"]["share_to_chat_emitted"] is True
    assert compat["shell_bridge_methods_verified_count"] == 27


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-12",
    tier=4,
    features=("BSKY-F11", "BSKY-F12", "BSKY-F22", "BSKY-F27"),
    modes=("local", "live"),
    description="Workflow 12: Discovery power user (Trends, 6-tab Search + post-only collapse vs lang:, grouped Notifs & badge sync)",
)
def test_t4_wf_12_discovery_trends_advanced_search_and_notifications_sync(env: BlueskyE2EEnv) -> None:
    alice = env.create_pds_account(prefix="wf12a")
    bob = env.create_pds_account(prefix="wf12b")
    human, bot = env.create_human_and_bot(prefix="wf12bt")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    tok = f"powersearch_{secrets.token_hex(4)}"

    post = _create_post(env, alice, f"Trending Rust ATProto launch {tok} #blueskyrust", tags=["blueskyrust"])
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": bob.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": alice.did, "createdAt": _iso_now()}},
        auth=bob,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": bob.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=bob,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": bob.did, "collection": "app.bsky.feed.repost", "record": {"$type": "app.bsky.feed.repost", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=bob,
        expected_status=200,
    )
    _create_post(
        env, bob, "Great launch!", reply={"root": {"uri": post["uri"], "cid": post["cid"]}, "parent": {"uri": post["uri"], "cid": post["cid"]}}
    )

    trends = env.xrpc_get("app.bsky.unspecced.getTrends", expected_status=200).require_json()
    assert isinstance(trends.get("trends"), list)
    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()["posts"]
    assert any(p.get("uri") == post["uri"] for p in sp)
    sa = env.xrpc_get("app.bsky.actor.searchActors", params={"q": bot.handle.split(".")[0]}, expected_status=200).require_json()["actors"]
    assert any(a.get("did") == bot_did for a in sa)

    before_cnt = int(env.xrpc_get("app.bsky.notification.getUnreadCount", auth=alice, expected_status=200).require_json()["count"])
    assert before_cnt >= 3
    grouped = env.xrpc_get("app.bsky.notification.getGroupedNotifications", auth=alice, expected_status=200).require_json()
    assert len(grouped.get("notifications") or []) >= 1
    env.xrpc_post("app.bsky.notification.updateSeen", {"seenAt": _iso_now()}, auth=alice, expected_status=200)
    after_cnt = int(env.xrpc_get("app.bsky.notification.getUnreadCount", auth=alice, expected_status=200).require_json()["count"])
    assert after_cnt == 0

    sn = env.probe_ui_section("search_notifications")
    assert set(sn["explore_sections"]) >= {"trends", "videos", "suggested_accounts", "starter_packs", "featured_ai_bots"}
    assert sn["search_tabs"] == ["Top", "Latest", "People", "AI Bots", "Feeds", "Starter Packs"]
    assert sn["post_only_filter_tabs"] == ["Top", "Latest"] and sn["lang_filter_preserves_all_tabs"] is True
    assert sn["grouped_likes_reposts_follows"] is True and sn["refresh_pill_triggers_reload"] is True
    assert sn["mark_all_seen_clears_page_rail_badge"] == 0


# ============================================================================
# WF-13 .. WF-16: Curation, Data Sovereignty, Viewport/IME/Ledger & Live Cutover
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-13",
    tier=4,
    features=("BSKY-F07", "BSKY-F12", "BSKY-F13", "BSKY-F28"),
    modes=("local", "live"),
    description="Workflow 13: Community curation (Curated & Mod Lists/listblock, Starter Pack 'Follow All', and deleted Bookmark recovery)",
)
def test_t4_wf_13_community_curation_lists_starter_pack_and_bookmark_recovery(env: BlueskyE2EEnv) -> None:
    curator = env.create_pds_account(prefix="wf13c")
    member = env.create_pds_account(prefix="wf13m")
    troll = env.create_pds_account(prefix="wf13t")
    viewer = env.create_pds_account(prefix="wf13v")

    m_post = _create_post(env, member, "Curated Rust community post")
    t_post = _create_post(env, troll, "Troll post hidden by modlist")
    t_quote = _create_post(
        env, viewer, "Quoting troll before listblock", embed={"$type": "app.bsky.embed.record", "record": {"uri": t_post["uri"], "cid": t_post["cid"]}}
    )

    # Curated list + member + Starter Pack
    cur_list = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": curator.did,
            "collection": "app.bsky.graph.list",
            "record": {"$type": "app.bsky.graph.list", "purpose": "app.bsky.graph.defs#curatelist", "name": "Rust Builders", "createdAt": _iso_now()},
        },
        auth=curator,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": curator.did, "collection": "app.bsky.graph.listitem", "record": {"$type": "app.bsky.graph.listitem", "subject": member.did, "list": cur_list["uri"], "createdAt": _iso_now()}},
        auth=curator,
        expected_status=200,
    )
    sp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": curator.did,
            "collection": "app.bsky.graph.starterpack",
            "record": {"$type": "app.bsky.graph.starterpack", "name": "Bluesky Rust Pack", "list": cur_list["uri"], "createdAt": _iso_now()},
        },
        auth=curator,
        expected_status=200,
    ).require_json()

    # Mod list + listblock bulk-blocking troll for viewer
    mod_list = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": curator.did,
            "collection": "app.bsky.graph.list",
            "record": {"$type": "app.bsky.graph.list", "purpose": "app.bsky.graph.defs#modlist", "name": "Spam Trolls", "createdAt": _iso_now()},
        },
        auth=curator,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": curator.did, "collection": "app.bsky.graph.listitem", "record": {"$type": "app.bsky.graph.listitem", "subject": troll.did, "list": mod_list["uri"], "createdAt": _iso_now()}},
        auth=curator,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": viewer.did, "collection": "app.bsky.graph.listblock", "record": {"$type": "app.bsky.graph.listblock", "subject": mod_list["uri"], "createdAt": _iso_now()}},
        auth=viewer,
        expected_status=200,
    )

    lfeed = env.xrpc_get("app.bsky.feed.getListFeed", params={"list": cur_list["uri"]}, auth=viewer, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == m_post["uri"] for it in lfeed)
    assert all((it.get("post") or {}).get("uri") != t_post["uri"] for it in lfeed)

    qv = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [t_quote["uri"]]}, auth=viewer, expected_status=200).require_json()["posts"][0]
    assert ((qv.get("embed") or {}).get("record") or {}).get("$type") == "app.bsky.embed.record#viewBlocked"

    # Starter Pack "Follow All" atomic applyWrites
    sp_view = env.xrpc_get("app.bsky.graph.getStarterPack", params={"starterPack": sp["uri"]}, expected_status=200).require_json()["starterPack"]
    assert sp_view.get("uri") == sp["uri"]
    env.xrpc_post(
        "com.atproto.repo.applyWrites",
        {
            "repo": viewer.did,
            "writes": [
                {"$type": "com.atproto.repo.applyWrites#create", "collection": "app.bsky.graph.follow", "value": {"$type": "app.bsky.graph.follow", "subject": curator.did, "createdAt": _iso_now()}},
                {"$type": "com.atproto.repo.applyWrites#create", "collection": "app.bsky.graph.follow", "value": {"$type": "app.bsky.graph.follow", "subject": member.did, "createdAt": _iso_now()}},
            ],
        },
        auth=viewer,
        expected_status=200,
    )
    follows = env.xrpc_get("app.bsky.graph.getFollows", params={"actor": viewer.did}, expected_status=200).require_json()["follows"]
    assert {curator.did, member.did}.issubset({f.get("did") for f in follows})

    # Bookmark -> author deletes post -> graceful #notFoundPost -> deleteBookmark
    env.xrpc_post("app.bsky.bookmark.createBookmark", {"uri": m_post["uri"], "cid": m_post["cid"]}, auth=viewer, expected_status=200)
    env.xrpc_post("com.atproto.repo.deleteRecord", {"repo": member.did, "collection": "app.bsky.feed.post", "rkey": m_post["uri"].rsplit("/", 1)[-1]}, auth=member, expected_status=200)
    bms = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=viewer, expected_status=200).require_json()["bookmarks"]
    assert any((bm.get("item") or {}).get("$type") == "app.bsky.feed.defs#notFoundPost" or (bm.get("subject") or {}).get("uri") == m_post["uri"] for bm in bms)
    env.xrpc_post("app.bsky.bookmark.deleteBookmark", {"uri": m_post["uri"]}, auth=viewer, expected_status=200)

    flpb = env.probe_ui_section("feeds_lists_packs_bookmarks")
    assert flpb["starter_pack_wizard_steps"] == 3 and flpb["bookmark_not_found_graceful_remove"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-14",
    tier=4,
    features=("BSKY-F01", "BSKY-F02", "BSKY-F04", "BSKY-F06", "BSKY-F07", "BSKY-F30"),
    modes=("local", "live"),
    description="Workflow 14: Data sovereignty & security (scoped App Password, Automation 'bot' label, handle migration & offline CARv1 verify)",
)
def test_t4_wf_14_data_sovereignty_app_passwords_handle_migration_and_car_export(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="wf14")

    # Mint non-privileged App Password -> verify destructive action blocked -> revoke -> login blocked
    ap_data = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "wf14-scoped", "privileged": False},
        auth=acct,
        expected_status=200,
    ).require_json()
    ap_pw = ap_data.get("password", "")
    assert APP_PASSWORD_RE.fullmatch(ap_pw)
    ap_sess = env.xrpc_post(
        "com.atproto.server.createSession", {"identifier": acct.handle, "password": ap_pw}, expected_status=200
    ).require_json()
    del_attempt = env.xrpc_post(
        "com.atproto.server.deleteAccount",
        {"did": acct.did, "password": ap_pw, "token": "000000"},
        token=ap_sess["accessJwt"],
    )
    assert del_attempt.status in (401, 403)
    env.xrpc_post("com.atproto.server.revokeAppPassword", {"name": "wf14-scoped"}, auth=acct, expected_status=200)
    revoked_login = env.xrpc_post("com.atproto.server.createSession", {"identifier": acct.handle, "password": ap_pw})
    assert revoked_login.status == 401

    # Toggle {val: 'bot'} Automation Label + migrate handle
    prof_write = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {
                "$type": "app.bsky.actor.profile",
                "displayName": "Sovereign Automated Actor",
                "labels": {"$type": "com.atproto.label.defs#selfLabels", "values": [{"val": "bot"}]},
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    new_handle = env.make_unique_handle(prefix="wf14mig")
    env.xrpc_post("com.atproto.identity.updateHandle", {"handle": new_handle}, auth=acct, expected_status=200)
    res_h = env.xrpc_get("com.atproto.identity.resolveHandle", params={"handle": new_handle}, expected_status=200).require_json()
    assert res_h.get("did") == acct.did
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": acct.did}, expected_status=200).require_json()
    assert f"at://{new_handle}" in ((desc.get("didDoc") or {}).get("alsoKnownAs") or [])

    # Export full CARv1 and independently verify DRISL-CBOR, Commit v3 signature & MST record
    mk = _extract_atproto_multikey(desc.get("didDoc") or acct.did_doc or {})
    car = env.verify_car_v1(
        env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200).body,
        verify_cids=True,
        strict_cbor=True,
    )
    commit = env.verify_drisl_cbor(car.blocks[car.roots[0].to_str()], strict=True)
    verify_commit_v3(commit, expected_did=acct.did, multikey=mk)
    mst_map = walk_car_mst(car, commit["data"])
    assert mst_map.get("app.bsky.actor.profile/self") == CidV1.from_str(prof_write["cid"])

    compat = env.probe_ui_section("settings_bot_studio_compat")
    assert compat["displays_did_handle_pds_relay"] is True and compat["car_export_triggered"] is True
    assert compat["app_password_create_revoke_ok"] is True and compat["automation_label_bot_toggle_ok"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-15",
    tier=4,
    features=("BSKY-F21", "BSKY-F24", "BSKY-F25", "BSKY-F29", "BSKY-F30"),
    modes=("local",),
    description="Workflow 15: Multi-viewport (1440/1200/900/640px), CJK IME, 5-level Escape, OpenBot UI/UX & ledger closure coexistence",
)
def test_t4_wf_15_multi_viewport_cjk_ime_escape_openbot_and_ledger_coexistence(env: BlueskyE2EEnv) -> None:
    shell = env.probe_ui_section("theme_shell")
    vp640 = env.probe_ui_scenario("f21_narrow_640", "theme_shell")
    comp301 = env.probe_ui_scenario("f25_over_300_graphemes", "composer")
    thread_ui = env.probe_ui_section("post_thread")
    mod_ui = env.probe_ui_section("moderation_ozone")
    compat = env.probe_ui_section("settings_bot_studio_compat")

    assert shell["breakpoints"]["vp_1440"]["left"] == 240 and shell["breakpoints"]["vp_1440"]["center"] == 600
    assert shell["breakpoints"]["vp_1200"]["left"] == 80 and shell["breakpoints"]["vp_900"]["right"] == 0
    assert vp640["breakpoints"]["vp_640"]["columns"] == 1 and vp640["breakpoints"]["vp_640"]["horizontal_overflow_px"] == 0
    assert comp301["over_300_pie_hex"].lower() == "#e60000" and comp301["over_300_publish_blocked"] is True
    assert thread_ui["tree_indent_px"] == 16 and mod_ui["under_18_disables_adult_toggle"] is True

    assert compat["shell_bridge_methods_verified_count"] == 27
    assert compat["cmd_shift_c_toggles_community"] is True
    assert compat["cjk_ime_preedit_cleared_on_switch"] is True
    assert compat["escape_cascade_order"] == ["Popover", "Modal", "InputBlur", "RouteBack", "Chats"]
    assert compat["logout_tears_down_workspace"] is True
    assert compat["compute_community_hub_legacy_blue_count"] == 0 and compat["allow_dead_code_count"] == 0

    r_f30 = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f30_atproto_settings_bot_studio_ime_escape_and_shell_bridge",
        min_passed=1,
    )
    r_f18 = env.run_cargo_test("gpui_telegram_desktop", "openbot_uiux_refactor_e2e", "ui_f18_", min_passed=1)
    r_f20 = env.run_cargo_test(
        "gpui_telegram_desktop",
        "openbot_uiux_refactor_e2e",
        "ui_f20_compat_consts_plush_assets_and_ui_probe_validation",
        min_passed=1,
    )
    assert all(r.total_passed >= 1 and not r.failed_tests for r in (r_f30, r_f18, r_f20))

    ledger = env.run_script(
        [sys.executable, "-B", "scripts/verify_ledger_closure.py", "--ci-without-upstream", "--skip-cargo"],
        timeout=240,
    )
    l_out = ledger.stdout + "\n" + ledger.stderr
    assert "Traceback (most recent call last):" not in l_out
    assert all(marker in l_out for marker in _REQUIRED_LEDGER_MARKERS)
    sa1 = env.run_script([sys.executable, "-B", "scripts/run_openbot_e2e_suite.py", "--self-audit"], timeout=60)
    sa2 = env.run_script([sys.executable, "-B", "scripts/run_openbot_uiux_e2e.py", "--self-audit"], timeout=60)
    assert sa1.returncode == 0 and sa2.returncode == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T4-WF-16",
    tier=4,
    features=("BSKY-F08", "BSKY-F09", "BSKY-F14", "BSKY-F15", "BSKY-F16", "BSKY-F31"),
    modes=("live",),
    description="Workflow 16: Live production https://connect.ombhrum.com v2.2.0 smoke, WSS Jetstream, Tier 5 adversarial & Release v2.2.0",
)
def test_t4_wf_16_live_production_cutover_adversarial_and_release_v220(env: BlueskyE2EEnv) -> None:
    ws_ver = _parse_workspace_version(env.check_artifact("Cargo.toml").read_text(encoding="utf-8"))
    assert ws_ver >= (2, 2, 0)

    # Live production status & multi-pillar ATProto HTTP endpoints
    st_r = env.http_request("GET", f"{env.live_url}/api/v1/status")
    assert st_r.status == 200
    st = st_r.require_json()
    assert st.get("status") == "healthy"
    assert _parse_semver(str(st.get("version", ""))) == ws_ver
    assert {"atproto", "bluesky", "community"}.issubset(set(st.get("capabilities") or []))

    h_r = env.http_request("GET", f"{env.live_url}/xrpc/_health")
    did_r = env.http_request("GET", f"{env.live_url}/.well-known/did.json")
    oz_r = env.http_request("GET", f"{env.live_url}/.well-known/ozone-metadata.json")
    ds_r = env.http_request("GET", f"{env.live_url}/xrpc/com.atproto.server.describeServer")
    fg_r = env.http_request("GET", f"{env.live_url}/xrpc/app.bsky.feed.describeFeedGenerator")
    lh_r = env.http_request("GET", f"{env.live_url}/xrpc/com.atproto.sync.listHosts")
    ql_r = env.http_request("GET", f"{env.live_url}/xrpc/com.atproto.label.queryLabels", params={"uriPatterns": ["*"]})
    assert all(r.status == 200 for r in (h_r, did_r, oz_r, ds_r, fg_r, lh_r, ql_r))
    svc_ids = {str(s.get("id", "")) for s in (did_r.require_json().get("service") or [])}
    assert any(s.endswith("#atproto_pds") for s in svc_ids) and any(s.endswith("#bsky_appview") for s in svc_ids)
    assert any(s.endswith("#bsky_fg") for s in svc_ids) and len(fg_r.require_json().get("feeds") or []) >= 1

    # Negative live routing guards (no Bot API 404 collision; foreign tls-check rejected)
    unk_r = env.http_request("GET", f"{env.live_url}/xrpc/com.atproto.unknown.wf16Missing")
    assert unk_r.status in (400, 501) and isinstance(unk_r.require_json().get("error"), str)
    tls_bad = env.http_request("GET", f"{env.live_url}/tls-check", params={"domain": "evil.invalid"})
    assert tls_bad.status in (400, 404)

    # Live WSS Jetstream upgrade through Cloudflare Worker
    with env.ws_connect("/subscribe?wantedCollections=app.bsky.feed.post", base_url=env.live_url, timeout=8.0) as ws:
        ws.send_ping(b"wf16")
        frame = ws.recv_frame(timeout=5.0, auto_pong=True)
        assert frame.opcode in (0x1, 0xA)
        if frame.opcode == 0xA:
            assert frame.payload == b"wf16"
        else:
            assert isinstance(json.loads(frame.payload.decode("utf-8")), dict)

    # Tier 5 adversarial gate + ledger closure + GitHub Release v2.2.0 verification
    t5 = env.run_script([sys.executable, "-B", "scripts/run_bluesky_e2e.py", "--tier", "5"], timeout=300)
    assert t5.returncode == 0, f"Tier 5 adversarial failed (rc={t5.returncode}): {(t5.stdout + t5.stderr)[-400:]}"

    ledger = env.run_script(
        [sys.executable, "-B", "scripts/verify_ledger_closure.py", "--ci-without-upstream", "--skip-cargo"],
        timeout=240,
    )
    assert all(m in (ledger.stdout + "\n" + ledger.stderr) for m in _REQUIRED_LEDGER_MARKERS)

    tags = env.run_script(["git", "tag", "-l", "v2.2.*"], timeout=30)
    assert tags.returncode == 0 and "v2.2.0" in tags.stdout.splitlines()
    rel = env.run_script(
        ["gh", "release", "view", "v2.2.0", "-R", "bhrumom/gpui-telegram", "--json", "tagName,isDraft,assets"],
        timeout=60,
    )
    assert rel.returncode == 0, f"gh release view v2.2.0 failed: {rel.stderr}"
    rel_data = json.loads(rel.stdout)
    assert rel_data.get("tagName") == "v2.2.0" and rel_data.get("isDraft") is False
    asset_names = {str(a.get("name", "")) for a in (rel_data.get("assets") or [])}
    assert {"latest-mac.json", "latest-windows.json", "browser-engine-index.json"}.issubset(asset_names)
    assert any(n.startswith("Fabushi-") and "macos" in n and n.endswith(".zip") for n in asset_names)
    assert any(n.startswith("Fabushi-") and "windows" in n and n.endswith(".zip") for n in asset_names)
