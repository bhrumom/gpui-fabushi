"""Area 1 Tier 1 — Protocol Identity, Data Integrity & Cryptography (BSKY-F01..BSKY-F05).

25 isolated happy-path opaque-box tests (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime

from tests.e2e_bluesky.atproto_wire import (
    AT_URI_RE,
    DID_RE,
    TID_RE,
    UTF8_CJK_EMOJI_POST,
    UTF8_EXACT_300_GRAPHEMES,
    CidV1,
    decode_drisl,
    facet_byte_slice,
    parse_car_v1,
    parse_multikey,
    verify_commit_v3,
    walk_car_mst,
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
    raise AssertionError(f"DID document missing #atproto publicKeyMultibase: {did_doc!r}")


# ============================================================================
# BSKY-F01 — ATProto Identifiers & Syntax (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F01-01",
    tier=1,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core validates canonical did:plc and did:web syntax vectors",
)
def test_t1_f01_01_did_syntax_vectors(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("did", "did_plc", "did_web"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F01-02",
    tier=1,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core normalizes and validates multi-label ATProto handles",
)
def test_t1_f01_02_handle_syntax_vectors(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("handle",), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F01-03",
    tier=1,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core parses valid AtUri, NSID, and RecordKey syntax vectors",
)
def test_t1_f01_03_aturi_nsid_rkey_vectors(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core",
        topic_keywords=("aturi", "at_uri", "nsid", "rkey", "record_key"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F01-04",
    tier=1,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core generates and parses monotonic 13-char base32-sortable TIDs",
)
def test_t1_f01_04_tid_monotonic_vectors(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("tid",), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F01-05",
    tier=1,
    features=("BSKY-F01",),
    modes=("local", "live"),
    description="Live did.json exposes valid DID and resolveHandle normalizes uppercase handles",
)
def test_t1_f01_05_live_did_doc_and_resolve_handle(env: BlueskyE2EEnv) -> None:
    doc = env.get_server_did_doc()
    assert DID_RE.fullmatch(doc["id"]), f"Invalid server DID in did.json: {doc['id']!r}"
    assert isinstance(doc.get("verificationMethod"), list) and len(doc["verificationMethod"]) >= 1
    acct = env.create_pds_account(prefix="f01")
    resp = env.xrpc_get(
        "com.atproto.identity.resolveHandle",
        params={"handle": acct.handle.upper()},
        expected_status=200,
    )
    data = resp.require_json()
    assert data.get("did") == acct.did
    assert DID_RE.fullmatch(acct.did)


# ============================================================================
# BSKY-F02 — DRISL-CBOR Data Model & CIDv1 (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F02-01",
    tier=1,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core encodes and decodes canonical RFC 8949 DRISL-CBOR map ordering",
)
def test_t1_f02_01_drisl_cbor_roundtrip(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("drisl", "cbor"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F02-02",
    tier=1,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core encodes and decodes CBOR Tag 42 CIDv1 links with 0x00 prefix",
)
def test_t1_f02_02_drisl_tag42_cid_links(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("tag42", "tag_42", "cid", "link"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F02-03",
    tier=1,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core bridges $link and $bytes JSON data model to DRISL-CBOR",
)
def test_t1_f02_03_json_link_bytes_bridge(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("json", "bytes", "link", "data_model"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F02-04",
    tier=1,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core computes canonical CIDv1 (0x71/0x55, SHA-256, base32lower)",
)
def test_t1_f02_04_cidv1_blessed_codecs(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("cid", "cidv1", "base32"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F02-05",
    tier=1,
    features=("BSKY-F02",),
    modes=("local", "live"),
    description="Wire getBlocks returns strict DRISL-CBOR matching CIDv1 hash and Tag 42 links",
)
def test_t1_f02_05_live_getblocks_drisl_and_cid(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f02")
    root_resp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "drisl root", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    reply_resp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "drisl reply",
                "createdAt": _iso_now(),
                "reply": {
                    "root": {"uri": root_resp["uri"], "cid": root_resp["cid"]},
                    "parent": {"uri": root_resp["uri"], "cid": root_resp["cid"]},
                },
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    rec_cid_str = reply_resp["cid"]
    blk_resp = env.xrpc_get(
        "com.atproto.sync.getBlocks",
        params={"did": acct.did, "cids": [rec_cid_str]},
        expected_status=200,
    )
    car = parse_car_v1(blk_resp.body, verify_cids=True, strict_cbor=True)
    assert rec_cid_str in car.blocks
    blk_bytes = car.blocks[rec_cid_str]
    assert CidV1.from_dag_cbor(blk_bytes).to_str() == rec_cid_str
    decoded = decode_drisl(blk_bytes, strict=True)
    assert decoded["text"] == "drisl reply"
    assert decoded["reply"]["root"]["cid"] == root_resp["cid"]


# ============================================================================
# BSKY-F03 — Cryptography (k256 & p256) (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F03-01",
    tier=1,
    features=("BSKY-F03",),
    modes=("local",),
    description="atproto_core performs Secp256k1 (k256) keygen and 64-byte low-S ECDSA sign/verify",
)
def test_t1_f03_01_k256_low_s_sign_verify(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("k256", "secp256k1"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F03-02",
    tier=1,
    features=("BSKY-F03",),
    modes=("local",),
    description="atproto_core performs NIST P-256 (p256) keygen and 64-byte low-S ECDSA sign/verify",
)
def test_t1_f03_02_p256_low_s_sign_verify(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("p256", "secp256r1"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F03-03",
    tier=1,
    features=("BSKY-F03",),
    modes=("local",),
    description="atproto_core encodes and decodes Multikey (zQ3sh/zDn) and did:key interop fixtures",
)
def test_t1_f03_03_multikey_and_did_key_interop(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("multikey", "did_key", "didkey"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F03-04",
    tier=1,
    features=("BSKY-F03",),
    modes=("local", "live"),
    description="Account DID document exposes valid compressed SEC1 #atproto Multikey on curve",
)
def test_t1_f03_04_account_did_doc_multikey_valid(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f03mk")
    desc = env.xrpc_get(
        "com.atproto.repo.describeRepo",
        params={"repo": acct.did},
        expected_status=200,
    ).require_json()
    did_doc = desc.get("didDoc") or acct.did_doc
    assert isinstance(did_doc, dict), f"Missing didDoc in describeRepo: {desc!r}"
    mk = _extract_atproto_multikey(did_doc)
    curve, pub33 = parse_multikey(mk)
    assert curve in ("k256", "p256")
    assert len(pub33) == 33 and pub33[0] in (0x02, 0x03)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F03-05",
    tier=1,
    features=("BSKY-F03",),
    modes=("local", "live"),
    description="Independent pure-Python ECDSA verifies low-S Commit v3 signature from getRepo CARv1",
)
def test_t1_f03_05_live_commit_low_s_ecdsa_verify(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f03sig")
    desc = env.xrpc_get(
        "com.atproto.repo.describeRepo",
        params={"repo": acct.did},
        expected_status=200,
    ).require_json()
    mk = _extract_atproto_multikey(desc.get("didDoc") or acct.did_doc or {})
    car_resp = env.xrpc_get(
        "com.atproto.sync.getRepo",
        params={"did": acct.did},
        expected_status=200,
    )
    car = parse_car_v1(car_resp.body, verify_cids=True, strict_cbor=True)
    root_cid = car.roots[0]
    commit = decode_drisl(car.blocks[root_cid.to_str()], strict=True)
    verified = verify_commit_v3(commit, expected_did=acct.did, multikey=mk)
    assert verified["version"] == 3
    assert len(verified["sig"]) == 64


# ============================================================================
# BSKY-F04 — Deterministic MST, Commit v3 & CARv1 (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F04-01",
    tier=1,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core matches all 4 official ATProto fanout-4 MST key depth vectors",
)
def test_t1_f04_01_mst_depth_vectors(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("mst_key_depth", "depth", "mst"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F04-02",
    tier=1,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core produces insertion-order-independent deterministic MST roots",
)
def test_t1_f04_02_mst_determinism_prefix_compression(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("mst", "determin", "prefix"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F04-03",
    tier=1,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core verifies Sync 1.1 MST operation inversion and Commit v3 serialization",
)
def test_t1_f04_03_sync11_invert_and_commit_v3(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("invert", "commit", "sync"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F04-04",
    tier=1,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core reads and writes CARv1 archives and validates raw BlobRef structures",
)
def test_t1_f04_04_car_v1_and_blobref(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("car", "blob"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F04-05",
    tier=1,
    features=("BSKY-F04",),
    modes=("local", "live"),
    description="Independent CARv1/MST walker extracts all 3 committed posts/profile from live getRepo",
)
def test_t1_f04_05_live_car_v1_mst_walk(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f04mst")
    p1 = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "mst post 1", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    p2 = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": "mst post 2", "createdAt": _iso_now()},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    prof = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {"$type": "app.bsky.actor.profile", "displayName": "MST Walker"},
        },
        auth=acct,
        expected_status=200,
    ).require_json()

    car_resp = env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200)
    car = parse_car_v1(car_resp.body, verify_cids=True, strict_cbor=True)
    commit = decode_drisl(car.blocks[car.roots[0].to_str()], strict=True)
    verify_commit_v3(commit, expected_did=acct.did)
    mst_entries = walk_car_mst(car, commit["data"])

    k1 = "app.bsky.feed.post/" + p1["uri"].rsplit("/", 1)[-1]
    k2 = "app.bsky.feed.post/" + p2["uri"].rsplit("/", 1)[-1]
    assert mst_entries[k1].to_str() == p1["cid"]
    assert mst_entries[k2].to_str() == p2["cid"]
    assert mst_entries["app.bsky.actor.profile/self"].to_str() == prof["cid"]


# ============================================================================
# BSKY-F05 — Typed Lexicon Schemas & RichText Facets (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F05-01",
    tier=1,
    features=("BSKY-F05",),
    modes=("local",),
    description="atproto_core validates typed app.bsky.feed.* and actor.profile Lexicon schemas",
)
def test_t1_f05_01_lexicon_feed_profile_schemas(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core",
        topic_keywords=("lexicon", "post", "profile", "threadgate", "postgate"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F05-02",
    tier=1,
    features=("BSKY-F05",),
    modes=("local",),
    description="atproto_core validates graph, embed, ozone, and app.fabushi.bot/creation Lexicons",
)
def test_t1_f05_02_lexicon_fabushi_ozone_embed(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core",
        topic_keywords=("fabushi", "ozone", "embed", "graph", "lexicon"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F05-03",
    tier=1,
    features=("BSKY-F05",),
    modes=("local",),
    description="atproto_core computes UAX #29 grapheme counts and UTF-8 byte-slice RichText facets",
)
def test_t1_f05_03_richtext_grapheme_facet_parser(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("facet", "richtext", "grapheme"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F05-04",
    tier=1,
    features=("BSKY-F05",),
    modes=("local", "live"),
    description="Live createRecord/getRecord preserves CJK+ZWJ emoji text and exact UTF-8 byte facets",
)
def test_t1_f05_04_live_cjk_zwj_facets_roundtrip(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f05utf")
    mention_slice = facet_byte_slice(UTF8_CJK_EMOJI_POST, "@alice.bsky.social")
    tag_slice = facet_byte_slice(UTF8_CJK_EMOJI_POST, "#rust")
    created = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": UTF8_CJK_EMOJI_POST,
                "createdAt": _iso_now(),
                "facets": [
                    {
                        "index": mention_slice,
                        "features": [{"$type": "app.bsky.richtext.facet#mention", "did": acct.did}],
                    },
                    {
                        "index": tag_slice,
                        "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": "rust"}],
                    },
                ],
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    rkey = created["uri"].rsplit("/", 1)[-1]
    assert AT_URI_RE.fullmatch(created["uri"]) and TID_RE.fullmatch(rkey)
    fetched = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey},
        expected_status=200,
    ).require_json()
    val = fetched["value"]
    assert val["text"] == UTF8_CJK_EMOJI_POST
    assert val["facets"][0]["index"] == {"byteStart": 32, "byteEnd": 50}
    assert val["facets"][1]["index"] == {"byteStart": 51, "byteEnd": 56}


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F05-05",
    tier=1,
    features=("BSKY-F05",),
    modes=("local", "live"),
    description="Live PDS accepts exact 300-grapheme ZWJ emoji post (360 code points, 540 bytes)",
)
def test_t1_f05_05_live_exact_300_graphemes_accepted(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f05g300")
    created = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": UTF8_EXACT_300_GRAPHEMES,
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    rkey = created["uri"].rsplit("/", 1)[-1]
    fetched = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey},
        expected_status=200,
    ).require_json()
    assert fetched["value"]["text"] == UTF8_EXACT_300_GRAPHEMES
    assert CidV1.from_str(created["cid"]).to_str() == created["cid"]
