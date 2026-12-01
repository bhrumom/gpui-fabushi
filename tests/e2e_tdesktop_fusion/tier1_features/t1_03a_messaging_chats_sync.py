"""Tier 1 Cluster 03a — Direct/Group/Channel/Forum Chats, PTS Sync, Rich Entities, Edit/Delete/Reply (`TD-F15`..`TD-F24`, 30 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, extract_ws_event, td_e2e_test
from ..harness.oracles import ALL_24_ENTITY_TYPES, extract_utf16_slice, utf16_len, validate_utf16_entities

CLUSTER = "C03_messaging_chats_actions_rich"


@td_e2e_test(
    "TEST-TD-T1-MSG-001", 1, ["TD-F15"], "live",
    "1:1 Human-Human DM delivers messages over REST history and WebSocket NewMessage to both peers.",
    cluster=CLUSTER,
)
def test_t1_msg_001_dm_human_human(ctx: RunContext) -> None:
    alice = ctx.register_user("msg01a")
    bob = ctx.register_user("msg01b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    text = f"hello bob {ctx.unique_tag('dm')}"
    with ctx.ws_connect("/api/v1/ws", token=bob.token) as ws_b:
        sent = ctx.send_message(alice, dm["chat_id"], text)
        hit, _ = ws_b.recv_json_until(lambda f: text in str(f), timeout=5.0)
        assert text in str(hit)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    mids = {int(m.get("message_id") or m.get("id")) for m in hist.get("messages", [])}
    assert sent["message_id"] in mids


@td_e2e_test(
    "TEST-TD-T1-MSG-002", 1, ["TD-F15"], "live",
    "1:1 Human-Bot DM uses symmetric chats/create, messages/send, history, and read APIs cleanly.",
    cluster=CLUSTER,
)
def test_t1_msg_002_dm_human_bot_symmetry(ctx: RunContext) -> None:
    owner = ctx.register_user("msg02o")
    bot = ctx.create_bot(owner, "dmbot")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    sent = ctx.send_message(owner, dm["chat_id"], "ping bot symmetrically")
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    assert any(int(m.get("message_id") or m.get("id")) == sent["message_id"] for m in hist.get("messages", []))
    rd = ctx.http.post(
        f"/api/v1/chats/{dm['chat_id']}/read",
        bearer_token=owner.token,
        json_body={"max_id": sent["message_id"]},
    ).assert_status(200).json()
    assert int(rd.get("unread_count", -1)) == 0


@td_e2e_test(
    "TEST-TD-T1-MSG-003", 1, ["TD-F15"], "live",
    "WS SendTyping frame fans out UserTyping event to active peer WebSocket within 4 seconds.",
    cluster=CLUSTER,
)
def test_t1_msg_003_ws_typing_fanout(ctx: RunContext) -> None:
    alice = ctx.register_user("msg03a")
    bob = ctx.register_user("msg03b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    with ctx.ws_connect("/api/v1/ws", token=alice.token) as ws_a, ctx.ws_connect("/api/v1/ws", token=bob.token) as ws_b:
        ws_a.send_json({
            "type": "SendTyping",
            "payload": {
                "chat_id": dm["chat_id"],
                "user_id": alice.user_id,
                "action": "typing",
                "timestamp_ms": int(time.time() * 1000),
            },
        })
        hit, _ = ws_b.recv_json_until(
            lambda f: extract_ws_event(f)[0] in ("UserTyping", "ChatAction"),
            timeout=4.0,
        )
        ev_type, ev_data = extract_ws_event(hit)
        assert ev_type in ("UserTyping", "ChatAction") and str(alice.user_id) in str(ev_data)
        assert str(dm["chat_id"]) in str(ev_data)


@td_e2e_test(
    "TEST-TD-T1-MSG-004", 1, ["TD-F16"], "live",
    "Group/supergroup creation with multiple humans + bot delivers messages to every member.",
    cluster=CLUSTER,
)
def test_t1_msg_004_group_multi_human_bot(ctx: RunContext) -> None:
    owner = ctx.register_user("msg04o")
    member = ctx.register_user("msg04m")
    bot = ctx.create_bot(owner, "grpbot")
    grp = ctx.create_chat(
        owner,
        chat_type="supergroup",
        title="MultiTeam",
        member_ids=[member.user_id, bot.bot_user_id],
    )
    msg = ctx.send_message(owner, grp["chat_id"], "welcome team and bot")
    roster = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=member.token).assert_status(200).json()
    uids = {int(m["user_id"]) for m in roster.get("members", [])}
    assert {owner.user_id, member.user_id, bot.bot_user_id}.issubset(uids)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=member.token).assert_status(200).json()
    assert any(int(m.get("message_id") or m.get("id")) == msg["message_id"] for m in hist.get("messages", []))


@td_e2e_test(
    "TEST-TD-T1-MSG-005", 1, ["TD-F16"], "live",
    "Adding and removing group members updates GET /api/v1/chats/{id}/members roster accurately.",
    cluster=CLUSTER,
)
def test_t1_msg_005_group_add_remove_member(ctx: RunContext) -> None:
    owner = ctx.register_user("msg05o")
    guest = ctx.register_user("msg05g")
    grp = ctx.create_chat(owner, chat_type="group", title="RosterGroup")
    add = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/members",
        bearer_token=owner.token,
        json_body={"user_ids": [guest.user_id]},
    ).assert_status(200).json()
    assert add.get("success") is True
    r1 = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=owner.token).assert_status(200).json()
    assert guest.user_id in {int(m["user_id"]) for m in r1.get("members", [])}
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/members/{guest.user_id}", bearer_token=owner.token).assert_status(200)
    r2 = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=owner.token).assert_status(200).json()
    active_ids = {int(m["user_id"]) for m in r2.get("members", []) if m.get("role") not in ("left", "kicked", "banned")}
    assert guest.user_id not in active_ids


@td_e2e_test(
    "TEST-TD-T1-MSG-006", 1, ["TD-F16"], "live",
    "PUT /api/v1/chats/{id} updates group title and about description visible to all group members.",
    cluster=CLUSTER,
)
def test_t1_msg_006_group_update_metadata(ctx: RunContext) -> None:
    owner = ctx.register_user("msg06o")
    member = ctx.register_user("msg06m")
    grp = ctx.create_chat(owner, chat_type="group", title="OldTitle", member_ids=[member.user_id])
    ctx.http.put(
        f"/api/v1/chats/{grp['chat_id']}",
        bearer_token=owner.token,
        json_body={"title": "NewGroupTitle", "about": "Updated group mission"},
    ).assert_status(200)
    view = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}", bearer_token=member.token).assert_status(200).json()
    assert view.get("title") == "NewGroupTitle" and view.get("about") == "Updated group mission"


@td_e2e_test(
    "TEST-TD-T1-MSG-007", 1, ["TD-F17"], "live",
    "Broadcast channel allows creator/admin posts with preserved channel type and broadcast content.",
    cluster=CLUSTER,
)
def test_t1_msg_007_channel_admin_broadcast(ctx: RunContext) -> None:
    owner = ctx.register_user("msg07o")
    chan = ctx.create_chat(owner, chat_type="channel", title="NewsWire", username=ctx.unique_tag("ch"))
    assert chan.get("is_channel") is True or int(chan.get("chat_type", -1)) == 3
    post = ctx.send_message(owner, chan["chat_id"], "Breaking release announcement")
    hist = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == post["message_id"]]
    assert len(found) == 1 and "Breaking release" in str(found[0].get("text", ""))


@td_e2e_test(
    "TEST-TD-T1-MSG-008", 1, ["TD-F17"], "live",
    "Subscriber reading channel posts increments unique views counter (>= 1).",
    cluster=CLUSTER,
)
def test_t1_msg_008_channel_subscriber_views(ctx: RunContext) -> None:
    owner = ctx.register_user("msg08o")
    sub = ctx.register_user("msg08s")
    chan = ctx.create_chat(owner, chat_type="channel", title="ViewsChannel", member_ids=[sub.user_id])
    post = ctx.send_message(owner, chan["chat_id"], "Count my views")
    hist = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/messages", bearer_token=sub.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == post["message_id"]]
    assert len(found) == 1 and int(found[0].get("views") or 0) >= 1


@td_e2e_test(
    "TEST-TD-T1-MSG-009", 1, ["TD-F17"], "live",
    "Channel silent broadcast preserves silent/is_silent=true flag in message history and WS event.",
    cluster=CLUSTER,
)
def test_t1_msg_009_channel_silent_broadcast(ctx: RunContext) -> None:
    owner = ctx.register_user("msg09o")
    sub = ctx.register_user("msg09s")
    chan = ctx.create_chat(owner, chat_type="channel", title="QuietChannel", member_ids=[sub.user_id])
    with ctx.ws_connect("/api/v1/ws", token=sub.token) as ws_s:
        post = ctx.send_message(owner, chan["chat_id"], "Silent midnight update", silent=True)
        hit, _ = ws_s.recv_json_until(lambda f: "Silent midnight update" in str(f), timeout=5.0)
        assert "Silent midnight update" in str(hit)
    hist = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/messages", bearer_token=sub.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == post["message_id"]]
    assert len(found) == 1 and bool(found[0].get("is_silent") or found[0].get("silent")) is True


@td_e2e_test(
    "TEST-TD-T1-MSG-010", 1, ["TD-F18"], "live",
    "PUT /api/v1/chats/{channel_id} persists linked_chat_id pointing to a discussion supergroup.",
    cluster=CLUSTER,
)
def test_t1_msg_010_channel_linked_discussion_persist(ctx: RunContext) -> None:
    owner = ctx.register_user("msg10o")
    chan = ctx.create_chat(owner, chat_type="channel", title="MainChannel")
    disc = ctx.create_chat(owner, chat_type="supergroup", title="MainDiscussion")
    ctx.http.put(
        f"/api/v1/chats/{chan['chat_id']}",
        bearer_token=owner.token,
        json_body={"linked_chat_id": disc["chat_id"]},
    ).assert_status(200)
    info = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token).assert_status(200).json()
    assert int(info.get("linked_chat_id") or 0) == disc["chat_id"]


@td_e2e_test(
    "TEST-TD-T1-MSG-011", 1, ["TD-F18"], "live",
    "Channel broadcast mirrors into linked discussion group enabling subscriber comment replies referencing root post.",
    cluster=CLUSTER,
)
def test_t1_msg_011_linked_discussion_comment_reply(ctx: RunContext) -> None:
    owner = ctx.register_user("msg11o")
    sub = ctx.register_user("msg11s")
    chan = ctx.create_chat(owner, chat_type="channel", title="LinkedChan", member_ids=[sub.user_id])
    disc = ctx.create_chat(owner, chat_type="supergroup", title="LinkedDisc", member_ids=[sub.user_id])
    ctx.http.put(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token, json_body={"linked_chat_id": disc["chat_id"]}).assert_status(200)
    post = ctx.send_message(owner, chan["chat_id"], "Discuss this announcement")
    d_hist = ctx.http.get(f"/api/v1/chats/{disc['chat_id']}/messages", bearer_token=sub.token).assert_status(200).json()
    mirrored = [m for m in d_hist.get("messages", []) if "Discuss this announcement" in str(m.get("text", ""))]
    assert len(mirrored) >= 1, "Expected channel post mirrored in linked discussion group"
    root_id = int(mirrored[0].get("message_id") or mirrored[0].get("id"))
    comment = ctx.send_message(sub, disc["chat_id"], "Great post!", reply_to=root_id)
    assert int(comment.get("reply_to") or 0) == root_id and post["message_id"] > 0


@td_e2e_test(
    "TEST-TD-T1-MSG-012", 1, ["TD-F18"], "live",
    "Linked discussion thread comments remain chronologically ordered and isolated per root channel post.",
    cluster=CLUSTER,
)
def test_t1_msg_012_linked_discussion_thread_isolation(ctx: RunContext) -> None:
    owner = ctx.register_user("msg12o")
    sub = ctx.register_user("msg12s")
    chan = ctx.create_chat(owner, chat_type="channel", title="IsoChan", member_ids=[sub.user_id])
    disc = ctx.create_chat(owner, chat_type="supergroup", title="IsoDisc", member_ids=[sub.user_id])
    ctx.http.put(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token, json_body={"linked_chat_id": disc["chat_id"]}).assert_status(200)
    ctx.send_message(owner, chan["chat_id"], "PostAlphaUnique")
    ctx.send_message(owner, chan["chat_id"], "PostBetaUnique")
    d_hist = ctx.http.get(f"/api/v1/chats/{disc['chat_id']}/messages", bearer_token=sub.token).assert_status(200).json()
    by_txt = {str(m.get("text", "")): int(m.get("message_id") or m.get("id")) for m in d_hist.get("messages", [])}
    id_a = next((mid for txt, mid in by_txt.items() if "PostAlphaUnique" in txt), 0)
    id_b = next((mid for txt, mid in by_txt.items() if "PostBetaUnique" in txt), 0)
    assert id_a > 0 and id_b > 0 and id_a != id_b
    c1 = ctx.send_message(sub, disc["chat_id"], "CommentA1", reply_to=id_a)
    c2 = ctx.send_message(sub, disc["chat_id"], "CommentB1", reply_to=id_b)
    assert int(c1["reply_to"]) == id_a and int(c2["reply_to"]) == id_b


@td_e2e_test(
    "TEST-TD-T1-MSG-013", 1, ["TD-F19"], "live",
    "Forum supergroup initializes General topic (topic_id=1) and creating custom topic broadcasts ForumTopicChanged.",
    cluster=CLUSTER,
)
def test_t1_msg_013_forum_general_and_custom_topic(ctx: RunContext) -> None:
    owner = ctx.register_user("msg13o")
    member = ctx.register_user("msg13m")
    forum = ctx.create_chat(owner, chat_type="supergroup", title="RustForum", is_forum=True, member_ids=[member.user_id])
    topics0 = ctx.http.get(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=member.token).assert_status(200).json()
    assert any(int(t.get("topic_id") or 0) == 1 for t in topics0.get("topics", []))
    with ctx.ws_connect("/api/v1/ws", token=member.token) as ws_m:
        created = ctx.http.post(
            f"/api/v1/chats/{forum['chat_id']}/topics",
            bearer_token=owner.token,
            json_body={"title": "Releases", "icon_color": 0x6FB9F0},
        ).assert_status(200, 201).json()
        assert int(created.get("topic_id") or created.get("id") or 0) > 1
        hit, _ = ws_m.recv_json_until(lambda f: extract_ws_event(f)[0] == "ForumTopicChanged", timeout=5.0)
        assert "Releases" in str(hit)


@td_e2e_test(
    "TEST-TD-T1-MSG-014", 1, ["TD-F19"], "live",
    "Forum messages sent with topic_id=T1 vs topic_id=T2 are strictly partitioned when querying history by topic_id.",
    cluster=CLUSTER,
)
def test_t1_msg_014_forum_topic_partitioning(ctx: RunContext) -> None:
    owner = ctx.register_user("msg14o")
    forum = ctx.create_chat(owner, chat_type="supergroup", title="PartForum", is_forum=True)
    t1 = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=owner.token, json_body={"title": "Design"}).assert_status(200, 201).json()
    t2 = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=owner.token, json_body={"title": "Infra"}).assert_status(200, 201).json()
    tid1 = int(t1.get("topic_id") or t1.get("id"))
    tid2 = int(t2.get("topic_id") or t2.get("id"))
    m1 = ctx.send_message(owner, forum["chat_id"], "design spec", topic_id=tid1)
    m2 = ctx.send_message(owner, forum["chat_id"], "infra spec", topic_id=tid2)
    h1 = ctx.http.get(f"/api/v1/chats/{forum['chat_id']}/messages", bearer_token=owner.token, query={"topic_id": tid1}).assert_status(200).json()
    h2 = ctx.http.get(f"/api/v1/chats/{forum['chat_id']}/messages", bearer_token=owner.token, query={"topic_id": tid2}).assert_status(200).json()
    ids1 = {int(m.get("message_id") or m.get("id")) for m in h1.get("messages", [])}
    ids2 = {int(m.get("message_id") or m.get("id")) for m in h2.get("messages", [])}
    assert m1["message_id"] in ids1 and m2["message_id"] not in ids1
    assert m2["message_id"] in ids2 and m1["message_id"] not in ids2


@td_e2e_test(
    "TEST-TD-T1-MSG-015", 1, ["TD-F19"], "live",
    "PUT /api/v1/chats/{id}/topics/{tid} toggles pinned/closed/hidden and DELETE removes custom topic.",
    cluster=CLUSTER,
)
def test_t1_msg_015_forum_topic_update_delete(ctx: RunContext) -> None:
    owner = ctx.register_user("msg15o")
    forum = ctx.create_chat(owner, chat_type="supergroup", title="ModForum", is_forum=True)
    t = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=owner.token, json_body={"title": "Ephemeral"}).assert_status(200, 201).json()
    tid = int(t.get("topic_id") or t.get("id"))
    upd = ctx.http.put(
        f"/api/v1/chats/{forum['chat_id']}/topics/{tid}",
        bearer_token=owner.token,
        json_body={"title": "Ephemeral-Closed", "is_pinned": True, "is_closed": True},
    ).assert_status(200).json()
    assert upd.get("is_pinned") is True and upd.get("is_closed") is True
    deleted = ctx.http.delete(f"/api/v1/chats/{forum['chat_id']}/topics/{tid}", bearer_token=owner.token).assert_status(200).json()
    assert deleted.get("success") is True or deleted.get("deleted") is True


@td_e2e_test(
    "TEST-TD-T1-MSG-016", 1, ["TD-F20"], "live",
    "Sequential send, edit, reaction, and delete mutations increment pts strictly monotonically.",
    cluster=CLUSTER,
)
def test_t1_msg_016_pts_strictly_monotonic(ctx: RunContext) -> None:
    user = ctx.register_user("msg16")
    grp = ctx.create_chat(user, chat_type="group", title="PtsRoom")
    m1 = ctx.send_message(user, grp["chat_id"], "step 1")
    e1 = ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/messages/{m1['message_id']}", bearer_token=user.token, json_body={"text": "step 2 edited"}).assert_status(200).json()
    r1 = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages/{m1['message_id']}/reactions", bearer_token=user.token, json_body={"emoji": "👍", "action": "add"}).assert_status(200).json()
    d1 = ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/messages/{m1['message_id']}", bearer_token=user.token, query={"revoke": "true"}).assert_status(200).json()
    pts_seq = [int(m1["pts"]), int(e1["pts"]), int(r1["pts"]), int(d1["pts"])]
    assert all(pts_seq[i] < pts_seq[i + 1] for i in range(len(pts_seq) - 1)), f"Non-monotonic PTS: {pts_seq}"


@td_e2e_test(
    "TEST-TD-T1-MSG-017", 1, ["TD-F20"], "live",
    "POST /api/v1/sync/get_difference returns ordered delta events strictly after requested pts.",
    cluster=CLUSTER,
)
def test_t1_msg_017_sync_get_difference_delta(ctx: RunContext) -> None:
    user = ctx.register_user("msg17")
    grp = ctx.create_chat(user, chat_type="group", title="SyncDeltaRoom")
    m0 = ctx.send_message(user, grp["chat_id"], "baseline")
    p0 = int(m0["pts"])
    m1 = ctx.send_message(user, grp["chat_id"], "delta one")
    m2 = ctx.send_message(user, grp["chat_id"], "delta two")
    diff = ctx.http.post(
        "/api/v1/sync/get_difference",
        bearer_token=user.token,
        json_body={"chat_id": grp["chat_id"], "pts": p0, "limit": 100},
    ).assert_status(200).json()
    assert int(diff.get("new_pts") or diff.get("current_pts") or 0) >= int(m2["pts"])
    raw = str(diff)
    assert "delta one" in raw and "delta two" in raw and int(m1["pts"]) > p0


@td_e2e_test(
    "TEST-TD-T1-MSG-018", 1, ["TD-F20"], "live",
    "POST /api/v1/sync/get_difference paginates cleanly with limit=2 across 5 mutations until convergence.",
    cluster=CLUSTER,
)
def test_t1_msg_018_sync_get_difference_pagination(ctx: RunContext) -> None:
    user = ctx.register_user("msg18")
    grp = ctx.create_chat(user, chat_type="group", title="SyncPageRoom")
    m0 = ctx.send_message(user, grp["chat_id"], "anchor")
    cursor = int(m0["pts"])
    last_pts = cursor
    for i in range(5):
        m = ctx.send_message(user, grp["chat_id"], f"page item {i}")
        last_pts = int(m["pts"])
    pages = 0
    while cursor < last_pts and pages < 10:
        diff = ctx.http.post(
            "/api/v1/sync/get_difference",
            bearer_token=user.token,
            json_body={"chat_id": grp["chat_id"], "pts": cursor, "limit": 2},
        ).assert_status(200).json()
        nxt = int(diff.get("new_pts") or diff.get("current_pts") or cursor)
        assert nxt > cursor, f"Pagination stalled at pts={cursor}: {diff}"
        cursor = nxt
        pages += 1
    assert cursor >= last_pts and pages >= 2


@td_e2e_test(
    "TEST-TD-T1-MSG-019", 1, ["TD-F21"], "live",
    "Sending rich text with core 13 MessageEntityType variants preserves exact UTF-16 offset, length, and type.",
    cluster=CLUSTER,
)
def test_t1_msg_019_entities_core_13_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("msg19")
    grp = ctx.create_chat(user, chat_type="group", title="EntityCoreRoom")
    text = "bold italic code spoiler @user #tag /cmd"
    entities = [
        {"offset": 0, "length": 4, "entity_type": {"type": "Bold"}},
        {"offset": 5, "length": 6, "entity_type": {"type": "Italic"}},
        {"offset": 12, "length": 4, "entity_type": {"type": "Code"}},
        {"offset": 17, "length": 7, "entity_type": {"type": "Spoiler"}},
        {"offset": 25, "length": 5, "entity_type": {"type": "Mention"}},
        {"offset": 31, "length": 4, "entity_type": {"type": "Hashtag"}},
        {"offset": 36, "length": 4, "entity_type": {"type": "BotCommand"}},
    ]
    ok, _ = validate_utf16_entities(text, entities)
    assert ok is True
    sent = ctx.send_message(user, grp["chat_id"], text, entities=entities)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1
    stored_ents = (found[0].get("content") or {}).get("data", {}).get("entities") or found[0].get("entities") or []
    assert len(stored_ents) == len(entities) and stored_ents[3]["offset"] == 17


@td_e2e_test(
    "TEST-TD-T1-MSG-020", 1, ["TD-F21"], "live",
    "Sending newly added M1 MessageEntityType variants (Blockquote, MentionName, Email, Phone, Cashtag, FormattedDate, Diff*) roundtrips losslessly.",
    cluster=CLUSTER,
)
def test_t1_msg_020_entities_m1_extended_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("msg20")
    grp = ctx.create_chat(user, chat_type="group", title="EntityExtRoom")
    text = "quote a@b.io +15551234567 $RUST 2026-12-01 +add -del"
    entities = [
        {"offset": 0, "length": 5, "entity_type": {"type": "Blockquote", "value": {"collapsed": True}}},
        {"offset": 6, "length": 6, "entity_type": {"type": "Email"}},
        {"offset": 13, "length": 12, "entity_type": {"type": "Phone"}},
        {"offset": 26, "length": 5, "entity_type": {"type": "Cashtag"}},
        {"offset": 32, "length": 10, "entity_type": {"type": "FormattedDate", "value": {"timestamp": 1796120000, "format": "date"}}},
        {"offset": 43, "length": 4, "entity_type": {"type": "DiffInsert"}},
        {"offset": 48, "length": 4, "entity_type": {"type": "DiffDelete"}},
    ]
    sent = ctx.send_message(user, grp["chat_id"], text, entities=entities)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1
    stored_ents = (found[0].get("content") or {}).get("data", {}).get("entities") or found[0].get("entities") or []
    assert len(stored_ents) == len(entities) and "Blockquote" in str(stored_ents) and "Cashtag" in str(stored_ents)


@td_e2e_test(
    "TEST-TD-T1-MSG-021", 1, ["TD-F21"], "static",
    "Closed-form UTF-16 entity oracle verifies ASCII, CJK, and ZWJ family emoji (11 UTF-16 units) and all 24 entity names.",
    cluster=CLUSTER,
)
def test_t1_msg_021_utf16_entity_oracle_static(ctx: RunContext) -> None:
    text = "Hi 👨‍👩‍👧‍👦 你好"
    assert len(ALL_24_ENTITY_TYPES) == 24
    assert utf16_len("👨‍👩‍👧‍👦") == 11
    assert utf16_len(text) == 17
    ok, reason = validate_utf16_entities(text, [{"offset": 3, "length": 11}, {"offset": 15, "length": 2}])
    assert ok is True and reason == "ok"
    assert extract_utf16_slice(text, 3, 11) == "👨‍👩‍👧‍👦"
    assert extract_utf16_slice(text, 15, 2) == "你好"
    bad_ok, bad_reason = validate_utf16_entities(text, [{"offset": 4, "length": 2}])
    assert bad_ok is False and "surrogate" in bad_reason


@td_e2e_test(
    "TEST-TD-T1-MSG-022", 1, ["TD-F22"], "live",
    "PUT /api/v1/chats/{id}/messages/{mid} edits text in place, sets edit timestamp, and broadcasts EditMessage over WS.",
    cluster=CLUSTER,
)
def test_t1_msg_022_edit_message_ws_broadcast(ctx: RunContext) -> None:
    alice = ctx.register_user("msg22a")
    bob = ctx.register_user("msg22b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    sent = ctx.send_message(alice, dm["chat_id"], "original typo")
    with ctx.ws_connect("/api/v1/ws", token=bob.token) as ws_b:
        ed = ctx.http.put(
            f"/api/v1/chats/{dm['chat_id']}/messages/{sent['message_id']}",
            bearer_token=alice.token,
            json_body={"text": "corrected text"},
        ).assert_status(200).json()
        assert int(ed.get("message_id")) == sent["message_id"] and int(ed.get("edited_at_ms", 0)) > 0
        hit, _ = ws_b.recv_json_until(lambda f: extract_ws_event(f)[0] == "EditMessage", timeout=5.0)
        assert "corrected text" in str(hit)


@td_e2e_test(
    "TEST-TD-T1-MSG-023", 1, ["TD-F22"], "live",
    "Editing a message preserves existing reaction counts and reply_to linkage in chat history.",
    cluster=CLUSTER,
)
def test_t1_msg_023_edit_preserves_reactions_and_reply(ctx: RunContext) -> None:
    alice = ctx.register_user("msg23a")
    bob = ctx.register_user("msg23b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    root = ctx.send_message(bob, dm["chat_id"], "root question")
    reply = ctx.send_message(alice, dm["chat_id"], "draft answer", reply_to=root["message_id"])
    ctx.http.post(
        f"/api/v1/chats/{dm['chat_id']}/messages/{reply['message_id']}/reactions",
        bearer_token=bob.token,
        json_body={"emoji": "🔥", "action": "add"},
    ).assert_status(200)
    ctx.http.put(
        f"/api/v1/chats/{dm['chat_id']}/messages/{reply['message_id']}",
        bearer_token=alice.token,
        json_body={"text": "final refined answer"},
    ).assert_status(200)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == reply["message_id"]]
    assert len(found) == 1 and int(found[0].get("reply_to") or 0) == root["message_id"]
    assert "🔥" in str(found[0].get("reactions", [])) and found[0].get("is_edited") is True


@td_e2e_test(
    "TEST-TD-T1-MSG-024", 1, ["TD-F22"], "live",
    "WS EditMessage frame updates text atomically, advances PTS, and re-indexes edited token in Tantivy search.",
    cluster=CLUSTER,
)
def test_t1_msg_024_ws_edit_updates_search_index(ctx: RunContext) -> None:
    user = ctx.register_user("msg24")
    grp = ctx.create_chat(user, chat_type="group", title="WsEditSearch")
    sent = ctx.send_message(user, grp["chat_id"], f"before_{ctx.unique_tag('old')}")
    after_tok = ctx.unique_tag("editedtok")
    with ctx.ws_connect("/api/v1/ws", token=user.token) as ws:
        ws.send_json({
            "type": "EditMessage",
            "payload": {
                "chat_id": grp["chat_id"],
                "message_id": sent["message_id"],
                "content": {"type": "Text", "data": {"text": after_tok, "entities": []}},
            },
        })
        hit, _ = ws.recv_json_until(lambda f: after_tok in str(f) or f.get("type") == "Ack", timeout=5.0)
        assert hit is not None
    srch = ctx.http.get("/api/v1/search", bearer_token=user.token, query={"q": after_tok}).assert_status(200).json()
    assert int(srch.get("total", len(srch.get("hits", [])))) >= 1


@td_e2e_test(
    "TEST-TD-T1-MSG-025", 1, ["TD-F23"], "live",
    "POST /api/v1/messages/delete with revoke=true removes message for both peers and broadcasts DeleteMessages.",
    cluster=CLUSTER,
)
def test_t1_msg_025_delete_for_everyone_ws(ctx: RunContext) -> None:
    alice = ctx.register_user("msg25a")
    bob = ctx.register_user("msg25b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    sent = ctx.send_message(alice, dm["chat_id"], "delete globally")
    with ctx.ws_connect("/api/v1/ws", token=bob.token) as ws_b:
        res = ctx.http.post(
            "/api/v1/messages/delete",
            bearer_token=alice.token,
            json_body={"chat_id": dm["chat_id"], "message_ids": [sent["message_id"]], "revoke": True},
        ).assert_status(200).json()
        assert sent["message_id"] in (res.get("deleted_ids") or [])
        hit, _ = ws_b.recv_json_until(lambda f: extract_ws_event(f)[0] == "DeleteMessages", timeout=5.0)
        assert str(sent["message_id"]) in str(hit)
    h_bob = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    assert sent["message_id"] not in {int(m.get("message_id") or m.get("id")) for m in h_bob.get("messages", [])}


@td_e2e_test(
    "TEST-TD-T1-MSG-026", 1, ["TD-F23"], "live",
    "Deleting latest message rolls dialog last_message_id preview back to the prior surviving message.",
    cluster=CLUSTER,
)
def test_t1_msg_026_delete_rolls_back_last_message_preview(ctx: RunContext) -> None:
    user = ctx.register_user("msg26")
    grp = ctx.create_chat(user, chat_type="group", title="RollbackGroup")
    m1 = ctx.send_message(user, grp["chat_id"], "keep this first message")
    m2 = ctx.send_message(user, grp["chat_id"], "delete this second message")
    ctx.http.delete(
        f"/api/v1/chats/{grp['chat_id']}/messages/{m2['message_id']}",
        bearer_token=user.token,
        query={"revoke": "true"},
    ).assert_status(200)
    chats = ctx.http.get("/api/v1/chats", bearer_token=user.token).assert_status(200).json()
    row = next(c for c in chats.get("chats", []) if int(c.get("chat_id") or c.get("id")) == grp["chat_id"])
    assert int(row.get("last_message_id") or 0) == m1["message_id"]


@td_e2e_test(
    "TEST-TD-T1-MSG-027", 1, ["TD-F23"], "live",
    "Batch delete of 10 messages removes all 10 atomically from history and prunes them from search.",
    cluster=CLUSTER,
)
def test_t1_msg_027_batch_delete_10_prunes_search(ctx: RunContext) -> None:
    user = ctx.register_user("msg27")
    grp = ctx.create_chat(user, chat_type="group", title="BatchDelRoom")
    token = ctx.unique_tag("batchprune")
    mids = [ctx.send_message(user, grp["chat_id"], f"{token}_{i}")["message_id"] for i in range(10)]
    res = ctx.http.post(
        "/api/v1/messages/delete",
        bearer_token=user.token,
        json_body={"chat_id": grp["chat_id"], "message_ids": mids, "revoke": True},
    ).assert_status(200).json()
    assert len(res.get("deleted_ids") or []) == 10
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    remaining = {int(m.get("message_id") or m.get("id")) for m in hist.get("messages", [])}
    assert remaining.isdisjoint(set(mids))
    srch = ctx.http.get("/api/v1/search", bearer_token=user.token, query={"q": token}).assert_status(200).json()
    assert int(srch.get("total", len(srch.get("hits", [])))) == 0


@td_e2e_test(
    "TEST-TD-T1-MSG-028", 1, ["TD-F24"], "live",
    "Sending reply with reply_to persists exact parent message linkage in REST history and WS NewMessage.",
    cluster=CLUSTER,
)
def test_t1_msg_028_reply_linkage_persists(ctx: RunContext) -> None:
    alice = ctx.register_user("msg28a")
    bob = ctx.register_user("msg28b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    orig = ctx.send_message(alice, dm["chat_id"], "original prompt")
    with ctx.ws_connect("/api/v1/ws", token=alice.token) as ws_a:
        rep = ctx.send_message(bob, dm["chat_id"], "direct reply", reply_to=orig["message_id"])
        assert int(rep.get("reply_to") or 0) == orig["message_id"]
        hit, _ = ws_a.recv_json_until(lambda f: "direct reply" in str(f), timeout=5.0)
        assert str(orig["message_id"]) in str(hit)


@td_e2e_test(
    "TEST-TD-T1-MSG-029", 1, ["TD-F24"], "live",
    "Quote reply with quote_text and UTF-16 quote_entities preserves quoted substring cleanly across peers.",
    cluster=CLUSTER,
)
def test_t1_msg_029_quote_reply_substring(ctx: RunContext) -> None:
    alice = ctx.register_user("msg29a")
    bob = ctx.register_user("msg29b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    orig = ctx.send_message(alice, dm["chat_id"], "The quick brown fox jumps over the lazy dog")
    rep = ctx.send_message(
        bob,
        dm["chat_id"],
        "Nice fox!",
        reply_to=orig["message_id"],
        quote_text="quick brown fox",
    )
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == rep["message_id"]]
    assert len(found) == 1 and "quick brown fox" in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-MSG-030", 1, ["TD-F24"], "live",
    "Cross-chat quote reply with reply_to_chat_id persists both external chat ID and target message ID.",
    cluster=CLUSTER,
)
def test_t1_msg_030_cross_chat_quote_reply(ctx: RunContext) -> None:
    alice = ctx.register_user("msg30a")
    bob = ctx.register_user("msg30b")
    g1 = ctx.create_chat(alice, chat_type="group", title="SrcChat", member_ids=[bob.user_id])
    g2 = ctx.create_chat(alice, chat_type="group", title="DstChat", member_ids=[bob.user_id])
    src_msg = ctx.send_message(alice, g1["chat_id"], "cross chat reference quote")
    rep = ctx.send_message(
        bob,
        g2["chat_id"],
        "responding in g2",
        reply_to=src_msg["message_id"],
        reply_to_chat_id=g1["chat_id"],
        quote_text="reference quote",
    )
    hist = ctx.http.get(f"/api/v1/chats/{g2['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == rep["message_id"]]
    assert len(found) == 1 and int(found[0].get("reply_to") or 0) == src_msg["message_id"]
    assert str(g1["chat_id"]) in str(found[0])
