"""Tier 3 — Cross-Feature Pairwise Combination Tests (32 Tests: TEST-BSKY-T3-PAIR-01..32).

Every feature BSKY-F01..BSKY-F31 appears in >= 2 pairwise tests (min=2, max=3),
exercising real multi-component boundaries across ATProto core, PDS, Relay/Jetstream,
AppView, FeedGen, Ozone, Unified Server & AI Bots, Client SDK, Desktop UI, and Production.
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
from typing import Any, Dict, List, Tuple

from tests.e2e_bluesky.atproto_wire import (
    AT_URI_RE,
    DID_RE,
    HANDLE_RE,
    MINIMAL_PNG_1X1,
    TID_RE,
    UTF8_CJK_EMOJI_POST,
    CidV1,
    WsTimeoutError,
    canonical_label_bytes,
    decode_drisl,
    encode_drisl,
    facet_byte_slice,
    is_low_s,
    mst_key_depth,
    parse_accept_labelers,
    parse_multikey,
    recv_cbor_firehose_frame,
    verify_commit_v3,
    verify_ecdsa_sha256,
    walk_car_mst,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test

_CURVE_ORDERS: Dict[str, int] = {
    "k256": 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141,
    "p256": 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551,
}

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


def _to_high_s(sig: bytes, curve: str) -> bytes:
    n = _CURVE_ORDERS[curve]
    s = int.from_bytes(sig[32:], "big")
    high_s = n - s
    return sig[:32] + high_s.to_bytes(32, "big")


# ============================================================================
# PAIR-01 .. PAIR-06: Protocol Core, Crypto, MST, PDS Auth & Repo Writes
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-01",
    tier=3,
    features=("BSKY-F01", "BSKY-F06"),
    modes=("local", "live"),
    description="Mixed-case handle normalization across createAccount, updateHandle, resolveHandle, well-known, and at+jwt",
)
def test_t3_pair_01_handle_syntax_and_pds_auth_identity(env: BlueskyE2EEnv) -> None:
    base_handle = env.make_unique_handle(prefix="pair01")
    mixed_handle = base_handle[:4].upper() + base_handle[4:]
    acct = env.create_pds_account(handle=mixed_handle)
    assert acct.handle == base_handle.lower() and HANDLE_RE.fullmatch(acct.handle)
    assert DID_RE.fullmatch(acct.did)
    hdr, pay = env.verify_jwt(acct.access_jwt, expected_typ="at+jwt", expected_sub=acct.did)
    assert hdr.get("typ") == "at+jwt" and pay.get("sub") == acct.did

    new_handle = env.make_unique_handle(prefix="pair01upd")
    env.xrpc_post("com.atproto.identity.updateHandle", {"handle": new_handle}, auth=acct, expected_status=200)
    resolved = env.xrpc_get(
        "com.atproto.identity.resolveHandle", params={"handle": new_handle}, expected_status=200
    ).require_json()
    assert resolved.get("did") == acct.did
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": acct.did}, expected_status=200).require_json()
    aka = (desc.get("didDoc") or {}).get("alsoKnownAs") or []
    assert f"at://{new_handle}" in aka
    wk = env.http_request("GET", "/.well-known/atproto-did", headers={"Host": new_handle})
    assert wk.status == 200 and wk.text().strip() == acct.did


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-02",
    tier=3,
    features=("BSKY-F01", "BSKY-F05"),
    modes=("local", "live"),
    description="CJK+ZWJ RichText facets byte slices pair with AT-URI and monotonic 13-char TID record keys",
)
def test_t3_pair_02_identifiers_and_cjk_emoji_richtext_facets(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair02")
    target = env.create_pds_account(prefix="pair02m")
    url_str = "https://bsky.app/profile/atproto.com"
    text = f"你好👨‍👩‍👧‍👦 @{target.handle} #rustbsky {url_str}"
    mention_slice = facet_byte_slice(text, f"@{target.handle}")
    tag_slice = facet_byte_slice(text, "#rustbsky")
    link_slice = facet_byte_slice(text, url_str)
    facets = [
        {"index": mention_slice, "features": [{"$type": "app.bsky.richtext.facet#mention", "did": target.did}]},
        {"index": tag_slice, "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": "rustbsky"}]},
        {"index": link_slice, "features": [{"$type": "app.bsky.richtext.facet#link", "uri": url_str}]},
    ]
    p1 = _create_post(env, acct, text, facets=facets)
    p2 = _create_post(env, acct, UTF8_CJK_EMOJI_POST)
    assert AT_URI_RE.fullmatch(p1["uri"]) and AT_URI_RE.fullmatch(p2["uri"])
    rkey1 = p1["uri"].rsplit("/", 1)[-1]
    rkey2 = p2["uri"].rsplit("/", 1)[-1]
    assert TID_RE.fullmatch(rkey1) and TID_RE.fullmatch(rkey2) and rkey2 > rkey1

    fetched = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.feed.post", "rkey": rkey1},
        expected_status=200,
    ).require_json()["value"]
    raw_bytes = fetched["text"].encode("utf-8")
    stored_facets = fetched.get("facets") or []
    assert len(stored_facets) == 3
    m_idx = stored_facets[0]["index"]
    t_idx = stored_facets[1]["index"]
    l_idx = stored_facets[2]["index"]
    assert raw_bytes[m_idx["byteStart"] : m_idx["byteEnd"]].decode("utf-8") == f"@{target.handle}"
    assert raw_bytes[t_idx["byteStart"] : t_idx["byteEnd"]].decode("utf-8") == "#rustbsky"
    assert raw_bytes[l_idx["byteStart"] : l_idx["byteEnd"]].decode("utf-8") == url_str


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-03",
    tier=3,
    features=("BSKY-F02", "BSKY-F03"),
    modes=("local",),
    description="Exported repo Commit v3 satisfies RFC 8949 DRISL-CBOR canonicalization and low-S ECDSA vs high-S rejection",
)
def test_t3_pair_03_drisl_cbor_and_low_s_ecdsa_crypto(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair03")
    _create_post(env, acct, "drisl crypto verification post")
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": acct.did}, expected_status=200).require_json()
    mk = _extract_atproto_multikey(desc.get("didDoc") or acct.did_doc or {})
    curve, pub33 = parse_multikey(mk)
    assert curve in ("k256", "p256") and len(pub33) == 33
    assert mk.startswith(("zQ3sh", "zDn"))

    car_bytes = env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200).body
    car = env.verify_car_v1(car_bytes, verify_cids=True, strict_cbor=True)
    root_bytes = car.blocks[car.roots[0].to_str()]
    commit = env.verify_drisl_cbor(root_bytes, strict=True)
    assert encode_drisl(commit) == root_bytes
    verify_commit_v3(commit, expected_did=acct.did, multikey=mk)
    assert is_low_s(commit["sig"], curve) is True

    unsigned_cbor = encode_drisl({k: v for k, v in commit.items() if k != "sig"})
    high_s_sig = _to_high_s(commit["sig"], curve)
    assert verify_ecdsa_sha256(unsigned_cbor, high_s_sig, mk, require_low_s=True) is False
    cargo_res = env.run_cargo_test(
        "atproto_core",
        topic_keywords=("drisl", "cbor", "ecdsa", "low_s", "multikey", "crypto"),
        min_passed=1,
    )
    assert cargo_res.total_passed >= 1 and not cargo_res.failed_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-04",
    tier=3,
    features=("BSKY-F02", "BSKY-F04"),
    modes=("local", "live"),
    description="Multi-record applyWrites builds verifiable CARv1 Commit v3, fanout-4 MST nodes, and Merkle record proof",
)
def test_t3_pair_04_drisl_and_deterministic_mst_car_proof(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair04")
    rkeys = ("3k2a00000001a", "3k2a00000002b", "3k2a00000003c")
    writes = [
        {
            "$type": "com.atproto.repo.applyWrites#create",
            "collection": "app.bsky.feed.post",
            "rkey": rk,
            "value": {"$type": "app.bsky.feed.post", "text": f"mst node {idx}", "createdAt": _iso_now()},
        }
        for idx, rk in enumerate(rkeys)
    ]
    aw = env.xrpc_post(
        "com.atproto.repo.applyWrites", {"repo": acct.did, "writes": writes}, auth=acct, expected_status=200
    ).require_json()
    written_cids = {rk: res["cid"] for rk, res in zip(rkeys, aw.get("results") or [])}
    assert len(written_cids) == 3

    car_bytes = env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200).body
    car = env.verify_car_v1(car_bytes, verify_cids=True, strict_cbor=True)
    commit = env.verify_drisl_cbor(car.blocks[car.roots[0].to_str()], strict=True)
    verify_commit_v3(commit, expected_did=acct.did)
    assert "prev" in commit and isinstance(commit["data"], CidV1)
    mst_map = walk_car_mst(car, commit["data"])
    for rk, cid_str in written_cids.items():
        full_key = f"app.bsky.feed.post/{rk}"
        assert full_key in mst_map and mst_map[full_key].to_str() == cid_str
        assert mst_key_depth(full_key) >= 0

    proof_bytes = env.xrpc_get(
        "com.atproto.sync.getRecord",
        params={"did": acct.did, "collection": "app.bsky.feed.post", "rkey": rkeys[1]},
        expected_status=200,
    ).body
    proof_car = env.verify_car_v1(proof_bytes, verify_cids=True, strict_cbor=True)
    assert written_cids[rkeys[1]] in proof_car.blocks


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-05",
    tier=3,
    features=("BSKY-F03", "BSKY-F15"),
    modes=("local", "live"),
    description="Ozone signed label issuance and neg:true negation verify against #atproto_label Multikey with low-S ECDSA",
)
def test_t3_pair_05_crypto_multikey_and_ozone_signed_labels(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair05")
    post = _create_post(env, acct, "ozone signed label verification subject")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    curve, pub33 = parse_multikey(label_mk)
    assert curve in ("k256", "p256") and len(pub33) == 33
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
    pos_labels = env.xrpc_get(
        "com.atproto.label.queryLabels", params={"uriPatterns": [post["uri"]]}, expected_status=200
    ).require_json()["labels"]
    pos_hits = [lb for lb in pos_labels if lb.get("val") == "spam" and lb.get("neg") is not True]
    assert len(pos_hits) >= 1
    assert "$type" not in pos_hits[-1] and pos_hits[-1].get("neg") is not False
    assert len(canonical_label_bytes(pos_hits[-1])) > 0
    assert env.verify_signed_label(pos_hits[-1], label_mk) is True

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
    all_labels = env.xrpc_get(
        "com.atproto.label.queryLabels", params={"uriPatterns": [post["uri"]]}, expected_status=200
    ).require_json()["labels"]
    neg_hits = [lb for lb in all_labels if lb.get("val") == "spam" and lb.get("neg") is True]
    assert len(neg_hits) >= 1 and env.verify_signed_label(neg_hits[-1], label_mk) is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-06",
    tier=3,
    features=("BSKY-F04", "BSKY-F07"),
    modes=("local", "live"),
    description="uploadBlob + swapCommit CAS guards applyWrites, binds raw CIDv1 into MST, and clears missing blobs",
)
def test_t3_pair_06_mst_swap_commit_and_blob_binding(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair06")
    blob = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    expected_blob_cid = CidV1.from_raw(MINIMAL_PNG_1X1).to_str()
    assert (blob.get("ref") or {}).get("$link") == expected_blob_cid

    head = env.xrpc_get("com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200).require_json()
    stale_cid = CidV1.from_dag_cbor(encode_drisl({"stale": 1})).to_str()
    bad_swap = env.xrpc_post(
        "com.atproto.repo.applyWrites",
        {
            "repo": acct.did,
            "swapCommit": stale_cid,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "value": {"$type": "app.bsky.feed.post", "text": "must fail swap", "createdAt": _iso_now()},
                }
            ],
        },
        auth=acct,
    )
    assert bad_swap.status == 400 and "InvalidSwap" in bad_swap.text()

    ok_swap = env.xrpc_post(
        "com.atproto.repo.applyWrites",
        {
            "repo": acct.did,
            "swapCommit": head["cid"],
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": "3k2a00000006b",
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "bound blob post",
                        "createdAt": _iso_now(),
                        "embed": {"$type": "app.bsky.embed.images", "images": [{"alt": "1px", "image": blob}]},
                    },
                }
            ],
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    assert (ok_swap.get("commit") or {}).get("cid") != head["cid"]
    car_bytes = env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200).body
    car = env.verify_car_v1(car_bytes, verify_cids=True, strict_cbor=True)
    commit = env.verify_drisl_cbor(car.blocks[car.roots[0].to_str()], strict=True)
    mst_map = walk_car_mst(car, commit["data"])
    assert "app.bsky.feed.post/3k2a00000006b" in mst_map
    missing = env.xrpc_get("com.atproto.repo.listMissingBlobs", auth=acct, expected_status=200).require_json()["blobs"]
    assert all(b.get("cid") != expected_blob_cid for b in missing)


# ============================================================================
# PAIR-07 .. PAIR-13: Sync 1.1 Relay, Jetstream, Embeds, RAW Overlay & Deployment
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-07",
    tier=3,
    features=("BSKY-F04", "BSKY-F09"),
    modes=("local",),
    description="Relay VerifyRepoCommit enforces Sync 1.1 MST inversion and monotonic global seq on subscribeRepos",
)
def test_t3_pair_07_mst_sync11_and_relay_verify_commit(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair07")
    seqs: List[int] = []
    with env.ws_connect("/xrpc/com.atproto.sync.subscribeRepos", timeout=5.0) as ws:
        p1 = _create_post(env, acct, "sync11 commit one")
        p2 = _create_post(env, acct, "sync11 commit two")
        last_body: Dict[str, Any] = {}
        for _ in range(30):
            hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
            if hdr.get("op") == 1 and hdr.get("t") == "#commit" and body.get("repo") == acct.did:
                seqs.append(int(body["seq"]))
                last_body = body
                if len(seqs) >= 2:
                    break
        assert len(seqs) >= 2 and seqs[1] > seqs[0]
        assert len(last_body.get("ops") or []) <= 200
        assert len(last_body.get("blocks") or b"") <= 2 * 1024 * 1024
        car = env.verify_car_v1(last_body["blocks"], verify_cids=True, strict_cbor=True)
        assert p2["cid"] in car.blocks or p1["cid"] in car.blocks
    relay_res = env.run_cargo_test(
        "atproto_relay",
        topic_keywords=("verify", "commit", "mst", "invert", "sync", "rev"),
        min_passed=1,
    )
    assert relay_res.total_passed >= 1 and not relay_res.failed_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-08",
    tier=3,
    features=("BSKY-F05", "BSKY-F12"),
    modes=("local", "live"),
    description="recordWithMedia (4 ALT images + quote) and CJK facets hydrate fully in getPosts and getPostThread",
)
def test_t3_pair_08_lexicon_record_with_media_and_appview_hydration(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair08")
    quoted = _create_post(env, acct, "quoted root post for recordWithMedia")
    imgs = []
    for idx in range(4):
        blob = env.xrpc_post(
            "com.atproto.repo.uploadBlob",
            raw_body=MINIMAL_PNG_1X1,
            content_type="image/png",
            auth=acct,
            expected_status=200,
        ).require_json()["blob"]
        imgs.append({"alt": f"Gallery alt {idx + 1}", "image": blob, "aspectRatio": {"width": 1, "height": 1}})
    text = f"图集测试👨‍👩‍👧‍👦 #gallery @{acct.handle}"
    facets = [
        {"index": facet_byte_slice(text, "#gallery"), "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": "gallery"}]},
        {"index": facet_byte_slice(text, f"@{acct.handle}"), "features": [{"$type": "app.bsky.richtext.facet#mention", "did": acct.did}]},
    ]
    post = _create_post(
        env,
        acct,
        text,
        facets=facets,
        embed={
            "$type": "app.bsky.embed.recordWithMedia",
            "record": {"record": {"uri": quoted["uri"], "cid": quoted["cid"]}},
            "media": {"$type": "app.bsky.embed.images", "images": imgs},
        },
    )
    posts = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [post["uri"]]}, expected_status=200).require_json()["posts"]
    assert len(posts) == 1
    embed = posts[0].get("embed") or {}
    assert embed.get("$type") == "app.bsky.embed.recordWithMedia#view"
    media_imgs = (embed.get("media") or {}).get("images") or []
    assert len(media_imgs) == 4 and all(im.get("alt", "").startswith("Gallery alt ") for im in media_imgs)
    rec_view = (embed.get("record") or {}).get("record") or {}
    assert rec_view.get("$type") == "app.bsky.embed.record#viewRecord" and rec_view.get("uri") == quoted["uri"]
    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": post["uri"], "depth": 2}, expected_status=200).require_json()["thread"]
    assert len(((th.get("post") or {}).get("record") or {}).get("facets") or []) == 2


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-09",
    tier=3,
    features=("BSKY-F06", "BSKY-F08"),
    modes=("local", "live"),
    description="getServiceAuth ES256K/ES256 JWT pairs with atproto-proxy getTimeline and monotonic RAW Atproto-Repo-Rev",
)
def test_t3_pair_09_service_auth_jwt_and_pds_proxy_raw_overlay(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair09")
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": acct.did}, expected_status=200).require_json()
    mk = _extract_atproto_multikey(desc.get("didDoc") or acct.did_doc or {})
    srv_did = env.get_server_did_doc()["id"]
    aud = f"{srv_did}#bsky_appview"
    lxm = "app.bsky.feed.getTimeline"
    svc_tok = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": aud, "lxm": lxm, "exp": int(time.time()) + 300},
        auth=acct,
        expected_status=200,
    ).require_json()["token"]
    hdr, pay = env.verify_jwt(
        svc_tok,
        expected_alg=("ES256K", "ES256"),
        expected_iss=acct.did,
        expected_aud=aud,
        expected_lxm=lxm,
        max_ttl_secs=3600,
        multikey=mk,
    )
    assert hdr["alg"] in ("ES256K", "ES256") and pay["aud"] == aud

    marker = f"raw-proxy-{secrets.token_hex(4)}"
    created = _create_post(env, acct, marker)
    commit_rev = (created.get("commit") or {}).get("rev", "")
    tl = env.xrpc_get(
        "app.bsky.feed.getTimeline",
        params={"limit": 10},
        auth=acct,
        headers={"atproto-proxy": aud},
        expected_status=200,
    )
    feed_uris = [(it.get("post") or {}).get("uri") for it in (tl.require_json().get("feed") or [])]
    assert created["uri"] in feed_uris
    rev_hdr = tl.header("atproto-repo-rev", "") or ""
    assert TID_RE.fullmatch(rev_hdr) and (not commit_rev or rev_hdr >= commit_rev)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-10",
    tier=3,
    features=("BSKY-F07", "BSKY-F08"),
    modes=("local", "live"),
    description="uploadBlob + createRecord pairs sandboxed getBlob headers with 2-item DRISL-CBOR subscribeRepos delivery",
)
def test_t3_pair_10_blob_upload_csp_and_cbor_firehose_stream(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair10")
    blob = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    blob_cid = blob["ref"]["$link"]
    with env.ws_connect("/xrpc/com.atproto.sync.subscribeRepos", timeout=5.0) as ws:
        post = _create_post(
            env,
            acct,
            "blob plus firehose",
            embed={"$type": "app.bsky.embed.images", "images": [{"alt": "px", "image": blob}]},
        )
        matched = None
        for _ in range(20):
            hdr, body = recv_cbor_firehose_frame(ws, timeout=4.0)
            if hdr.get("op") == 1 and hdr.get("t") == "#commit" and body.get("repo") == acct.did:
                matched = body
                break
        assert matched is not None
        car = env.verify_car_v1(matched["blocks"], verify_cids=True, strict_cbor=True)
        assert post["cid"] in car.blocks

    got_blob = env.xrpc_get(
        "com.atproto.sync.getBlob", params={"did": acct.did, "cid": blob_cid}, expected_status=200
    )
    assert got_blob.body == MINIMAL_PNG_1X1
    csp = got_blob.header("content-security-policy", "") or ""
    assert "default-src 'none'" in csp and "sandbox" in csp
    assert (got_blob.header("x-content-type-options", "") or "").lower() == "nosniff"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-11",
    tier=3,
    features=("BSKY-F08", "BSKY-F10", "BSKY-F31"),
    modes=("local", "live"),
    description="PDS health/well-known/tls-check align with infra/bluesky-pds Caddy kit, Cargo.toml >=2.2.0, and deploy-backend.yml",
)
def test_t3_pair_11_pds_well_known_deployment_kit_and_release_wiring(env: BlueskyE2EEnv) -> None:
    health = env.http_request("GET", "/xrpc/_health")
    assert health.status == 200 and isinstance(health.require_json().get("version"), str)
    oauth = env.http_request("GET", "/.well-known/oauth-protected-resource")
    assert oauth.status == 200 and isinstance(oauth.require_json(), dict)
    host_only = urllib.parse.urlsplit(env.base_url).hostname or "localhost"
    tls_ok = env.http_request("GET", "/tls-check", params={"domain": host_only})
    assert tls_ok.status == 200

    compose_txt = env.check_artifact("infra/bluesky-pds/compose.yaml").read_text(encoding="utf-8")
    caddy_path = env.check_artifact("infra/bluesky-pds").joinpath("Caddyfile")
    kit_txt = compose_txt + ("\n" + caddy_path.read_text(encoding="utf-8") if caddy_path.is_file() else "")
    assert "/tls-check" in kit_txt and "on_demand" in kit_txt.lower()
    df_txt = env.check_artifact("infra/bluesky-pds/Dockerfile").read_text(encoding="utf-8")
    assert "cargo build" in df_txt and "FROM node" not in df_txt

    cargo_txt = env.check_artifact("Cargo.toml").read_text(encoding="utf-8")
    assert _parse_workspace_version(cargo_txt) >= (2, 2, 0)
    deploy_txt = env.check_artifact(".github/workflows/deploy-backend.yml").read_text(encoding="utf-8")
    for crate in ("atproto_core", "atproto_pds", "atproto_relay", "bsky_appview", "bsky_feedgen", "bsky_ozone"):
        assert crate in deploy_txt, f"deploy-backend.yml missing crate path filter for {crate}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-12",
    tier=3,
    features=("BSKY-F09", "BSKY-F10"),
    modes=("local",),
    description="requestCrawl (matching pdsadmin kit) populates Relay listHosts/getHostStatus/listRepos and getRepo redirect",
)
def test_t3_pair_12_relay_crawl_and_self_hosted_pdsadmin_contract(env: BlueskyE2EEnv) -> None:
    kit_dir = env.check_artifact("infra/bluesky-pds")
    sample_env = env.check_artifact("infra/bluesky-pds/sample.env").read_text(encoding="utf-8")
    assert "PDS_CRAWLERS=" in sample_env and "PDS_HOSTNAME=" in sample_env
    acct = env.create_pds_account(prefix="pair12")
    _create_post(env, acct, "crawled pds record")
    host_only = urllib.parse.urlsplit(env.base_url).hostname or "localhost"
    env.xrpc_post("com.atproto.sync.requestCrawl", {"hostname": host_only}, expected_status=200)
    hosts = env.xrpc_get("com.atproto.sync.listHosts", expected_status=200).require_json()["hosts"]
    assert any(h.get("hostname") == host_only for h in hosts)
    st = env.xrpc_get("com.atproto.sync.getHostStatus", params={"hostname": host_only}, expected_status=200).require_json()
    assert st.get("hostname") == host_only and st.get("status") in ("active", "idle")
    repos = env.xrpc_get("com.atproto.sync.listRepos", expected_status=200).require_json()["repos"]
    assert any(r.get("did") == acct.did for r in repos)
    repo_resp = env.xrpc_get("com.atproto.sync.getRepo", params={"did": acct.did})
    assert repo_resp.status in (200, 302, 307)
    if repo_resp.status in (302, 307):
        assert isinstance(repo_resp.header("location"), str) and "/xrpc/com.atproto.sync.getRepo" in (repo_resp.header("location") or "")
    else:
        assert len(env.verify_car_v1(repo_resp.body).roots) >= 1
    assert any(kit_dir.rglob("*crawl*")) or (kit_dir / "pdsadmin").exists()


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-13",
    tier=3,
    features=("BSKY-F09", "BSKY-F11"),
    modes=("local", "live"),
    description="Jetstream /subscribe options_update streams image post into AppView Tantivy BM25 search and /img/ proxy",
)
def test_t3_pair_13_jetstream_filtered_stream_to_appview_search_and_thumb(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair13")
    blob = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    tok = f"jetstream_bm25_{secrets.token_hex(4)}"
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
            f"Indexed via Jetstream {tok}",
            embed={"$type": "app.bsky.embed.images", "images": [{"alt": "js-thumb", "image": blob}]},
        )
        evt = json.loads(ws.recv_frame(timeout=4.0).payload.decode("utf-8"))
        assert evt.get("kind") == "commit" and evt.get("did") == acct.did
        assert (evt.get("commit") or {}).get("collection") == "app.bsky.feed.post"

    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()["posts"]
    matched = [p for p in sp if p.get("uri") == post["uri"]]
    assert len(matched) == 1
    thumb_url = ((matched[0].get("embed") or {}).get("images") or [{}])[0].get("thumb", "")
    assert isinstance(thumb_url, str) and thumb_url
    thumb = env.http_request("GET", thumb_url)
    assert thumb.status == 200 and (thumb.header("content-type", "") or "").lower().startswith("image/")


# ============================================================================
# PAIR-14 .. PAIR-20: AppView Hydration, Safety Gates, FeedGen, Ozone & Bots
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-14",
    tier=3,
    features=("BSKY-F11", "BSKY-F12"),
    modes=("local", "live"),
    description="AppView indexing across posts/likes/reposts/follows/bookmarks hydrates search, timeline, notifications, and viewer flags",
)
def test_t3_pair_14_appview_indexer_to_five_hydrated_xrpc_surfaces(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="pair14a")
    b = env.create_pds_account(prefix="pair14b")
    tok = f"idx5surf_{secrets.token_hex(4)}"
    post = _create_post(env, a, f"Indexed multi-surface post {tok}")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.graph.follow", "record": {"$type": "app.bsky.graph.follow", "subject": a.did, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.repost", "record": {"$type": "app.bsky.feed.repost", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    env.xrpc_post("app.bsky.bookmark.createBookmark", {"uri": post["uri"], "cid": post["cid"]}, auth=b, expected_status=200)

    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, auth=b, expected_status=200).require_json()["posts"]
    assert any(p.get("uri") == post["uri"] for p in sp)
    ta = env.xrpc_get("app.bsky.actor.searchActorsTypeahead", params={"q": a.handle.split(".")[0]}, expected_status=200).require_json()["actors"]
    assert any(act.get("did") == a.did for act in ta)
    tl_resp = env.xrpc_get("app.bsky.feed.getTimeline", params={"limit": 20}, auth=b, expected_status=200)
    tl_posts = [it.get("post") or {} for it in (tl_resp.require_json().get("feed") or []) if (it.get("post") or {}).get("uri") == post["uri"]]
    assert len(tl_posts) == 1
    viewer = tl_posts[0].get("viewer") or {}
    assert bool(viewer.get("like")) and bool(viewer.get("repost"))
    notifs = env.xrpc_get("app.bsky.notification.getGroupedNotifications", auth=a, expected_status=200).require_json()
    assert len(notifs.get("notifications") or []) >= 1
    bms = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=b, expected_status=200).require_json()["bookmarks"]
    assert any((bm.get("subject") or {}).get("uri") == post["uri"] or (bm.get("item") or {}).get("uri") == post["uri"] for bm in bms)
    env.xrpc_post("app.bsky.bookmark.deleteBookmark", {"uri": post["uri"]}, auth=b, expected_status=200)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-15",
    tier=3,
    features=("BSKY-F12", "BSKY-F13"),
    modes=("local", "live"),
    description="Thread hydration enforces rkey-bound threadgate (#followerRule + hiddenReplies), postgate detach, and block together",
)
def test_t3_pair_15_thread_hydration_and_combined_safety_gates(env: BlueskyE2EEnv) -> None:
    author = env.create_pds_account(prefix="pair15a")
    outsider = env.create_pds_account(prefix="pair15b")
    troll = env.create_pds_account(prefix="pair15c")
    root = _create_post(env, author, "combined safety gates root")
    rkey = root["uri"].rsplit("/", 1)[-1]
    hidden_rep = _create_post(
        env, outsider, "reply to hide", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    troll_rep = _create_post(
        env, troll, "blocked troll reply", reply={"root": {"uri": root["uri"], "cid": root["cid"]}, "parent": {"uri": root["uri"], "cid": root["cid"]}}
    )
    quote = _create_post(
        env, outsider, "quote to detach", embed={"$type": "app.bsky.embed.record", "record": {"uri": root["uri"], "cid": root["cid"]}}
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
                "hiddenReplies": [hidden_rep["uri"]],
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

    th_out = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": root["uri"], "depth": 4}, auth=outsider, expected_status=200).require_json()["thread"]
    assert ((th_out.get("post") or {}).get("viewer") or {}).get("replyDisabled") is True
    visible_uris = [(r.get("post") or {}).get("uri") for r in (th_out.get("replies") or [])]
    assert hidden_rep["uri"] not in visible_uris
    th_troll = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": troll_rep["uri"], "parentHeight": 4}, auth=author, expected_status=200).require_json()["thread"]
    assert th_troll.get("$type") == "app.bsky.feed.defs#blockedPost"
    qv = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": [quote["uri"]]}, auth=outsider, expected_status=200).require_json()["posts"][0]
    assert ((qv.get("embed") or {}).get("record") or {}).get("$type") == "app.bsky.embed.record#viewDetached"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-16",
    tier=3,
    features=("BSKY-F13", "BSKY-F15"),
    modes=("local", "live"),
    description="Ozone !warn and !takedown labels interact with RFC-9651 atproto-accept-labelers (<did>, ;redact, empty, invalid)",
)
def test_t3_pair_16_safety_gates_rfc9651_and_ozone_takedown_redaction(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair16")
    post = _create_post(env, acct, "labeler header negotiation subject")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()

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
    r_warn = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [post["uri"]]},
        headers={"atproto-accept-labelers": ozone_did},
        expected_status=200,
    )
    warn_labels = (r_warn.require_json()["posts"][0]).get("labels") or []
    assert any(lb.get("val") == "!warn" and env.verify_signed_label(lb, label_mk) for lb in warn_labels)
    assert any(d == ozone_did for d, _ in parse_accept_labelers(r_warn.header("atproto-content-labelers", "") or ""))

    r_empty = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [post["uri"]]},
        headers={"atproto-accept-labelers": ""},
        expected_status=200,
    ).require_json()["posts"][0]
    assert len(r_empty.get("labels") or []) == 0

    bad_hdr = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [post["uri"]]},
        headers={"atproto-accept-labelers": "not-a-valid-did;;;===="},
    )
    assert bad_hdr.status == 400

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
    r_redact = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [post["uri"]]},
        headers={"atproto-accept-labelers": f"{ozone_did};redact"},
        expected_status=200,
    ).require_json()["posts"]
    assert all(p.get("uri") != post["uri"] for p in r_redact)

    # Clean up emitted labels via signed negation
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


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-17",
    tier=3,
    features=("BSKY-F11", "BSKY-F14"),
    modes=("local", "live"),
    description="AppView indexed posts power FeedGen #bsky_fg skeleton with service JWT, getFeed hydration, and sendInteractions",
)
def test_t3_pair_17_appview_indexer_to_feedgen_skeleton_and_interactions(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="pair17a")
    b = env.create_pds_account(prefix="pair17b")
    post = _create_post(env, a, "high engagement feedgen candidate #atproto")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.like", "record": {"$type": "app.bsky.feed.like", "subject": {"uri": post["uri"], "cid": post["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    doc = env.get_server_did_doc()
    assert any(str(s.get("id", "")).endswith("#bsky_fg") for s in (doc.get("service") or []))
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    discover_uri = next(f["uri"] for f in desc["feeds"] if "discover" in f["uri"])
    svc_jwt = env.xrpc_get(
        "com.atproto.server.getServiceAuth",
        params={"aud": f"{desc['did']}#bsky_fg", "lxm": "app.bsky.feed.getFeedSkeleton", "exp": int(time.time()) + 180},
        auth=b,
        expected_status=200,
    ).require_json()["token"]
    skel = env.xrpc_get(
        "app.bsky.feed.getFeedSkeleton", params={"feed": discover_uri, "limit": 10}, token=svc_jwt, expected_status=200
    ).require_json()
    skel_uris = [item["post"] for item in (skel.get("feed") or [])]
    assert len(skel_uris) >= 1 and all(AT_URI_RE.fullmatch(u) for u in skel_uris)

    hyd = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": discover_uri, "limit": 10}, auth=b, expected_status=200).require_json()
    hyd_uris = [(it.get("post") or {}).get("uri") for it in (hyd.get("feed") or [])]
    assert any(u in hyd_uris for u in skel_uris)
    inter = env.xrpc_post(
        "app.bsky.feed.sendInteractions",
        {"interactions": [{"item": post["uri"], "event": "app.bsky.feed.defs#interactionLike", "feedContext": "discover:v1"}]},
        auth=b,
        expected_status=200,
    )
    assert inter.status == 200


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-18",
    tier=3,
    features=("BSKY-F14", "BSKY-F18"),
    modes=("local", "live"),
    description="AI Bot registers custom feed generator and cross-posts creation surfaced in both Bot Showcase and custom feed",
)
def test_t3_pair_18_feedgen_and_ai_bot_custom_feed_creation_crosspost(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="pair18")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    srv_did = env.get_server_did_doc()["id"]
    tag = f"botcurated{secrets.token_hex(3)}"

    ap = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "pair18-fg", "privileged": False},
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
            "rkey": f"bot-{tag}",
            "record": {"$type": "app.bsky.feed.generator", "did": srv_did, "displayName": f"AI Picks #{tag}", "createdAt": _iso_now()},
        },
        token=b_jwt,
        expected_status=200,
    ).require_json()
    item = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": bot_did,
            "collection": "app.fabushi.creation.item",
            "record": {
                "$type": "app.fabushi.creation.item",
                "kind": "music",
                "title": f"Synth Track #{tag}",
                "summary": f"AI composed soundtrack #{tag}",
                "createdAt": _iso_now(),
            },
        },
        token=b_jwt,
        expected_status=200,
    ).require_json()
    xpost = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": bot_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": f"New AI music creation #{tag}",
                "tags": [tag],
                "embed": {
                    "$type": "app.bsky.embed.external",
                    "external": {"uri": f"https://connect.ombhrum.com/creations/{item['uri'].rsplit('/', 1)[-1]}", "title": f"Synth Track #{tag}", "description": "AI Creation"},
                },
                "createdAt": _iso_now(),
            },
        },
        token=b_jwt,
        expected_status=200,
    ).require_json()

    actor_feeds = env.xrpc_get("app.bsky.feed.getActorFeeds", params={"actor": bot_did}, expected_status=200).require_json()["feeds"]
    assert any(f.get("uri") == fg["uri"] for f in actor_feeds)
    custom_feed = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": fg["uri"], "limit": 10}, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == xpost["uri"] for it in custom_feed)
    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    bot_showcase_uri = next(f["uri"] for f in desc["feeds"] if "bot-showcase" in f["uri"])
    bs_feed = env.xrpc_get("app.bsky.feed.getFeed", params={"feed": bot_showcase_uri, "limit": 20}, expected_status=200).require_json()["feed"]
    assert any((it.get("post") or {}).get("uri") == xpost["uri"] for it in bs_feed)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-19",
    tier=3,
    features=("BSKY-F15", "BSKY-F18"),
    modes=("local", "live"),
    description="AI-Bot AutoMod flags spam post via Jetstream with modTool audit trail and signed label; human mod negates cleanly",
)
def test_t3_pair_19_ozone_and_ai_bot_automod_override_lifecycle(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="pair19")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    spam_post = _create_post(
        env,
        acct,
        "FREE CRYPTO SCAM CLICK NOW http://phishing-e2e.invalid/steal-keys #automod-test-spam",
    )
    bot_ev = None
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
            bot_ev = evs[0]
            break
        time.sleep(0.3)
    assert bot_ev is not None and isinstance(bot_ev.get("modTool"), dict)
    assert isinstance((bot_ev.get("modTool") or {}).get("name"), str)

    labels = env.xrpc_get("com.atproto.label.queryLabels", params={"uriPatterns": [spam_post["uri"]]}, expected_status=200).require_json()["labels"]
    active = [lb for lb in labels if lb.get("neg") is not True]
    assert len(active) >= 1 and env.verify_signed_label(active[-1], label_mk) is True
    flagged_val = active[-1]["val"]

    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": [], "negateLabelVals": [flagged_val]},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": spam_post["uri"], "cid": spam_post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    after_labels = env.xrpc_get("com.atproto.label.queryLabels", params={"uriPatterns": [spam_post["uri"]]}, expected_status=200).require_json()["labels"]
    neg_matches = [lb for lb in after_labels if lb.get("val") == flagged_val and lb.get("neg") is True]
    assert len(neg_matches) >= 1 and env.verify_signed_label(neg_matches[-1], label_mk) is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-20",
    tier=3,
    features=("BSKY-F16", "BSKY-F17"),
    modes=("local", "live"),
    description="Unified server /api/v1/status & /xrpc fallback pair with automatic AI Bot DID, K-256 MST, 'bot' label, and declaration",
)
def test_t3_pair_20_unified_server_routing_and_bot_auto_provisioning(env: BlueskyE2EEnv) -> None:
    status_data = env.http_request("GET", "/api/v1/status").require_json()
    caps = set(status_data.get("capabilities") or [])
    assert status_data.get("status") == "healthy"
    assert ("atproto" in caps) and ("bluesky" in caps)
    unk = env.http_request("GET", "/xrpc/com.atproto.unknown.pair20NoMethod")
    assert unk.status in (400, 501)
    assert isinstance(unk.require_json().get("error"), str)

    human, bot = env.create_human_and_bot(prefix="pair20", autonomy="mention_only", capabilities=["chat", "review"])
    human_did = human.did or _resolve_actor_did(env, human.actor_id, human.token)
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    assert DID_RE.fullmatch(bot_did) and bot_did != human_did
    desc = env.xrpc_get("com.atproto.repo.describeRepo", params={"repo": bot_did}, expected_status=200).require_json()
    mk = _extract_atproto_multikey(desc.get("didDoc") or {})
    car = env.verify_car_v1(env.xrpc_get("com.atproto.sync.getRepo", params={"did": bot_did}, expected_status=200).body)
    verify_commit_v3(decode_drisl(car.blocks[car.roots[0].to_str()], strict=True), expected_did=bot_did, multikey=mk)
    prof = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": bot_did, "collection": "app.bsky.actor.profile", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    assert "bot" in [v.get("val") for v in ((prof.get("labels") or {}).get("values") or [])]
    decl = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": bot_did, "collection": "app.fabushi.bot.declaration", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    assert decl.get("ownerDid") == human_did and decl.get("maxLoopHops") == 5


# ============================================================================
# PAIR-21 .. PAIR-26: Single-Source Bot/REST/Hermes Parity & Desktop Core Pairs
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-21",
    tier=3,
    features=("BSKY-F16", "BSKY-F19"),
    modes=("local", "live"),
    description="Single source of truth: Bot API, XRPC, legacy REST, and WS CommunityEvent all reflect signed ATProto MST records",
)
def test_t3_pair_21_unified_server_and_zero_split_brain_legacy_bot_parity(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="pair21")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    m_bot = f"bot-ssot-{secrets.token_hex(4)}"
    m_xrpc = f"xrpc-ssot-{secrets.token_hex(4)}"

    with env.ws_connect(f"/api/v1/ws?token={urllib.parse.quote(human.token)}", timeout=5.0) as leg_ws:
        r_bot = env.bot_api_call(bot.bot_token, "community.createPost", {"text": m_bot}, route_style="split")
        assert r_bot.status == 200 and r_bot.require_json().get("ok") is True
        saw_ws = False
        deadline = time.monotonic() + 4.0
        while time.monotonic() < deadline:
            try:
                fr = leg_ws.recv_frame(timeout=0.8)
            except WsTimeoutError:
                break
            if fr.opcode == 0x1:
                txt = fr.payload.decode("utf-8", errors="ignore")
                if "CommunityEvent" in txt or m_bot in txt:
                    saw_ws = True
                    break
        assert saw_ws is True

    af = env.xrpc_get("app.bsky.feed.getAuthorFeed", params={"actor": bot_did, "limit": 10}, expected_status=200).require_json()["feed"]
    assert any(m_bot in (((it.get("post") or {}).get("record") or {}).get("text", "")) for it in af)
    leg_feed = env.rest_request("GET", "/api/v1/community/feed", bearer=human.token)
    assert leg_feed.status == 200 and m_bot in leg_feed.text()

    pds_u = env.create_pds_account(prefix="pair21u")
    _create_post(env, pds_u, m_xrpc)
    bot_srch = env.bot_api_call(bot.bot_token, "community.search", {"query": m_xrpc}, route_style="concat")
    assert bot_srch.status == 200 and bot_srch.require_json().get("ok") is True and m_xrpc in bot_srch.text()


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-22",
    tier=3,
    features=("BSKY-F17", "BSKY-F18"),
    modes=("local", "live"),
    description="3-mode bot auth pairs with Jetstream @mention wake, 5-hop BotLoopGuard halt, echo filter, and threadgate compliance",
)
def test_t3_pair_22_bot_auth_modes_and_jetstream_loop_guard_compliance(env: BlueskyE2EEnv) -> None:
    human, bot_a = env.create_human_and_bot(prefix="pair22a", autonomy="mention_only")
    bot_b = env.create_bot_actor(human, prefix="pair22b", autonomy="mention_only")
    bot_a_did = bot_a.did or _resolve_actor_did(env, bot_a.actor_id, human.token)

    # Act-As-Bot root post + 5 alternating bot hops -> 6th blocked by BotLoopGuard
    act_as_post = env.rest_request(
        "POST",
        "/api/v1/community/posts",
        payload={"body": "Bot A thread via ActAsOwnedActor"},
        bearer=human.token,
        act_as_actor_id=bot_a.actor_id,
    )
    assert act_as_post.status in (200, 201)
    post_obj = act_as_post.require_json().get("post") or act_as_post.require_json()
    post_id = post_obj["post_id"]
    for hop in range(5):
        tok = bot_b.bot_token if hop % 2 == 0 else bot_a.bot_token
        r = env.bot_api_call(tok, "community.createComment", {"post_id": post_id, "text": f"unique debate turn {hop + 1} {secrets.token_hex(2)}"})
        assert r.status == 200 and r.require_json().get("ok") is True
    r6 = env.bot_api_call(bot_b.bot_token, "community.createComment", {"post_id": post_id, "text": "blocked sixth consecutive bot hop"})
    assert r6.status == 400 and r6.require_json().get("ok") is False

    # Threadgate allow:[] prevents autonomous @mention bot reply
    poster = env.create_pds_account(prefix="pair22g")
    txt = f"Closed thread mentioning @{bot_a.handle}"
    gated = _create_post(
        env,
        poster,
        txt,
        facets=[{"index": facet_byte_slice(txt, f"@{bot_a.handle}"), "features": [{"$type": "app.bsky.richtext.facet#mention", "did": bot_a_did}]}],
    )
    rkey = gated["uri"].rsplit("/", 1)[-1]
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": poster.did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": rkey,
            "record": {"$type": "app.bsky.feed.threadgate", "post": gated["uri"], "allow": [], "createdAt": _iso_now()},
        },
        auth=poster,
        expected_status=200,
    )
    time.sleep(1.5)
    th = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": gated["uri"], "depth": 3}, expected_status=200).require_json()["thread"]
    replier_dids = [((r.get("post") or {}).get("author") or {}).get("did") for r in (th.get("replies") or [])]
    assert bot_a_did not in replier_dids


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-23",
    tier=3,
    features=("BSKY-F17", "BSKY-F19"),
    modes=("local", "live"),
    description="Provisioned AI Bot executes Bot API create/quote/like/search with 'bot' label and non-owner Act-As-Bot fails 403",
)
def test_t3_pair_23_bot_identity_bot_api_and_non_owner_impersonation_403(env: BlueskyE2EEnv) -> None:
    owner, bot = env.create_human_and_bot(prefix="pair23o")
    intruder = env.register_legacy_user(prefix="pair23i")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, owner.token)
    tok = f"botquote_{secrets.token_hex(4)}"

    root_r = env.bot_api_call(bot.bot_token, "community.createPost", {"text": f"Origin {tok}"})
    assert root_r.status == 200 and root_r.require_json().get("ok") is True
    root_id = root_r.require_json()["result"]["post_id"]
    q_r = env.bot_api_call(bot.bot_token, "community.quotePost", {"quoted_post_id": root_id, "text": f"Quote {tok}"})
    l_r = env.bot_api_call(bot.bot_token, "community.like", {"post_id": root_id})
    s_r = env.bot_api_call(bot.bot_token, "community.search", {"query": tok})
    assert all(r.status == 200 and r.require_json().get("ok") is True for r in (q_r, l_r, s_r))

    prof = env.xrpc_get("app.bsky.actor.getProfile", params={"actor": bot_did}, expected_status=200).require_json()
    assert "bot" in {lb.get("val") for lb in (prof.get("labels") or [])}

    spoof = env.rest_request(
        "POST",
        "/api/v1/community/posts",
        payload={"body": "unauthorized bot spoof"},
        bearer=intruder.token,
        act_as_actor_id=bot.actor_id,
    )
    assert spoof.status == 403


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-24",
    tier=3,
    features=("BSKY-F20", "BSKY-F21", "BSKY-F30"),
    modes=("local",),
    description="Client ATProto SDK integrates with Bluesky 3-col ALF Light/Dim/Dark shell, ProfileCard switcher, and 27 shell bridges",
)
def test_t3_pair_24_client_sdk_alf_desktop_shell_and_27_compat_bridges(env: BlueskyE2EEnv) -> None:
    cli_res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_act_as_bot_and_service_auth_bridge",
        min_passed=1,
    )
    assert cli_res.total_passed >= 1 and not cli_res.failed_tests

    shell = env.probe_ui_section("theme_shell")
    assert shell["light"]["bg"].upper() == "#FFFFFF"
    assert shell["dim"]["bg"].upper() == "#151D28"
    assert shell["dark"]["bg"].upper() == "#000000"
    assert shell["left_nav"]["has_human_bot_switcher"] is True
    assert shell["left_nav"]["profile_card_avatar_px"] == 48
    assert shell["host_shell"]["page_rail_width_px"] == 52
    assert shell["host_shell"]["mounted_inside_inset_card"] is True
    assert shell["host_shell"]["legacy_blue_pill_count"] == 0

    compat = env.probe_ui_section("settings_bot_studio_compat")
    assert compat["shell_bridge_methods_verified_count"] == 27
    assert compat["compute_community_hub_legacy_blue_count"] == 0
    assert compat["allow_dead_code_count"] == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-25",
    tier=3,
    features=("BSKY-F20", "BSKY-F22"),
    modes=("local",),
    description="Client SDK timeline/feed/offline SQLite fallback pairs with Home 600px sticky TabBar, LoadLatestBtn, and empty recovery",
)
def test_t3_pair_25_client_sdk_offline_fallback_and_home_tabbar(env: BlueskyE2EEnv) -> None:
    cli_appview = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_appview_feed_thread_profile_and_ozone_client",
        min_passed=1,
    )
    cli_offline = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_offline_sqlite_fallback_and_connect_base_url",
        min_passed=1,
    )
    assert cli_appview.total_passed >= 1 and cli_offline.total_passed >= 1

    home = env.probe_ui_section("home_feeds")
    assert home["butterfly_size_px"] == 28
    assert home["tab_bar_width_px"] == 600 and home["active_underline_px"] == 3
    assert "Following" in home["default_tabs"] and "Discover" in home["default_tabs"]
    assert home["load_latest_btn_px"] == 42 and home["pagination_cursor_advanced"] is True
    recovery = env.probe_ui_scenario("f22_empty_saved_feeds", "home_feeds")
    assert recovery["empty_saved_feeds_recovery_restores"] == ["Following", "Discover"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-26",
    tier=3,
    features=("BSKY-F21", "BSKY-F23"),
    modes=("local",),
    description="ALF Light/Dim/Dark theme tokens align with PostFeedItem accents, 10 ATProto embeds, and ContentHider shields",
)
def test_t3_pair_26_alf_theme_tokens_and_post_feed_item_embeds(env: BlueskyE2EEnv) -> None:
    shell = env.probe_ui_section("theme_shell")
    card = env.probe_ui_section("post_card")
    accents = shell["accents"]
    assert accents["like"].upper() == "#EC4899"
    assert accents["repost"].upper() == "#09B35E"
    assert accents["labeler_purple"].upper() == "#6900FF"
    assert shell["host_shell"]["alf_blues_flagged_legacy"] == 0
    assert shell["host_shell"]["telegram_blues_flagged_legacy"] == 4

    assert card["controls"]["like_hex"].upper() == accents["like"].upper()
    assert card["avatar_px"] == 42 and card["thread_line_px"] == 2
    expected_embeds = {
        "images", "gallery", "external", "video", "record",
        "recordWithMedia", "feed", "list", "starter_pack", "placeholders",
    }
    assert expected_embeds.issubset(set(card["supported_embed_types"]))
    assert card["content_hider"]["overridable_toggles_show"] is True
    no_ov = env.probe_ui_scenario("f23_no_override_label", "post_card")
    assert no_ov["content_hider"]["no_override_hides_show_and_opens_details"] is True


# ============================================================================
# PAIR-27 .. PAIR-32: Feed->Thread->Compose->Profile->Search->Ozone->Live Prod
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-27",
    tier=3,
    features=("BSKY-F22", "BSKY-F24"),
    modes=("local", "live"),
    description="Feed repost+quote counts match split ThreadItemAnchor counts and home_feeds/post_thread UI contracts align",
)
def test_t3_pair_27_home_feed_stream_to_post_thread_anchor_counts(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="pair27a")
    b = env.create_pds_account(prefix="pair27b")
    root = _create_post(env, a, "feed to thread consistency root")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": b.did, "collection": "app.bsky.feed.repost", "record": {"$type": "app.bsky.feed.repost", "subject": {"uri": root["uri"], "cid": root["cid"]}, "createdAt": _iso_now()}},
        auth=b,
        expected_status=200,
    )
    _create_post(
        env, b, "quote for split count", embed={"$type": "app.bsky.embed.record", "record": {"uri": root["uri"], "cid": root["cid"]}}
    )
    af = env.xrpc_get("app.bsky.feed.getAuthorFeed", params={"actor": a.did, "limit": 10}, expected_status=200).require_json()["feed"]
    feed_post = next(it["post"] for it in af if (it.get("post") or {}).get("uri") == root["uri"])
    th_post = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": root["uri"], "depth": 4}, expected_status=200).require_json()["thread"]["post"]
    feed_combined = int(feed_post.get("repostCount", 0)) + int(feed_post.get("quoteCount", 0))
    assert feed_combined == int(th_post.get("repostCount", 0)) + int(th_post.get("quoteCount", 0))
    assert int(th_post.get("repostCount", 0)) >= 1 and int(th_post.get("quoteCount", 0)) >= 1

    home = env.probe_ui_section("home_feeds")
    thread_ui = env.probe_ui_section("post_thread")
    assert home["has_live_firehose_banner"] is True
    assert thread_ui["split_repost_and_quote_counts"] is True
    assert thread_ui["who_can_reply_badge_visible"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-28",
    tier=3,
    features=("BSKY-F23", "BSKY-F25"),
    modes=("local",),
    description="Multi-post Composer (4 ALT images, graphic-media self-label, Threadgate, Act-As-Bot) aligns with PostFeedItem UI",
)
def test_t3_pair_28_composer_thread_self_labels_and_post_card_rendering(env: BlueskyE2EEnv) -> None:
    comp = env.probe_ui_section("composer")
    card = env.probe_ui_section("post_card")
    assert comp["max_graphemes"] == 300 and comp["max_gallery_images"] == 4
    assert comp["max_alt_text"] == 2000 and comp["fifth_image_rejected"] is True
    assert "graphic-media" in comp["self_label_values"]
    assert comp["bot_tools"]["act_as_bot"] is True and comp["bot_tools"]["co_draft"] is True
    assert str(comp["multi_post_thread_numbering"]).startswith("1/")

    assert card["image_grid_layouts"] == [1, 2, 3, 4] and card["alt_badge_visible"] is True
    assert card["has_verified_and_bot_badge"] is True and card["has_bot_model_role_pill"] is True
    assert card["controls"]["reply_disabled_opacity"] == 0.6
    assert card["content_hider"]["overridable_toggles_show"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-29",
    tier=3,
    features=("BSKY-F24", "BSKY-F26"),
    modes=("local",),
    description="PostThread author/mention navigation pairs with Standard, Labeler (20-cap), and AI Bot ProfileScreen + DM bridge",
)
def test_t3_pair_29_post_thread_navigation_to_profile_and_bot_dm_bridge(env: BlueskyE2EEnv) -> None:
    thread_ui = env.probe_ui_section("post_thread")
    prof = env.probe_ui_section("profile")
    assert thread_ui["linear_avi_px"] == 42 and thread_ui["tree_indent_px"] == 16
    assert thread_ui["tree_avi_px"] == 24 and thread_ui["summon_bot_popover_opens"] is True

    assert prof["banner_height_px"] == 150 and prof["avatar_px"] == 90
    assert prof["avatar_top_px"] == 104 and prof["avatar_left_px"] == 10
    assert prof["labeler_sub_cap"] == 20 and prof["labeler_21st_shows_cant_subscribe"] is True
    assert "Labels" in prof["labeler_tabs"]
    assert "Bot Capabilities & Creations" in prof["bot_tabs"]
    assert prof["chat_with_bot_emits_open_dm"] is True
    assert prof["invalid_handle_badge"] == "⚠Invalid Handle"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-30",
    tier=3,
    features=("BSKY-F25", "BSKY-F27", "BSKY-F28"),
    modes=("local", "live"),
    description="Published faceted @bot post, custom feed, and Starter Pack surface in Search, Notifications, SavedFeeds, and Bookmarks",
)
def test_t3_pair_30_compose_to_search_notifications_saved_feeds_and_bookmarks(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="pair30")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    author = env.create_pds_account(prefix="pair30a")
    srv_did = env.get_server_did_doc()["id"]
    tok = f"discover30_{secrets.token_hex(4)}"

    txt = f"Check out @{bot.handle} #{tok}"
    post = _create_post(
        env,
        author,
        txt,
        tags=[tok],
        facets=[
            {"index": facet_byte_slice(txt, f"@{bot.handle}"), "features": [{"$type": "app.bsky.richtext.facet#mention", "did": bot_did}]},
            {"index": facet_byte_slice(txt, f"#{tok}"), "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": tok}]},
        ],
    )
    fg = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": author.did,
            "collection": "app.bsky.feed.generator",
            "rkey": f"feed-{tok}",
            "record": {"$type": "app.bsky.feed.generator", "did": srv_did, "displayName": f"Feed {tok}", "createdAt": _iso_now()},
        },
        auth=author,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "app.bsky.actor.putPreferences",
        {
            "preferences": [
                {
                    "$type": "app.bsky.actor.defs#savedFeedsPrefV2",
                    "items": [
                        {"id": "following", "type": "timeline", "value": "following", "pinned": True},
                        {"id": "custom30", "type": "feed", "value": fg["uri"], "pinned": True},
                    ],
                }
            ]
        },
        auth=author,
        expected_status=200,
    )
    env.xrpc_post("app.bsky.bookmark.createBookmark", {"uri": post["uri"], "cid": post["cid"]}, auth=author, expected_status=200)

    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()["posts"]
    assert any(p.get("uri") == post["uri"] for p in sp)
    sa = env.xrpc_get("app.bsky.actor.searchActors", params={"q": bot.handle.split(".")[0]}, expected_status=200).require_json()["actors"]
    assert any(a.get("did") == bot_did for a in sa)
    env.xrpc_post("com.atproto.repo.deleteRecord", {"repo": author.did, "collection": "app.bsky.feed.post", "rkey": post["uri"].rsplit("/", 1)[-1]}, auth=author, expected_status=200)
    bms = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=author, expected_status=200).require_json()["bookmarks"]
    assert any((bm.get("item") or {}).get("$type") == "app.bsky.feed.defs#notFoundPost" or (bm.get("subject") or {}).get("uri") == post["uri"] for bm in bms)
    env.xrpc_post("app.bsky.bookmark.deleteBookmark", {"uri": post["uri"]}, auth=author, expected_status=200)

    sn = env.probe_ui_section("search_notifications")
    flpb = env.probe_ui_section("feeds_lists_packs_bookmarks")
    assert sn["search_tabs"] == ["Top", "Latest", "People", "AI Bots", "Feeds", "Starter Packs"]
    assert sn["post_only_filter_tabs"] == ["Top", "Latest"] and sn["lang_filter_preserves_all_tabs"] is True
    assert flpb["bookmark_not_found_graceful_remove"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-31",
    tier=3,
    features=("BSKY-F26", "BSKY-F27", "BSKY-F29"),
    modes=("local", "live"),
    description="Reporting a profile opens Ozone reviewOpen, signed label hydrates on getProfile, and triage RBAC blocks takedown",
)
def test_t3_pair_31_profile_report_ozone_queue_and_rbac_enforcement(env: BlueskyE2EEnv) -> None:
    reporter = env.create_pds_account(prefix="pair31r")
    subject = env.create_pds_account(prefix="pair31s")
    triage_user = env.create_pds_account(prefix="pair31t")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()

    rep = env.xrpc_post(
        "com.atproto.moderation.createReport",
        {
            "reasonType": "com.atproto.moderation.defs#reasonMisleading",
            "reason": "Fake account or bot impersonation test",
            "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": subject.did},
        },
        auth=reporter,
        expected_status=200,
    ).require_json()
    assert rep.get("id") is not None

    env.xrpc_post(
        "tools.ozone.team.addMember",
        {"did": triage_user.did, "role": "tools.ozone.team.defs#roleTriage"},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    triage_td = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventTakedown", "comment": "unauthorized triage takedown"},
            "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": subject.did},
            "createdBy": triage_user.did,
        },
        auth=triage_user,
    )
    assert triage_td.status in (401, 403)

    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": ["impersonation"], "negateLabelVals": []},
            "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": subject.did},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    prof = env.xrpc_get(
        "app.bsky.actor.getProfile",
        params={"actor": subject.did},
        headers={"atproto-accept-labelers": ozone_did},
        expected_status=200,
    ).require_json()
    matched_lbs = [lb for lb in (prof.get("labels") or []) if lb.get("val") == "impersonation"]
    assert len(matched_lbs) >= 1 and env.verify_signed_label(matched_lbs[-1], label_mk) is True

    # Clean up emitted label & triage member
    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventLabel", "createLabelVals": [], "negateLabelVals": ["impersonation"]},
            "subject": {"$type": "com.atproto.admin.defs#repoRef", "did": subject.did},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    env.xrpc_post("tools.ozone.team.deleteMember", {"did": triage_user.did}, token=mod_tok, basic_auth=mod_basic, expected_status=200)

    mod_ui = env.probe_ui_section("moderation_ozone")
    assert mod_ui["report_categories_count"] == 8 and mod_ui["report_includes_fake_bot"] is True
    assert mod_ui["ozone_rbac_triage_cannot_takedown"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T3-PAIR-32",
    tier=3,
    features=("BSKY-F28", "BSKY-F29", "BSKY-F30", "BSKY-F31"),
    modes=("live",),
    description="Live https://connect.ombhrum.com v2.2.0 Ozone/FeedGen parity aligns with desktop studio, 27 bridges, and ledger closure",
)
def test_t3_pair_32_operator_studio_ledger_and_live_production_parity(env: BlueskyE2EEnv) -> None:
    st_resp = env.http_request("GET", f"{env.live_url}/api/v1/status")
    assert st_resp.status == 200
    st = st_resp.require_json()
    assert st.get("status") == "healthy"
    assert _parse_semver(str(st.get("version", ""))) >= (2, 2, 0)
    caps = set(st.get("capabilities") or [])
    assert {"atproto", "bluesky", "community"}.issubset(caps)

    fg_resp = env.http_request("GET", f"{env.live_url}/xrpc/app.bsky.feed.describeFeedGenerator")
    assert fg_resp.status == 200 and len(fg_resp.require_json().get("feeds") or []) >= 1
    oz_resp = env.http_request("GET", f"{env.live_url}/.well-known/ozone-metadata.json")
    assert oz_resp.status == 200 and DID_RE.fullmatch(oz_resp.require_json().get("did", ""))

    flpb = env.probe_ui_section("feeds_lists_packs_bookmarks")
    mod_ui = env.probe_ui_section("moderation_ozone")
    compat = env.probe_ui_section("settings_bot_studio_compat")
    assert flpb["feeds_dir_has_ai_bot_feeds"] is True
    assert mod_ui["ozone_queue_tabs"] == ["Open", "Escalated", "Queued", "Assigned", "Closed"]
    assert compat["shell_bridge_methods_verified_count"] == 27 and compat["allow_dead_code_count"] == 0

    ledger = env.run_script(
        [sys.executable, "-B", "scripts/verify_ledger_closure.py", "--ci-without-upstream", "--skip-cargo"],
        timeout=240,
    )
    out = ledger.stdout + "\n" + ledger.stderr
    assert "Traceback (most recent call last):" not in out
    missing = [m for m in _REQUIRED_LEDGER_MARKERS if m not in out]
    assert not missing, f"verify_ledger_closure.py missing PASS markers: {missing}"
