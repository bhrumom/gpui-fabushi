"""Area 5 Tier 1 — Client SDK & Bluesky Desktop Core (BSKY-F20..BSKY-F25).

30 isolated happy-path opaque-box tests (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import secrets
from typing import Any, Dict, List

from tests.e2e_bluesky.atproto_wire import (
    DID_RE,
    TID_RE,
    UTF8_CJK_EMOJI_POST,
    facet_byte_slice,
)
from tests.e2e_bluesky.harness import BlueskyE2EEnv
from tests.e2e_bluesky.registry import bluesky_e2e_test


def _iso_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _hex(val: Any) -> str:
    assert isinstance(val, str) and val.strip().startswith("#"), f"Expected hex color, got {val!r}"
    return val.strip().upper()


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


def _extract_font_scale(scales: Any, key: str, idx: int) -> float:
    if isinstance(scales, dict):
        for cand in (key, key.lstrip("+"), int(key)):
            if cand in scales:
                return float(scales[cand])
    elif isinstance(scales, (list, tuple)) and len(scales) > idx:
        return float(scales[idx])
    raise AssertionError(f"Missing font scale entry {key!r} in {scales!r}")


# ============================================================================
# BSKY-F20 — Client ATProto XRPC SDK & Online/Offline Facade (5 Tier 1 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F20-01",
    tier=1,
    features=("BSKY-F20",),
    modes=("local", "live"),
    description="Client SDK completes createSession, refreshSession, and App Password round-trip",
)
def test_t1_f20_01_client_xrpc_session_refresh_and_app_password(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_xrpc_session_refresh_and_app_password",
        min_passed=1,
        env_extra={"BLUESKY_E2E_BASE_URL": env.base_url},
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F20-02",
    tier=1,
    features=("BSKY-F20",),
    modes=("local", "live"),
    description="Client SDK executes PDS repo CRUD, uploadBlob, and Atproto-Repo-Rev RAW overlay",
)
def test_t1_f20_02_client_pds_repo_crud_blob_and_raw(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_pds_repo_crud_blob_and_raw_overlay",
        min_passed=1,
        env_extra={"BLUESKY_E2E_BASE_URL": env.base_url},
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F20-03",
    tier=1,
    features=("BSKY-F20",),
    modes=("local", "live"),
    description="Client SDK hydrates AppView feed, thread, profile, Ozone labels, and Jetstream WS",
)
def test_t1_f20_03_client_appview_ozone_and_jetstream(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_appview_feed_thread_profile_and_ozone_client",
        min_passed=1,
        env_extra={"BLUESKY_E2E_BASE_URL": env.base_url},
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F20-04",
    tier=1,
    features=("BSKY-F20",),
    modes=("local",),
    description="CommunityClientFacade bridges Act-As-Bot, bot App Password, and ES256K service auth",
)
def test_t1_f20_04_client_act_as_bot_and_service_auth(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_act_as_bot_and_service_auth_bridge",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F20-05",
    tier=1,
    features=("BSKY-F20",),
    modes=("local",),
    description="Client offline SQLite fallback, connect.ombhrum.com ATProto URL, and legacy tests pass",
)
def test_t1_f20_05_client_offline_sqlite_and_legacy_compat(env: BlueskyE2EEnv) -> None:
    res_bsky = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_offline_sqlite_fallback_and_connect_base_url",
        min_passed=1,
    )
    res_legacy = env.run_cargo_test(
        "gpui_telegram_client",
        "community_client_tests",
        "",
        min_passed=15,
    )
    assert res_bsky.total_passed >= 1 and not res_bsky.failed_tests
    assert res_legacy.total_passed >= 15 and not res_legacy.failed_tests


# ============================================================================
# BSKY-F21 — Bluesky @bsky.app/alf@0.2.2 Theme & 3-Col Desktop Shell (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F21-01",
    tier=1,
    features=("BSKY-F21",),
    modes=("local",),
    description="ALF theme probe matches exact Light, Dim, Dark, and accent hex tokens",
)
def test_t1_f21_01_alf_theme_hex_tokens(env: BlueskyE2EEnv) -> None:
    ts = env.probe_ui_section("theme_shell")
    light = ts.get("light") or {}
    dim = ts.get("dim") or {}
    dark = ts.get("dark") or {}
    accents = ts.get("accents") or {}
    assert _hex(light.get("bg")) == "#FFFFFF"
    assert _hex(light.get("border_low")) == "#DCE2EA"
    assert _hex(light.get("primary")) == "#006AFF"
    assert _hex(dim.get("bg")) == "#151D28"
    assert _hex(dim.get("border_low")) == "#2C3A4E"
    assert _hex(dim.get("primary")) == "#0F73FF"
    assert _hex(dim.get("link")) == "#4D97FF"
    assert _hex(dark.get("bg")) == "#000000"
    assert _hex(dark.get("border_low")) == "#232E3E"
    assert _hex(dark.get("primary")) == "#006AFF"
    assert _hex(dark.get("link")) == "#4291FF"
    assert _hex(accents.get("like")) == "#EC4899"
    assert _hex(accents.get("repost")) == "#09B35E"
    assert _hex(accents.get("labeler_purple")) == "#6900FF"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F21-02",
    tier=1,
    features=("BSKY-F21",),
    modes=("local",),
    description="3-column desktop shell matches exact 1440px, 1200px, and 900px responsive breakpoints",
)
def test_t1_f21_02_desktop_three_column_breakpoints(env: BlueskyE2EEnv) -> None:
    ts = env.probe_ui_section("theme_shell")
    bps = ts.get("breakpoints") or {}
    vp1440 = bps.get("vp_1440") or {}
    vp1200 = bps.get("vp_1200") or {}
    vp900 = bps.get("vp_900") or {}
    assert vp1440.get("left") == 240 and vp1440.get("center") == 600 and vp1440.get("right") == 300
    assert vp1200.get("left") == 80 and vp1200.get("center") == 600 and vp1200.get("right") == 250
    assert vp1200.get("offset") == -105
    assert vp900.get("left") == 80 and vp900.get("center") == 600 and vp900.get("right") == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F21-03",
    tier=1,
    features=("BSKY-F21",),
    modes=("local",),
    description="LeftNav exposes 48px ProfileCard Human/Bot switcher, 10 nav links, and New post CTA",
)
def test_t1_f21_03_left_nav_profile_switcher_and_cta(env: BlueskyE2EEnv) -> None:
    ts = env.probe_ui_section("theme_shell")
    ln = ts.get("left_nav") or {}
    assert ln.get("profile_card_avatar_px") == 48
    assert ln.get("has_human_bot_switcher") is True
    assert ln.get("nav_items_count") == 10
    assert ln.get("compose_cta_text") == "New post"
    assert ln.get("compose_minimal_px") == 48


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F21-04",
    tier=1,
    features=("BSKY-F21",),
    modes=("local",),
    description="RightNav renders Search, Pinned Feeds, 5 Trends, Featured AI Bots, footer, and font scales",
)
def test_t1_f21_04_right_nav_widgets_and_font_scales(env: BlueskyE2EEnv) -> None:
    ts = env.probe_ui_section("theme_shell")
    rn = ts.get("right_nav") or {}
    assert rn.get("has_search") is True
    assert rn.get("has_pinned_feeds") is True
    assert rn.get("trending_count") == 5
    assert rn.get("has_featured_ai_bots") is True
    assert rn.get("has_footer") is True
    scales = ts.get("font_scales")
    assert abs(_extract_font_scale(scales, "-1", 0) - 0.9375) < 1e-4
    assert abs(_extract_font_scale(scales, "0", 1) - 1.0) < 1e-4
    assert abs(_extract_font_scale(scales, "+1", 2) - 1.0625) < 1e-4


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F21-05",
    tier=1,
    features=("BSKY-F21",),
    modes=("local",),
    description="Bluesky shell mounts inside 52px PageRail inset card with zero legacy blue pills",
)
def test_t1_f21_05_inset_card_shell_and_cargo_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f21_alf_themes_breakpoints_and_inset_card_shell",
        min_passed=1,
    )
    assert res.total_passed >= 1 and not res.failed_tests
    hs = (env.probe_ui_section("theme_shell").get("host_shell") or {})
    assert hs.get("page_rail_width_px") == 52
    assert hs.get("mounted_inside_inset_card") is True
    assert hs.get("legacy_blue_pill_count") == 0
    assert hs.get("alf_blues_flagged_legacy") == 0


# ============================================================================
# BSKY-F22 — Home Header, Pinned Feed TabBar & Live New-Posts Stream (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F22-01",
    tier=1,
    features=("BSKY-F22",),
    modes=("local",),
    description="Home header displays 28px butterfly mark and 600px sticky TabBar with 3px underline",
)
def test_t1_f22_01_home_header_butterfly_and_tabbar(env: BlueskyE2EEnv) -> None:
    hf = env.probe_ui_section("home_feeds")
    assert hf.get("butterfly_size_px") == 28
    assert hf.get("tab_bar_width_px") == 600
    assert hf.get("active_underline_px") == 3
    tabs = hf.get("default_tabs") or []
    assert "Following" in tabs and "Discover" in tabs


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F22-02",
    tier=1,
    features=("BSKY-F22",),
    modes=("local", "live"),
    description="getPreferences returns savedFeedsPrefV2 and getTimeline hydrates authenticated posts",
)
def test_t1_f22_02_preferences_saved_feeds_and_timeline(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f22tl")
    post = _create_post(env, acct, f"home timeline post {secrets.token_hex(3)}")
    prefs_resp = env.xrpc_get("app.bsky.actor.getPreferences", auth=acct, expected_status=200)
    prefs = prefs_resp.require_json().get("preferences") or []
    assert any(
        isinstance(p, dict) and "savedFeedsPrefV2" in str(p.get("$type", ""))
        for p in prefs
    ), f"Expected savedFeedsPrefV2 in getPreferences: {prefs!r}"
    tl_resp = env.xrpc_get(
        "app.bsky.feed.getTimeline", params={"limit": 10}, auth=acct, expected_status=200
    )
    tl_data = tl_resp.require_json()
    feed_items = tl_data.get("feed") or []
    assert isinstance(feed_items, list) and len(feed_items) >= 1
    uris = [(it.get("post") or {}).get("uri") for it in feed_items]
    assert post["uri"] in uris
    first_post = feed_items[0].get("post") or {}
    assert isinstance(first_post.get("uri"), str) and isinstance(first_post.get("record"), dict)


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F22-03",
    tier=1,
    features=("BSKY-F22",),
    modes=("local", "live"),
    description="Discover and Bot Showcase feeds hydrate FeedViewPosts and paginate without duplicates",
)
def test_t1_f22_03_discover_and_bot_showcase_feed_pagination(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f22fg")
    for idx in range(4):
        _create_post(env, acct, f"discover page candidate #{idx} {secrets.token_hex(3)}")
    _, bot = env.create_human_and_bot(prefix="f22bot")
    bot_res = env.bot_api_call(bot.bot_token, "community.createPost", {"text": "bot showcase feed post"})
    assert bot_res.status == 200

    desc = env.xrpc_get("app.bsky.feed.describeFeedGenerator", expected_status=200).require_json()
    feed_uris = [f.get("uri", "") for f in (desc.get("feeds") or [])]
    discover_uri = next((u for u in feed_uris if "discover" in u), "")
    bot_uri = next((u for u in feed_uris if "bot-showcase" in u), "")
    assert discover_uri.startswith("at://") and bot_uri.startswith("at://")

    page1 = env.xrpc_get(
        "app.bsky.feed.getFeed", params={"feed": discover_uri, "limit": 2}, expected_status=200
    ).require_json()
    p1_items = page1.get("feed") or []
    assert len(p1_items) >= 1
    p1_uris = [(it.get("post") or {}).get("uri") for it in p1_items]
    assert all(isinstance(u, str) and u.startswith("at://") for u in p1_uris)
    cursor = page1.get("cursor")
    if cursor:
        page2 = env.xrpc_get(
            "app.bsky.feed.getFeed",
            params={"feed": discover_uri, "limit": 2, "cursor": cursor},
            expected_status=200,
        ).require_json()
        p2_uris = [(it.get("post") or {}).get("uri") for it in (page2.get("feed") or [])]
        assert not (set(p1_uris) & set(p2_uris)), f"Duplicate posts across pages: {p1_uris} vs {p2_uris}"

    bs_data = env.xrpc_get(
        "app.bsky.feed.getFeed", params={"feed": bot_uri, "limit": 5}, expected_status=200
    ).require_json()
    bs_items = bs_data.get("feed") or []
    assert isinstance(bs_items, list) and len(bs_items) >= 1


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F22-04",
    tier=1,
    features=("BSKY-F22",),
    modes=("local",),
    description="Home stream exposes 42px LoadLatestBtn, live firehose banner, soft reset, and cursor paging",
)
def test_t1_f22_04_load_latest_firehose_banner_and_pagination(env: BlueskyE2EEnv) -> None:
    hf = env.probe_ui_section("home_feeds")
    assert hf.get("load_latest_btn_px") == 42
    assert hf.get("has_live_firehose_banner") is True
    assert hf.get("soft_reset_triggered") is True
    assert hf.get("pagination_cursor_advanced") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F22-05",
    tier=1,
    features=("BSKY-F22",),
    modes=("local",),
    description="Desktop Rust test verifies Home header, TabBar switching, paging, and empty-feed recovery",
)
def test_t1_f22_05_home_feeds_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f22_home_header_tabbar_load_latest_and_empty_recovery",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F23 — PostFeedItem + 10 ATProto Embeds + Ozone Shields + Controls (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F23-01",
    tier=1,
    features=("BSKY-F23",),
    modes=("local",),
    description="PostFeedItem renders 42px avatar, 2px connectors, BotBadge/role pill, CJK facets, and Translate",
)
def test_t1_f23_01_post_card_geometry_badges_and_facets(env: BlueskyE2EEnv) -> None:
    pc = env.probe_ui_section("post_card")
    assert pc.get("avatar_px") == 42
    assert pc.get("thread_line_px") == 2
    assert pc.get("has_verified_and_bot_badge") is True
    assert pc.get("has_bot_model_role_pill") is True
    assert pc.get("cjk_emoji_facet_utf8_bytes_ok") is True
    assert pc.get("inline_translate_toggles") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F23-02",
    tier=1,
    features=("BSKY-F23",),
    modes=("local",),
    description="PostFeedItem supports all 10 ATProto embeds, 1-4 image grids, ALT badge, and Lightbox",
)
def test_t1_f23_02_post_card_all_ten_embeds_and_gallery(env: BlueskyE2EEnv) -> None:
    pc = env.probe_ui_section("post_card")
    expected_embeds = {
        "images",
        "gallery",
        "external",
        "video",
        "record",
        "recordWithMedia",
        "feed",
        "list",
        "starter_pack",
        "placeholders",
    }
    supported = set(pc.get("supported_embed_types") or [])
    assert expected_embeds.issubset(supported), f"Missing embed types: {expected_embeds - supported}"
    assert pc.get("image_grid_layouts") == [1, 2, 3, 4]
    assert pc.get("alt_badge_visible") is True
    assert pc.get("lightbox_action_emitted") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F23-03",
    tier=1,
    features=("BSKY-F23",),
    modes=("local",),
    description="PostFeedItem ContentHider, 6-control bar (#EC4899 Like), at:// share, and 14-item PostMenu work",
)
def test_t1_f23_03_post_card_hider_controls_and_menu(env: BlueskyE2EEnv) -> None:
    pc = env.probe_ui_section("post_card")
    ch = pc.get("content_hider") or {}
    ctrl = pc.get("controls") or {}
    assert ch.get("overridable_toggles_show") is True
    assert _hex(ctrl.get("like_hex")) == "#EC4899"
    assert ctrl.get("bookmark_toggled") is True
    assert ctrl.get("share_has_at_uri_and_did") is True
    assert ctrl.get("share_to_chat_emitted") is True
    assert int(ctrl.get("post_menu_item_count", 0)) >= 14


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F23-04",
    tier=1,
    features=("BSKY-F23",),
    modes=("local", "live"),
    description="Hydrated PostView preserves CJK UTF-8 facets, recordWithMedia embed, counts, and bot label",
)
def test_t1_f23_04_hydrated_post_view_facets_embed_and_bot_label(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f23pv")
    quoted = _create_post(env, acct, "quoted base post")
    mention_slice = facet_byte_slice(UTF8_CJK_EMOJI_POST, "@alice.bsky.social")
    tag_slice = facet_byte_slice(UTF8_CJK_EMOJI_POST, "#rust")
    rich = _create_post(
        env,
        acct,
        UTF8_CJK_EMOJI_POST,
        facets=[
            {
                "index": mention_slice,
                "features": [{"$type": "app.bsky.richtext.facet#mention", "did": acct.did}],
            },
            {
                "index": tag_slice,
                "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": "rust"}],
            },
        ],
        embed={
            "$type": "app.bsky.embed.recordWithMedia",
            "record": {"record": {"uri": quoted["uri"], "cid": quoted["cid"]}},
            "media": {
                "$type": "app.bsky.embed.external",
                "external": {
                    "uri": "https://bsky.app",
                    "title": "Bluesky External Card",
                    "description": "ATProto link preview",
                },
            },
        },
    )

    human, bot = env.create_human_and_bot(prefix="f23bot")
    bot_did = bot.did or _resolve_actor_did(env, bot.actor_id, human.token)
    env.bot_api_call(bot.bot_token, "community.createPost", {"text": "bot label check post"})
    bot_feed = env.xrpc_get(
        "app.bsky.feed.getAuthorFeed", params={"actor": bot_did, "limit": 5}, expected_status=200
    ).require_json()["feed"]
    assert len(bot_feed) >= 1
    bot_post_uri = (bot_feed[0].get("post") or {}).get("uri")
    assert isinstance(bot_post_uri, str) and bot_post_uri.startswith("at://")

    posts = env.xrpc_get(
        "app.bsky.feed.getPosts",
        params={"uris": [rich["uri"], bot_post_uri]},
        expected_status=200,
    ).require_json()["posts"]
    by_uri = {p.get("uri"): p for p in posts}
    rpv = by_uri.get(rich["uri"]) or {}
    bpv = by_uri.get(bot_post_uri) or {}
    rec_facets = (rpv.get("record") or {}).get("facets") or []
    assert len(rec_facets) == 2 and rec_facets[0].get("index") == mention_slice
    assert "recordWithMedia" in str((rpv.get("embed") or {}).get("$type", ""))
    for cnt_key in ("replyCount", "repostCount", "quoteCount", "likeCount"):
        assert isinstance(rpv.get(cnt_key), int), f"Missing int {cnt_key} on PostView"
    bot_labels = [lb.get("val") for lb in ((bpv.get("author") or {}).get("labels") or [])]
    assert "bot" in bot_labels, f"Expected 'bot' label on bot author: {bpv.get('author')!r}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F23-05",
    tier=1,
    features=("BSKY-F23",),
    modes=("local",),
    description="Desktop Rust test verifies PostFeedItem 10 embeds, shields, 6-control bar, and PostMenu",
)
def test_t1_f23_05_post_card_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f23_post_feed_item_10_embeds_shields_and_controls",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F24 — PostThread View (Ancestors, Anchor, Gates & Reply Tree) (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F24-01",
    tier=1,
    features=("BSKY-F24",),
    modes=("local",),
    description="PostThread probe matches linear 42px avi, 16px tree indent, 24px tree avi, and 16.9px anchor",
)
def test_t1_f24_01_post_thread_geometry_and_anchor_specs(env: BlueskyE2EEnv) -> None:
    pt = env.probe_ui_section("post_thread")
    assert pt.get("linear_avi_px") == 42
    assert pt.get("tree_indent_px") == 16
    assert pt.get("tree_avi_px") == 24
    assert abs(float(pt.get("anchor_font_px", 0.0)) - 16.9) < 0.05
    assert pt.get("anchor_single_image_uncropped") is True
    assert pt.get("has_exact_timestamp") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F24-02",
    tier=1,
    features=("BSKY-F24",),
    modes=("local", "live"),
    description="getPostThread hydrates 3-level ancestor parent chain and child replies accurately",
)
def test_t1_f24_02_post_thread_three_level_ancestors_and_replies(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f24tr")
    root = _create_post(env, acct, "thread ancestor root")
    child1 = _create_post(
        env,
        acct,
        "thread level 1 reply",
        reply={
            "root": {"uri": root["uri"], "cid": root["cid"]},
            "parent": {"uri": root["uri"], "cid": root["cid"]},
        },
    )
    child2 = _create_post(
        env,
        acct,
        "thread level 2 reply",
        reply={
            "root": {"uri": root["uri"], "cid": root["cid"]},
            "parent": {"uri": child1["uri"], "cid": child1["cid"]},
        },
    )
    th = env.xrpc_get(
        "app.bsky.feed.getPostThread",
        params={"uri": child2["uri"], "depth": 6, "parentHeight": 80},
        expected_status=200,
    ).require_json()["thread"]
    assert (th.get("post") or {}).get("uri") == child2["uri"]
    parent1 = th.get("parent") or {}
    parent0 = parent1.get("parent") or {}
    assert (parent1.get("post") or {}).get("uri") == child1["uri"]
    assert (parent0.get("post") or {}).get("uri") == root["uri"]

    root_th = env.xrpc_get(
        "app.bsky.feed.getPostThread",
        params={"uri": root["uri"], "depth": 6, "parentHeight": 80},
        expected_status=200,
    ).require_json()["thread"]
    reply_uris = [(r.get("post") or {}).get("uri") for r in (root_th.get("replies") or [])]
    assert child1["uri"] in reply_uris


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F24-03",
    tier=1,
    features=("BSKY-F24",),
    modes=("local", "live"),
    description="Thread engagement lists (getLikes, getRepostedBy, getQuotes) and split anchor counts align",
)
def test_t1_f24_03_thread_engagement_lists_and_split_counts(env: BlueskyE2EEnv) -> None:
    a = env.create_pds_account(prefix="f24ea")
    b = env.create_pds_account(prefix="f24eb")
    root = _create_post(env, a, "engagement counts anchor post")
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": b.did,
            "collection": "app.bsky.feed.like",
            "record": {
                "$type": "app.bsky.feed.like",
                "subject": {"uri": root["uri"], "cid": root["cid"]},
                "createdAt": _iso_now(),
            },
        },
        auth=b,
        expected_status=200,
    )
    env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": b.did,
            "collection": "app.bsky.feed.repost",
            "record": {
                "$type": "app.bsky.feed.repost",
                "subject": {"uri": root["uri"], "cid": root["cid"]},
                "createdAt": _iso_now(),
            },
        },
        auth=b,
        expected_status=200,
    )
    quote = _create_post(
        env,
        b,
        "quote of anchor post",
        embed={"$type": "app.bsky.embed.record", "record": {"uri": root["uri"], "cid": root["cid"]}},
    )
    likes = env.xrpc_get("app.bsky.feed.getLikes", params={"uri": root["uri"]}, expected_status=200).require_json()["likes"]
    reposts = env.xrpc_get("app.bsky.feed.getRepostedBy", params={"uri": root["uri"]}, expected_status=200).require_json()["repostedBy"]
    quotes = env.xrpc_get("app.bsky.feed.getQuotes", params={"uri": root["uri"]}, expected_status=200).require_json()["posts"]
    assert any((lk.get("actor") or {}).get("did") == b.did for lk in likes)
    assert any(rp.get("did") == b.did for rp in reposts)
    assert any(qp.get("uri") == quote["uri"] for qp in quotes)
    th_post = env.xrpc_get(
        "app.bsky.feed.getPostThread", params={"uri": root["uri"]}, expected_status=200
    ).require_json()["thread"]["post"]
    assert th_post.get("repostCount") == 1 and th_post.get("quoteCount") == 1
    if env.mode == "local":
        pt = env.probe_ui_section("post_thread")
        assert pt.get("split_repost_and_quote_counts") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F24-04",
    tier=1,
    features=("BSKY-F24",),
    modes=("local",),
    description="PostThread renders WhoCanReply badge, 24px compose prompt, hidden replies reveal, and Summon Bot",
)
def test_t1_f24_04_post_thread_gates_prompt_and_summon_bot(env: BlueskyE2EEnv) -> None:
    pt = env.probe_ui_section("post_thread")
    assert pt.get("who_can_reply_badge_visible") is True
    assert pt.get("compose_prompt_avi_px") == 24
    assert pt.get("show_other_replies_reveals_hidden") is True
    assert pt.get("summon_bot_popover_opens") is True
    assert pt.get("split_repost_and_quote_counts") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F24-05",
    tier=1,
    features=("BSKY-F24",),
    modes=("local",),
    description="Desktop Rust test verifies PostThread ancestors, anchor, tree layout, gates, and Summon Bot",
)
def test_t1_f24_05_post_thread_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f24_post_thread_ancestors_anchor_gates_and_tree",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F25 — Multi-Post Composer + AI Bot First-Class Compose Tools (5 T1)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F25-01",
    tier=1,
    features=("BSKY-F25",),
    modes=("local",),
    description="Composer tracks 300-grapheme UAX #29 count, 1000 draft cap, and @bot/#tag autocomplete",
)
def test_t1_f25_01_composer_grapheme_bounds_and_autocomplete(env: BlueskyE2EEnv) -> None:
    comp = env.probe_ui_section("composer")
    assert comp.get("max_graphemes") == 300
    assert comp.get("max_draft_graphemes") == 1000
    g_cnt = int(comp.get("cjk_zwj_grapheme_count", 0))
    assert 0 < g_cnt < len(UTF8_CJK_EMOJI_POST.encode("utf-8"))
    assert comp.get("mention_bot_autocomplete_ok") is True
    assert comp.get("hashtag_autocomplete_ok") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F25-02",
    tier=1,
    features=("BSKY-F25",),
    modes=("local",),
    description="Composer supports 1/N multi-post numbering, 4 images, 2000-char ALT, link card, and 4 self-labels",
)
def test_t1_f25_02_composer_thread_gallery_alt_and_self_labels(env: BlueskyE2EEnv) -> None:
    comp = env.probe_ui_section("composer")
    assert comp.get("multi_post_thread_numbering") == "1/3"
    assert comp.get("max_gallery_images") == 4
    assert comp.get("max_alt_text") == 2000
    assert comp.get("link_card_resolved") is True
    assert set(comp.get("self_label_values") or []) == {
        "sexual",
        "nudity",
        "porn",
        "graphic-media",
    }


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F25-03",
    tier=1,
    features=("BSKY-F25",),
    modes=("local",),
    description="Composer exposes all Threadgate/Postgate controls, draft round-trip, and AI Bot compose tools",
)
def test_t1_f25_03_composer_gates_drafts_and_ai_bot_tools(env: BlueskyE2EEnv) -> None:
    comp = env.probe_ui_section("composer")
    rules = {str(r).lower() for r in (comp.get("threadgate_rules_supported") or [])}
    expected_rules = {"everybody", "nobody", "mentioned", "followers", "following", "list"}
    assert expected_rules.issubset(rules), f"Missing threadgate rules: {expected_rules - rules}"
    assert comp.get("postgate_disable_quotes_supported") is True
    assert comp.get("draft_roundtrip_ok") is True
    bt = comp.get("bot_tools") or {}
    assert bt.get("act_as_bot") is True
    assert bt.get("co_draft") is True
    assert bt.get("summon_bot") is True
    assert bt.get("attach_creation") is True


def _make_valid_tid() -> str:
    alphabet = "234567abcdefghijklmnopqrstuvwxyz"
    raw = secrets.token_bytes(12)
    tail = "".join(alphabet[b % len(alphabet)] for b in raw)
    tid = "3" + tail
    assert TID_RE.fullmatch(tid)
    return tid


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F25-04",
    tier=1,
    features=("BSKY-F25",),
    modes=("local", "live"),
    description="Draft CRUD and atomic applyWrites 2-post thread with rkey-matched threadgate and self-labels succeed",
)
def test_t1_f25_04_draft_crud_and_atomic_thread_apply_writes(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f25dr")
    created_draft = env.xrpc_post(
        "app.bsky.draft.createDraft",
        {
            "draft": {
                "deviceName": "e2e-desktop",
                "posts": [{"text": "Draft post before publishing"}],
            }
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    draft_id = created_draft.get("id")
    assert isinstance(draft_id, str) and len(draft_id) > 0
    drafts = env.xrpc_get("app.bsky.draft.getDrafts", auth=acct, expected_status=200).require_json().get("drafts") or []
    assert any(d.get("id") == draft_id for d in drafts)
    env.xrpc_post("app.bsky.draft.deleteDraft", {"id": draft_id}, auth=acct, expected_status=200)

    root_rkey = _make_valid_tid()
    root_uri = f"at://{acct.did}/app.bsky.feed.post/{root_rkey}"
    aw1 = env.xrpc_post(
        "com.atproto.repo.applyWrites",
        {
            "repo": acct.did,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "rkey": root_rkey,
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "Thread part 1/2 with self-label",
                        "createdAt": _iso_now(),
                        "labels": {
                            "$type": "com.atproto.label.defs#selfLabels",
                            "values": [{"val": "graphic-media"}],
                        },
                    },
                },
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.threadgate",
                    "rkey": root_rkey,
                    "value": {
                        "$type": "app.bsky.feed.threadgate",
                        "post": root_uri,
                        "allow": [{"$type": "app.bsky.feed.threadgate#followerRule"}],
                        "createdAt": _iso_now(),
                    },
                },
            ],
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    results1: List[Dict[str, Any]] = aw1.get("results") or []
    assert len(results1) == 2 and results1[0].get("uri") == root_uri
    root_cid = results1[0]["cid"]

    aw2 = env.xrpc_post(
        "com.atproto.repo.applyWrites",
        {
            "repo": acct.did,
            "writes": [
                {
                    "$type": "com.atproto.repo.applyWrites#create",
                    "collection": "app.bsky.feed.post",
                    "value": {
                        "$type": "app.bsky.feed.post",
                        "text": "Thread part 2/2",
                        "createdAt": _iso_now(),
                        "reply": {
                            "root": {"uri": root_uri, "cid": root_cid},
                            "parent": {"uri": root_uri, "cid": root_cid},
                        },
                    },
                }
            ],
        },
        auth=acct,
        expected_status=200,
    ).require_json()
    part2_uri = (aw2.get("results") or [{}])[0].get("uri")
    th = env.xrpc_get(
        "app.bsky.feed.getPostThread", params={"uri": root_uri}, auth=acct, expected_status=200
    ).require_json()["thread"]
    reply_uris = [(r.get("post") or {}).get("uri") for r in (th.get("replies") or [])]
    assert part2_uri in reply_uris
    assert (th.get("post") or {}).get("threadgate") is not None


@bluesky_e2e_test(
    test_id="TEST-BSKY-T1-F25-05",
    tier=1,
    features=("BSKY-F25",),
    modes=("local",),
    description="Desktop Rust test verifies Composer graphemes, threads, gallery ALT, gates, and bot tools",
)
def test_t1_f25_05_composer_rust_test(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_desktop",
        "bluesky_desktop_ui_e2e",
        "bsky_f25_composer_graphemes_facets_gates_and_bot_tools",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests
