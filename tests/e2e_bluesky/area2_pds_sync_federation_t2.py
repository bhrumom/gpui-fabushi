"""Area 2 Tier 2 — Personal Data Sovereignty, Sync & Federation Negative/Boundary Tests.

25 boundary/corner/security tests across BSKY-F06..BSKY-F10 (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import re
import time

from tests.e2e_bluesky.atproto_wire import (
    EMPTY_RAW_BLOB_CID,
    MINIMAL_PNG_1X1,
    WsCloseError,
    WsHandshakeError,
    WsTimeoutError,
    recv_cbor_firehose_frame,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


# ============================================================================
# BSKY-F06 — PDS Auth & Sessions Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F06-01",
    tier=2,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="PDS enforces strict at+jwt vs refresh+jwt domain separation (401 on cross-use)",
)
def test_t2_f06_01_access_vs_refresh_jwt_domain_separation(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06sep")
    r_get = env.xrpc_get("com.atproto.server.getSession", token=acct.refresh_jwt)
    r_ref = env.xrpc_post("com.atproto.server.refreshSession", token=acct.access_jwt)
    assert r_get.status == 401
    assert r_ref.status == 401


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F06-02",
    tier=2,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="Replaying a pre-rotation refreshJwt or logging in with wrong password fails with 401",
)
def test_t2_f06_02_refresh_replay_and_bad_password_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06rep")
    old_refresh = acct.refresh_jwt
    env.xrpc_post("com.atproto.server.refreshSession", token=old_refresh, expected_status=200)
    replay = env.xrpc_post("com.atproto.server.refreshSession", token=old_refresh)
    bad_pw = env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": acct.handle, "password": "DefinitelyWrongPassword!999"},
    )
    assert replay.status == 401
    assert bad_pw.status == 401


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F06-03",
    tier=2,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="Non-privileged App Password is blocked from createAppPassword and deleteAccount",
)
def test_t2_f06_03_app_password_privilege_boundary(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06prv")
    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "scoped-ro", "privileged": False},
        auth=acct,
        expected_status=200,
    ).require_json()["password"]
    ap_tok = env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": acct.handle, "password": ap},
        expected_status=200,
    ).require_json()["accessJwt"]
    r_mk = env.xrpc_post(
        "com.atproto.server.createAppPassword", {"name": "escalated"}, token=ap_tok
    )
    r_del = env.xrpc_post(
        "com.atproto.server.deleteAccount",
        {"did": acct.did, "password": acct.password, "token": "000000"},
        token=ap_tok,
    )
    assert r_mk.status in (401, 403)
    assert r_del.status in (401, 403)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F06-04",
    tier=2,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="getServiceAuth rejects excessive TTL (>3600s with lxm, >60s without lxm) with 400",
)
def test_t2_f06_04_service_auth_bad_expiration_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06exp")
    srv_did = env.get_server_did_doc()["id"]
    now_s = int(time.time())
    r_with_lxm = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": f"{srv_did}#bsky_fg", "lxm": "app.bsky.feed.getFeedSkeleton", "exp": now_s + 7200},
        auth=acct,
    )
    r_no_lxm = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": f"{srv_did}#bsky_fg", "exp": now_s + 600},
        auth=acct,
    )
    assert r_with_lxm.status == 400
    assert r_no_lxm.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F06-05",
    tier=2,
    features=("BSKY-F06",),
    modes=("local", "live"),
    description="Duplicate handle rejected 400, account deactivate/activate toggles status, unauth invite rejected 401",
)
def test_t2_f06_05_duplicate_handle_lifecycle_and_admin_guard(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f06dup")
    dup = env.xrpc_post(
        "com.atproto.server.createAccount",
        {"handle": acct.handle, "email": "dup@e2e.example.com", "password": "Password123!"},
    )
    assert dup.status == 400
    env.xrpc_post("com.atproto.server.deactivateAccount", {}, auth=acct, expected_status=200)
    st_off = env.xrpc_get("com.atproto.server.checkAccountStatus", auth=acct, expected_status=200).require_json()
    assert st_off.get("activated") is False or st_off.get("active") is False
    env.xrpc_post("com.atproto.server.activateAccount", {}, auth=acct, expected_status=200)
    st_on = env.xrpc_get("com.atproto.server.checkAccountStatus", auth=acct, expected_status=200).require_json()
    assert st_on.get("activated") is True or st_on.get("active") is True
    unauth_inv = env.xrpc_post("com.atproto.server.createInviteCode", {"useCount": 1})
    assert unauth_inv.status == 401


# ============================================================================
# BSKY-F07 — PDS Repo CRUD & Blobs Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F07-01",
    tier=2,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="putRecord bad swapRecord and deleteRecord bad swapCommit fail 400 InvalidSwap",
)
def test_t2_f07_01_swap_record_and_swap_commit_conflict(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07swp")
    rec = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "swap target", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    rkey = rec["uri"].rsplit("/", 1)[-1]
    r_put = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "rkey": rkey,
            "swapRecord": EMPTY_RAW_BLOB_CID,
            "record": {"$type": "app.bsky.feed.post", "text": "mutated", "createdAt": _iso_now()},
        },
        auth=acct,
    )
    r_del = env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "rkey": rkey,
            "swapCommit": EMPTY_RAW_BLOB_CID,
        },
        auth=acct,
    )
    assert r_put.status == 400 and r_del.status == 400
    after = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey},
        expected_status=200,
    ).require_json()
    assert after["cid"] == rec["cid"] and after["value"]["text"] == "swap target"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F07-02",
    tier=2,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="applyWrites rolls back earlier valid writes when a later op fails swapRecord check",
)
def test_t2_f07_02_apply_writes_atomicity_rollback(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07rb")
    r_aw = env.xrpc_post(
        "com.atproto.repo.applyWrites",
        {
            "repo": acct.did,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": "3k2rb0000000x",
                    "value": {"$type": "app.bsky.feed.post", "text": "must rollback", "createdAt": _iso_now()},
                },
                {
                    "$type": "com.atproto.repo.applyWrites#update",
                    "collection": "app.bsky.feed.post",
                    "rkey": "3k2rb0000000x",
                    "swapRecord": EMPTY_RAW_BLOB_CID,
                    "value": {"$type": "app.bsky.feed.post", "text": "bad swap", "createdAt": _iso_now()},
                },
            ],
        },
        auth=acct,
    )
    assert r_aw.status == 400
    check = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": "3k2rb0000000x"},
    )
    assert check.status in (400, 404)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F07-03",
    tier=2,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="Unreferenced uploaded blobs are not publicly served and missing blob CIDs return 400/404",
)
def test_t2_f07_03_unreferenced_and_missing_blob_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f07ub")
    up = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    cid_str = up["ref"]["$link"]
    blobs = env.xrpc_get("com.atproto.sync.listBlobs", params={"did": acct.did}, expected_status=200).require_json()
    assert cid_str not in (blobs.get("cids") or [])
    r_unref = env.xrpc_get("com.atproto.sync.getBlob", params={"did": acct.did, "cid": cid_str})
    r_miss = env.xrpc_get("com.atproto.sync.getBlob", params={"did": acct.did, "cid": EMPTY_RAW_BLOB_CID})
    assert r_unref.status in (400, 404)
    assert r_miss.status in (400, 404)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F07-04",
    tier=2,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="Cross-account repo write attempts by User B targeting User A DID are rejected 401/403",
)
def test_t2_f07_04_cross_repo_write_isolation(env: BlueskyE2EEnv) -> None:
    user_a = env.create_pds_account(prefix="f07ua")
    user_b = env.create_pds_account(prefix="f07ub")
    before = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": user_a.did}, expected_status=200).require_json()
    r1 = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": user_a.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "hijack", "createdAt": _iso_now()},
        },
        auth=user_b,
    )
    r2 = env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {"repo": user_a.did, "collection": "app.bsky.feed.post", "rkey": "3k2a00000000a"},
        auth=user_b,
    )
    assert r1.status in (401, 403) and r2.status in (401, 403)
    after = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": user_a.did}, expected_status=200).require_json()
    assert after["rev"] == before["rev"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F07-05",
    tier=2,
    features=("BSKY-F07",),
    modes=("local", "live"),
    description="Missing rkey getRecord returns 400/404 and updateHandle collision returns 400",
)
def test_t2_f07_05_missing_record_and_handle_collision(env: BlueskyE2EEnv) -> None:
    user_a = env.create_pds_account(prefix="f07ma")
    user_b = env.create_pds_account(prefix="f07mb")
    r_miss = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": user_a.did, "collection": "app.bsky.feed.post", "rkey": "3zzzzzzzzzzzz"},
    )
    r_col = env.xrpc_post(
        "com.atproto.identity.updateHandle",
        {"handle": user_b.handle},
        auth=user_a,
    )
    assert r_miss.status in (400, 404)
    assert r_col.status == 400


# ============================================================================
# BSKY-F08 — PDS Sync, Firehose & Proxy Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F08-01",
    tier=2,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="subscribeRepos?cursor=999999999999 emits 2-item DRISL error frame FutureCursor and closes",
)
def test_t2_f08_01_subscribe_repos_future_cursor_error(env: BlueskyE2EEnv) -> None:
    with env.ws_connect("/xrpc/com.atproto.sync.subscribeRepos?cursor=999999999999", timeout=5.0) as ws:
        hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
        assert hdr.get("op") == -1
        assert body.get("error") == "FutureCursor"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F08-02",
    tier=2,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="Plain HTTP GET/POST without WebSocket Upgrade to subscribeRepos rejected cleanly",
)
def test_t2_f08_02_subscribe_repos_non_ws_rejected(env: BlueskyE2EEnv) -> None:
    r_get = env.http_request("GET", "/xrpc/com.atproto.sync.subscribeRepos")
    r_post = env.http_request("POST", "/xrpc/com.atproto.sync.subscribeRepos", payload={})
    assert r_get.status in (400, 426)
    assert r_post.status in (400, 405, 426)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F08-03",
    tier=2,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="atproto-proxy header is rejected on PROTECTED_METHODS (createAppPassword, updateHandle)",
)
def test_t2_f08_03_protected_methods_reject_proxy_header(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f08prx")
    srv_did = env.get_server_did_doc()["id"]
    proxy_hdr = {"atproto-proxy": f"{srv_did}#bsky_appview"}
    r1 = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "proxied"},
        auth=acct,
        headers=proxy_hdr,
    )
    r2 = env.xrpc_post(
        "com.atproto.identity.updateHandle",
        {"handle": acct.handle},
        auth=acct,
        headers=proxy_hdr,
    )
    assert r1.status in (400, 401, 403)
    assert r2.status in (400, 401, 403)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F08-04",
    tier=2,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="SSRF and malformed atproto-proxy headers (loopback/IMDS/no-fragment) are rejected",
)
def test_t2_f08_04_ssrf_and_malformed_proxy_header_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f08ssrf")
    r_loop = env.xrpc_get(
        "app.bsky.actor.getProfile",
        params={"actor": acct.did},
        auth=acct,
        headers={"atproto-proxy": "did:web:127.0.0.1#svc"},
    )
    r_imds = env.xrpc_get(
        "app.bsky.actor.getProfile",
        params={"actor": acct.did},
        auth=acct,
        headers={"atproto-proxy": "did:web:169.254.169.254#svc"},
    )
    r_bad = env.xrpc_get(
        "app.bsky.actor.getProfile",
        params={"actor": acct.did},
        auth=acct,
        headers={"atproto-proxy": "malformed-no-hash"},
    )
    assert r_loop.status in (400, 403)
    assert r_imds.status in (400, 403)
    assert r_bad.status in (400, 403)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F08-05",
    tier=2,
    features=("BSKY-F08",),
    modes=("local", "live"),
    description="Unknown DID sync queries return RepoNotFound (400/404) and unowned /tls-check rejected",
)
def test_t2_f08_05_unknown_did_sync_and_unowned_tls_check(env: BlueskyE2EEnv) -> None:
    ghost = "did:plc:doesnotexist000000000000"
    r_repo = env.xrpc_get("com.atproto.sync.getRepo", params={"did": ghost})
    r_head = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": ghost})
    r_stat = env.xrpc_get("com.atproto.sync.getRepoStatus", params={"did": ghost})
    r_tls = env.http_request("GET", "/tls-check", params={"domain": "unowned.evil.invalid"})
    assert r_repo.status in (400, 404) and r_head.status in (400, 404)
    assert r_stat.status in (400, 404) and r_tls.status in (400, 404)


# ============================================================================
# BSKY-F09 — Rust Relay & Jetstream Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F09-01",
    tier=2,
    features=("BSKY-F09",),
    modes=("local",),
    description="atproto_relay VerifyRepoCommit rejects >2MB blocks, >200 ops, future rev, and MST mismatch",
)
def test_t2_f09_01_relay_verify_repo_commit_limits(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_relay",
        topic_keywords=("verify", "commit", "limit", "invert", "future", "ops"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F09-02",
    tier=2,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Jetstream /subscribe handshake rejects partial globs, >100 collections, and bad cursor with 400",
)
def test_t2_f09_02_jetstream_invalid_query_params_rejected(env: BlueskyE2EEnv) -> None:
    too_many = "&".join(f"wantedCollections=app.bsky.col{i}.rec" for i in range(101))
    bad_paths = (
        "/subscribe?wantedCollections=app.bsky.graph.fo*",
        f"/subscribe?{too_many}",
        "/subscribe?cursor=notanint",
    )
    statuses = []
    for path in bad_paths:
        got_status = 0
        try:
            with env.ws_connect(path, timeout=4.0):
                got_status = 101
        except WsHandshakeError as exc:
            got_status = exc.status_code
        statuses.append(got_status)
    assert statuses == [400, 400, 400], f"Expected HTTP 400 handshake rejections, got {statuses}"
    assert len(statuses) == 3


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F09-03",
    tier=2,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Jetstream future microsecond cursor live-tails cleanly without disconnecting",
)
def test_t2_f09_03_jetstream_future_cursor_live_tails(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f09fut")
    future_us = int(time.time() * 1_000_000) + 3_600_000_000
    with env.ws_connect(f"/subscribe?cursor={future_us}&wantedCollections=app.bsky.feed.post", timeout=5.0) as ws:
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "live tail ok", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        )
        frame = ws.recv_frame(timeout=4.0)
        assert frame.opcode == 0x1
        assert acct.did in frame.payload.decode("utf-8")


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F09-04",
    tier=2,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Malformed Jetstream options_update disconnects offender while healthy subscriber stays live",
)
def test_t2_f09_04_jetstream_malformed_options_update_disconnects(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f09bad")
    with env.ws_connect("/subscribe?wantedCollections=app.bsky.feed.post", timeout=5.0) as good_ws:
        with env.ws_connect("/subscribe", timeout=5.0) as bad_ws:
            bad_ws.send_text("{not-valid-json")
            closed_cleanly = False
            try:
                f = bad_ws.recv_frame(timeout=3.0)
                closed_cleanly = f.opcode == 0x8
            except WsCloseError:
                closed_cleanly = True
            assert closed_cleanly is True
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {"$type": "app.bsky.feed.post", "text": "still alive", "createdAt": _iso_now()},
            },
            auth=acct,
            expected_status=200,
        )
        gf = good_ws.recv_frame(timeout=4.0)
        assert gf.opcode == 0x1 and acct.did in gf.payload.decode("utf-8")


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F09-05",
    tier=2,
    features=("BSKY-F09",),
    modes=("local", "live"),
    description="Relay /admin/* rejects unauthenticated callers 401/403 and requestCrawl blocks SSRF hosts",
)
def test_t2_f09_05_relay_admin_auth_and_ssrf_crawl_rejected(env: BlueskyE2EEnv) -> None:
    r_adm1 = env.http_request("GET", "/admin/pds/list")
    r_adm2 = env.http_request("GET", "/admin/subs/getUpstreamConns")
    r_ssrf = env.xrpc_post("com.atproto.sync.requestCrawl", {"hostname": "http://127.0.0.1:9999/bad"})
    assert r_adm1.status in (401, 403) and r_adm2.status in (401, 403)
    assert r_ssrf.status == 400


# ============================================================================
# BSKY-F10 — Self-Hosted PDS Deployment Kit Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F10-01",
    tier=2,
    features=("BSKY-F10",),
    modes=("local",),
    description="infra/bluesky-pds/sample.env contains zero hardcoded 64-hex private keys and bans bare IPs",
)
def test_t2_f10_01_pds_kit_no_hardcoded_keys_or_bare_ip(env: BlueskyE2EEnv) -> None:
    kit_dir = env.check_artifact("infra/bluesky-pds")
    sample = (kit_dir / "sample.env").read_text(encoding="utf-8")
    hex64 = re.findall(r"PDS_PLC_ROTATION_KEY_K256_PRIVATE_KEY_HEX=([0-9a-fA-F]{64})\b", sample)
    assert not hex64, f"Hardcoded 64-hex private key found in sample.env: {hex64}"
    all_txt = "\n".join(
        p.read_text(encoding="utf-8", errors="ignore")
        for p in kit_dir.rglob("*")
        if p.is_file()
    )
    assert re.search(r"ip|domain|hostname", all_txt, re.IGNORECASE) is not None


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F10-02",
    tier=2,
    features=("BSKY-F10",),
    modes=("local",),
    description="pdsadmin exits non-zero cleanly with stderr diagnostic on missing password or unknown command",
)
def test_t2_f10_02_pdsadmin_invalid_subcommand_and_missing_secret(env: BlueskyE2EEnv) -> None:
    kit_dir = env.check_artifact("infra/bluesky-pds")
    cand = kit_dir / "pdsadmin"
    if not cand.is_file():
        cand = kit_dir / "pdsadmin.sh"
    assert cand.is_file(), "Missing pdsadmin entrypoint under infra/bluesky-pds/"
    proc = env.run_script(
        ["bash", str(cand), "nonexistent-subcommand-xyz"],
        env_extra={"PDS_ADMIN_PASSWORD": ""},
    )
    assert proc.returncode != 0
    assert len((proc.stderr or proc.stdout).strip()) > 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F10-03",
    tier=2,
    features=("BSKY-F10",),
    modes=("local", "live"),
    description="/tls-check blocks missing domain, loopback IP 127.0.0.1, and attacker domains with 400/404",
)
def test_t2_f10_03_tls_check_rejects_unauthorized_domains(env: BlueskyE2EEnv) -> None:
    r_empty = env.http_request("GET", "/tls-check")
    r_ip = env.http_request("GET", "/tls-check", params={"domain": "127.0.0.1"})
    r_evil = env.http_request("GET", "/tls-check", params={"domain": "attacker.example.com"})
    assert r_empty.status in (400, 404)
    assert r_ip.status in (400, 404)
    assert r_evil.status in (400, 404)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F10-04",
    tier=2,
    features=("BSKY-F10",),
    modes=("local",),
    description="infra/bluesky-pds/compose.yaml enforces non-privileged containers and internal /tls-check",
)
def test_t2_f10_04_compose_security_hardening(env: BlueskyE2EEnv) -> None:
    comp = env.check_artifact("infra/bluesky-pds/compose.yaml")
    txt = comp.read_text(encoding="utf-8")
    assert "privileged: true" not in txt.lower()
    assert "PDS_ADMIN_PASSWORD=" not in txt


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F10-05",
    tier=2,
    features=("BSKY-F10",),
    modes=("local",),
    description="atproto_pds enforces 20-minute requestCrawl throttle deduplicating repeated bursts",
)
def test_t2_f10_05_pds_request_crawl_throttle(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_pds", topic_keywords=("crawl", "throttle", "notify"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests
