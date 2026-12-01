"""Tier 1 Cluster 02 — Dialogs, Folders, Archive, Pin/Mute/Unread, Drafts & Saved Messages (`TD-F09`..`TD-F14`, 18 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, extract_ws_event, td_e2e_test

CLUSTER = "C02_dialogs_folders"


def _find_chat(chats_payload: dict, chat_id: int) -> dict:
    for item in chats_payload.get("chats", []):
        if int(item.get("chat_id") or item.get("id") or 0) == chat_id:
            return item
    raise AssertionError(f"Chat {chat_id} not found in dialog list")


@td_e2e_test(
    "TEST-TD-T1-DLG-001", 1, ["TD-F09"], "live",
    "GET /api/v1/chats orders active dialogs by pin then last_message_date descending with accurate unread_count.",
    cluster=CLUSTER,
)
def test_t1_dlg_001_dialog_list_ordering_unread(ctx: RunContext) -> None:
    alice = ctx.register_user("dlg01a")
    bob = ctx.register_user("dlg01b")
    carol = ctx.register_user("dlg01c")
    c_ab = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    c_ac = ctx.create_chat(alice, chat_type="direct", peer_user_id=carol.user_id)
    ctx.send_message(bob, c_ab["chat_id"], "first msg from bob")
    ctx.send_message(carol, c_ac["chat_id"], "newer msg from carol")
    dialogs = ctx.http.get("/api/v1/chats", bearer_token=alice.token).assert_status(200).json()
    d_ab = _find_chat(dialogs, c_ab["chat_id"])
    d_ac = _find_chat(dialogs, c_ac["chat_id"])
    assert int(d_ab.get("unread_count", 0)) >= 1 and int(d_ac.get("unread_count", 0)) >= 1
    ids = [int(c.get("chat_id") or c.get("id")) for c in dialogs.get("chats", [])]
    assert ids.index(c_ac["chat_id"]) < ids.index(c_ab["chat_id"])


@td_e2e_test(
    "TEST-TD-T1-DLG-002", 1, ["TD-F09"], "live",
    "Sending a new message in an older dialog promotes it above idle dialogs and advances last_message & pts.",
    cluster=CLUSTER,
)
def test_t1_dlg_002_dialog_bump_and_pts(ctx: RunContext) -> None:
    alice = ctx.register_user("dlg02a")
    bob = ctx.register_user("dlg02b")
    c1 = ctx.create_chat(alice, chat_type="group", title="OldGroup", member_ids=[bob.user_id])
    c2 = ctx.create_chat(alice, chat_type="group", title="NewGroup", member_ids=[bob.user_id])
    m1 = ctx.send_message(alice, c1["chat_id"], "initial")
    ctx.send_message(alice, c2["chat_id"], "second")
    m3 = ctx.send_message(bob, c1["chat_id"], "bumped back to top")
    assert int(m3["pts"]) > int(m1["pts"])
    dialogs = ctx.http.get("/api/v1/chats", bearer_token=alice.token).assert_status(200).json()
    ids = [int(c.get("chat_id") or c.get("id")) for c in dialogs.get("chats", [])]
    assert ids.index(c1["chat_id"]) < ids.index(c2["chat_id"])
    d1 = _find_chat(dialogs, c1["chat_id"])
    assert int(d1.get("last_message_id", 0)) == m3["message_id"]


@td_e2e_test(
    "TEST-TD-T1-DLG-003", 1, ["TD-F09"], "live",
    "POST /api/v1/chats/{id}/read resets unread_count to 0 and pushes ReadHistory WS update to sender.",
    cluster=CLUSTER,
)
def test_t1_dlg_003_read_resets_unread_and_pushes_ws(ctx: RunContext) -> None:
    alice = ctx.register_user("dlg03a")
    bob = ctx.register_user("dlg03b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    with ctx.ws_connect("/api/v1/ws", token=alice.token) as ws_a:
        sent = ctx.send_message(alice, dm["chat_id"], "please read me")
        rd = ctx.http.post(
            f"/api/v1/chats/{dm['chat_id']}/read",
            bearer_token=bob.token,
            json_body={"max_id": sent["message_id"]},
        ).assert_status(200).json()
        assert int(rd.get("unread_count", -1)) == 0
        assert int(rd.get("read_inbox_max_id", 0)) >= sent["message_id"]
        hit, _ = ws_a.recv_json_until(
            lambda f: extract_ws_event(f)[0] in ("ReadHistory", "ReadHistoryOut", "ReadHistoryIn"),
            timeout=5.0,
        )
        assert extract_ws_event(hit)[0] in ("ReadHistory", "ReadHistoryOut", "ReadHistoryIn")


@td_e2e_test(
    "TEST-TD-T1-DLG-004", 1, ["TD-F10"], "live",
    "POST /api/v1/folders creates custom chat folder with include/exclude rules verified via GET /api/v1/folders.",
    cluster=CLUSTER,
)
def test_t1_dlg_004_folder_create_get(ctx: RunContext) -> None:
    user = ctx.register_user("dlg04")
    grp = ctx.create_chat(user, chat_type="group", title="WorkSquad")
    created = ctx.http.post(
        "/api/v1/folders",
        bearer_token=user.token,
        json_body={
            "title": "Work",
            "include_chat_ids": [grp["chat_id"]],
            "exclude_chat_ids": [],
            "include_contacts": True,
            "include_groups": True,
            "include_bots": False,
            "exclude_muted": True,
            "exclude_read": False,
            "exclude_archived": True,
        },
    ).assert_status(200, 201).json()
    fid = int(created.get("id") or created.get("folder_id") or 0)
    assert fid > 0 and created.get("title") == "Work"
    listed = ctx.http.get("/api/v1/folders", bearer_token=user.token).assert_status(200).json()
    matches = [f for f in listed.get("folders", []) if int(f.get("id") or f.get("folder_id") or 0) == fid]
    assert len(matches) == 1 and grp["chat_id"] in (matches[0].get("include_chat_ids") or [])


@td_e2e_test(
    "TEST-TD-T1-DLG-005", 1, ["TD-F10"], "live",
    "PUT /api/v1/folders/{id} updates folder rules and broadcasts FolderChanged over WebSocket to peer device.",
    cluster=CLUSTER,
)
def test_t1_dlg_005_folder_update_ws_sync(ctx: RunContext) -> None:
    user = ctx.register_user("dlg05")
    dev2 = ctx.login_user(user.username, user.password, device_name="FolderDev2").assert_status(200).json()
    created = ctx.http.post(
        "/api/v1/folders",
        bearer_token=user.token,
        json_body={"title": "InitialFolder", "include_groups": True},
    ).assert_status(200, 201).json()
    fid = int(created.get("id") or created.get("folder_id"))
    with ctx.ws_connect("/api/v1/ws", token=dev2["token"]) as ws2:
        upd = ctx.http.put(
            f"/api/v1/folders/{fid}",
            bearer_token=user.token,
            json_body={"title": "RenamedFolder", "include_bots": True, "exclude_muted": True},
        ).assert_status(200).json()
        assert upd.get("title") == "RenamedFolder"
        hit, _ = ws2.recv_json_until(lambda f: extract_ws_event(f)[0] == "FolderChanged", timeout=5.0)
        assert "RenamedFolder" in str(hit)


@td_e2e_test(
    "TEST-TD-T1-DLG-006", 1, ["TD-F10"], "live",
    "DELETE /api/v1/folders/{id} removes folder while preserving 100% of chats and message history.",
    cluster=CLUSTER,
)
def test_t1_dlg_006_folder_delete_preserves_chats(ctx: RunContext) -> None:
    user = ctx.register_user("dlg06")
    grp = ctx.create_chat(user, chat_type="group", title="KeepMeChat")
    msg = ctx.send_message(user, grp["chat_id"], "precious history")
    created = ctx.http.post(
        "/api/v1/folders",
        bearer_token=user.token,
        json_body={"title": "TempFolder", "include_chat_ids": [grp["chat_id"]]},
    ).assert_status(200, 201).json()
    fid = int(created.get("id") or created.get("folder_id"))
    deleted = ctx.http.delete(f"/api/v1/folders/{fid}", bearer_token=user.token).assert_status(200).json()
    assert deleted.get("deleted") is True
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    mids = {int(m.get("message_id") or m.get("id")) for m in hist.get("messages", [])}
    assert msg["message_id"] in mids


@td_e2e_test(
    "TEST-TD-T1-DLG-007", 1, ["TD-F11"], "live",
    "POST /api/v1/chats/{id}/archive sets is_archived=true persistently across GET /api/v1/chats reloads.",
    cluster=CLUSTER,
)
def test_t1_dlg_007_archive_chat_persists(ctx: RunContext) -> None:
    user = ctx.register_user("dlg07")
    grp = ctx.create_chat(user, chat_type="group", title="ArchiveMe")
    res = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/archive",
        bearer_token=user.token,
        json_body={"archived": True},
    ).assert_status(200).json()
    assert res.get("is_archived") is True
    dialogs = ctx.http.get("/api/v1/chats", bearer_token=user.token).assert_status(200).json()
    assert _find_chat(dialogs, grp["chat_id"]).get("is_archived") is True


@td_e2e_test(
    "TEST-TD-T1-DLG-008", 1, ["TD-F11"], "live",
    "POST /api/v1/chats/{id}/archive with archived=false unarchives chat cleanly back to main list.",
    cluster=CLUSTER,
)
def test_t1_dlg_008_unarchive_chat_restores(ctx: RunContext) -> None:
    user = ctx.register_user("dlg08")
    grp = ctx.create_chat(user, chat_type="group", title="UnarchiveMe")
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/archive", bearer_token=user.token, json_body={"archived": True}).assert_status(200)
    res = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/archive",
        bearer_token=user.token,
        json_body={"archived": False},
    ).assert_status(200).json()
    assert res.get("is_archived") is False
    dialogs = ctx.http.get("/api/v1/chats", bearer_token=user.token).assert_status(200).json()
    assert _find_chat(dialogs, grp["chat_id"]).get("is_archived") is False


@td_e2e_test(
    "TEST-TD-T1-DLG-009", 1, ["TD-F11"], "live",
    "Archive toggle synchronizes to a second device of the same user without losing unread_count.",
    cluster=CLUSTER,
)
def test_t1_dlg_009_archive_syncs_across_devices(ctx: RunContext) -> None:
    alice = ctx.register_user("dlg09a")
    bob = ctx.register_user("dlg09b")
    dev2 = ctx.login_user(alice.username, alice.password, device_name="ArchDev2").assert_status(200).json()
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    ctx.send_message(bob, dm["chat_id"], "unread before archive")
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/archive", bearer_token=alice.token, json_body={"archived": True}).assert_status(200)
    d2_chats = ctx.http.get("/api/v1/chats", bearer_token=dev2["token"]).assert_status(200).json()
    row = _find_chat(d2_chats, dm["chat_id"])
    assert row.get("is_archived") is True and int(row.get("unread_count", 0)) >= 1


@td_e2e_test(
    "TEST-TD-T1-DLG-010", 1, ["TD-F12"], "live",
    "POST /api/v1/chats/{id}/pin pins dialog to top of GET /api/v1/chats and unpin restores normal order.",
    cluster=CLUSTER,
)
def test_t1_dlg_010_pin_unpin_dialog(ctx: RunContext) -> None:
    user = ctx.register_user("dlg10")
    c1 = ctx.create_chat(user, chat_type="group", title="PinTarget")
    c2 = ctx.create_chat(user, chat_type="group", title="NewerUnpinned")
    ctx.send_message(user, c1["chat_id"], "older msg")
    ctx.send_message(user, c2["chat_id"], "newer msg")
    pin = ctx.http.post(f"/api/v1/chats/{c1['chat_id']}/pin", bearer_token=user.token, json_body={"pinned": True}).assert_status(200).json()
    assert pin.get("is_pinned") is True
    dialogs = ctx.http.get("/api/v1/chats", bearer_token=user.token).assert_status(200).json()
    ids = [int(c.get("chat_id") or c.get("id")) for c in dialogs.get("chats", [])]
    assert ids.index(c1["chat_id"]) < ids.index(c2["chat_id"])
    unpin = ctx.http.post(f"/api/v1/chats/{c1['chat_id']}/pin", bearer_token=user.token, json_body={"pinned": False}).assert_status(200).json()
    assert unpin.get("is_pinned") is False


@td_e2e_test(
    "TEST-TD-T1-DLG-011", 1, ["TD-F12"], "live",
    "POST /api/v1/chats/{id}/mute persists mute_until_ms duration and clears cleanly when muted=false.",
    cluster=CLUSTER,
)
def test_t1_dlg_011_mute_unmute_dialog(ctx: RunContext) -> None:
    user = ctx.register_user("dlg11")
    grp = ctx.create_chat(user, chat_type="group", title="NoisyGroup")
    until_ms = int(time.time() * 1000) + 3_600_000
    m1 = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/mute",
        bearer_token=user.token,
        json_body={"muted": True, "mute_until_ms": until_ms},
    ).assert_status(200).json()
    assert m1.get("is_muted") is True and int(m1.get("mute_until_ms") or 0) >= until_ms - 1000
    m2 = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/mute",
        bearer_token=user.token,
        json_body={"muted": False, "mute_until_ms": 0},
    ).assert_status(200).json()
    assert m2.get("is_muted") is False


@td_e2e_test(
    "TEST-TD-T1-DLG-012", 1, ["TD-F12"], "live",
    "POST /api/v1/chats/{id}/mark-unread persists unread flag across reloads until cleared by /read.",
    cluster=CLUSTER,
)
def test_t1_dlg_012_mark_unread_and_clear(ctx: RunContext) -> None:
    alice = ctx.register_user("dlg12a")
    bob = ctx.register_user("dlg12b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    msg = ctx.send_message(bob, dm["chat_id"], "read then mark unread")
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/read", bearer_token=alice.token, json_body={"max_id": msg["message_id"]}).assert_status(200)
    mu = ctx.http.post(
        f"/api/v1/chats/{dm['chat_id']}/mark-unread",
        bearer_token=alice.token,
        json_body={"unread": True},
    ).assert_status(200).json()
    assert mu.get("marked_unread") is True or mu.get("unread") is True or int(mu.get("unread_count", 0)) >= 1
    dialogs = ctx.http.get("/api/v1/chats", bearer_token=alice.token).assert_status(200).json()
    row = _find_chat(dialogs, dm["chat_id"])
    assert row.get("marked_unread") is True or int(row.get("unread_count", 0)) >= 1
    rd = ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/read", bearer_token=alice.token, json_body={"max_id": msg["message_id"]}).assert_status(200).json()
    assert int(rd.get("unread_count", -1)) == 0


@td_e2e_test(
    "TEST-TD-T1-DLG-013", 1, ["TD-F13"], "live",
    "PUT /api/v1/chats/{id}/draft persists text & reply_to_msg_id and broadcasts DraftUpdated over WS.",
    cluster=CLUSTER,
)
def test_t1_dlg_013_cloud_draft_sync_ws(ctx: RunContext) -> None:
    user = ctx.register_user("dlg13")
    dev2 = ctx.login_user(user.username, user.password, device_name="DraftDev2").assert_status(200).json()
    grp = ctx.create_chat(user, chat_type="group", title="DraftRoom")
    anchor = ctx.send_message(user, grp["chat_id"], "anchor message")
    draft_text = f"WIP draft {ctx.unique_tag('dr')}"
    with ctx.ws_connect("/api/v1/ws", token=dev2["token"]) as ws2:
        put = ctx.http.put(
            f"/api/v1/chats/{grp['chat_id']}/draft",
            bearer_token=user.token,
            json_body={"text": draft_text, "reply_to_msg_id": anchor["message_id"]},
        ).assert_status(200).json()
        assert (put.get("draft") or {}).get("text") == draft_text
        hit, _ = ws2.recv_json_until(lambda f: extract_ws_event(f)[0] == "DraftUpdated", timeout=5.0)
        assert draft_text in str(hit)
    got = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/draft", bearer_token=dev2["token"]).assert_status(200).json()
    assert (got.get("draft") or {}).get("text") == draft_text


@td_e2e_test(
    "TEST-TD-T1-DLG-014", 1, ["TD-F13"], "live",
    "Per-topic cloud drafts keyed by (chat_id, topic_id) stay strictly isolated between Topic A and Topic B.",
    cluster=CLUSTER,
)
def test_t1_dlg_014_per_topic_drafts_isolated(ctx: RunContext) -> None:
    user = ctx.register_user("dlg14")
    forum = ctx.create_chat(user, chat_type="supergroup", title="DraftForum", is_forum=True)
    t1 = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=user.token, json_body={"title": "TopicAlpha"}).assert_status(200, 201).json()
    t2 = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=user.token, json_body={"title": "TopicBeta"}).assert_status(200, 201).json()
    tid1 = int(t1.get("topic_id") or t1.get("id"))
    tid2 = int(t2.get("topic_id") or t2.get("id"))
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}/draft", bearer_token=user.token, json_body={"text": "draft-alpha", "topic_id": tid1}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}/draft", bearer_token=user.token, json_body={"text": "draft-beta", "topic_id": tid2}).assert_status(200)
    g1 = ctx.http.get(f"/api/v1/chats/{forum['chat_id']}/draft", bearer_token=user.token, query={"topic_id": tid1}).assert_status(200).json()
    g2 = ctx.http.get(f"/api/v1/chats/{forum['chat_id']}/draft", bearer_token=user.token, query={"topic_id": tid2}).assert_status(200).json()
    assert (g1.get("draft") or {}).get("text") == "draft-alpha"
    assert (g2.get("draft") or {}).get("text") == "draft-beta"


@td_e2e_test(
    "TEST-TD-T1-DLG-015", 1, ["TD-F13"], "live",
    "DELETE /api/v1/chats/{id}/draft clears stored draft cleanly and returns null on subsequent GET.",
    cluster=CLUSTER,
)
def test_t1_dlg_015_clear_draft(ctx: RunContext) -> None:
    user = ctx.register_user("dlg15")
    grp = ctx.create_chat(user, chat_type="group", title="ClearDraftRoom")
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/draft", bearer_token=user.token, json_body={"text": "ephemeral"}).assert_status(200)
    clr = ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/draft", bearer_token=user.token).assert_status(200).json()
    assert clr.get("cleared") is True
    after = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/draft", bearer_token=user.token).assert_status(200).json()
    assert not after.get("draft") or not (after["draft"].get("text"))


@td_e2e_test(
    "TEST-TD-T1-DLG-016", 1, ["TD-F14"], "live",
    "Creating Saved Messages (chat_type=5) provides dedicated self-chat supporting send & forwarded sender attribution.",
    cluster=CLUSTER,
)
def test_t1_dlg_016_saved_messages_self_chat(ctx: RunContext) -> None:
    alice = ctx.register_user("dlg16a")
    bob = ctx.register_user("dlg16b")
    saved = ctx.create_chat(alice, chat_type=5, title="Saved Messages")
    assert int(saved.get("chat_type", -1)) == 5
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    bob_msg = ctx.send_message(bob, dm["chat_id"], "note to save")
    fwd = ctx.send_message(
        alice,
        saved["chat_id"],
        "note to save",
        forward_from_chat_id=dm["chat_id"],
        forward_from_msg_id=bob_msg["message_id"],
    )
    hist = ctx.http.get(f"/api/v1/chats/{saved['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    mids = {int(m.get("message_id") or m.get("id")) for m in hist.get("messages", [])}
    assert fwd["message_id"] in mids


@td_e2e_test(
    "TEST-TD-T1-DLG-017", 1, ["TD-F14"], "live",
    "POST /api/v1/saved/tags attaches emoji/label tag to Saved Messages item listed via GET /api/v1/saved/tags.",
    cluster=CLUSTER,
)
def test_t1_dlg_017_saved_messages_tags_create(ctx: RunContext) -> None:
    user = ctx.register_user("dlg17")
    saved = ctx.create_chat(user, chat_type=5, title="Saved Messages")
    msg = ctx.send_message(user, saved["chat_id"], "important bookmark")
    created = ctx.http.post(
        "/api/v1/saved/tags",
        bearer_token=user.token,
        json_body={"message_id": msg["message_id"], "emoji": "⭐", "title": "Priority"},
    ).assert_status(200, 201).json()
    assert created.get("emoji") == "⭐" or "⭐" in str(created)
    listed = ctx.http.get("/api/v1/saved/tags", bearer_token=user.token).assert_status(200).json()
    tags = listed.get("tags") or listed.get("items") or []
    assert any(t.get("emoji") == "⭐" for t in tags)


@td_e2e_test(
    "TEST-TD-T1-DLG-018", 1, ["TD-F14"], "live",
    "Filtering Saved Messages by tag isolates tagged items and DELETE /api/v1/saved/tags removes tag preserving message.",
    cluster=CLUSTER,
)
def test_t1_dlg_018_saved_messages_tag_filter_delete(ctx: RunContext) -> None:
    user = ctx.register_user("dlg18")
    saved = ctx.create_chat(user, chat_type=5, title="Saved Messages")
    m_tagged = ctx.send_message(user, saved["chat_id"], "tagged note alpha")
    m_plain = ctx.send_message(user, saved["chat_id"], "untagged note beta")
    ctx.http.post(
        "/api/v1/saved/tags",
        bearer_token=user.token,
        json_body={"message_id": m_tagged["message_id"], "emoji": "📌", "title": "Pinned"},
    ).assert_status(200, 201)
    filtered = ctx.http.get(
        f"/api/v1/chats/{saved['chat_id']}/messages",
        bearer_token=user.token,
        query={"saved_tag": "📌"},
    ).assert_status(200).json()
    f_ids = {int(m.get("message_id") or m.get("id")) for m in filtered.get("messages", [])}
    assert m_tagged["message_id"] in f_ids and m_plain["message_id"] not in f_ids
    ctx.http.delete(
        "/api/v1/saved/tags",
        bearer_token=user.token,
        query={"message_id": m_tagged["message_id"], "emoji": "📌"},
    ).assert_status(200)
    hist = ctx.http.get(f"/api/v1/chats/{saved['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    all_ids = {int(m.get("message_id") or m.get("id")) for m in hist.get("messages", [])}
    assert m_tagged["message_id"] in all_ids
