"""Tier 2 Module 3 — Replies, NoForwards, Pins, Scheduled, Armed TTL, Reactions, Polls/Quiz, Albums, Todo & Dice Boundaries (11 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, td_e2e_test


@td_e2e_test(
    "TEST-TD-T2-RICH-001", 2, ["TD-F24"], "live",
    "Cross-chat reply referencing an inaccessible chat_id returns 403 and oversized quote_text is rejected or bounded.",
)
def test_t2_rich_001_cross_chat_reply_inaccessible_and_oversized_quote(ctx: RunContext) -> None:
    alice = ctx.register_user("t2r01a")
    bob = ctx.register_user("t2r01b")
    secret_chat = ctx.create_chat(alice, chat_type="group", title="AlicePrivate")
    secret_msg = ctx.send_message(alice, secret_chat["chat_id"], "top secret text")
    bob_chat = ctx.create_chat(bob, chat_type="group", title="BobRoom")
    r_forbid = ctx.http.post(
        f"/api/v1/chats/{bob_chat['chat_id']}/messages",
        bearer_token=bob.token,
        json_body={"text": "trying cross quote", "reply_to": secret_msg["message_id"], "reply_to_chat_id": secret_chat["chat_id"]},
    )
    assert r_forbid.status in (400, 403, 404)
    r_big = ctx.http.post(
        f"/api/v1/chats/{bob_chat['chat_id']}/messages",
        bearer_token=bob.token,
        json_body={"text": "quote", "quote_text": "Q" * 3000},
    )
    assert r_big.status == 400 or (r_big.status in (200, 201) and len(str(r_big.json().get("quote_text", ""))) <= 1024)


@td_e2e_test(
    "TEST-TD-T2-RICH-002", 2, ["TD-F25"], "live",
    "EC-09: Forwarding a message from a NoForwards (protected_content=true) channel/group returns 403.",
    edge_case="EC-09",
)
def test_t2_rich_002_no_forwards_protected_403_ec09(ctx: RunContext) -> None:
    owner = ctx.register_user("t2r02o")
    member = ctx.register_user("t2r02m")
    chan = ctx.create_chat(owner, chat_type="channel", title="ProtectedChan", member_ids=[member.user_id])
    ctx.http.put(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token, json_body={"no_forwards": True, "protected_content": True}).assert_status(200)
    post = ctx.send_message(owner, chan["chat_id"], "copyright protected content")
    dst = ctx.create_chat(member, chat_type="group", title="LeakTarget")
    r = ctx.http.post(
        f"/api/v1/chats/{dst['chat_id']}/messages",
        bearer_token=member.token,
        json_body={"text": "copy", "forward_from_chat_id": chan["chat_id"], "forward_from_msg_id": post["message_id"]},
    )
    assert r.status == 403, f"NoForwards protection violated: got HTTP {r.status}"


@td_e2e_test(
    "TEST-TD-T2-RICH-003", 2, ["TD-F26"], "live",
    "Non-admin member cannot pin messages (403) and pinning a deleted/nonexistent message returns 404.",
)
def test_t2_rich_003_pin_non_admin_and_deleted_msg(ctx: RunContext) -> None:
    owner = ctx.register_user("t2r03o")
    member = ctx.register_user("t2r03m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="PinAclRoom", member_ids=[member.user_id])
    msg = ctx.send_message(owner, grp["chat_id"], "pin target")
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=member.token, json_body={"message_id": msg["message_id"]}).assert_status(403)
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}", bearer_token=owner.token, query={"revoke": "true"}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=owner.token, json_body={"message_id": msg["message_id"]}).assert_status(400, 404)


@td_e2e_test(
    "TEST-TD-T2-RICH-004", 2, ["TD-F27"], "live",
    "Scheduling a message with a past timestamp returns 400 without corrupting live history.",
)
def test_t2_rich_004_schedule_past_timestamp_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2r04")
    grp = ctx.create_chat(user, chat_type="group", title="PastSchedRoom")
    past_ms = int(time.time() * 1000) - 120_000
    r = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages",
        bearer_token=user.token,
        json_body={"text": "in the past", "scheduled_at_ms": past_ms},
    )
    assert r.status == 400, f"Expected 400 for past scheduled_at_ms, got {r.status}"
    sched = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/scheduled", bearer_token=user.token).assert_status(200).json()
    assert "in the past" not in str(sched)


@td_e2e_test(
    "TEST-TD-T2-RICH-005", 2, ["TD-F28"], "live",
    "EC-07: Non-admin changing chat TTL returns 403 and armed self-destruct message expiry cannot be extended by stale chat TTL changes.",
    edge_case="EC-07",
)
def test_t2_rich_005_ttl_acl_and_armed_expiry_fence_ec07(ctx: RunContext) -> None:
    owner = ctx.register_user("t2r05o")
    member = ctx.register_user("t2r05m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="TtlFenceRoom", member_ids=[member.user_id])
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/ttl", bearer_token=member.token, json_body={"ttl_seconds": 60}).assert_status(403)
    armed = ctx.send_message(owner, grp["chat_id"], "self destruct armed", ttl_seconds=2)
    exp0 = int(armed.get("expires_at_ms") or 0)
    assert exp0 > 0
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/ttl", bearer_token=owner.token, json_body={"ttl_seconds": 86400}).assert_status(200)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == armed["message_id"]]
    assert not found or 0 < int(found[0].get("expires_at_ms") or 0) <= exp0 + 1000, (
        f"Armed TTL expiry was cleared or extended: exp0={exp0}, found={found}"
    )


@td_e2e_test(
    "TEST-TD-T2-RICH-006", 2, ["TD-F29"], "live",
    "Reacting on a non-member chat returns 403/404 and empty emoji reaction returns 400.",
)
def test_t2_rich_006_reaction_non_member_and_empty_emoji(ctx: RunContext) -> None:
    owner = ctx.register_user("t2r06o")
    outsider = ctx.register_user("t2r06x")
    grp = ctx.create_chat(owner, chat_type="group", title="ReactAcl")
    msg = ctx.send_message(owner, grp["chat_id"], "private msg")
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}/reactions", bearer_token=outsider.token, json_body={"emoji": "👍", "action": "add"}).assert_status(403, 404)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}/reactions", bearer_token=owner.token, json_body={"emoji": "", "action": "add"}).assert_status(400)


@td_e2e_test(
    "TEST-TD-T2-RICH-007", 2, ["TD-F30"], "live",
    "EC-13: Poll with 1 or 33 options returns 400; quiz revote returns 403; voting on closed poll returns 400.",
    edge_case="EC-13",
)
def test_t2_rich_007_poll_limits_quiz_revote_and_closed_ec13(ctx: RunContext) -> None:
    owner = ctx.register_user("t2r07o")
    voter = ctx.register_user("t2r07v")
    grp = ctx.create_chat(owner, chat_type="group", title="PollBounds", member_ids=[voter.user_id])
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/polls", bearer_token=owner.token, json_body={"question": "Too few?", "options": ["OnlyOne"]}).assert_status(400)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/polls", bearer_token=owner.token, json_body={"question": "Too many?", "options": [f"Opt{i}" for i in range(33)]}).assert_status(400)
    qz = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/polls",
        bearer_token=owner.token,
        json_body={"question": "Quiz?", "options": ["A", "B"], "is_quiz": True, "correct_option_id": 0},
    ).assert_status(200, 201).json()
    qid = (qz.get("poll") or {}).get("poll_id") or (qz.get("poll") or {}).get("id")
    ctx.http.post(f"/api/v1/polls/{qid}/vote", bearer_token=voter.token, json_body={"option_ids": [0]}).assert_status(200)
    ctx.http.post(f"/api/v1/polls/{qid}/vote", bearer_token=voter.token, json_body={"option_ids": [1]}).assert_status(403)
    ctx.http.post(f"/api/v1/polls/{qid}/close", bearer_token=owner.token).assert_status(200)
    ctx.http.post(f"/api/v1/polls/{qid}/vote", bearer_token=owner.token, json_body={"option_ids": [0]}).assert_status(400)


@td_e2e_test(
    "TEST-TD-T2-RICH-008", 2, ["TD-F31"], "live",
    "Sending >10 items sharing one grouped_id album rejects the 11th item cleanly with 400.",
)
def test_t2_rich_008_album_max_10_items_enforced(ctx: RunContext) -> None:
    user = ctx.register_user("t2r08")
    grp = ctx.create_chat(user, chat_type="group", title="AlbumCapRoom")
    gid = int(time.time() * 1000) + 800
    up = ctx.upload_bytes(user, b"\x89PNG\r\n\x1a\n" + b"\x09" * 40, filename="al.png", mime_type="image/png", chat_id=grp["chat_id"])
    for idx in range(10):
        ctx.send_message(user, grp["chat_id"], f"item {idx}", media_id=up["file_id"], grouped_id=gid)
    r11 = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages",
        bearer_token=user.token,
        json_body={"text": "item 11 overflow", "media_id": up["file_id"], "grouped_id": gid},
    )
    assert r11.status == 400, f"Expected 400 for 11th album item, got {r11.status}"
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    album_items = [m for m in hist.get("messages", []) if int(m.get("grouped_id") or 0) == gid]
    assert len(album_items) == 10, f"Expected exactly 10 album items, got {len(album_items)}"


@td_e2e_test(
    "TEST-TD-T2-RICH-009", 2, ["TD-F32"], "live",
    "EC-13: Todo checklist rejects 0 or 33 tasks (400) and blocks non-creator toggle/append when permissions are false (403).",
    edge_case="EC-13",
)
def test_t2_rich_009_todo_limits_and_permissions_ec13(ctx: RunContext) -> None:
    owner = ctx.register_user("t2r09o")
    peer = ctx.register_user("t2r09p")
    grp = ctx.create_chat(owner, chat_type="group", title="TodoBounds", member_ids=[peer.user_id])
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages",
        bearer_token=owner.token,
        json_body={"content": {"type": "Todo", "data": {"id": "todo_empty", "title": "EmptyTodo", "items": [], "completed_count": 0}}},
    ).assert_status(400)
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages",
        bearer_token=owner.token,
        json_body={"content": {"type": "Todo", "data": {"id": "todo_over", "title": "Overflow", "items": [{"id": str(i), "title": f"T{i}", "completed": False} for i in range(1, 34)], "completed_count": 0}}},
    ).assert_status(400)
    locked = ctx.send_message(
        owner,
        grp["chat_id"],
        content={
            "type": "Todo",
            "data": {"id": "todo_locked", "title": "OwnerOnly", "items": [{"id": "1", "title": "Step 1", "completed": False}], "completed_count": 0},
        },
        others_can_append=False,
        others_can_complete=False,
    )
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages/{locked['message_id']}/todo/toggle", bearer_token=peer.token, json_body={"item_id": "1", "completed": True}).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages/{locked['message_id']}/todo/append", bearer_token=peer.token, json_body={"text": "Unauthorized"}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-RICH-010", 2, ["TD-F33"], "live",
    "Batch delete rejects empty message_ids=[] (400) and forbids non-admin from globally deleting another member's message (403).",
)
def test_t2_rich_010_batch_delete_empty_and_unauthorized(ctx: RunContext) -> None:
    owner = ctx.register_user("t2r10o")
    member = ctx.register_user("t2r10m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="BatchAcl", member_ids=[member.user_id])
    owner_msg = ctx.send_message(owner, grp["chat_id"], "owner only")
    ctx.http.post("/api/v1/messages/delete", bearer_token=member.token, json_body={"chat_id": grp["chat_id"], "message_ids": [], "revoke": True}).assert_status(400)
    ctx.http.post("/api/v1/messages/delete", bearer_token=member.token, json_body={"chat_id": grp["chat_id"], "message_ids": [owner_msg["message_id"]], "revoke": True}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-RICH-011", 2, ["TD-F34"], "live",
    "MessageContent::Dice rejects unsupported emoji (400) and rejects/ignores client-spoofed out-of-range dice value.",
)
def test_t2_rich_011_dice_invalid_emoji_and_server_roll_integrity(ctx: RunContext) -> None:
    user = ctx.register_user("t2r11")
    grp = ctx.create_chat(user, chat_type="group", title="DiceBounds")
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages",
        bearer_token=user.token,
        json_body={"content": {"type": "Dice", "data": {"emoji": "🍌", "value": 999}}},
    ).assert_status(400)
    valid = ctx.send_message(user, grp["chat_id"], content={"type": "Dice", "data": {"emoji": "🎲", "value": 999}})
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == valid["message_id"]]
    val = int(((found[0].get("content") or {}).get("data") or {}).get("value", 0))
    assert 1 <= val <= 6, f"Server accepted client-spoofed dice value={val}"
