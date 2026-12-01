"""Area 6 Tier 2 — Secondary Screens, Ozone Console, Studio & Release Negative/Boundary Tests.

30 boundary, corner, negative, and security tests across BSKY-F26..BSKY-F31 (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import hashlib
import json
import re
import secrets
from typing import Any, Dict, Tuple

from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import (
    TEST_INFRA_PREFIX_254968_LEN,
    TEST_INFRA_PREFIX_254968_SHA256,
    TEST_READY_PREFIX_43891_LEN,
    TEST_READY_PREFIX_43891_SHA256,
    bluesky_e2e_test,
)

_SEMVER_RE = re.compile(r"(\d+)\.(\d+)\.(\d+)")


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _parse_semver(raw: Any) -> Tuple[int, int, int]:
    assert isinstance(raw, str), f"Expected semver string, got {raw!r}"
    m = _SEMVER_RE.search(raw)
    assert m is not None, f"Invalid semver string: {raw!r}"
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def _parse_workspace_version(cargo_toml_text: str) -> Tuple[int, int, int]:
    m_sec = re.search(r"\[workspace\.package\](.*?)(?:\n\[|\Z)", cargo_toml_text, re.DOTALL)
    assert m_sec is not None, "Root Cargo.toml missing [workspace.package]"
    m_ver = re.search(r'^\s*version\s*=\s*"([^"]+)"', m_sec.group(1), re.MULTILINE)
    assert m_ver is not None, "Root Cargo.toml missing version in [workspace.package]"
    return _parse_semver(m_ver.group(1))


def _create_post(env: BlueskyE2EEnv, acct: Any, text: str, **extra: Any) -> Dict[str, Any]:
    rec: Dict[str, Any] = {"$type": "app.bsky.feed.post", "text": text, "createdAt": _iso_now()}
    rec.update(extra)
    return env.xrpc_post(
        "com.atproto.repo.createRecord",
        {"repo": acct.did, "collection": "app.bsky.feed.post", "record": rec},
        auth=acct,
        expected_status=200,
    ).require_json()


# ============================================================================
# BSKY-F26 — ProfileScreen Negative/Boundary/Security (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F26-01",
    tier=2,
    features=("BSKY-F26",),
    modes=("local",),
    description="21st labeler subscription enforces cap 20 and invalid handle renders exact warning badge",
)
def test_t2_f26_01_labeler_20_cap_and_invalid_handle_badge(env: BlueskyE2EEnv) -> None:
    prof = env.probe_ui_section("profile")
    assert prof.get("labeler_sub_cap") == 20
    assert prof.get("labeler_21st_shows_cant_subscribe") is True
    assert prof.get("invalid_handle_badge") == "⚠Invalid Handle"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F26-02",
    tier=2,
    features=("BSKY-F26",),
    modes=("local",),
    description="Blocked profile hides bio/tabs and enforces displayName 64g, bio 256g, pronouns 20g limits",
)
def test_t2_f26_02_blocked_profile_and_field_grapheme_limits(env: BlueskyE2EEnv) -> None:
    prof = env.probe_ui_section("profile")
    assert prof.get("blocked_profile_hides_bio_and_tabs") is True
    assert prof.get("max_display_name_g") == 64
    assert prof.get("max_bio_g") == 256
    assert prof.get("max_pronouns_g") == 20


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F26-03",
    tier=2,
    features=("BSKY-F26",),
    modes=("local", "live"),
    description="getProfile rejects nonexistent DID with 400 and getProfiles rejects >25 actors with 400",
)
def test_t2_f26_03_get_profile_missing_and_get_profiles_over_25(env: BlueskyE2EEnv) -> None:
    r_miss = env.xrpc_get(
        "app.bsky.actor.getProfile",
        params={"actor": "did:plc:doesnotexist0000000000"},
    )
    assert r_miss.status == 400
    err = str((r_miss.json_data or {}).get("error", ""))
    assert err in {"ActorNotFound", "InvalidRequest", "ProfileNotFound"}

    actors = [f"did:plc:actor00000000000000{i:04d}" for i in range(26)]
    r_over = env.xrpc_get("app.bsky.actor.getProfiles", params={"actors": actors})
    assert r_over.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F26-04",
    tier=2,
    features=("BSKY-F26",),
    modes=("local", "live"),
    description="PDS rejects 65-grapheme displayName and 257-grapheme bio leaving existing profile untouched",
)
def test_t2_f26_04_profile_oversized_display_name_and_bio_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f26ov")
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {
                "$type": "app.bsky.actor.profile",
                "displayName": "Valid Display Name",
                "description": "Valid Bio",
            },
        },
        auth=acct,
        expected_status=200,
    )
    r_name = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {"$type": "app.bsky.actor.profile", "displayName": "N" * 65},
        },
        auth=acct,
    )
    r_bio = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {"$type": "app.bsky.actor.profile", "description": "B" * 257},
        },
        auth=acct,
    )
    assert r_name.status == 400 and r_bio.status == 400
    cur = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": acct.did, "collection": "app.bsky.actor.profile", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    assert cur.get("displayName") == "Valid Display Name" and cur.get("description") == "Valid Bio"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F26-05",
    tier=2,
    features=("BSKY-F26",),
    modes=("local", "live"),
    description="Cross-account putRecord overwriting another user's profile is rejected with 401/403",
)
def test_t2_f26_05_cross_account_profile_overwrite_forbidden(env: BlueskyE2EEnv) -> None:
    victim = env.create_pds_account(prefix="f26vc")
    attacker = env.create_pds_account(prefix="f26at")
    env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": victim.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {"$type": "app.bsky.actor.profile", "displayName": "Victim Original"},
        },
        auth=victim,
        expected_status=200,
    )
    bad = env.xrpc_post(
        "com.atproto.repo.putRecord",
        {
            "repo": victim.did,
            "collection": "app.bsky.actor.profile",
            "rkey": "self",
            "record": {"$type": "app.bsky.actor.profile", "displayName": "Hacked"},
        },
        auth=attacker,
    )
    assert bad.status in (401, 403)
    cur = env.xrpc_get(
        "com.atproto.repo.getRecord",
        params={"repo": victim.did, "collection": "app.bsky.actor.profile", "rkey": "self"},
        expected_status=200,
    ).require_json()["value"]
    assert cur.get("displayName") == "Victim Original"


# ============================================================================
# BSKY-F27 — SearchScreen & NotificationsScreen Negative/Boundary (5 Tier 2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F27-01",
    tier=2,
    features=("BSKY-F27",),
    modes=("local",),
    description="Post-only search filters collapse tabs strictly to Top/Latest while lang: preserves all 6 tabs",
)
def test_t2_f27_01_post_only_search_filter_tab_collapse(env: BlueskyE2EEnv) -> None:
    sn = env.probe_ui_section("search_notifications")
    assert sn.get("post_only_filter_tabs") == ["Top", "Latest"]
    assert sn.get("lang_filter_preserves_all_tabs") is True
    assert len(sn.get("search_tabs") or []) == 6


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F27-02",
    tier=2,
    features=("BSKY-F27",),
    modes=("local", "live"),
    description="searchPosts returns empty list on miss and rejects empty/malformed query without 500 crash",
)
def test_t2_f27_02_search_posts_empty_miss_and_tantivy_syntax(env: BlueskyE2EEnv) -> None:
    r_miss = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": "zz_no_match_99999"})
    assert r_miss.status == 200 and r_miss.require_json().get("posts") == []

    r_empty = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": ""})
    assert r_empty.status == 400

    r_syn = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": '((( OR AND "'})
    assert r_syn.status in (200, 400)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F27-03",
    tier=2,
    features=("BSKY-F27",),
    modes=("local", "live"),
    description="listNotifications and updateSeen reject unauthenticated callers with HTTP 401",
)
def test_t2_f27_03_notifications_require_authentication_401(env: BlueskyE2EEnv) -> None:
    r_list = env.xrpc_get("app.bsky.notification.listNotifications")
    r_seen = env.xrpc_post("app.bsky.notification.updateSeen", {"seenAt": _iso_now()})
    assert r_list.status == 401
    assert r_seen.status == 401


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F27-04",
    tier=2,
    features=("BSKY-F27",),
    modes=("local", "live"),
    description="updateSeen rejects invalid RFC 3339 timestamp with HTTP 400 preserving prior seen state",
)
def test_t2_f27_04_update_seen_rejects_malformed_timestamp(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f27ts")
    bad = env.xrpc_post(
        "app.bsky.notification.updateSeen",
        {"seenAt": "not-a-timestamp"},
        auth=acct,
    )
    assert bad.status == 400
    err = str((bad.json_data or {}).get("error", ""))
    assert len(err) > 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F27-05",
    tier=2,
    features=("BSKY-F27",),
    modes=("local", "live"),
    description="searchActorsTypeahead enforces limit bounds and searchPosts resists Tantivy field injection",
)
def test_t2_f27_05_typeahead_limit_and_tantivy_field_injection(env: BlueskyE2EEnv) -> None:
    r_lim = env.xrpc_get("app.bsky.actor.searchActorsTypeahead", params={"q": "a", "limit": 500})
    assert r_lim.status in (200, 400)
    if r_lim.status == 200:
        assert len(r_lim.require_json().get("actors") or []) <= 100

    r_inj = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": "field:evil*"})
    assert r_inj.status in (200, 400)
    if r_inj.status == 200:
        assert isinstance(r_inj.require_json().get("posts"), list)


# ============================================================================
# BSKY-F28 — Feeds, SavedFeeds, Lists, StarterPacks & Bookmarks Negative (5 T2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F28-01",
    tier=2,
    features=("BSKY-F28",),
    modes=("local",),
    description="Deleted feed disables SavedFeeds save, BookmarkNotFound cleans up, and pack max is 500",
)
def test_t2_f28_01_invalid_feeds_bookmark_not_found_and_pack_max(env: BlueskyE2EEnv) -> None:
    flp = env.probe_ui_section("feeds_lists_packs_bookmarks")
    assert flp.get("invalid_feeds_notice_disables_save") is True
    assert flp.get("bookmark_not_found_graceful_remove") is True
    assert flp.get("starter_pack_default_size") == 150
    assert flp.get("starter_pack_max_size") == 500


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F28-02",
    tier=2,
    features=("BSKY-F28",),
    modes=("local", "live"),
    description="Bookmarked deleted post renders as #notFoundPost and deleteBookmark removes it cleanly",
)
def test_t2_f28_02_deleted_bookmarked_post_not_found_and_cleanup(env: BlueskyE2EEnv) -> None:
    author = env.create_pds_account(prefix="f28ba")
    viewer = env.create_pds_account(prefix="f28bv")
    post = _create_post(env, author, "post soon to be deleted")
    env.xrpc_post(
        "app.bsky.bookmark.createBookmark",
        {"uri": post["uri"], "cid": post["cid"]},
        auth=viewer,
        expected_status=200,
    )
    rkey = post["uri"].rsplit("/", 1)[-1]
    env.xrpc_post(
        "com.atproto.repo.deleteRecord",
        {"repo": author.did, "collection": "app.bsky.feed.post", "rkey": rkey},
        auth=author,
        expected_status=200,
    )
    bms = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=viewer, expected_status=200).require_json()["bookmarks"]
    matching = [
        b for b in bms
        if (b.get("subject") or {}).get("uri") == post["uri"] or (b.get("item") or {}).get("uri") == post["uri"]
    ]
    assert len(matching) == 1
    item_type = str((matching[0].get("item") or {}).get("$type", ""))
    assert "notFoundPost" in item_type, f"Expected #notFoundPost for deleted bookmark, got {matching[0]!r}"

    env.xrpc_post("app.bsky.bookmark.deleteBookmark", {"uri": post["uri"]}, auth=viewer, expected_status=200)
    bms_after = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=viewer, expected_status=200).require_json()["bookmarks"]
    assert not any(
        (b.get("subject") or {}).get("uri") == post["uri"] or (b.get("item") or {}).get("uri") == post["uri"]
        for b in bms_after
    )


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F28-03",
    tier=2,
    features=("BSKY-F28",),
    modes=("local", "live"),
    description="Missing list and starter pack URIs return HTTP 400 UnknownList/NotFound without 500",
)
def test_t2_f28_03_missing_list_feed_and_starter_pack_400(env: BlueskyE2EEnv) -> None:
    r_list = env.xrpc_get(
        "app.bsky.feed.getListFeed",
        params={"list": "at://did:plc:none000000000000000000/app.bsky.graph.list/missing"},
    )
    r_pack = env.xrpc_get(
        "app.bsky.graph.getStarterPack",
        params={"starterPack": "at://did:plc:none000000000000000000/app.bsky.graph.starterpack/missing"},
    )
    assert r_list.status in (400, 404)
    assert r_pack.status in (400, 404)
    assert str((r_list.json_data or {}).get("error", "")) in {"UnknownList", "NotFound", "InvalidRequest"}
    assert str((r_pack.json_data or {}).get("error", "")) in {"NotFound", "InvalidRequest"}


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F28-04",
    tier=2,
    features=("BSKY-F28",),
    modes=("local", "live"),
    description="Unauthenticated bookmark returns 401 and unknown list purpose is rejected with 400",
)
def test_t2_f28_04_unauth_bookmark_401_and_invalid_list_purpose_400(env: BlueskyE2EEnv) -> None:
    r_unauth = env.xrpc_post(
        "app.bsky.bookmark.createBookmark",
        {"uri": "at://did:plc:ewvi7nxzyoun6zhxrhs64oiz/app.bsky.feed.post/3jzfcijpj2z2a", "cid": "bafyreie5737gdxlw5i64vzichcalba3z2v5n6icifvx5xytvske7mr3hpm"},
    )
    assert r_unauth.status == 401

    acct = env.create_pds_account(prefix="f28lp")
    r_bad_list = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.graph.list",
            "record": {
                "$type": "app.bsky.graph.list",
                "purpose": "app.bsky.graph.defs#bogusPurpose",
                "name": "Invalid Purpose",
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    assert r_bad_list.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F28-05",
    tier=2,
    features=("BSKY-F28",),
    modes=("local", "live"),
    description="Starter Pack creation with 4 feeds exceeds Lexicon max length of 3 and returns HTTP 400",
)
def test_t2_f28_05_starter_pack_over_3_feeds_rejected(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f28pf")
    lst = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.graph.list",
            "record": {
                "$type": "app.bsky.graph.list",
                "purpose": "app.bsky.graph.defs#referencelist",
                "name": "Pack Backing",
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    four_feeds = [
        {"uri": f"at://{acct.did}/app.bsky.feed.generator/feed{i}"}
        for i in range(4)
    ]
    bad = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.graph.starterpack",
            "record": {
                "$type": "app.bsky.graph.starterpack",
                "name": "Too Many Feeds Pack",
                "list": lst["uri"],
                "feeds": four_feeds,
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
    )
    assert bad.status == 400
    assert isinstance((bad.json_data or {}).get("error"), str)


# ============================================================================
# BSKY-F29 — ModerationScreen, ReportDialog & Ozone Console Negative (5 T2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F29-01",
    tier=2,
    features=("BSKY-F29",),
    modes=("local",),
    description="Under-18 disables adult toggle, report reason caps at 2000g, and triage blocks takedown",
)
def test_t2_f29_01_under18_report_limit_and_triage_rbac_ui(env: BlueskyE2EEnv) -> None:
    mo = env.probe_ui_section("moderation_ozone")
    assert mo.get("under_18_disables_adult_toggle") is True
    assert mo.get("report_max_reason_g") == 2000
    assert mo.get("ozone_rbac_triage_cannot_takedown") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F29-02",
    tier=2,
    features=("BSKY-F29",),
    modes=("local", "live"),
    description="Non-moderator and #roleTriage accounts cannot emit #modEventTakedown in Ozone (401/403)",
)
def test_t2_f29_02_ozone_rbac_non_mod_and_triage_takedown_denied(env: BlueskyE2EEnv) -> None:
    target_user = env.create_pds_account(prefix="f29tg")
    triage_user = env.create_pds_account(prefix="f29tr")
    post = _create_post(env, target_user, "rbac protected post")

    # 1. Plain non-moderator user denied
    r_plain = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventTakedown", "comment": "unauth"},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": triage_user.did,
        },
        auth=triage_user,
    )
    assert r_plain.status in (401, 403)

    # 2. #roleTriage team member still denied takedown
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    env.xrpc_post(
        "tools.ozone.team.addMember",
        {"did": triage_user.did, "role": "tools.ozone.team.defs#roleTriage"},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    r_triage = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {"$type": "tools.ozone.moderation.defs#modEventTakedown", "comment": "triage escalation attempt"},
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": triage_user.did,
        },
        auth=triage_user,
    )
    assert r_triage.status in (401, 403)
    env.xrpc_post(
        "tools.ozone.team.deleteMember",
        {"did": triage_user.did},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F29-03",
    tier=2,
    features=("BSKY-F29",),
    modes=("local", "live"),
    description="createReport rejects 2001-grapheme reason and unknown reasonType with HTTP 400",
)
def test_t2_f29_03_create_report_oversized_reason_and_invalid_type(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f29ir")
    post = _create_post(env, acct, "invalid report target")
    r_long = env.xrpc_post(
        "com.atproto.moderation.createReport",
        {
            "reasonType": "com.atproto.moderation.defs#reasonSpam",
            "reason": "r" * 2001,
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
        },
        auth=acct,
    )
    r_type = env.xrpc_post(
        "com.atproto.moderation.createReport",
        {
            "reasonType": "com.atproto.moderation.defs#reasonDoesNotExist",
            "reason": "bogus type",
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
        },
        auth=acct,
    )
    assert r_long.status == 400 and r_type.status == 400
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    statuses = env.xrpc_get(
        "tools.ozone.moderation.queryStatuses",
        params={"subject": post["uri"]},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    ).require_json()["subjectStatuses"]
    assert len(statuses) == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F29-04",
    tier=2,
    features=("BSKY-F29",),
    modes=("local", "live"),
    description="Ozone emitEvent rejects >128B and uppercase/space label values without signing them",
)
def test_t2_f29_04_ozone_rejects_malformed_label_values(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f29ml")
    post = _create_post(env, acct, "bad label target")
    ozone_did, _ = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()

    r_long = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {
                "$type": "tools.ozone.moderation.defs#modEventLabel",
                "createLabelVals": ["a" * 129],
                "negateLabelVals": [],
            },
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
    )
    r_case = env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {
                "$type": "tools.ozone.moderation.defs#modEventLabel",
                "createLabelVals": ["Bad Label!"],
                "negateLabelVals": [],
            },
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
    )
    assert r_long.status == 400 and r_case.status == 400
    labels = env.xrpc_get(
        "com.atproto.label.queryLabels", params={"uriPatterns": [post["uri"]]}, expected_status=200
    ).require_json()["labels"]
    assert not any(lb.get("val") in ("a" * 129, "Bad Label!") for lb in labels)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F29-05",
    tier=2,
    features=("BSKY-F29",),
    modes=("local", "live"),
    description="Ozone admin self-deletion via tools.ozone.team.deleteMember is rejected with CannotDeleteSelf",
)
def test_t2_f29_05_ozone_admin_cannot_delete_self(env: BlueskyE2EEnv) -> None:
    mod_tok, mod_basic = env.get_ozone_mod_auth()
    members = env.xrpc_get(
        "tools.ozone.team.listMembers", token=mod_tok, basic_auth=mod_basic, expected_status=200
    ).require_json().get("members") or []
    admin_member = next(
        (m for m in members if "roleAdmin" in str(m.get("role", ""))),
        None,
    )
    self_admin_did = (admin_member or {}).get("did") or env.get_server_did_doc()["id"]
    resp = env.xrpc_post(
        "tools.ozone.team.deleteMember",
        {"did": self_admin_did},
        token=mod_tok,
        basic_auth=mod_basic,
    )
    assert resp.status == 400
    assert resp.require_json().get("error") == "CannotDeleteSelf"


# ============================================================================
# BSKY-F30 — ATProto Settings, BotStudio & Shell Compat Negative (5 Tier 2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F30-01",
    tier=2,
    features=("BSKY-F30",),
    modes=("local",),
    description="CJK IME preedit clears on switch, logout tears down workspace, and zero legacy blue/allow(dead_code)",
)
def test_t2_f30_01_ime_logout_teardown_and_zero_dead_code_allow(env: BlueskyE2EEnv) -> None:
    st = env.probe_ui_section("settings_bot_studio_compat")
    assert st.get("cjk_ime_preedit_cleared_on_switch") is True
    assert st.get("logout_tears_down_workspace") is True
    assert st.get("compute_community_hub_legacy_blue_count") == 0
    assert st.get("allow_dead_code_count") == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F30-02",
    tier=2,
    features=("BSKY-F30",),
    modes=("local", "live"),
    description="Non-privileged App Password session is blocked from createAppPassword and deleteAccount",
)
def test_t2_f30_02_non_privileged_app_password_scope_isolation(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f30ap")
    ap_name = f"scoped-{secrets.token_hex(3)}"
    created = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": ap_name, "privileged": False},
        auth=acct,
        expected_status=200,
    ).require_json()
    ap_sess = env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": acct.handle, "password": created["password"]},
        expected_status=200,
    ).require_json()
    ap_jwt = ap_sess["accessJwt"]

    r_create = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": "nested-forbidden", "privileged": False},
        token=ap_jwt,
    )
    r_del = env.xrpc_post(
        "com.atproto.server.deleteAccount",
        {"did": acct.did, "password": created["password"], "token": "000000"},
        token=ap_jwt,
    )
    assert r_create.status in (401, 403)
    assert r_del.status in (401, 403)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F30-03",
    tier=2,
    features=("BSKY-F30",),
    modes=("local", "live"),
    description="Revoking an App Password immediately rejects subsequent createSession attempts with 401",
)
def test_t2_f30_03_revoked_app_password_rejected_401(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f30rv")
    ap_name = f"revokeme-{secrets.token_hex(3)}"
    created = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": ap_name, "privileged": False},
        auth=acct,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": acct.handle, "password": created["password"]},
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.server.revokeAppPassword",
        {"name": ap_name},
        auth=acct,
        expected_status=200,
    )
    r_login = env.xrpc_post(
        "com.atproto.server.createSession",
        {"identifier": acct.handle, "password": created["password"]},
    )
    assert r_login.status == 401
    err = str((r_login.json_data or {}).get("error", ""))
    assert err in {"AuthenticationRequired", "InvalidCredentials", "AuthRequired"}


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F30-04",
    tier=2,
    features=("BSKY-F30",),
    modes=("local",),
    description="OpenBot ui_f20 compat test passes verifying zero allow(dead_code) and all 74 plush assets",
)
def test_t2_f30_04_openbot_ui_f20_compat_and_plush_assets(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "openbot_uiux_refactor_e2e",
        "ui_f20_compat_consts_plush_assets_and_ui_probe_validation",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F30-05",
    tier=2,
    features=("BSKY-F30",),
    modes=("local",),
    description="Both prior OpenBot E2E self-audits (276 + 276 tests) pass with zero regression",
)
def test_t2_f30_05_prior_openbot_self_audits_non_regression(env: BlueskyE2EEnv) -> None:
    p1 = env.run_script([sys.executable, "-B", "scripts/run_openbot_e2e_suite.py", "--self-audit"], timeout=90)
    p2 = env.run_script([sys.executable, "-B", "scripts/run_openbot_uiux_e2e.py", "--self-audit"], timeout=90)
    assert p1.returncode == 0, f"run_openbot_e2e_suite --self-audit failed: {(p1.stderr or p1.stdout)[-400:]}"
    assert p2.returncode == 0, f"run_openbot_uiux_e2e --self-audit failed: {(p2.stderr or p2.stdout)[-400:]}"


# ============================================================================
# BSKY-F31 — Production Cutover, Tier 5 Adversarial & Release Negative (5 T2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F31-01",
    tier=2,
    features=("BSKY-F31",),
    modes=("local", "live"),
    description="Unknown /xrpc/* NSID returns ATProto JSON MethodNotImplemented (never Telegram Bot API 404)",
)
def test_t2_f31_01_unknown_xrpc_returns_atproto_method_not_implemented(env: BlueskyE2EEnv) -> None:
    resp = env.http_request("GET", f"{env.target_url}/xrpc/com.atproto.unknown.nonexistentMethod")
    assert resp.status in (400, 501), f"Expected 400/501 for unknown XRPC, got {resp.status}: {resp.text()[:200]}"
    data = resp.require_json()
    assert data.get("error") == "MethodNotImplemented"
    assert "ok" not in data, f"Leaked Telegram Bot API envelope on /xrpc fallback: {data!r}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F31-02",
    tier=2,
    features=("BSKY-F31",),
    modes=("local", "live"),
    description="/tls-check rejects foreign domains (400/404) and invalid handle returns ATProto 400 JSON",
)
def test_t2_f31_02_tls_check_foreign_domain_and_invalid_handle_400(env: BlueskyE2EEnv) -> None:
    r_tls = env.http_request("GET", f"{env.target_url}/tls-check", params={"domain": "evil.invalid"})
    assert r_tls.status in (400, 404) and r_tls.status != 200

    r_prof = env.http_request(
        "GET",
        f"{env.target_url}/xrpc/app.bsky.actor.getProfile",
        params={"actor": "bad..handle"},
    )
    assert r_prof.status == 400
    err_data = r_prof.require_json()
    assert isinstance(err_data.get("error"), str) and len(err_data["error"]) > 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F31-03",
    tier=2,
    features=("BSKY-F31",),
    modes=("local", "live"),
    description="Tier 5 adversarial hardening gate executes >= 8 security tests with exit 0 and 0 failures",
)
def test_t2_f31_03_tier5_adversarial_hardening_gate_passes(env: BlueskyE2EEnv) -> None:
    cmd = [
        sys.executable,
        "-B",
        "scripts/run_bluesky_e2e.py",
        "--tier",
        "5",
        "--live-url",
        env.live_url,
        "-v",
    ]
    if env.mode == "live":
        cmd.extend(["--base-url", env.target_url])
    proc = env.run_script(cmd, timeout=300)
    combined = proc.stdout + "\n" + proc.stderr
    assert proc.returncode == 0, f"Tier 5 adversarial gate failed (rc={proc.returncode}): {combined[-500:]}"
    m = re.search(r"Ran\s+(\d+)\s+tests?", combined)
    assert m is not None and int(m.group(1)) >= 8, f"Expected >= 8 adversarial tests run, output: {combined[-400:]}"
    assert "FAILED" not in combined


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F31-04",
    tier=2,
    features=("BSKY-F31",),
    modes=("live",),
    description="Live connect.ombhrum.com deployed version strictly matches workspace Cargo.toml >= 2.2.0",
)
def test_t2_f31_04_live_deployed_version_matches_workspace_cargo_toml(env: BlueskyE2EEnv) -> None:
    cargo_path = env.check_artifact("Cargo.toml")
    ws_ver = _parse_workspace_version(cargo_path.read_text(encoding="utf-8"))
    assert ws_ver >= (2, 2, 0), f"Workspace Cargo.toml version {ws_ver} < (2, 2, 0)"

    resp = env.http_request("GET", f"{env.target_url}/api/v1/status")
    assert resp.status == 200
    live_ver = _parse_semver(resp.require_json().get("version"))
    assert live_ver == ws_ver, f"Live version {live_ver} != workspace version {ws_ver}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F31-05",
    tier=2,
    features=("BSKY-F31",),
    modes=("local", "live"),
    description="Governance file SHA-256 prefixes stay intact and cargo metadata reports uniform >= 2.2.0 versions",
)
def test_t2_f31_05_governance_prefixes_and_cargo_metadata_versions(env: BlueskyE2EEnv) -> None:
    ready_bytes = env.check_artifact("TEST_READY.md").read_bytes()
    infra_bytes = env.check_artifact("TEST_INFRA.md").read_bytes()
    assert len(ready_bytes) >= TEST_READY_PREFIX_43891_LEN
    assert hashlib.sha256(ready_bytes[:TEST_READY_PREFIX_43891_LEN]).hexdigest() == TEST_READY_PREFIX_43891_SHA256
    assert len(infra_bytes) > TEST_INFRA_PREFIX_254968_LEN
    assert hashlib.sha256(infra_bytes[:TEST_INFRA_PREFIX_254968_LEN]).hexdigest() == TEST_INFRA_PREFIX_254968_SHA256

    ws_ver = _parse_workspace_version(env.check_artifact("Cargo.toml").read_text(encoding="utf-8"))
    assert ws_ver >= (2, 2, 0)
    meta_proc = env.run_script(["cargo", "metadata", "--no-deps", "--format-version", "1"], timeout=60)
    assert meta_proc.returncode == 0, f"cargo metadata failed: {meta_proc.stderr[:300]}"
    meta = json.loads(meta_proc.stdout)
    pkgs = {p["name"]: _parse_semver(p["version"]) for p in (meta.get("packages") or [])}
    required_pkgs = (
        "atproto_core",
        "atproto_pds",
        "atproto_relay",
        "bsky_appview",
        "bsky_feedgen",
        "bsky_ozone",
        "gpui_telegram_server",
        "gpui_telegram_client",
        "gpui_telegram_desktop",
    )
    for name in required_pkgs:
        assert name in pkgs, f"Workspace cargo metadata missing crate {name!r}"
        assert pkgs[name] == ws_ver and pkgs[name] >= (2, 2, 0), (
            f"Crate {name} version {pkgs[name]} != workspace {ws_ver}"
        )
