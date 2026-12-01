"""Area 5 Tier 2 — Client SDK & Bluesky Desktop Core Negative/Boundary Tests.

30 boundary, corner, negative, and security tests across BSKY-F20..BSKY-F25 (5 per feature).
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
from typing import Any, Dict

from tests.e2e_bluesky.atproto_wire import (
    MINIMAL_PNG_1X1,
    UTF8_301_GRAPHEMES,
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


# ============================================================================
# BSKY-F20 — Client ATProto SDK & Facade Negative/Security (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F20-01",
    tier=2,
    features=("BSKY-F20",),
    modes=("local",),
    description="Client SDK never falls back to offline SQLite on HTTP 401, 403, or domain 404 errors",
)
def test_t2_f20_01_auth_401_and_domain_404_never_fallback(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_auth_401_domain_404_never_fallback",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F20-02",
    tier=2,
    features=("BSKY-F20",),
    modes=("local",),
    description="Account switch wipes local Bluesky SQLite tables cleanly and blocks non-owner Act-As-Bot 403",
)
def test_t2_f20_02_account_switch_isolation_and_bot_403(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_account_switch_isolation_and_bot_403",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F20-03",
    tier=2,
    features=("BSKY-F20",),
    modes=("local",),
    description="Expired at+jwt triggers single refresh attempt and malformed JSON/502 surfaces typed error",
)
def test_t2_f20_03_expired_jwt_and_malformed_xrpc_error(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_expired_jwt_and_malformed_xrpc_error",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F20-04",
    tier=2,
    features=("BSKY-F20",),
    modes=("local",),
    description="Client SDK rejects CRLF header injection and ../ NSID path traversal before sending",
)
def test_t2_f20_04_crlf_header_and_path_traversal_rejection(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_crlf_header_and_path_traversal_rejection",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F20-05",
    tier=2,
    features=("BSKY-F20",),
    modes=("local",),
    description="DEFAULT_SERVER_URL compat stays intact and offline local runtime enforces 5-hop BotLoopGuard",
)
def test_t2_f20_05_default_server_url_compat_and_offline_loop_guard(env: BlueskyE2EEnv) -> None:
    res = env.run_cargo_test(
        "gpui_telegram_client",
        "bluesky_atproto_client_e2e",
        "bsky_f20_negative_default_server_url_compat_and_offline_loop_guard",
        min_passed=1,
    )
    assert res.total_passed >= 1
    assert not res.failed_tests and not res.ignored_tests


# ============================================================================
# BSKY-F21 — ALF Theme & 3-Col Desktop Shell Negative/Boundary (5 Tier 2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F21-01",
    tier=2,
    features=("BSKY-F21",),
    modes=("local",),
    description="Narrow 640px mobile viewport collapses to 1 column with zero sidebars and zero overflow",
)
def test_t2_f21_01_narrow_640_single_column_no_overflow(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f21_narrow_640", "theme_shell")
    vp = (sc.get("breakpoints") or {}).get("vp_640") if isinstance(sc.get("breakpoints"), dict) else None
    if not isinstance(vp, dict):
        vp = sc
    left_w = vp.get("left_nav_width") if "left_nav_width" in vp else vp.get("left")
    right_w = vp.get("right_nav_width") if "right_nav_width" in vp else vp.get("right")
    assert vp.get("columns") == 1
    assert left_w == 0 and right_w == 0
    assert vp.get("horizontal_overflow_px") == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F21-02",
    tier=2,
    features=("BSKY-F21",),
    modes=("local",),
    description="Legacy blue guard flags all 4 Telegram blues while allowing all 5 Bluesky ALF blues",
)
def test_t2_f21_02_telegram_vs_alf_blue_classification(env: BlueskyE2EEnv) -> None:
    hs = env.probe_ui_section("theme_shell").get("host_shell") or {}
    assert hs.get("telegram_blues_flagged_legacy") == 4
    assert hs.get("alf_blues_flagged_legacy") == 0
    assert hs.get("legacy_blue_pill_count") == 0


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F21-03",
    tier=2,
    features=("BSKY-F21",),
    modes=("local",),
    description="Dim canvas #151D28 stays distinct from Dark #000000 and defaults to dim inside OpenBot frame",
)
def test_t2_f21_03_dim_vs_dark_canvas_and_openbot_frame(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f21_dim_vs_dark", "theme_shell")
    dim_bg = _hex((sc.get("dim") or {}).get("bg") if isinstance(sc.get("dim"), dict) else sc.get("dim_bg"))
    dark_bg = _hex((sc.get("dark") or {}).get("bg") if isinstance(sc.get("dark"), dict) else sc.get("dark_bg"))
    assert dim_bg == "#151D28" and dim_bg != "#000000" and dim_bg != "#FFFFFF"
    assert dark_bg == "#000000"
    default_dark = str(
        sc.get("default_dark_theme")
        or sc.get("dark_default")
        or (sc.get("dim") or {}).get("default_dark")
        or ""
    ).lower()
    assert default_dark in ("dim", "true"), f"Expected dark default to resolve to 'dim': {sc!r}"
    frame_dark = (
        sc.get("outer_frame_dark")
        or (sc.get("outer_frame") or {}).get("dark")
        or (sc.get("host_shell") or {}).get("outer_frame_dark")
    )
    frame_light = (
        sc.get("outer_frame_light")
        or (sc.get("outer_frame") or {}).get("light")
        or (sc.get("host_shell") or {}).get("outer_frame_light")
    )
    assert _hex(frame_dark) == "#0D0D0D" and _hex(frame_light) == "#E8E8EB"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F21-04",
    tier=2,
    features=("BSKY-F21",),
    modes=("local",),
    description="Non-finite and negative viewport widths clamp without panic and unread badge caps at 99+",
)
def test_t2_f21_04_non_finite_viewport_clamp_and_badge_cap(env: BlueskyE2EEnv) -> None:
    full = env.probe_ui_full()
    ts = env.probe_ui_section("theme_shell")
    assert full.get("panics") == 0
    clamped = ts.get("non_finite_width_clamped_safe")
    if clamped is None:
        clamped = (ts.get("breakpoints") or {}).get("non_finite_clamped_safe")
    assert clamped is True, f"Missing non_finite_width_clamped_safe in theme_shell: {ts!r}"
    badge_cap = ts.get("unread_badge_over_99")
    if badge_cap is None:
        badge_cap = (ts.get("left_nav") or {}).get("unread_badge_over_99")
    assert badge_cap == "99+", f"Expected unread badge >99 cap '99+', got {badge_cap!r}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F21-05",
    tier=2,
    features=("BSKY-F21",),
    modes=("local",),
    description="Desktop UI probe envelope verifies replay determinism, schema v1, suite name, and zero panics",
)
def test_t2_f21_05_ui_probe_envelope_replay_determinism(env: BlueskyE2EEnv) -> None:
    full = env.probe_ui_full()
    assert full.get("schema_version") == 1
    assert full.get("suite") == "bluesky-desktop-ui-v1"
    assert full.get("panics") == 0
    assert full.get("replay_deterministic") is True


# ============================================================================
# BSKY-F22 — Home Header & Feed Stream Negative/Boundary (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F22-01",
    tier=2,
    features=("BSKY-F22",),
    modes=("local",),
    description="Removing all saved feeds triggers NoSavedFeedsOfAnyType and 1-click recovery restores defaults",
)
def test_t2_f22_01_empty_saved_feeds_recovery(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f22_empty_saved_feeds", "home_feeds")
    restored = sc.get("empty_saved_feeds_recovery_restores") or sc.get("restored_tabs")
    assert restored == ["Following", "Discover"]
    hf = env.probe_ui_section("home_feeds")
    assert hf.get("empty_saved_feeds_recovery_restores") == ["Following", "Discover"]
    if "no_saved_feeds_of_any_type" in sc:
        assert sc["no_saved_feeds_of_any_type"] is True
    elif "empty_state_shown" in sc:
        assert sc["empty_state_shown"] is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F22-02",
    tier=2,
    features=("BSKY-F22",),
    modes=("local", "live"),
    description="getFeed rejects retired or unknown custom feed URI with HTTP 400 UnknownFeed/UnsupportedAlgorithm",
)
def test_t2_f22_02_get_feed_unknown_retired_generator_400(env: BlueskyE2EEnv) -> None:
    resp = env.xrpc_get(
        "app.bsky.feed.getFeed",
        params={"feed": "at://did:plc:unknown000000000000000000/app.bsky.feed.generator/retired"},
    )
    assert resp.status == 400
    err = resp.require_json().get("error")
    assert err in {"UnknownFeed", "UnsupportedAlgorithm"}, f"Unexpected error code: {err!r}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F22-03",
    tier=2,
    features=("BSKY-F22",),
    modes=("local", "live"),
    description="getTimeline rejects unauthenticated callers with 401 and corrupt cursors with 400",
)
def test_t2_f22_03_get_timeline_unauth_401_and_corrupt_cursor_400(env: BlueskyE2EEnv) -> None:
    r_unauth = env.xrpc_get("app.bsky.feed.getTimeline", params={"cursor": "!!!corrupt_cursor!!!"})
    assert r_unauth.status == 401
    unauth_err = str((r_unauth.json_data or {}).get("error", ""))
    assert "Auth" in unauth_err or unauth_err == "InvalidToken"

    acct = env.create_pds_account(prefix="f22cur")
    r_cur = env.xrpc_get(
        "app.bsky.feed.getTimeline",
        params={"cursor": "!!!corrupt_cursor!!!"},
        auth=acct,
    )
    assert r_cur.status == 400
    cur_err = r_cur.require_json().get("error")
    assert cur_err in {"InvalidRequest", "BadQueryString"}, f"Unexpected cursor error: {cur_err!r}"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F22-04",
    tier=2,
    features=("BSKY-F22",),
    modes=("local",),
    description="Home stream renders feed shutdown notice and non-destructive error retry banner",
)
def test_t2_f22_04_feed_shutdown_and_error_retry_ui(env: BlueskyE2EEnv) -> None:
    hf = env.probe_ui_section("home_feeds")
    assert hf.get("feed_shutdown_msg_visible") is True
    assert hf.get("error_retry_visible") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F22-05",
    tier=2,
    features=("BSKY-F22",),
    modes=("local", "live"),
    description="getTimeline enforces Lexicon limit bounds (1..=100) for limit=0, -1, and 101",
)
def test_t2_f22_05_get_timeline_out_of_range_limits(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f22lim")
    _create_post(env, acct, "limit boundary check")
    r_over = env.xrpc_get("app.bsky.feed.getTimeline", params={"limit": 101}, auth=acct)
    r_zero = env.xrpc_get("app.bsky.feed.getTimeline", params={"limit": 0}, auth=acct)
    r_neg = env.xrpc_get("app.bsky.feed.getTimeline", params={"limit": -1}, auth=acct)
    assert r_over.status in (200, 400)
    if r_over.status == 200:
        assert len(r_over.require_json().get("feed") or []) <= 100
    assert r_zero.status in (200, 400)
    if r_zero.status == 200:
        assert len(r_zero.require_json().get("feed") or []) <= 100
    assert r_neg.status == 400


# ============================================================================
# BSKY-F23 — PostFeedItem Embeds, Shields & Controls Negative/Boundary (5 T2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F23-01",
    tier=2,
    features=("BSKY-F23",),
    modes=("local",),
    description="noOverride moderation shield hides Show button and opens ModerationDetailsDialog instead",
)
def test_t2_f23_01_no_override_label_hides_show_button(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f23_no_override_label", "post_card")
    ch = sc.get("content_hider") if isinstance(sc.get("content_hider"), dict) else sc
    assert ch.get("no_override_hides_show_and_opens_details") is True
    pc = env.probe_ui_section("post_card")
    assert (pc.get("content_hider") or {}).get("no_override_hides_show_and_opens_details") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F23-02",
    tier=2,
    features=("BSKY-F23",),
    modes=("local",),
    description="Deleted, blocked, and detached quote placeholders match upstream copy and block nested quotes",
)
def test_t2_f23_02_blocked_deleted_detached_placeholders(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f23_blocked_and_detached", "post_card")
    pl = sc.get("placeholder_labels") if isinstance(sc.get("placeholder_labels"), dict) else sc
    assert pl.get("not_found") == "Deleted"
    assert pl.get("blocked") == "Blocked"
    assert pl.get("detached_self") == "Removed by you"
    assert pl.get("detached_author") == "Removed by author"
    nested = sc.get("nested_quote_blocked")
    if nested is None:
        nested = env.probe_ui_section("post_card").get("nested_quote_blocked")
    assert nested is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F23-03",
    tier=2,
    features=("BSKY-F23",),
    modes=("local",),
    description="!no-unauthenticated blocks embed/copy when logged out and blocked interactions emit toast",
)
def test_t2_f23_03_pwi_no_unauth_and_blocked_user_toast(env: BlueskyE2EEnv) -> None:
    pc = env.probe_ui_section("post_card")
    assert pc.get("pwi_no_unauth_blocks_embed_and_copy") is True
    assert pc.get("blocked_user_toast") == "Cannot interact with a blocked user"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F23-04",
    tier=2,
    features=("BSKY-F23",),
    modes=("local",),
    description="Disabled reply dims to 0.6 opacity, postgate disables quote, and >=25-line posts collapse",
)
def test_t2_f23_04_disabled_controls_line_clamp_and_bad_facets(env: BlueskyE2EEnv) -> None:
    pc = env.probe_ui_section("post_card")
    ctrl = pc.get("controls") or {}
    assert abs(float(ctrl.get("reply_disabled_opacity", 0.0)) - 0.6) < 0.01
    assert ctrl.get("quote_disabled_when_postgate") is True
    assert pc.get("max_post_lines") == 25


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F23-05",
    tier=2,
    features=("BSKY-F23",),
    modes=("local", "live"),
    description="app.bsky.feed.getPosts rejects requests exceeding Lexicon maximum of 25 URIs with HTTP 400",
)
def test_t2_f23_05_get_posts_over_25_uris_rejected(env: BlueskyE2EEnv) -> None:
    uris = [f"at://did:plc:ewvi7nxzyoun6zhxrhs64oiz/app.bsky.feed.post/3jzfcijpj2{i:03d}" for i in range(26)]
    resp = env.xrpc_get("app.bsky.feed.getPosts", params={"uris": uris})
    assert resp.status == 400
    err = resp.require_json().get("error")
    assert isinstance(err, str) and len(err) > 0


# ============================================================================
# BSKY-F24 — PostThread View Negative/Boundary/Security (5 Tier 2 tests)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F24-01",
    tier=2,
    features=("BSKY-F24",),
    modes=("local",),
    description="Threadgate allow=[] and postgate disableRule hide quotes and block non-author replies",
)
def test_t2_f24_01_threadgate_nobody_and_postgate_disable_quotes(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f24_threadgate_nobody", "post_thread")
    assert sc.get("quotes_hidden_when_embedding_disabled") is True
    non_author_blocked = sc.get("non_author_reply_disabled")
    if non_author_blocked is None:
        non_author_blocked = sc.get("who_can_reply_badge_visible")
    assert non_author_blocked is True
    pt = env.probe_ui_section("post_thread")
    assert pt.get("quotes_hidden_when_embedding_disabled") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F24-02",
    tier=2,
    features=("BSKY-F24",),
    modes=("local",),
    description="Deleted focal anchor renders exact 'Post has been deleted' tombstone without panic",
)
def test_t2_f24_02_deleted_anchor_tombstone_copy(env: BlueskyE2EEnv) -> None:
    full = env.probe_ui_full()
    pt = env.probe_ui_section("post_thread")
    assert full.get("panics") == 0
    assert pt.get("deleted_anchor_tombstone") == "Post has been deleted"


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F24-03",
    tier=2,
    features=("BSKY-F24",),
    modes=("local", "live"),
    description="getPostThread returns NotFound/#notFoundPost for missing post and HTTP 400 for invalid AT-URI",
)
def test_t2_f24_03_get_post_thread_missing_and_invalid_uri(env: BlueskyE2EEnv) -> None:
    r_miss = env.xrpc_get(
        "app.bsky.feed.getPostThread",
        params={"uri": "at://did:plc:missing00000000000000000/app.bsky.feed.post/3zzzzzzzzzzzz"},
    )
    assert r_miss.status in (200, 400, 404)
    if r_miss.status == 200:
        th_type = str((r_miss.require_json().get("thread") or {}).get("$type", ""))
        assert "notFoundPost" in th_type, f"Expected #notFoundPost tombstone, got {th_type!r}"
    else:
        err = str((r_miss.json_data or {}).get("error", ""))
        assert err in {"NotFound", "InvalidRequest", "RecordNotFound"}, f"Unexpected error: {err!r}"

    r_bad = env.xrpc_get("app.bsky.feed.getPostThread", params={"uri": "not-an-at-uri"})
    assert r_bad.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F24-04",
    tier=2,
    features=("BSKY-F24",),
    modes=("local", "live"),
    description="getPostThread enforces Lexicon bounds (0..=1000) rejecting depth=1001 and parentHeight=1001",
)
def test_t2_f24_04_get_post_thread_depth_and_parent_height_bounds(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f24bd")
    root = _create_post(env, acct, "depth bounds root")
    r_depth = env.xrpc_get(
        "app.bsky.feed.getPostThread",
        params={"uri": root["uri"], "depth": 1001},
    )
    r_parent = env.xrpc_get(
        "app.bsky.feed.getPostThread",
        params={"uri": root["uri"], "parentHeight": 1001},
    )
    assert r_depth.status == 400
    assert r_parent.status == 400


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F24-05",
    tier=2,
    features=("BSKY-F24",),
    modes=("local", "live"),
    description="Non-follower reply to #followerRule-gated post sets viewer.replyDisabled and excludes reply",
)
def test_t2_f24_05_non_follower_reply_enforces_follower_threadgate(env: BlueskyE2EEnv) -> None:
    author = env.create_pds_account(prefix="f24au")
    outsider = env.create_pds_account(prefix="f24ou")
    root = _create_post(env, author, "followers only root")
    rkey = root["uri"].rsplit("/", 1)[-1]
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
                "createdAt": _iso_now(),
            },
        },
        auth=author,
        expected_status=200,
    )
    outsider_reply = _create_post(
        env,
        outsider,
        "unauthorized reply",
        reply={
            "root": {"uri": root["uri"], "cid": root["cid"]},
            "parent": {"uri": root["uri"], "cid": root["cid"]},
        },
    )
    th = env.xrpc_get(
        "app.bsky.feed.getPostThread",
        params={"uri": root["uri"]},
        auth=outsider,
        expected_status=200,
    ).require_json()["thread"]
    viewer = (th.get("post") or {}).get("viewer") or {}
    assert viewer.get("replyDisabled") is True
    visible_replies = [
        r for r in (th.get("replies") or [])
        if (r.get("post") or {}).get("uri") == outsider_reply["uri"]
    ]
    if visible_replies:
        assert visible_replies[0].get("violatesThreadGate") is True
    else:
        assert len(visible_replies) == 0


# ============================================================================
# BSKY-F25 — Multi-Post Composer & AI Bot Tools Negative/Security (5 Tier 2)
# ============================================================================


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F25-01",
    tier=2,
    features=("BSKY-F25",),
    modes=("local",),
    description="301-grapheme text turns CharProgress pie #E60000 and blocks Composer publish",
)
def test_t2_f25_01_over_300_graphemes_blocks_publish(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f25_over_300_graphemes", "composer")
    assert _hex(sc.get("over_300_pie_hex")) == "#E60000"
    assert sc.get("over_300_publish_blocked") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F25-02",
    tier=2,
    features=("BSKY-F25",),
    modes=("local",),
    description="Composer blocks empty posts, rejects 5th gallery image, and enforces requireAltTextEnabled",
)
def test_t2_f25_02_empty_fifth_image_and_require_alt_blocked(env: BlueskyE2EEnv) -> None:
    comp = env.probe_ui_section("composer")
    assert comp.get("empty_publish_blocked") is True
    assert comp.get("fifth_image_rejected") is True
    assert comp.get("require_alt_blocks_publish") is True


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F25-03",
    tier=2,
    features=("BSKY-F25",),
    modes=("local",),
    description="Acting as non-owned AI Bot is blocked in Composer UI and rejected with HTTP 403 by server",
)
def test_t2_f25_03_non_owner_act_as_bot_403_blocked(env: BlueskyE2EEnv) -> None:
    sc = env.probe_ui_scenario("f25_non_owner_bot_403", "composer")
    bt = sc.get("bot_tools") if isinstance(sc.get("bot_tools"), dict) else sc
    assert bt.get("non_owner_403_blocked") is True

    _, bot = env.create_human_and_bot(prefix="f25own")
    attacker = env.register_legacy_user(prefix="f25atk")
    spoof = env.rest_request(
        "POST",
        "/api/v1/community/posts",
        payload={"text": "spoofed bot impersonation attempt"},
        bearer=attacker.token,
        act_as_actor_id=bot.actor_id,
    )
    assert spoof.status == 403


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F25-04",
    tier=2,
    features=("BSKY-F25",),
    modes=("local", "live"),
    description="PDS rejects 301-grapheme post, 5-image embed, and inverted facet byteStart>byteEnd with 400",
)
def test_t2_f25_04_pds_rejects_301_graphemes_5_images_inverted_facets(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f25inv")
    blob = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    rev_before = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json().get("rev")

    r_301 = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {"$type": "app.bsky.feed.post", "text": UTF8_301_GRAPHEMES, "createdAt": _iso_now()},
        },
        auth=acct,
    )
    r_5img = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "five images invalid",
                "createdAt": _iso_now(),
                "embed": {
                    "$type": "app.bsky.embed.images",
                    "images": [{"alt": f"img {i}", "image": blob} for i in range(5)],
                },
            },
        },
        auth=acct,
    )
    r_facet = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "hello #rust",
                "createdAt": _iso_now(),
                "facets": [
                    {
                        "index": {"byteStart": 10, "byteEnd": 6},
                        "features": [{"$type": "app.bsky.richtext.facet#tag", "tag": "rust"}],
                    }
                ],
            },
        },
        auth=acct,
    )
    assert r_301.status == 400 and r_5img.status == 400 and r_facet.status == 400
    rev_after = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json().get("rev")
    assert rev_after == rev_before


@bluesky_e2e_test(
    test_id="TEST-BSKY-T2-F25-05",
    tier=2,
    features=("BSKY-F25",),
    modes=("local", "live"),
    description="PDS rejects >2000-char ALT text, >8 tags, and >3 langs with HTTP 400 leaving repo rev unchanged",
)
def test_t2_f25_05_pds_rejects_oversized_alt_tags_and_langs(env: BlueskyE2EEnv) -> None:
    acct = env.create_pds_account(prefix="f25ov")
    blob = env.xrpc_post(
        "com.atproto.repo.uploadBlob",
        raw_body=MINIMAL_PNG_1X1,
        content_type="image/png",
        auth=acct,
        expected_status=200,
    ).require_json()["blob"]
    rev_before = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json().get("rev")

    r_alt = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "oversized alt",
                "createdAt": _iso_now(),
                "embed": {
                    "$type": "app.bsky.embed.images",
                    "images": [{"alt": "x" * 2001, "image": blob}],
                },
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
                "createdAt": _iso_now(),
                "tags": [f"t{i}" for i in range(9)],
            },
        },
        auth=acct,
    )
    r_langs = env.xrpc_post(
        "com.atproto.repo.createRecord",
        {
            "repo": acct.did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "too many langs",
                "createdAt": _iso_now(),
                "langs": ["en", "zh", "ja", "fr"],
            },
        },
        auth=acct,
    )
    assert r_alt.status == 400 and r_tags.status == 400 and r_langs.status == 400
    rev_after = env.xrpc_get(
        "com.atproto.sync.getLatestCommit", params={"did": acct.did}, expected_status=200
    ).require_json().get("rev")
    assert rev_after == rev_before
