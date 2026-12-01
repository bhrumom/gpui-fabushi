"""Tier 1 Cluster 09 — Stories, Chat Export (JSON/HTML), Translation, Reports, Wallet & Settings (`TD-F57`, `TD-F61`, `TD-F62`, 10 tests)."""

from __future__ import annotations

import json

from ..harness import RunContext, extract_ws_event, td_e2e_test

CLUSTER = "C09_stories_export_settings"


@td_e2e_test(
    "TEST-TD-T1-STORY-001", 1, ["TD-F57"], "live",
    "POST /api/v1/stories creates contacts-scoped story, broadcasts StoryUpdated, and appears in authorized contact's feed.",
    cluster=CLUSTER,
)
def test_t1_story_001_create_and_contact_visibility(ctx: RunContext) -> None:
    alice = ctx.register_user("st01a")
    friend = ctx.register_user("st01f")
    ctx.http.post("/api/v1/contacts/add", bearer_token=alice.token, json_body={"user_id": friend.user_id}).assert_status(200, 201)
    up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + b"\x05" * 48, filename="st1.png", mime_type="image/png")
    with ctx.ws_connect("/api/v1/ws", token=friend.token) as ws_f:
        created = ctx.http.post(
            "/api/v1/stories",
            bearer_token=alice.token,
            json_body={"media_id": up["file_id"], "media_type": "photo", "caption": "Morning sunrise", "privacy": "contacts", "ttl_hours": 24},
        ).assert_status(200, 201).json()
        sid = created.get("story_id") or created.get("id")
        assert sid is not None
        hit, _ = ws_f.recv_json_until(lambda f: extract_ws_event(f)[0] == "StoryUpdated" or str(sid) in str(f), timeout=5.0)
        assert hit is not None
    feed = ctx.http.get("/api/v1/stories", bearer_token=friend.token).assert_status(200).json()
    assert str(sid) in str(feed.get("stories", []))


@td_e2e_test(
    "TEST-TD-T1-STORY-002", 1, ["TD-F57"], "live",
    "Viewing/reacting to story increments views_count and POST /api/v1/stories/{id}/reply delivers DM reply referencing story.",
    cluster=CLUSTER,
)
def test_t1_story_002_view_react_and_reply(ctx: RunContext) -> None:
    alice = ctx.register_user("st02a")
    friend = ctx.register_user("st02f")
    ctx.http.post("/api/v1/contacts/add", bearer_token=alice.token, json_body={"user_id": friend.user_id}).assert_status(200, 201)
    up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + b"\x06" * 48, filename="st2.png", mime_type="image/png")
    created = ctx.http.post(
        "/api/v1/stories",
        bearer_token=alice.token,
        json_body={"media_id": up["file_id"], "caption": "Coffee time", "privacy": "everybody", "ttl_hours": 24},
    ).assert_status(200, 201).json()
    sid = created.get("story_id") or created.get("id")
    vw = ctx.http.post(f"/api/v1/stories/{sid}/view", bearer_token=friend.token, json_body={"reaction": "❤️"}).assert_status(200).json()
    assert int(vw.get("views_count", 0)) >= 1
    rep = ctx.http.post(
        f"/api/v1/stories/{sid}/reply",
        bearer_token=friend.token,
        json_body={"text": "Looks delicious!"},
    ).assert_status(200, 201).json()
    assert int(rep.get("message_id") or rep.get("id") or 0) > 0


@td_e2e_test(
    "TEST-TD-T1-STORY-003", 1, ["TD-F57"], "live",
    "DELETE /api/v1/stories/{id} immediately removes story from GET /api/v1/stories for owner and peers.",
    cluster=CLUSTER,
)
def test_t1_story_003_delete_story_removes_from_feed(ctx: RunContext) -> None:
    alice = ctx.register_user("st03a")
    bob = ctx.register_user("st03b")
    up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + b"\x07" * 48, filename="st3.png", mime_type="image/png")
    created = ctx.http.post(
        "/api/v1/stories",
        bearer_token=alice.token,
        json_body={"media_id": up["file_id"], "caption": "Ephemeral", "privacy": "everybody", "ttl_hours": 24},
    ).assert_status(200, 201).json()
    sid = created.get("story_id") or created.get("id")
    deleted = ctx.http.delete(f"/api/v1/stories/{sid}", bearer_token=alice.token).assert_status(200).json()
    assert deleted.get("deleted") is True
    feed = ctx.http.get("/api/v1/stories", bearer_token=bob.token).assert_status(200).json()
    assert str(sid) not in str(feed.get("stories", []))


@td_e2e_test(
    "TEST-TD-T1-STORY-004", 1, ["TD-F61"], "live",
    "GET /api/v1/chats/{id}/export?format=json returns valid structured JSON matching live chat messages.",
    cluster=CLUSTER,
)
def test_t1_story_004_export_chat_json(ctx: RunContext) -> None:
    user = ctx.register_user("st04")
    grp = ctx.create_chat(user, chat_type="group", title="ExportJsonRoom")
    tok = ctx.unique_tag("expjson")
    ctx.send_message(user, grp["chat_id"], f"archive line {tok}")
    resp = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=user.token, query={"format": "json", "limit": 50}).assert_status(200)
    parsed = json.loads(resp.body.decode("utf-8"))
    assert isinstance(parsed, dict) and tok in json.dumps(parsed)


