"""Area 1 Tier 2 — Protocol Identity, Data Integrity & Cryptography Negative/Boundary Tests.

25 boundary/corner/security tests across BSKY-F01..BSKY-F05 (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime

from tests.e2e_bluesky.atproto_wire import (
    EMPTY_RAW_BLOB_CID,
    UTF8_301_GRAPHEMES,
    UTF8_CJK_EMOJI_POST,
    UTF8_OVER_3000_BYTES_UNDER_300_GRAPHEMES,
    CidV1,
    decode_drisl,
    encode_car_v1,
    encode_drisl,
    parse_car_v1,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


# ============================================================================
# BSKY-F01 — ATProto Identifiers & Syntax Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F01-01",
    tier=2,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core rejects malformed DIDs, uppercase methods, fragments, and >2048 chars",
)
def test_t2_f01_01_invalid_did_rejection(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("did", "invalid"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F01-02",
    tier=2,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core rejects invalid handles and disallowed TLDs (.local, .onion, .arpa)",
)
def test_t2_f01_02_invalid_handle_tld_rejection(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("handle", "invalid", "tld"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F01-03",
    tier=2,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core rejects invalid AtUri paths and disallowed RecordKeys (. / .. / 513 chars)",
)
def test_t2_f01_03_invalid_aturi_and_rkey_rejection(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core",
        topic_keywords=("aturi", "at_uri", "rkey", "record_key", "invalid"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F01-04",
    tier=2,
    features=("BSKY-F01",),
    modes=("local",),
    description="atproto_core rejects malformed, hyphenated, uppercase, and out-of-range TIDs",
)
def test_t2_f01_04_invalid_tid_rejection(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("tid", "invalid"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F01-05",
    tier=2,
    features=("BSKY-F01",),
    modes=("local", "live"),
    description="Live resolveHandle and createAccount reject invalid handles/TLDs with HTTP 400",
)
def test_t2_f01_05_live_invalid_handle_rejected(env: BlueskyE2EEnv) -> None:
    r1 = env.xrpc_get("com.atproto.identity.resolveHandle", params={"handle": "john.0"})
    r2 = env.xrpc_get("com.atproto.identity.resolveHandle", params={"handle": "host.local"})
    r3 = env.xrpc_post(
        "com.atproto.server.createAccount",
        {"handle": "bad_name.org.", "email": "bad@e2e.example.com", "password": "Password123!"},
    )
    assert r1.status == 400 and isinstance(r1.require_json().get("error"), str)
    assert r2.status == 400 and isinstance(r2.require_json().get("error"), str)
    assert r3.status == 400 and isinstance(r3.require_json().get("error"), str)


# ============================================================================
# BSKY-F02 — DRISL-CBOR Data Model & CIDv1 Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F02-01",
    tier=2,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core strictly forbids float16/32/64 values in DRISL-CBOR and ATProto JSON",
)
def test_t2_f02_01_drisl_float_forbidden(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test("atproto_core", topic_keywords=("float", "drisl"), min_passed=1)
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F02-02",
    tier=2,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core rejects unsorted map keys, indefinite-length CBOR, and non-minimal ints",
)
def test_t2_f02_02_non_canonical_cbor_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core",
        topic_keywords=("canonical", "non_canonical", "order", "indefinite", "cbor"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F02-03",
    tier=2,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core preserves explicit-null vs missing-key distinction and 64-bit int bounds",
)
def test_t2_f02_03_null_vs_missing_and_int_bounds(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("null", "missing", "int", "drisl"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F02-04",
    tier=2,
    features=("BSKY-F02",),
    modes=("local",),
    description="atproto_core rejects CIDv0, non-blessed multicodecs, and non-SHA-256 multihashes",
)
def test_t2_f02_04_invalid_cid_codec_v0_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("cid", "invalid", "codec", "v0"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F02-05",
    tier=2,
    features=("BSKY-F02",),
    modes=("local", "live"),
    description="Live createRecord rejects JSON float fields instead of coercing into DRISL-CBOR",
)
def test_t2_f02_05_live_float_record_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f02flt")
    resp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "float forbidden test",
                "score": 1.5,
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    assert resp.status == 400
    err = resp.require_json()
    assert isinstance(err.get("error"), str) and len(err["error"]) > 0


# ============================================================================
# BSKY-F03 — Cryptography (k256 & p256) Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F03-01",
    tier=2,
    features=("BSKY-F03",),
    modes=("local",),
    description="atproto_core rejects high-S (malleable) k256 ECDSA signatures on CBOR commits",
)
def test_t2_f03_01_k256_high_s_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("low_s", "high_s", "malleab", "k256"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F03-02",
    tier=2,
    features=("BSKY-F03",),
    modes=("local",),
    description="atproto_core rejects high-S (malleable) p256 ECDSA signatures on CBOR commits",
)
def test_t2_f03_02_p256_high_s_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("low_s", "high_s", "malleab", "p256"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F03-03",
    tier=2,
    features=("BSKY-F03",),
    modes=("local",),
    description="atproto_core rejects ASN.1 DER signatures, wrong byte lengths, and tampered digests",
)
def test_t2_f03_03_der_and_tampered_sig_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("sig", "der", "invalid", "crypto"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F03-04",
    tier=2,
    features=("BSKY-F03",),
    modes=("local",),
    description="atproto_core rejects invalid multikey varints, uncompressed keys, and off-curve points",
)
def test_t2_f03_04_invalid_multikey_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core",
        topic_keywords=("multikey", "invalid", "uncompressed", "crypto"),
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F03-05",
    tier=2,
    features=("BSKY-F03",),
    modes=("local", "live"),
    description="Live importRepo rejects CARv1 with bit-flipped commit signature and keeps head rev intact",
)
def test_t2_f03_05_live_import_tampered_commit_sig_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f03tam")
    before = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json()
    car_resp = env.xrpc_get(
        "com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200
    )
    car = parse_car_v1(car_resp.body, verify_cids=True, strict_cbor=True)
    orig_root = car.roots[0]
    commit = decode_drisl(car.blocks[orig_root.to_str()], strict=True)
    sig_mut = bytearray(commit["sig"])
    sig_mut[0] ^= 0x01
    commit["sig"] = bytes(sig_mut)
    tampered_commit_bytes = encode_drisl(commit)
    tampered_root = CidV1.from_dag_cbor(tampered_commit_bytes)
    new_blocks = [(tampered_root, tampered_commit_bytes)] + [
        (cid, blk) for cid, blk in car.entries if cid != orig_root
    ]
    tampered_car = encode_car_v1([tampered_root], new_blocks)

    imp_resp = env.xrpc_post(
        "com.atproto.repo.importRepo",
        raw_body=tampered_car,
        content_type="application/vnd.ipld.car",
        auth=acct,
    )
    assert imp_resp.status == 400
    after = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json()
    assert after["cid"] == before["cid"] and after["rev"] == before["rev"]


# ============================================================================
# BSKY-F04 — Deterministic MST, Commit v3 & CARv1 Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F04-01",
    tier=2,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core enforces empty MST root CID and prunes empty top/bottom nodes",
)
def test_t2_f04_01_empty_mst_and_pruning(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("empty", "prune", "intermediate", "mst"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F04-02",
    tier=2,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core rejects Commit v3 missing mandatory prev key or version != 3",
)
def test_t2_f04_02_commit_missing_prev_or_bad_version(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("prev", "commit", "version", "invalid"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F04-03",
    tier=2,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core rejects truncated CARv1 varints, CID mismatches, and version != 1",
)
def test_t2_f04_03_corrupt_car_v1_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("car", "corrupt", "invalid", "mismatch"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F04-04",
    tier=2,
    features=("BSKY-F04",),
    modes=("local",),
    description="atproto_core rejects forged prevData or op prev CID mismatch during Sync 1.1 inversion",
)
def test_t2_f04_04_sync11_tampered_prevdata_rejected(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "atproto_core", topic_keywords=("invert", "fail", "mismatch", "mst"), min_passed=1
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F04-05",
    tier=2,
    features=("BSKY-F04",),
    modes=("local", "live"),
    description="Live PDS rejects unuploaded BlobRef and truncated CARv1 import without advancing commit",
)
def test_t2_f04_05_live_missing_blobref_and_corrupt_car_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f04bad")
    before = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json()
    bad_blob = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "missing blob",
                "createdAt": _iso_now(),
                "embed": {
                    "$type": "app.bsky.embed.images",
                    "images": [
                        {
                            "alt": "ghost",
                            "image": {
                                "$type": "blob",
                                "ref": {"$link": EMPTY_RAW_BLOB_CID},
                                "mimeType": "image/png",
                                "size": 67,
                            },
                        }
                    ],
                },
            },
        },
        auth=acct,
    )
    bad_car = env.xrpc_post(
        "com.atproto.repo.importRepo",
        raw_body=b"\x3a\xa2\x65roots",
        content_type="application/vnd.ipld.car",
        auth=acct,
    )
    assert bad_blob.status == 400
    assert bad_car.status == 400
    after = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json()
    assert after["rev"] == before["rev"]


# ============================================================================
# BSKY-F05 — Typed Lexicon Schemas & RichText Facets Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F05-01",
    tier=2,
    features=("BSKY-F05",),
    modes=("local", "live"),
    description="Live PDS rejects 301-grapheme ZWJ emoji post with HTTP 400 validation error",
)
def test_t2_f05_01_live_301_graphemes_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f05g301")
    resp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": UTF8_301_GRAPHEMES,
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    assert resp.status == 400
    assert isinstance(resp.require_json().get("error"), str)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F05-02",
    tier=2,
    features=("BSKY-F05",),
    modes=("local", "live"),
    description="Live PDS rejects 121-grapheme / 3025-byte post enforcing the 3000-byte UTF-8 ceiling",
)
def test_t2_f05_02_live_over_3000_bytes_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f05b3k")
    resp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": UTF8_OVER_3000_BYTES_UNDER_300_GRAPHEMES,
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    assert resp.status == 400
    assert isinstance(resp.require_json().get("error"), str)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F05-03",
    tier=2,
    features=("BSKY-F05",),
    modes=("local", "live"),
    description="Live PDS rejects inverted, out-of-bounds, and mid-UTF-8-character facet byte slices",
)
def test_t2_f05_03_live_invalid_facet_slices_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f05fac")
    bad_slices = (
        {"byteStart": 40, "byteEnd": 30},
        {"byteStart": 0, "byteEnd": 999},
        {"byteStart": 1, "byteEnd": 4},
    )
    statuses = []
    for sl in bad_slices:
        r = env.xrpc_post(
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
                            "index": sl,
                            "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": "bad"}],
                        }
                    ],
                },
            },
            auth=acct,
        )
        statuses.append(r.status)
    assert statuses == [400, 400, 400], f"Expected all 3 invalid facets rejected 400, got {statuses}"
    assert len(statuses) == 3


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F05-04",
    tier=2,
    features=("BSKY-F05",),
    modes=("local", "live"),
    description="Live PDS enforces Lexicon cardinality limits (>3 langs, >8 tags, >4 images)",
)
def test_t2_f05_04_live_lexicon_cardinality_limits(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f05card")
    r_langs = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "too many langs",
                "langs": ["en", "zh", "ja", "fr"],
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    r_tags = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "too many tags",
                "tags": [f"t{i}" for i in range(9)],
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    r_imgs = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "five images",
                "createdAt": _iso_now(),
                "embed": {
                    "$type": "app.bsky.embed.images",
                    "images": [
                        {
                            "alt": f"img {i}",
                            "image": {
                                "$type": "blob",
                                "ref": {"$link": EMPTY_RAW_BLOB_CID},
                                "mimeType": "image/png",
                                "size": 67,
                            },
                        }
                        for i in range(5)
                    ],
                },
            },
        },
        auth=acct,
    )
    assert r_langs.status == 400
    assert r_tags.status == 400
    assert r_imgs.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F05-05",
    tier=2,
    features=("BSKY-F05",),
    modes=("local", "live"),
    description="Live PDS rejects invalid app.fabushi.bot.declaration actorKind and 65-grapheme displayName",
)
def test_t2_f05_05_live_fabushi_and_profile_bounds_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f05fab")
    r_bot = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.fabushi.bot.declaration",
            "rkey": "self",
            "record": {
                "$type": "app.fabushi.bot.declaration",
                "actorKind": "unknown_kind",
                "ownerDid": acct.did,
                "autonomyMode": "manual",
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    r_prof = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {
                "$type": "app.bsky.actor.profile",
                "displayName": "A" * 65,
            },
        },
        auth=acct,
    )
    assert r_bot.status == 400
    assert r_prof.status == 400
