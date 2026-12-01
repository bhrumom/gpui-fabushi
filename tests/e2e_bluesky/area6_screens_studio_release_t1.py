"""Area 6 Tier 1 — Secondary Screens, Ozone Console, Studio & Release (BSKY-F26..BSKY-F31).

30 isolated happy-path opaque-box tests (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import json
import re
import secrets
from typing import Any, Dict, List, Tuple

from tests.e2e_bluesky.atproto_wire import (
    APP_PASSWORD_RE,
    DID_RE,
    decode_drisl,
    verify_commit_v3,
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

_SEMVER_RE = re.compile(r"(\d+)\.(\d+)\.(\d+)")


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _hex(val: Any) -> str:
    assert isinstance(val, str) and val.strip().startswith("#"), f"Expected hex color, got {val!r}"
    return val.strip().upper()


def _parse_semver(raw: Any) -> Tuple[int, int, int]:
    assert isinstance(raw, str), f"Expected semver string, got {raw!r}"
    m = _SEMVER_RE.search(raw)
    assert m is not None, f"Invalid semver string: {raw!r}"
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def _parse_workspace_version(cargo_toml_text: str) -> Tuple[int, int, int]:
    m_sec = re.search(r"\[workspace\.package\](.*?)(?:\n\[|\Z)", cargo_toml_text, re.DOTALL)
    assert m_sec is not None, "Root Cargo.toml missing [workspace.package] section"
    m_ver = re.search(r'^\s*version\s*=\s*"([^"]+)"', m_sec.group(1), re.MULTILINE)
    assert m_ver is not None, "Root Cargo.toml [workspace.package] missing version"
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


def _resolve_actor_did(env: BlueskyE2EEnv, actor_id: str, bearer: str) -> str:
    resp = env.rest_request("GET", f"/api/v1/community/actors/{actor_id}", bearer=bearer)
    assert resp.status == 200, f"GET actor {actor_id} failed: {resp.status} {resp.text()[:200]}"
    data = resp.require_json()
    actor = data.get("actor") if isinstance(data.get("actor"), dict) else data
    did = actor.get("did")
    assert isinstance(did, str) and DID_RE.fullmatch(did), f"Missing DID for {actor_id}: {actor!r}"
    return did


# ============================================================================
# BSKY-F26 — ProfileScreen (Standard, Labeler & AI Bot Profiles) (5 T1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F26-01",
    tier=1,
    features=("BSKY-F26",),
    modes=("local",),
    description="ProfileScreen matches Bluesky 150px banner, 90px avatar, 12px labeler radius, and #E91646 live ring",
)
def test_t1_f26_01_profile_banner_avatar_and_live_ring_geometry(env: BlueskyE2EEnv) -> None:
    prof = env.probe_ui_section("profile")
    assert prof.get("banner_height_px") == 150
    assert prof.get("avatar_px") == 90
    assert prof.get("avatar_frame_px") == 94
    assert prof.get("avatar_top_px") == 104
    assert prof.get("avatar_left_px") == 10
    assert prof.get("labeler_avatar_radius_px") == 12
    assert _hex(prof.get("live_ring_hex")) == "#E91646"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F26-02",
    tier=1,
    features=("BSKY-F26",),
    modes=("local",),
    description="ProfileScreen switches tabs dynamically for Standard, Labeler, and AI Bot profiles with DM bridge",
)
def test_t1_f26_02_profile_dynamic_tabs_and_chat_with_bot_bridge(env: BlueskyE2EEnv) -> None:
    prof = env.probe_ui_section("profile")
    std = set(prof.get("standard_tabs") or [])
    expected_std = {"Posts", "Replies", "Media", "Videos", "Likes", "Feeds", "Starter Packs", "Lists"}
    assert expected_std.issubset(std), f"Missing standard profile tabs: {expected_std - std}"
    lbl_tabs: List[str] = list(prof.get("labeler_tabs") or [])
    assert len(lbl_tabs) >= 2 and lbl_tabs[0] == "Labels" and "Lists" in lbl_tabs
    bot_tabs = set(prof.get("bot_tabs") or [])
    assert "Bot Capabilities & Creations" in bot_tabs
    assert prof.get("chat_with_bot_emits_open_dm") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F26-03",
    tier=1,
    features=("BSKY-F26",),
    modes=("local", "live"),
    description="getProfile hydrates AI Bot ProfileViewDetailed with bot label and filtered getAuthorFeed",
)
def test_t1_f26_03_bot_profile_detailed_and_author_feed(env: BlueskyE2EEnv) -> None:
    human, bot = env.create_human_and_bot(prefix="f26bp")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    post_resp = env.bot_api_call(bot.bot_token, "community.createPost", {"text": "bot profile root post"})
    assert post_resp.status == 200

    pv = env.xrpc_get(
        "app.bsky.actor.getProfile", params={"actor": bot_did}, expected_status=200
    ).require_json()
    assert pv.get("did") == bot_did and isinstance(pv.get("handle"), str)
    for k in ("followersCount", "followsCount", "postsCount"):
        assert isinstance(pv.get(k), int), f"Missing integer {k} on ProfileViewDetailed"
    assert int(pv.get("postsCount", 0)) >= 1
    label_vals = [lb.get("val") for lb in (pv.get("labels") or [])]
    assert "bot" in label_vals, f"Expected 'bot' label on bot profile: {pv!r}"

    af = env.xrpc_get(
        "app.bsky.feed.getAuthorFeed",
        params={"actor": bot_did, "filter": "posts_no_replies"},
        expected_status=200,
    ).require_json()["feed"]
    assert len(af) >= 1
    assert all((it.get("post") or {}).get("author", {}).get("did") == bot_did for it in af)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F26-04",
    tier=1,
    features=("BSKY-F26",),
    modes=("local", "live"),
    description="Labeler getServices returns detailed policies and putPreferences persists labeler subscription",
)
def test_t1_f26_04_labeler_get_services_and_subscribe_preference(env: BlueskyE2EEnv) -> None:
    labeler_did, _ = env.get_service_did_and_multikey("#atproto_label")
    svcs = env.xrpc_get(
        "app.bsky.labeler.getServices",
        params={"dids": [labeler_did], "detailed": "true"},
        expected_status=200,
    ).require_json()["views"]
    assert len(svcs) >= 1 and (svcs[0].get("creator") or {}).get("did") == labeler_did
    defs = (svcs[0].get("policies") or {}).get("labelValueDefinitions") or []
    assert isinstance(defs, list) and len(defs) >= 1

    acct = env.create_pds_account(prefix="f26sub")
    env.xrpc_post(
        "app.bsky.actor.putPreferences",
        {
            "preferences": [
                {
                    "$type": "app.bsky.actor.defs#labelersPref",
                    "labelers": [{"did": labeler_did}],
                }
            ]
        },
        auth=acct,
        expected_status=200,
    )
    prefs = env.xrpc_get("app.bsky.actor.getPreferences", auth=acct, expected_status=200).require_json().get("preferences") or []
    subscribed = [
        item.get("did")
        for pref in prefs
        if isinstance(pref, dict) and "labelersPref" in str(pref.get("$type", ""))
        for item in (pref.get("labelers") or [])
    ]
    assert labeler_did in subscribed


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F26-05",
    tier=1,
    features=("BSKY-F26",),
    modes=("local",),
    description="Desktop Rust test verifies Standard, Labeler 20-cap, and AI Bot ProfileScreen tabs",
)
def test_t1_f26_05_profile_screen_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f26_profile_standard_labeler_and_ai_bot_tabs",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F27 — SearchScreen & NotificationsScreen (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F27-01",
    tier=1,
    features=("BSKY-F27",),
    modes=("local",),
    description="Explore renders all 5 sections and SearchScreen exposes exact 6 tabs including AI Bots",
)
def test_t1_f27_01_explore_sections_and_six_search_tabs(env: BlueskyE2EEnv) -> None:
    sn = env.probe_ui_section("search_notifications")
    expected_explore = {"trends", "videos", "suggested_accounts", "starter_packs", "featured_ai_bots"}
    got_explore = set(sn.get("explore_sections") or [])
    assert expected_explore.issubset(got_explore), f"Missing Explore sections: {expected_explore - got_explore}"
    assert sn.get("search_tabs") == ["Top", "Latest", "People", "AI Bots", "Feeds", "Starter Packs"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F27-02",
    tier=1,
    features=("BSKY-F27",),
    modes=("local", "live"),
    description="searchPosts hits BM25 token, searchActors finds AI Bot with bot label, and getTrends returns list",
)
def test_t1_f27_02_search_posts_actors_and_trends_xrpc(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f27sp")
    tok = f"bskysearch_{secrets.token_hex(4)}"
    post = _create_post(env, acct, f"Testing BM25 discovery {tok} #bluesky")
    human, bot = env.create_human_and_bot(prefix="f27ab")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)

    sp = env.xrpc_get("app.bsky.feed.searchPosts", params={"q": tok}, expected_status=200).require_json()
    assert post["uri"] in [p.get("uri") for p in (sp.get("posts") or [])]

    sa = env.xrpc_get(
        "app.bsky.actor.searchActors", params={"q": bot.handle.split(".")[0]}, expected_status=200
    ).require_json()
    matched_bots = [a for a in (sa.get("actors") or []) if a.get("did") == bot_did]
    assert len(matched_bots) >= 1
    assert "bot" in [lb.get("val") for lb in (matched_bots[0].get("labels") or [])]

    trends = env.xrpc_get("app.bsky.unspecced.getTrends", expected_status=200).require_json()
    assert isinstance(trends.get("trends"), list)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F27-03",
    tier=1,
    features=("BSKY-F27",),
    modes=("local", "live"),
    description="Grouped notifications collect like/repost/reply events and updateSeen zeroes unreadCount",
)
def test_t1_f27_03_grouped_notifications_and_update_seen(env: BlueskyE2EEnv) -> None:
    author = env.create_pds_account(prefix="f27na")
    actor = env.create_pds_account(prefix="f27nb")
    root = _create_post(env, author, "notification target root")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": actor.did,
            "collection": "app.bsky.feed.like",
            "record": {
                "$type": "app.bsky.feed.like",
                "subject": {"uri": root["uri"], "cid": root["cid"]},
                "createdAt": _iso_now(),
            },
        },
        auth=actor,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": actor.did,
            "collection": "app.bsky.feed.repost",
            "record": {
                "$type": "app.bsky.feed.repost",
                "subject": {"uri": root["uri"], "cid": root["cid"]},
                "createdAt": _iso_now(),
            },
        },
        auth=actor,
        expected_status=200,
    )
    _create_post(
        env,
        actor,
        "reply notification trigger",
        reply={
            "root": {"uri": root["uri"], "cid": root["cid"]},
            "parent": {"uri": root["uri"], "cid": root["cid"]},
        },
    )

    grp = env.xrpc_get(
        "app.bsky.notification.getGroupedNotifications", auth=author, expected_status=200
    ).require_json()
    items = grp.get("notifications") or grp.get("groups") or []
    reasons = {it.get("reason") for it in items if isinstance(it, dict)}
    assert {"like", "repost", "reply"}.issubset(reasons), f"Missing notification reasons: {reasons!r}"

    unread_before = int(
        env.xrpc_get("app.bsky.notification.getUnreadCount", auth=author, expected_status=200)
        .require_json()
        .get("count", 0)
    )
    assert unread_before > 0
    env.xrpc_post(
        "app.bsky.notification.updateSeen",
        {"seenAt": _iso_now()},
        auth=author,
        expected_status=200,
    )
    unread_after = int(
        env.xrpc_get("app.bsky.notification.getUnreadCount", auth=author, expected_status=200)
        .require_json()
        .get("count", -1)
    )
    assert unread_after == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F27-04",
    tier=1,
    features=("BSKY-F27",),
    modes=("local",),
    description="NotificationsScreen groups events, reloads via RefreshPill, and clears PageRail badge to 0",
)
def test_t1_f27_04_notifications_grouping_refresh_and_badge_sync(env: BlueskyE2EEnv) -> None:
    sn = env.probe_ui_section("search_notifications")
    assert sn.get("grouped_likes_reposts_follows") is True
    assert sn.get("refresh_pill_triggers_reload") is True
    assert sn.get("mark_all_seen_clears_page_rail_badge") == 0
    assert sn.get("lang_filter_preserves_all_tabs") is True
    assert isinstance(sn.get("notif_tabs"), list) and len(sn["notif_tabs"]) >= 2


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F27-05",
    tier=1,
    features=("BSKY-F27",),
    modes=("local",),
    description="Desktop Rust test verifies Explore, 6-tab Search, AdvancedSearchDialog, and Notifications",
)
def test_t1_f27_05_search_and_notifications_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f27_search_advanced_collapse_and_grouped_notifications",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F28 — FeedsScreen, SavedFeeds, Lists, StarterPacks & Bookmarks (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F28-01",
    tier=1,
    features=("BSKY-F28",),
    modes=("local",),
    description="Feeds/Lists/StarterPacks probe verifies AI-Bot feeds, 68px SavedFeeds rows, and 3-step Wizard",
)
def test_t1_f28_01_feeds_saved_lists_starter_pack_ui_specs(env: BlueskyE2EEnv) -> None:
    flp = env.probe_ui_section("feeds_lists_packs_bookmarks")
    assert flp.get("feeds_dir_has_ai_bot_feeds") is True
    assert flp.get("custom_feed_reg_form_validates") is True
    assert flp.get("saved_feeds_row_height_px") == 68
    assert flp.get("saved_feeds_reorder_dirty_save") is True
    assert flp.get("starter_pack_wizard_steps") == 3
    purposes = {str(p).split("#")[-1] for p in (flp.get("list_purposes") or [])}
    assert {"curatelist", "modlist"}.issubset(purposes)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F28-02",
    tier=1,
    features=("BSKY-F28",),
    modes=("local", "live"),
    description="Pinning and reordering suggested/AI-Bot feeds persists exact savedFeedsPrefV2 order",
)
def test_t1_f28_02_suggested_feeds_pin_and_reorder_preferences(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f28sf")
    sugg = env.xrpc_get("app.bsky.feed.getSuggestedFeeds", expected_status=200).require_json()
    feeds = sugg.get("feeds") or []
    assert isinstance(feeds, list) and len(feeds) >= 2
    uri_a = feeds[0].get("uri")
    uri_b = feeds[1].get("uri")
    assert isinstance(uri_a, str) and isinstance(uri_b, str) and uri_a != uri_b

    desired_order = [uri_b, uri_a]
    env.xrpc_post(
        "app.bsky.actor.putPreferences",
        {
            "preferences": [
                {
                    "$type": "app.bsky.actor.defs#savedFeedsPrefV2",
                    "items": [
                        {"id": "f1", "type": "feed", "value": uri_b, "pinned": True},
                        {"id": "f2", "type": "feed", "value": uri_a, "pinned": True},
                    ],
                }
            ]
        },
        auth=acct,
        expected_status=200,
    )
    prefs = env.xrpc_get("app.bsky.actor.getPreferences", auth=acct, expected_status=200).require_json().get("preferences") or []
    sf_pref = next(
        (p for p in prefs if isinstance(p, dict) and "savedFeedsPrefV2" in str(p.get("$type", ""))),
        None,
    )
    assert sf_pref is not None
    persisted = [it.get("value") for it in (sf_pref.get("items") or []) if it.get("pinned")]
    assert persisted[:2] == desired_order


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F28-03",
    tier=1,
    features=("BSKY-F28",),
    modes=("local", "live"),
    description="Curated list CRUD hydrates getList members and isolates getListFeed strictly to members",
)
def test_t1_f28_03_curated_list_crud_and_list_feed_isolation(env: BlueskyE2EEnv) -> None:
    owner = env.create_pds_account(prefix="f28lo")
    member = env.create_pds_account(prefix="f28lm")
    outsider = env.create_pds_account(prefix="f28lx")
    member_post = _create_post(env, member, "curated list member post")
    outsider_post = _create_post(env, outsider, "non-member outsider post")

    lst = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": owner.did,
            "collection": "app.bsky.graph.list",
            "record": {
                "$type": "app.bsky.graph.list",
                "purpose": "app.bsky.graph.defs#curatelist",
                "name": "E2E Curated List",
                "createdAt": _iso_now(),
            },
        },
        auth=owner,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": owner.did,
            "collection": "app.bsky.graph.listitem",
            "record": {
                "$type": "app.bsky.graph.listitem",
                "subject": member.did,
                "list": lst["uri"],
                "createdAt": _iso_now(),
            },
        },
        auth=owner,
        expected_status=200,
    )

    gl = env.xrpc_get("app.bsky.graph.getList", params={"list": lst["uri"]}, expected_status=200).require_json()
    member_dids = [(it.get("subject") or {}).get("did") for it in (gl.get("items") or [])]
    assert member.did in member_dids and outsider.did not in member_dids

    lf = env.xrpc_get("app.bsky.feed.getListFeed", params={"list": lst["uri"]}, expected_status=200).require_json()["feed"]
    feed_uris = [(it.get("post") or {}).get("uri") for it in lf]
    assert member_post["uri"] in feed_uris and outsider_post["uri"] not in feed_uris


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F28-04",
    tier=1,
    features=("BSKY-F28",),
    modes=("local", "live"),
    description="Starter Pack resolves with member list and Bookmark create/list/delete round-trips cleanly",
)
def test_t1_f28_04_starter_pack_and_bookmark_crud_roundtrip(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f28sp")
    peer = env.create_pds_account(prefix="f28pr")
    post = _create_post(env, peer, "bookmarkable peer post")

    lst = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.graph.list",
            "record": {
                "$type": "app.bsky.graph.list",
                "purpose": "app.bsky.graph.defs#referencelist",
                "name": "Starter Pack Backing List",
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.graph.listitem",
            "record": {
                "$type": "app.bsky.graph.listitem",
                "subject": peer.did,
                "list": lst["uri"],
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
        expected_status=200,
    )
    sp = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.graph.starterpack",
            "record": {
                "$type": "app.bsky.graph.starterpack",
                "name": "Rust Bluesky Pack",
                "list": lst["uri"],
                "createdAt": _iso_now(),
            },
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    sp_view = env.xrpc_get(
        "app.bsky.graph.getStarterPack", params={"starterPack": sp["uri"]}, expected_status=200
    ).require_json()["starterPack"]
    assert sp_view.get("uri") == sp["uri"] and (sp_view.get("list") or {}).get("uri") == lst["uri"]

    env.xrpc_post(
        "app.bsky.bookmark.createBookmark",
        {"uri": post["uri"], "cid": post["cid"]},
        auth=acct,
        expected_status=200,
    )
    bm1 = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=acct, expected_status=200).require_json()["bookmarks"]
    assert any((b.get("subject") or {}).get("uri") == post["uri"] or (b.get("item") or {}).get("uri") == post["uri"] for b in bm1)

    env.xrpc_post("app.bsky.bookmark.deleteBookmark", {"uri": post["uri"]}, auth=acct, expected_status=200)
    bm2 = env.xrpc_get("app.bsky.bookmark.getBookmarks", auth=acct, expected_status=200).require_json()["bookmarks"]
    assert not any((b.get("subject") or {}).get("uri") == post["uri"] or (b.get("item") or {}).get("uri") == post["uri"] for b in bm2)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F28-05",
    tier=1,
    features=("BSKY-F28",),
    modes=("local",),
    description="Desktop Rust test verifies Feeds, SavedFeeds reorder, Lists, Starter Pack wizard, and Bookmarks",
)
def test_t1_f28_05_feeds_lists_starter_packs_bookmarks_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f28_feeds_saved_lists_starter_packs_and_bookmarks",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F29 — ModerationScreen, ReportDialog & Integrated Ozone Console (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F29-01",
    tier=1,
    features=("BSKY-F29",),
    modes=("local",),
    description="ModerationScreen exposes 20 labeler cap, 4 content filters, muted words, and 8 report categories",
)
def test_t1_f29_01_moderation_prefs_and_report_dialog_specs(env: BlueskyE2EEnv) -> None:
    mo = env.probe_ui_section("moderation_ozone")
    assert mo.get("labeler_cap") == 20
    assert set(mo.get("content_filter_labels") or []) == {
        "porn",
        "sexual",
        "graphic-media",
        "nudity",
    }
    assert mo.get("muted_words_crud_ok") is True
    assert mo.get("report_categories_count") == 8
    assert mo.get("report_includes_fake_bot") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F29-02",
    tier=1,
    features=("BSKY-F29",),
    modes=("local",),
    description="Integrated Ozone Console exposes 5 queue tabs, all 7 moderation events, and AI-Bot audit trail",
)
def test_t1_f29_02_ozone_console_queue_events_and_bot_audit_specs(env: BlueskyE2EEnv) -> None:
    mo = env.probe_ui_section("moderation_ozone")
    assert mo.get("ozone_queue_tabs") == ["Open", "Escalated", "Queued", "Assigned", "Closed"]
    events = {str(ev).lower() for ev in (mo.get("ozone_mod_events_supported") or [])}
    expected = {"label", "negate", "takedown", "reverse_takedown", "escalate", "acknowledge", "comment"}
    assert expected.issubset(events), f"Missing Ozone mod events: {expected - events}"
    assert mo.get("ozone_ai_bot_audit_visible") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F29-03",
    tier=1,
    features=("BSKY-F29",),
    modes=("local", "live"),
    description="createReport submits subject into Ozone moderation queue with reviewOpen status",
)
def test_t1_f29_03_create_report_and_query_ozone_statuses(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f29rp")
    post = _create_post(env, acct, "reportable post for ozone console")
    rep = env.xrpc_post(
        "com.atproto.moderation.createReport",
        {
            "reasonType": "com.atproto.moderation.defs#reasonSpam",
            "reason": "ReportDialog E2E test",
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    assert rep.get("id") is not None and rep.get("reportedBy") == acct.did

    mod_tok, mod_basic = env.get_ozone_mod_auth()
    statuses = env.xrpc_get(
        "tools.ozone.moderation.queryStatuses",
        params={"subject": post["uri"]},
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    ).require_json()["subjectStatuses"]
    assert len(statuses) >= 1 and "reviewOpen" in str(statuses[0].get("reviewState", ""))


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F29-04",
    tier=1,
    features=("BSKY-F29",),
    modes=("local", "live"),
    description="Ozone emitEvent issues cryptographically verified DRISL label and negates it cleanly",
)
def test_t1_f29_04_ozone_signed_label_apply_and_negate(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f29lb")
    post = _create_post(env, acct, "ozone signed label lifecycle")
    ozone_did, label_mk = env.get_service_did_and_multikey("#atproto_label")
    mod_tok, mod_basic = env.get_ozone_mod_auth()

    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {
                "$type": "tools.ozone.moderation.defs#modEventLabel",
                "createLabelVals": ["spam"],
                "negateLabelVals": [],
            },
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    labels_on = env.xrpc_get(
        "com.atproto.label.queryLabels", params={"uriPatterns": [post["uri"]]}, expected_status=200
    ).require_json()["labels"]
    applied = [lb for lb in labels_on if lb.get("val") == "spam" and lb.get("src") == ozone_did and not lb.get("neg")]
    assert len(applied) >= 1 and env.verify_signed_label(applied[-1], label_mk) is True

    env.xrpc_post(
        "tools.ozone.moderation.emitEvent",
        {
            "event": {
                "$type": "tools.ozone.moderation.defs#modEventLabel",
                "createLabelVals": [],
                "negateLabelVals": ["spam"],
            },
            "subject": {"$type": "com.atproto.repo.strongRef", "uri": post["uri"], "cid": post["cid"]},
            "createdBy": ozone_did,
        },
        token=mod_tok,
        basic_auth=mod_basic,
        expected_status=200,
    )
    labels_off = env.xrpc_get(
        "com.atproto.label.queryLabels", params={"uriPatterns": [post["uri"]]}, expected_status=200
    ).require_json()["labels"]
    negated = [lb for lb in labels_off if lb.get("val") == "spam" and lb.get("src") == ozone_did and lb.get("neg") is True]
    active_after = [lb for lb in labels_off if lb.get("val") == "spam" and lb.get("src") == ozone_did and not lb.get("neg")]
    if negated:
        assert env.verify_signed_label(negated[-1], label_mk) is True
    else:
        assert len(active_after) == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F29-05",
    tier=1,
    features=("BSKY-F29",),
    modes=("local",),
    description="Desktop Rust test verifies Moderation prefs, ReportDialog, and integrated Ozone Console",
)
def test_t1_f29_05_moderation_and_ozone_console_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f29_moderation_report_dialog_and_ozone_console",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F30 — ATProto Account/PDS/CAR/AppPasswords/BotStudio & Compat (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F30-01",
    tier=1,
    features=("BSKY-F30",),
    modes=("local",),
    description="Account & BotStudio UI exposes DID/PDS/Relay status, CAR export, AppPass, and Bot toggle",
)
def test_t1_f30_01_account_pds_car_apppass_and_bot_studio_ui(env: BlueskyE2EEnv) -> None:
    st = env.probe_ui_section("settings_bot_studio_compat")
    assert st.get("displays_did_handle_pds_relay") is True
    assert st.get("car_export_triggered") is True
    assert st.get("app_password_create_revoke_ok") is True
    assert st.get("automation_label_bot_toggle_ok") is True
    assert st.get("bot_studio_did_keypair_autonomy_ok") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F30-02",
    tier=1,
    features=("BSKY-F30",),
    modes=("local",),
    description="All 27 CommunityWorkspace shell bridges, Cmd+Shift+C, and 5-level Escape cascade hold",
)
def test_t1_f30_02_shell_bridges_shortcut_and_escape_cascade(env: BlueskyE2EEnv) -> None:
    st = env.probe_ui_section("settings_bot_studio_compat")
    assert st.get("shell_bridge_methods_verified_count") == 27
    assert st.get("cmd_shift_c_toggles_community") is True
    assert st.get("escape_cascade_order") == ["Popover", "Modal", "InputBlur", "RouteBack", "Chats"]


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F30-03",
    tier=1,
    features=("BSKY-F30",),
    modes=("local", "live"),
    description="getRepo .car export verifies as valid CARv1 Commit v3 and App Password create/list/revoke works",
)
def test_t1_f30_03_car_repo_export_and_app_password_lifecycle(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f30cr")
    _create_post(env, acct, "repo export anchor post")
    car_resp = env.xrpc_get(
        "com.atproto.sync.getRepo", params={"did": acct.did}, expected_status=200
    )
    car = env.verify_car_v1(car_resp.body, verify_cids=True, strict_cbor=True)
    root_blk = car.blocks[car.roots[0].to_str()]
    commit = decode_drisl(root_blk, strict=True)
    verify_commit_v3(commit, expected_did=acct.did)
    assert commit.get("version") == 3 and commit.get("did") == acct.did

    ap_name = f"studio-{secrets.token_hex(3)}"
    created = env.xrpc_post(
        "com.atproto.server.createAppPassword",
        {"name": ap_name, "privileged": False},
        auth=acct,
        expected_status=200,
    ).require_json()
    assert APP_PASSWORD_RE.fullmatch(str(created.get("password", "")))
    listed = env.xrpc_get(
        "com.atproto.server.listAppPasswords", auth=acct, expected_status=200
    ).require_json()["passwords"]
    assert any(p.get("name") == ap_name for p in listed)

    env.xrpc_post(
        "com.atproto.server.revokeAppPassword",
        {"name": ap_name},
        auth=acct,
        expected_status=200,
    )
    listed_after = env.xrpc_get(
        "com.atproto.server.listAppPasswords", auth=acct, expected_status=200
    ).require_json()["passwords"]
    assert not any(p.get("name") == ap_name for p in listed_after)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F30-04",
    tier=1,
    features=("BSKY-F30",),
    modes=("local",),
    description="Bluesky F30 desktop Rust test and OpenBot ui_f18_ community hub layout alignment both pass",
)
def test_t1_f30_04_studio_shell_bridge_and_openbot_ui_f18_compat(env: BlueskyE2EEnv) -> None:
    res_bsky = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f30_atproto_settings_bot_studio_ime_escape_and_shell_bridge",
        min_passed=1,
    )
    res_openbot = env.run_cargo_test(
        "gpui_telegram_desktop",
        "openbot_uiux_refactor_e2e",
        "ui_f18_",
        min_passed=1,
    )
    assert res_bsky.total_passed >= 1 and not res_bsky.failed_tests
    assert res_openbot.total_passed >= 1 and not res_openbot.failed_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F30-05",
    tier=1,
    features=("BSKY-F30",),
    modes=("local",),
    description="verify_ledger_closure.py passes all 14 core ledger gates with zero unexpected failures",
)
def test_t1_f30_05_verify_ledger_closure_14_core_gates(env: BlueskyE2EEnv) -> None:
    proc = env.run_script(
        [sys.executable, "-B", "scripts/verify_ledger_closure.py", "--ci-without-upstream", "--skip-cargo"],
        timeout=300,
    )
    out = proc.stdout + "\n" + proc.stderr
    assert proc.returncode in (0, 1) and "Traceback (most recent call last):" not in out
    missing = [m for m in _REQUIRED_LEDGER_MARKERS if m not in out]
    assert not missing, f"Missing ledger PASS markers: {missing}"
    unexpected_fails = [
        line.strip()
        for line in out.splitlines()
        if "[FAIL]" in line and "Gate 6.7" not in line
    ]
    assert not unexpected_fails, f"Unexpected ledger failures: {unexpected_fails}"


# ============================================================================
# BSKY-F31 — E2E, Tier 5 Adversarial, Live Production Deploy & Release (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F31-01",
    tier=1,
    features=("BSKY-F31",),
    modes=("live",),
    description="Live production /api/v1/status reports healthy v2.2.0+ with atproto, bluesky, and community",
)
def test_t1_f31_01_live_status_version_and_capabilities(env: BlueskyE2EEnv) -> None:
    resp = env.http_request("GET", f"{env.target_url}/api/v1/status")
    assert resp.status == 200, f"Live /api/v1/status returned HTTP {resp.status}: {resp.text()[:200]}"
    data = resp.require_json()
    assert data.get("status") == "healthy"
    ver = _parse_semver(data.get("version"))
    assert ver >= (2, 2, 0), f"Live version {ver} < (2, 2, 0)"
    caps = set(data.get("capabilities") or [])
    assert {"atproto", "bluesky", "community"}.issubset(caps), f"Missing live capabilities: {caps!r}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F31-02",
    tier=1,
    features=("BSKY-F31",),
    modes=("live",),
    description="Live edge serves all 6 ATProto/Bluesky HTTP routes and upgrades WSS /subscribe through CF Worker",
)
def test_t1_f31_02_live_atproto_endpoints_and_wss_jetstream(env: BlueskyE2EEnv) -> None:
    base = env.target_url
    r_health = env.http_request("GET", f"{base}/xrpc/_health")
    assert r_health.status == 200, (
        f"Live /xrpc/_health expected 200, got HTTP {r_health.status}: {r_health.text()[:200]}"
    )
    assert isinstance(r_health.require_json().get("version"), str)

    r_did = env.http_request("GET", f"{base}/.well-known/did.json")
    assert r_did.status == 200, f"Live /.well-known/did.json returned HTTP {r_did.status}"
    did_doc = r_did.require_json()
    svc_ids = {str(s.get("id", "")).split("#")[-1] for s in (did_doc.get("service") or [])}
    vm_ids = {str(v.get("id", "")).split("#")[-1] for v in (did_doc.get("verificationMethod") or [])}
    all_frags = svc_ids | vm_ids
    for req_frag in ("atproto_pds", "bsky_appview", "bsky_fg"):
        assert req_frag in all_frags, f"Live did.json missing #{req_frag}: {all_frags!r}"
    assert ("atproto_labeler" in all_frags) or ("atproto_label" in all_frags)

    r_oz = env.http_request("GET", f"{base}/.well-known/ozone-metadata.json")
    assert r_oz.status == 200, f"Live ozone-metadata.json returned HTTP {r_oz.status}"
    oz_data = r_oz.require_json()
    assert all(k in oz_data for k in ("did", "url", "publicKey"))

    r_pds = env.http_request("GET", f"{base}/xrpc/com.atproto.server.describeServer")
    assert r_pds.status == 200 and isinstance(r_pds.require_json().get("did"), str)

    r_fg = env.http_request("GET", f"{base}/xrpc/app.bsky.feed.describeFeedGenerator")
    assert r_fg.status == 200 and len(r_fg.require_json().get("feeds") or []) >= 1

    r_hosts = env.http_request("GET", f"{base}/xrpc/com.atproto.sync.listHosts")
    assert r_hosts.status == 200 and isinstance(r_hosts.require_json().get("hosts"), list)

    with env.ws_connect("/subscribe?wantedCollections=app.bsky.feed.post", base_url=base, timeout=8.0) as ws:
        assert not ws._closed


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F31-03",
    tier=1,
    features=("BSKY-F31",),
    modes=("local", "live"),
    description="Workspace Cargo.toml version is >= 2.2.0 and deploy-backend.yml tracks all 6 ATProto crates",
)
def test_t1_f31_03_workspace_version_and_deploy_backend_paths(env: BlueskyE2EEnv) -> None:
    cargo_path = env.check_artifact("Cargo.toml")
    ws_ver = _parse_workspace_version(cargo_path.read_text(encoding="utf-8"))
    assert ws_ver >= (2, 2, 0), f"Workspace version {ws_ver} < (2, 2, 0)"

    wf_path = env.check_artifact(".github/workflows/deploy-backend.yml")
    wf_text = wf_path.read_text(encoding="utf-8")
    m_push = re.search(r"^\s*push:\s*\n(.*?)(?:^\s{2}\w+:|\Z)", wf_text, re.MULTILINE | re.DOTALL)
    assert m_push is not None, "deploy-backend.yml missing on.push block"
    push_block = m_push.group(1)
    required_crates = (
        "crates/atproto_core",
        "crates/atproto_pds",
        "crates/atproto_relay",
        "crates/bsky_appview",
        "crates/bsky_feedgen",
        "crates/bsky_ozone",
    )
    missing_crates = [c for c in required_crates if c not in push_block]
    assert not missing_crates, f"deploy-backend.yml on.push.paths missing crates: {missing_crates}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F31-04",
    tier=1,
    features=("BSKY-F31",),
    modes=("local", "live"),
    description="Tier 5 adversarial directory executes with exit 0 and verify_ledger_closure passes 14 gates",
)
def test_t1_f31_04_tier5_adversarial_and_ledger_closure(env: BlueskyE2EEnv) -> None:
    adv_dir = env.check_artifact("tests/e2e_bluesky/tier5_adversarial")
    assert adv_dir.is_dir() and len(list(adv_dir.glob("test_*.py"))) >= 1

    t5 = env.run_script(
        [sys.executable, "-B", "scripts/run_bluesky_e2e.py", "--tier", "5"],
        timeout=300,
    )
    assert t5.returncode == 0, f"Tier 5 adversarial suite failed (rc={t5.returncode}): {(t5.stderr or t5.stdout)[-400:]}"

    led = env.run_script(
        [sys.executable, "-B", "scripts/verify_ledger_closure.py", "--ci-without-upstream", "--skip-cargo"],
        timeout=300,
    )
    out = led.stdout + "\n" + led.stderr
    missing = [m for m in _REQUIRED_LEDGER_MARKERS if m not in out]
    assert not missing, f"Missing ledger PASS markers: {missing}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F31-05",
    tier=1,
    features=("BSKY-F31",),
    modes=("live",),
    description="Git tag v2.2.0 and published non-draft GitHub Release v2.2.0 contain all required assets",
)
def test_t1_f31_05_git_tag_and_published_github_release_v220(env: BlueskyE2EEnv) -> None:
    tag_proc = env.run_script(["git", "tag", "-l", "v2.2.*"], timeout=30)
    assert tag_proc.returncode == 0
    tags = [ln.strip() for ln in tag_proc.stdout.splitlines() if ln.strip()]
    assert "v2.2.0" in tags, f"Git tag v2.2.0 missing; found: {tags!r}"

    gh_proc = env.run_script(
        [
            "gh",
            "release",
            "view",
            "v2.2.0",
            "-R",
            "bhrumom/gpui-telegram",
            "--json",
            "tagName,isDraft,assets",
        ],
        timeout=60,
    )
    assert gh_proc.returncode == 0, f"gh release view v2.2.0 failed: {gh_proc.stderr[:300]}"
    rel = json.loads(gh_proc.stdout)
    assert rel.get("tagName") == "v2.2.0" and rel.get("isDraft") is False
    names = [str(a.get("name", "")) for a in (rel.get("assets") or [])]
    for exact_asset in ("latest-mac.json", "latest-windows.json", "browser-engine-index.json"):
        assert exact_asset in names, f"Release v2.2.0 missing required asset {exact_asset!r}"
    assert any(n.startswith("Fabushi-") and "-macos-" in n and n.endswith(".zip") for n in names)
    assert any(n.startswith("Fabushi-") and "-windows-" in n and n.endswith(".zip") for n in names)