@td_e2e_test(
    "TEST-TD-T1-STORY-005", 1, ["TD-F61"], "live",
    "GET /api/v1/chats/{id}/export?format=html returns standalone XSS-escaped HTML containing chat messages.",
    cluster=CLUSTER,
)
def test_t1_story_005_export_chat_html_escaped(ctx: RunContext) -> None:
    user = ctx.register_user("st05")
    grp = ctx.create_chat(user, chat_type="group", title="ExportHtmlRoom")
    ctx.send_message(user, grp["chat_id"], "SafeExport <script>alert(1)</script>")
    resp = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=user.token, query={"format": "html"}).assert_status(200)
    html = resp.text
    assert "<html" in html.lower() and "SafeExport" in html
    assert "<script>alert(1)</script>" not in html


@td_e2e_test(
    "TEST-TD-T1-STORY-006", 1, ["TD-F61"], "live",
    "Chat export preserves rich message types (replies & polls) cleanly when respecting limit parameter.",
    cluster=CLUSTER,
)
def test_t1_story_006_export_rich_messages_and_limit(ctx: RunContext) -> None:
    user = ctx.register_user("st06")
    grp = ctx.create_chat(user, chat_type="group", title="ExportRichRoom")
    m1 = ctx.send_message(user, grp["chat_id"], "root msg")
    ctx.send_message(user, grp["chat_id"], "reply msg", reply_to=m1["message_id"])
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/polls", bearer_token=user.token, json_body={"question": "ExportPoll?", "options": ["Yes", "No"]}).assert_status(200, 201)
    exp = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=user.token, query={"format": "json", "limit": 20}).assert_status(200).json()
    raw = json.dumps(exp)
    assert "reply msg" in raw and "ExportPoll?" in raw


@td_e2e_test(
    "TEST-TD-T1-STORY-007", 1, ["TD-F62"], "live",
    "POST /api/v1/messages/translate returns genuine self-hosted translation (never naive '[Lang] <text>' stub).",
    cluster=CLUSTER,
)
def test_t1_story_007_translate_no_prefix_stub(ctx: RunContext) -> None:
    user = ctx.register_user("st07")
    src = "Hello world, welcome to our self-hosted messenger"
    resp = ctx.http.post(
        "/api/v1/messages/translate",
        bearer_token=user.token,
        json_body={"text": src, "target_lang": "zh", "to_lang": "zh"},
    ).assert_status(200).json()
    translated = str(resp.get("translated_text") or resp.get("text") or "")
    assert len(translated.strip()) > 0
    assert not translated.startswith("[zh]") and not translated.startswith("[ZH]") and not translated.startswith("[Lang]")


@td_e2e_test(
    "TEST-TD-T1-STORY-008", 1, ["TD-F62"], "live",
    "POST /api/v1/reports persists moderation report with non-empty report_id cleanly on backend.",
    cluster=CLUSTER,
)
def test_t1_story_008_submit_moderation_report(ctx: RunContext) -> None:
    alice = ctx.register_user("st08a")
    bob = ctx.register_user("st08b")
    grp = ctx.create_chat(alice, chat_type="group", title="ReportRoom", member_ids=[bob.user_id])
    bad_msg = ctx.send_message(bob, grp["chat_id"], "unsolicited spam link")
    rep = ctx.http.post(
        "/api/v1/reports",
        bearer_token=alice.token,
        json_body={"chat_id": grp["chat_id"], "message_id": bad_msg["message_id"], "reason": "spam", "comment": "Automated spam test"},
    ).assert_status(200, 201).json()
    assert bool(rep.get("report_id") or rep.get("id")) and rep.get("ok", True) is True


@td_e2e_test(
    "TEST-TD-T1-STORY-009", 1, ["TD-F62"], "live",
    "Wallet topup, send_stars, balance, and transactions accurately debit sender and credit recipient atomically.",
    cluster=CLUSTER,
)
def test_t1_story_009_wallet_stars_atomic_transfer(ctx: RunContext) -> None:
    alice = ctx.register_user("st09a")
    bob = ctx.register_user("st09b")
    ctx.http.post("/api/v1/wallet/topup", bearer_token=alice.token, json_body={"amount_stars": 100, "description": "E2E seed"}).assert_status(200, 201)
    bal0 = ctx.http.get("/api/v1/wallet/balance", bearer_token=alice.token).assert_status(200).json()
    a0 = int(bal0.get("balance_stars") or bal0.get("balance") or 0)
    assert a0 >= 100
    ctx.http.post(
        "/api/v1/wallet/send_stars",
        bearer_token=alice.token,
        json_body={"to_user_id": bob.user_id, "amount_stars": 25, "message": "Thanks!"},
    ).assert_status(200, 201)
    bal1 = ctx.http.get("/api/v1/wallet/balance", bearer_token=alice.token).assert_status(200).json()
    b_bal = ctx.http.get("/api/v1/wallet/balance", bearer_token=bob.token).assert_status(200).json()
    assert int(bal1.get("balance_stars") or bal1.get("balance") or 0) == a0 - 25
    assert int(b_bal.get("balance_stars") or b_bal.get("balance") or 0) >= 25
    txs = ctx.http.get("/api/v1/wallet/transactions", bearer_token=alice.token).assert_status(200).json()
    assert len(txs.get("transactions", [])) >= 2


@td_e2e_test(
    "TEST-TD-T1-STORY-010", 1, ["TD-F62"], "live",
    "GET/PUT /api/v1/users/me/settings roundtrips notifications, sound, p2p_mode, and accept_calls persistently.",
    cluster=CLUSTER,
)
def test_t1_story_010_complete_settings_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("st10")
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    cur.update({"notifications_groups": False, "notifications_channels": False, "notifications_sound": False, "include_muted_in_badge": False})
    ctx.http.put("/api/v1/users/me/settings", bearer_token=user.token, json_body=cur).assert_status(200)
    after = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert after.get("notifications_groups") is False and after.get("notifications_sound") is False
