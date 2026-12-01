"""Area 2 Tier 1 — Personal Data Sovereignty, Sync & Federation (BSKY-F06..BSKY-F10).

25 isolated happy-path opaque-box tests (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import json
import re
import time
import urllib.parse

from tests.e2e_bluesky.atproto_wire import (
    APP_PASSWORD_RE,
    DID_RE,
    MINIMAL_PNG_1X1,
    TID_RE,
    CidV1,
    WsTimeoutError,
    decode_jwt_unverified,
    parse_car_v1,
    parse_zstd_frame_header,
    recv_cbor_firehose_frame,
    verify_jwt_claims,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _extract_atproto_multikey(did_doc: dict) -> str:
    for vm in did_doc.get("verificationMethod") or []:
        vm_id = str(vm.get("id", ""))
        if vm_id == "#atproto" or vm_id.endswith("#atproto"):
            mk = vm.get("publicKeyMultibase")
            if isinstance(mk, str) and mk:
                return mk
    raise AssertionError(f"Missing #atproto verificationMethod in DID doc: {did_doc!r}")


# ============================================================================
# BSKY-F06 — PDS Auth, Sessions, App Passwords & Service Auth (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F06-01",
    tier=1,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="com.atproto.server.describeServer advertises valid DID, domains, and invite flag",
)
def test_t1_f06_01_describe_server(env: BlueskyE2EEnv) -> None:
    resp = env.xrpc_get("com.atproto.server.describeServer", expected_status=200)
    data = resp.require_json()
    assert isinstance(data.get("did"), str) and DID_RE.fullmatch(data["did"])
    assert isinstance(data.get("availableUserDomains"), list) and len(data["availableUserDomains"]) >= 1
    assert isinstance(data.get("inviteCodeRequired"), bool)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F06-02",
    tier=1,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="createAccount issues at+jwt & refresh+jwt tokens and getSession returns active profile",
)
def test_t1_f06_02_create_account_and_get_session(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06s")
    a_hdr, a_pay, _, _ = decode_jwt_unverified(acct.access_jwt)
    r_hdr, r_pay, _, _ = decode_jwt_unverified(acct.refresh_jwt)
    assert a_hdr.get("typ") == "at+jwt" and a_pay.get("sub") == acct.did
    assert r_hdr.get("typ") == "refresh+jwt" and r_pay.get("sub") == acct.did
    sess = env.xrpc_get("com.atproto.server.getSession", auth=acct, expected_status=200).require_json()
    assert sess.get("did") == acct.did and sess.get("handle") == acct.handle
    assert sess.get("active") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F06-03",
    tier=1,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="createSession -> refreshSession rotates jti -> deleteSession revokes refresh token",
)
def test_t1_f06_03_session_refresh_rotation_and_delete(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06rot")
    login = env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": acct.handle, "password": acct.password},
        expected_status=200,
    ).require_json()
    _, old_pay, _, _ = decode_jwt_unverified(login["refreshJwt"])
    refreshed = env.xrpc_post(
        "com.atproto.server.refreshSession",
        token=login["refreshJwt"],
        expected_status=200,
    ).require_json()
    _, new_pay, _, _ = decode_jwt_unverified(refreshed["refreshJwt"])
    assert new_pay.get("jti") and new_pay.get("jti") != old_pay.get("jti")
    assert refreshed.get("did") == acct.did and isinstance(refreshed.get("accessJwt"), str)
    env.xrpc_post("com.atproto.server.deleteSession", token=refreshed["refreshJwt"], expected_status=200)
    post_del = env.xrpc_post("com.atproto.server.refreshSession", token=refreshed["refreshJwt"])
    assert post_del.status == 401


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F06-04",
    tier=1,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="Scoped App Password creates xxxx-xxxx-xxxx-xxxx credential, authenticates, and revokes",
)
def test_t1_f06_04_app_password_lifecycle(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06ap")
    created = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "e2e-cli", "privileged": False},
        auth=acct,
        expected_status=200,
    ).require_json()
    pw = created.get("password", "")
    assert APP_PASSWORD_RE.fullmatch(pw), f"Unexpected app password shape: {pw!r}"
    listed = env.xrpc_get("com.atproto.server.listAppPasswords", auth=acct, expected_status=200).require_json()
    names = [p.get("name") for p in (listed.get("passwords") or [])]
    assert "e2e-cli" in names
    ap_sess = env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": acct.handle, "password": pw},
        expected_status=200,
    ).require_json()
    _, ap_pay, _, _ = decode_jwt_unverified(ap_sess["accessJwt"])
    assert ap_pay.get("scope") == "com.atproto.appPass"
    env.xrpc_post("com.atproto.server.revokeAppPassword", {"name": "e2e-cli"}, auth=acct, expected_status=200)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F06-05",
    tier=1,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="getServiceAuth mints ES256K/ES256 JWT verified cryptographically against user Multikey",
)
def test_t1_f06_05_get_service_auth_ecdsa_verified(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06sa")
    desc = env.xrpc_get(
        "com.atproto.repo.describeRepo", params={"repo": acct.did}, expected_status=200
    ).require_json()
    mk = _extract_atproto_multikey(desc.get("didDoc") or acct.did_doc or {})
    srv_did = env.get_server_did_doc()["id"]
    aud = f"{srv_did}#bsky_fg"
    lxm = "app.bsky.feed.getFeedSkeleton"
    exp = int(time.time()) + 300
    tok_resp = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": aud, "lxm": lxm, "exp": exp},
        auth=acct,
        expected_status=200,
    ).require_json()
    hdr, pay = verify_jwt_claims(
        tok_resp["token"],
        expected_alg=("ES256K", "ES256"),
        expected_iss=acct.did,
        expected_aud=aud,
        expected_lxm=lxm,
        max_ttl_secs=3600,
        multikey=mk,
    )
    assert hdr["alg"] in ("ES256K", "ES256")
    assert pay["iss"] == acct.did and pay["lxm"] == lxm


# ============================================================================
# BSKY-F07 — PDS Repo CRUD, Atomic Writes, Blobs & Preferences (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F07-01",
    tier=1,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="PDS createRecord -> getRecord -> putRecord -> describeRepo -> deleteRecord advances rev",
)
def test_t1_f07_01_repo_crud_roundtrip(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07cr")
    c = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "v1 post", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    assert c["uri"].startswith(f"at://{acct.did}/app.bsky.feed.post/")
    rkey = c["uri"].rsplit("/", 1)[-1]
    rev1 = (c.get("commit") or {}).get("rev", "")
    g1 = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey},
        expected_status=200,
    ).require_json()
    assert g1["value"]["text"] == "v1 post"
    u = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "rkey": rkey,
            "record": {"$type": "app.bsky.feed.post", "text": "v2 post", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    rev2 = (u.get("commit") or {}).get("rev", "")
    assert u["cid"] != c["cid"]
    assert TID_RE.fullmatch(rev2) and (not rev1 or rev2 > rev1)
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": acct.did}, expected_status=200).require_json()
    assert "app.bsky.feed.post" in (desc.get("collections") or [])
    env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey},
        auth=acct,
        expected_status=200,
    )


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F07-02",
    tier=1,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="listRecords paginates cleanly via cursor with zero duplicates and supports reverse=true",
)
def test_t1_f07_02_list_records_pagination_and_reverse(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07pg")
    created_uris = []
    for idx in range(5):
        r = env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": f"page item {idx}", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        ).require_json()
        created_uris.append(r["uri"])
    collected = []
    cursor = None
    for _ in range(5):
        page = env.xrpc_get(
            "com.atproto.repo.listRecords",
            params={"repo": acct.did, "collection": "app.bsky.feed.post", "limit": 2, "cursor": cursor},
            expected_status=200,
        ).require_json()
        collected.extend(rec["uri"] for rec in (page.get("records") or []))
        cursor = page.get("cursor")
        if not cursor:
            break
    assert len(collected) == 5 and set(collected) == set(created_uris)
    rev_page = env.xrpc_get(
        "com.atproto.repo.listRecords",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "limit": 10, "reverse": "true"},
        expected_status=200,
    ).require_json()
    rev_uris = [rec["uri"] for rec in (rev_page.get("records") or [])]
    assert rev_uris == list(reversed(collected))


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F07-03",
    tier=1,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="applyWrites commits create, update, and delete atomically under a single commit rev",
)
def test_t1_f07_03_apply_writes_atomic_batch(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07aw")
    aw = env.xrpc_post(
        "com.atproto.repo.applyWrites",
        {
            "repo": acct.did,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": "3k2a00000000a",
                    "value": {"$type": "app.bsky.feed.post", "text": "initial A", "createdAt": _iso_now()},
                },
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": "3k2a00000000b",
                    "value": {"$type": "app.bsky.feed.post", "text": "initial B", "createdAt": _iso_now()},
                },
                {
                    "$type": "com.atproto.repo.applyWrites#update",
                    "collection": "app.bsky.feed.post",
                    "rkey": "3k2a00000000a",
                    "value": {"$type": "app.bsky.feed.post", "text": "updated A", "createdAt": _iso_now()},
                },
                {
                    "$type": "com.atproto.repo.applyWrites#delete",
                    "collection": "app.bsky.feed.post",
                    "rkey": "3k2a00000000b",
                },
            ],
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    assert TID_RE.fullmatch((aw.get("commit") or {}).get("rev", ""))
    ga = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": "3k2a00000000a"},
        expected_status=200,
    ).require_json()
    assert ga["value"]["text"] == "updated A"
    gb = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": "3k2a00000000b"},
    )
    assert gb.status in (400, 404)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F07-04",
    tier=1,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="uploadBlob computes raw CIDv1 and getBlob serves exact PNG with sandbox CSP + nosniff",
)
def test_t1_f07_04_upload_and_get_blob_headers(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07bl")
    up = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()
    blob = up["blob"]
    expected_cid = CidV1.from_raw(MINIMAL_PNG_1X1).to_str()
    assert blob.get("$type") == "blob"
    assert (blob.get("ref") or {}).get("$link") == expected_cid
    assert blob.get("size") == len(MINIMAL_PNG_1X1)
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "blob ref post",
                "createdAt": _iso_now(),
                "embed": {"$type": "app.bsky.embed.images", "images": [{"alt": "dot", "image": blob}]},
            },
        },
        auth=acct,
        expected_status=200,
    )
    got = env.xrpc_get(
        "com.atproto.sync.getBlob",
        params={"did": acct.did, "cid": expected_cid},
        expected_status=200,
    )
    assert got.body == MINIMAL_PNG_1X1
    csp = got.header("content-security-policy", "") or ""
    assert "default-src 'none'" in csp and "sandbox" in csp
    assert (got.header("x-content-type-options", "") or "").lower() == "nosniff"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F07-05",
    tier=1,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="actor.putPreferences/getPreferences persists unions and updateHandle updates resolution",
)
def test_t1_f07_05_preferences_and_update_handle(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07pr")
    prefs = [
        {"$type": "app.bsky.actor.defs#adultContentPref", "enabled": False},
        {
            "$type": "app.bsky.actor.defs#savedFeedsPrefV2",
            "items": [{"id": "following", "type": "timeline", "value": "following", "pinned": True}],
        },
    ]
    env.xrpc_post("app.bsky.actor.putPreferences", {"preferences": prefs}, auth=acct, expected_status=200)
    got = env.xrpc_get("app.bsky.actor.getPreferences", auth=acct, expected_status=200).require_json()
    types = {p.get("$type") for p in (got.get("preferences") or [])}
    assert "app.bsky.actor.defs#adultContentPref" in types
    assert "app.bsky.actor.defs#savedFeedsPrefV2" in types
    new_handle = env.make_unique_handle(prefix="f07upd")
    env.xrpc_post("com.atproto.identity.updateHandle", {"handle": new_handle}, auth=acct, expected_status=200)
    res = env.xrpc_get(
        "com.atproto.identity.resolveHandle", params={"handle": new_handle}, expected_status=200
    ).require_json()
    assert res.get("did") == acct.did


# ============================================================================
# BSKY-F08 — PDS Sync, CBOR Firehose, Proxy & RAW Overlay (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F08-01",
    tier=1,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="PDS sync getLatestCommit, getRepoStatus, listRepos, and listBlobs report committed state",
)
def test_t1_f08_01_sync_status_and_listing(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f08st")
    up = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "sync listing post",
                "createdAt": _iso_now(),
                "embed": {"$type": "app.bsky.embed.images", "images": [{"alt": "px", "image": up}]},
            },
        },
        auth=acct,
        expected_status=200,
    )
    head = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200).require_json()
    assert CidV1.from_str(head["cid"]).to_str() == head["cid"] and TID_RE.fullmatch(head["rev"])
    st = env.xrpc_get("com.atproto.sync.getRepoStatus", params={"did": acct.did}, expected_status=200).require_json()
    assert st.get("did") == acct.did and st.get("active") is True
    repos = env.xrpc_get("com.atproto.sync.listRepos", expected_status=200).require_json()
    assert any(r.get("did") == acct.did for r in (repos.get("repos") or []))
    blobs = env.xrpc_get("com.atproto.sync.listBlobs", params={"did": acct.did}, expected_status=200).require_json()
    assert up["ref"]["$link"] in (blobs.get("cids") or [])


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F08-02",
    tier=1,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="sync.getRepo?since=, getBlocks, and getRecord return verifiable CARv1 diffs & proofs",
)
def test_t1_f08_02_sync_car_diff_and_merkle_proof(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f08df")
    p1 = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "diff base", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    rev1 = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200).require_json()["rev"]
    p2 = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "diff delta", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    full_car = parse_car_v1(
        env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200).body
    )
    diff_car = parse_car_v1(
        env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did, "since": rev1}, expected_status=200).body
    )
    assert p2["cid"] in diff_car.blocks
    assert len(diff_car.blocks) <= len(full_car.blocks)
    rkey2 = p2["uri"].rsplit("/", 1)[-1]
    proof_car = parse_car_v1(
        env.xrpc_get(
            "com.atproto.sync.getRecord",
            params={"did": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey2},
            expected_status=200,
        ).body
    )
    assert p2["cid"] in proof_car.blocks and len(proof_car.roots) >= 1
    blk_car = parse_car_v1(
        env.xrpc_get("com.atproto.sync.getBlocks", params={"did": acct.did, "cids": [p1["cid"]]}, expected_status=200).body
    )
    assert p1["cid"] in blk_car.blocks


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F08-03",
    tier=1,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="WS subscribeRepos streams exact 2-item DRISL-CBOR #commit frames with verifiable CARv1 blocks",
)
def test_t1_f08_03_subscribe_repos_cbor_firehose(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f08fh")
    with env.ws_connect("/xrpc/com.atproto.sync.subscribeRepos", timeout=5.0) as ws:
        post = env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "firehose check", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        ).require_json()
        matched_payload = None
        for _ in range(15):
            hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
            if hdr.get("op") == 1 and hdr.get("t") == "#commit" and body.get("repo") == acct.did:
                matched_payload = body
                break
        assert matched_payload is not None, "Did not receive #commit frame for created record"
        assert isinstance(matched_payload.get("seq"), int)
        assert isinstance(matched_payload.get("commit"), CidV1)
        assert matched_payload.get("tooBig") is False
        assert isinstance(matched_payload.get("blobs"), list)
        car = parse_car_v1(matched_payload["blocks"], verify_cids=True, strict_cbor=True)
        assert post["cid"] in car.blocks


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F08-04",
    tier=1,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="PDS serves /xrpc/_health, /.well-known/oauth-protected-resource, atproto-did, and /tls-check",
)
def test_t1_f08_04_pds_well_known_health_and_tls_check(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f08wk")
    health = env.http_request("GET", "/xrpc/_health")
    assert health.status == 200 and isinstance(health.require_json().get("version"), str)
    oauth = env.http_request("GET", "/.well-known/oauth-protected-resource")
    assert oauth.status == 200 and isinstance(oauth.require_json(), dict)
    at_did = env.http_request("GET", "/.well-known/atproto-did", headers={"Host": acct.handle})
    assert at_did.status == 200 and at_did.text().strip() == acct.did
    host_only = urllib.parse.urlsplit(env.base_url).hostname or acct.handle
    tls_ok = env.http_request("GET", "/tls-check", params={"domain": acct.handle})
    if tls_ok.status != 200:
        tls_ok = env.http_request("GET", "/tls-check", params={"domain": host_only})
    assert tls_ok.status == 200


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F08-05",
    tier=1,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="Read-After-Write overlay surfaces fresh post immediately with monotonic Atproto-Repo-Rev",
)
def test_t1_f08_05_read_after_write_overlay_and_rev_header(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f08raw")
    marker = f"raw-marker-{int(time.time() * 1000)}"
    created = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": marker, "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    commit_rev = (created.get("commit") or {}).get("rev", "")
    feed_resp = env.xrpc_get(
        "app.bsky.feed.getAuthorFeed",
        params={"actor": acct.did, "limit": 10},
        auth=acct,
        expected_status=200,
    )
    uris = [(item.get("post") or {}).get("uri") for item in (feed_resp.require_json().get("feed") or [])]
    assert created["uri"] in uris
    rev_hdr = feed_resp.header("atproto-repo-rev", "") or ""
    assert TID_RE.fullmatch(rev_hdr)
    if commit_rev:
        assert rev_hdr >= commit_rev


# ============================================================================
# BSKY-F09 — Rust Relay (indigo) & Jetstream JSON Firehose (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F09-01",
    tier=1,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Relay exposes listHosts, getHostStatus, requestCrawl, and listRepos XRPC endpoints",
)
def test_t1_f09_01_relay_hosts_and_crawl_endpoints(env: BlueskyE2EEnv) -> None:
    hosts_resp = env.xrpc_get("com.atproto.sync.listHosts", expected_status=200).require_json()
    hosts = hosts_resp.get("hosts")
    assert isinstance(hosts, list)
    hostname = (
        hosts[0]["hostname"]
        if hosts and isinstance(hosts[0], dict) and hosts[0].get("hostname")
        else (urllib.parse.urlsplit(env.base_url).hostname or "localhost")
    )
    crawl_resp = env.xrpc_post("com.atproto.sync.requestCrawl", {"hostname": hostname}, expected_status=200)
    assert crawl_resp.status == 200
    st = env.xrpc_get("com.atproto.sync.getHostStatus", params={"hostname": hostname}, expected_status=200).require_json()
    assert st.get("hostname") == hostname
    repos = env.xrpc_get("com.atproto.sync.listRepos", expected_status=200).require_json()
    assert isinstance(repos.get("repos"), list)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F09-02",
    tier=1,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Relay subscribeRepos emits strictly increasing global seq and backfills via ?cursor=",
)
def test_t1_f09_02_relay_subscribe_repos_seq_and_cursor_backfill(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f09seq")
    seqs = []
    with env.ws_connect("/xrpc/com.atproto.sync.subscribeRepos", timeout=5.0) as ws:
        for idx in (1, 2):
            env.xrpc_post(
                "com.atproto.repo.createRecord",
                {
                    "repo": acct.did,
                    "collection": "app.bsky.feed.post",
                    "record": {"$type": "app.bsky.feed.post", "text": f"seq {idx}", "createdAt": _iso_now()},
                },
                auth=acct,
                expected_status=200,
            )
        for _ in range(25):
            hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
            if hdr.get("op") == 1 and hdr.get("t") == "#commit" and body.get("repo") == acct.did:
                seqs.append(int(body["seq"]))
                if len(seqs) >= 2:
                    break
    assert len(seqs) >= 2 and seqs[1] > seqs[0]
    with env.ws_connect(f"/xrpc/com.atproto.sync.subscribeRepos?cursor={seqs[0]}", timeout=5.0) as ws2:
        hdr2, body2 = recv_cbor_firehose_frame(ws2, timeout=4.0)
        assert hdr2.get("op") == 1 and int(body2["seq"]) >= seqs[0]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F09-03",
    tier=1,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Jetstream /subscribe?wantedCollections=app.bsky.feed.post streams posts and filters likes",
)
def test_t1_f09_03_jetstream_wanted_collections_filter(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f09js")
    with env.ws_connect("/subscribe?wantedCollections=app.bsky.feed.post", timeout=5.0) as ws:
        post = env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "jetstream post", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        ).require_json()
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.like",
                "record": {
                    "$type": "app.bsky.feed.like",
                    "subject": {"uri": post["uri"], "cid": post["cid"]},
                    "createdAt": _iso_now(),
                },
            },
            auth=acct,
            expected_status=200,
        )
        saw_post = False
        saw_like = False
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            try:
                frame = ws.recv_frame(timeout=0.8)
            except WsTimeoutError:
                if saw_post:
                    break
                continue
            if frame.opcode != 0x1:
                continue
            evt = json.loads(frame.payload.decode("utf-8"))
            if evt.get("did") != acct.did or evt.get("kind") != "commit":
                continue
            col = (evt.get("commit") or {}).get("collection")
            if col == "app.bsky.feed.post":
                saw_post = True
            elif col == "app.bsky.feed.like":
                saw_like = True
        assert saw_post is True
        assert saw_like is False


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F09-04",
    tier=1,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Jetstream wildcard collection glob + wantedDids + live options_update switches subscription",
)
def test_t1_f09_04_jetstream_glob_dids_and_options_update(env: BlueskyE2EEnv) -> None:
    u1 = env.create_pds_account(prefix="f09u1")
    u2 = env.create_pds_account(prefix="f09u2")
    qs = f"/subscribe?wantedCollections=app.bsky.feed.*&wantedDids={urllib.parse.quote(u1.did)}"
    with env.ws_connect(qs, timeout=5.0) as ws:
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": u1.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "u1 glob", "createdAt": _iso_now()},
            },
            auth=u1,
            expected_status=200,
        )
        evt1 = json.loads(ws.recv_frame(timeout=4.0).payload.decode("utf-8"))
        assert evt1.get("did") == u1.did and (evt1.get("commit") or {}).get("collection") == "app.bsky.feed.post"

        ws.send_text(
            json.dumps(
                {
                    "type": "options_update",
                    "payload": {
                        "wantedCollections": ["app.bsky.graph.follow"],
                        "wantedDids": [u1.did],
                    },
                }
            )
        )
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": u1.did,
                "collection": "app.bsky.graph.follow",
                "record": {
                    "$type": "app.bsky.graph.follow",
                    "subject": u2.did,
                    "createdAt": _iso_now(),
                },
            },
            auth=u1,
            expected_status=200,
        )
        evt2 = json.loads(ws.recv_frame(timeout=4.0).payload.decode("utf-8"))
        assert evt2.get("did") == u1.did
        assert (evt2.get("commit") or {}).get("collection") == "app.bsky.graph.follow"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F09-05",
    tier=1,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Jetstream requireHello=true pauses until options_update and compress=true emits ZSTD magic",
)
def test_t1_f09_05_jetstream_require_hello_and_zstd_compress(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f09zh")
    with env.ws_connect("/subscribe?requireHello=true", timeout=5.0) as ws:
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "pre-hello", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        )
        got_before_hello = False
        try:
            ws.recv_frame(timeout=0.6)
            got_before_hello = True
        except WsTimeoutError:
            got_before_hello = False
        assert got_before_hello is False
        ws.send_text(
            json.dumps(
                {
                    "type": "options_update",
                    "payload": {"wantedCollections": ["app.bsky.feed.post"], "wantedDids": [acct.did]},
                }
            )
        )
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "post-hello", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        )
        after_evt = json.loads(ws.recv_frame(timeout=4.0).payload.decode("utf-8"))
        assert after_evt.get("did") == acct.did

    with env.ws_connect(
        f"/subscribe?compress=true&wantedDids={urllib.parse.quote(acct.did)}", timeout=5.0
    ) as zws:
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "zstd frame", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        )
        zframe = zws.recv_frame(timeout=4.0)
        assert zframe.opcode == 0x2
        zhdr = parse_zstd_frame_header(zframe.payload)
        assert zhdr["magic_ok"] is True


# ============================================================================
# BSKY-F10 — Self-Hosted PDS & Bluesky Stack Deployment Kit (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F10-01",
    tier=1,
    features=("BSKY-F10",),
    modes=("local",),
    description="infra/bluesky-pds/Dockerfile builds pure-Rust PDS with /pds storage and zero Node runtime",
)
def test_t1_f10_01_pds_rust_dockerfile(env: BlueskyE2EEnv) -> None:
    df = env.check_artifact("infra/bluesky-pds/Dockerfile")
    txt = df.read_text(encoding="utf-8")
    assert "cargo build" in txt and "/pds" in txt
    assert "FROM node" not in txt and "apt-get install nodejs" not in txt


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F10-02",
    tier=1,
    features=("BSKY-F10",),
    modes=("local",),
    description="infra/bluesky-pds/compose.yaml wires Caddy on_demand_tls /tls-check and Rust PDS volume",
)
def test_t1_f10_02_pds_compose_and_caddy(env: BlueskyE2EEnv) -> None:
    comp = env.check_artifact("infra/bluesky-pds/compose.yaml")
    txt = comp.read_text(encoding="utf-8")
    caddy_path = comp.parent / "Caddyfile"
    combined = txt + ("\n" + caddy_path.read_text(encoding="utf-8") if caddy_path.is_file() else "")
    assert "caddy" in combined.lower() and "/tls-check" in combined
    assert "on_demand" in combined.lower() and "/pds" in combined


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F10-03",
    tier=1,
    features=("BSKY-F10",),
    modes=("local",),
    description="infra/bluesky-pds/sample.env declares all required ATProto PDS configuration variables",
)
def test_t1_f10_03_pds_sample_env_keys(env: BlueskyE2EEnv) -> None:
    env_file = env.check_artifact("infra/bluesky-pds/sample.env")
    txt = env_file.read_text(encoding="utf-8")
    required_keys = (
        "PDS_HOSTNAME",
        "PDS_JWT_SECRET",
        "PDS_ADMIN_PASSWORD",
        "PDS_PLC_ROTATION_KEY_K256_PRIVATE_KEY_HEX",
        "PDS_DATA_DIRECTORY",
        "PDS_BLOBSTORE_DISK_LOCATION",
        "PDS_BLOB_UPLOAD_LIMIT",
        "PDS_BSKY_APP_VIEW_URL",
        "PDS_BSKY_APP_VIEW_DID",
        "PDS_REPORT_SERVICE_URL",
        "PDS_REPORT_SERVICE_DID",
        "PDS_CRAWLERS",
    )
    missing = [k for k in required_keys if f"{k}=" not in txt]
    assert not missing, f"sample.env missing required keys: {missing}"
    assert "PDS_BLOB_UPLOAD_LIMIT=314572800" in txt


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F10-04",
    tier=1,
    features=("BSKY-F10",),
    modes=("local",),
    description="infra/bluesky-pds pdsadmin shell scripts pass bash -n syntax check and README exists",
)
def test_t1_f10_04_pdsadmin_scripts_and_readme(env: BlueskyE2EEnv) -> None:
    kit_dir = env.check_artifact("infra/bluesky-pds")
    readme = env.check_artifact("infra/bluesky-pds/README.md")
    scripts = sorted(kit_dir.rglob("*.sh"))
    pdsadmin_bin = kit_dir / "pdsadmin"
    if pdsadmin_bin.is_file():
        scripts.append(pdsadmin_bin)
    assert len(scripts) >= 1, "No pdsadmin shell scripts found under infra/bluesky-pds/"
    assert len(readme.read_text(encoding="utf-8").strip()) >= 80
    for sc in scripts:
        proc = env.run_script(["bash", "-n", str(sc)])
        assert proc.returncode == 0, f"bash -n failed on {sc.name}: {proc.stderr}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F10-05",
    tier=1,
    features=("BSKY-F10",),
    modes=("local", "live"),
    description="Live PDS/server serves /xrpc/_health, /robots.txt, and /tls-check for owned host",
)
def test_t1_f10_05_live_health_robots_and_tls_check(env: BlueskyE2EEnv) -> None:
    health = env.http_request("GET", "/xrpc/_health")
    robots = env.http_request("GET", "/robots.txt")
    host_only = urllib.parse.urlsplit(env.base_url).hostname or "localhost"
    tls_r = env.http_request("GET", "/tls-check", params={"domain": host_only})
    assert health.status == 200 and isinstance(health.require_json().get("version"), str)
    assert robots.status == 200 and len(robots.text().strip()) > 0
    assert tls_r.status == 200
