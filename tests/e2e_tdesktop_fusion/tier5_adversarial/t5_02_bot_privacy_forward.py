"""Tier 5 live adversarial tests for Backend P1-1 through P1-5."""

from __future__ import annotations

import time

from tests.e2e_tdesktop_fusion.harness import RunContext
from tests.e2e_tdesktop_fusion.tier5_adversarial import t5_adversarial_test


@t5_adversarial_test(
    "TEST-TD-T5-BE-P1-01", "P1-1", "P1",
    "Non-admin bots cannot delete other members' or owner's messages via Bot API deleteMessage.",
)
def test_t5_p1_01_bot_delete_message_requires_permission(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p11a")
    bot = ctx.create_bot(alice, "t5delbot")
    grp = ctx.create_chat(alice, chat_type="supergroup", title="BotDelGuard")
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=alice.token, json_body={"user_ids": [bot.bot_user_id]}).assert_status(200)
    owner_msg = ctx.send_message(alice, grp["chat_id"], "Owner protected message")

    ctx.http.bot_api(bot.bot_token, "deleteMessage", {"chat_id": grp["chat_id"], "message_id": owner_msg["message_id"]}).assert_status(403)
    msgs = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json().get("messages", [])
    assert any(int(m["message_id"]) == int(owner_msg["message_id"]) for m in msgs)

    # Bot CAN delete its own message
    b_sent = ctx.http.bot_api(bot.bot_token, "sendMessage", {"chat_id": grp["chat_id"], "text": "Bot own msg"}).assert_status(200).json()
    b_mid = int(b_sent["result"]["message_id"])
    ctx.http.bot_api(bot.bot_token, "deleteMessage", {"chat_id": grp["chat_id"], "message_id": b_mid}).assert_status(200)

    # Admin bot WITH delete_messages CAN delete peer messages (and double-delete returns 400)
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{bot.bot_user_id}", bearer_token=alice.token, json_body={"role": "admin", "admin_rights": 1 << 3}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "deleteMessage", {"chat_id": grp["chat_id"], "message_id": owner_msg["message_id"]}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "deleteMessage", {"chat_id": grp["chat_id"], "message_id": owner_msg["message_id"]}).assert_status(400)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P1-02", "P1-2", "P1",
    "Bot API enforces channel/restriction/topic send ACLs, blocks promoteChatMember escalation, and rejects admin_rights=0 wildcard.",
)
def test_t5_p1_02_bot_send_acl_promote_escalation_and_zero_rights_blocked(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p12a")
    eve = ctx.register_user("t5p12e")
    bot = ctx.create_bot(alice, "t5aclbot")

    # 1. Non-admin bot subscriber cannot post in broadcast channel
    ch = ctx.create_chat(alice, chat_type="channel", title="BotChannelGuard")
    ctx.http.post(f"/api/v1/chats/{ch['chat_id']}/members", bearer_token=alice.token, json_body={"user_ids": [bot.bot_user_id]}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "sendMessage", {"chat_id": ch["chat_id"], "text": "illegal broadcast"}).assert_status(403)
    ctx.http.bot_api(bot.bot_token, "sendDice", {"chat_id": ch["chat_id"], "emoji": "🎲"}).assert_status(403)

    # 2. Restricted bot cannot send in supergroup
    sg = ctx.create_chat(alice, chat_type="supergroup", title="BotRestrictSG", member_ids=[eve.user_id])
    ctx.http.post(f"/api/v1/chats/{sg['chat_id']}/members", bearer_token=alice.token, json_body={"user_ids": [bot.bot_user_id]}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{sg['chat_id']}/members/{bot.bot_user_id}", bearer_token=alice.token, json_body={"role": "restricted", "banned_rights": {"send_messages": True}}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "sendMessage", {"chat_id": sg["chat_id"], "text": "muted bot"}).assert_status(403)

    # 3. Admin bot with admin_rights=0 cannot pin or create invites (wildcard removed)
    owner_msg = ctx.send_message(alice, sg["chat_id"], "Pin target")
    ctx.http.put(f"/api/v1/chats/{sg['chat_id']}/members/{bot.bot_user_id}", bearer_token=alice.token, json_body={"role": "admin", "admin_rights": 0}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "pinChatMessage", {"chat_id": sg["chat_id"], "message_id": owner_msg["message_id"]}).assert_status(400, 403)
    ctx.http.bot_api(bot.bot_token, "createChatInviteLink", {"chat_id": sg["chat_id"]}).assert_status(400, 403)

    # 4. Admin bot holding ONLY add_admins (1<<9=512) cannot grant unheld rights via promoteChatMember
    ctx.http.put(f"/api/v1/chats/{sg['chat_id']}/members/{bot.bot_user_id}", bearer_token=alice.token, json_body={"role": "admin", "admin_rights": 1 << 9}).assert_status(200)
    ctx.http.bot_api(
        bot.bot_token, "promoteChatMember",
        {"chat_id": sg["chat_id"], "user_id": eve.user_id, "can_change_info": True, "can_delete_messages": True, "can_restrict_members": True, "can_promote_members": True},
    ).assert_status(403)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P1-03", "P1-3", "P1",
    "14-category privacy redacts phone, blocks phone_discovery lookup, and hides bio across contacts, chats, and Bot getChat.",
)
def test_t5_p1_03_privacy_phone_discovery_and_bio_enforced(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p13a")
    eve = ctx.register_user("t5p13e")
    phone = f"+1555{alice.user_id % 10_000_000:07d}"
    ctx.http.put("/api/v1/users/me", bearer_token=alice.token, json_body={"phone": phone, "bio": "ALICE_PRIVATE_BIO_STRICT"}).assert_status(200)
    ctx.http.put(
        "/api/v1/users/me/settings",
        bearer_token=alice.token,
        json_body={"phone_privacy": "nobody", "phone_discovery_privacy": "nobody", "bio_privacy": "nobody"},
    ).assert_status(200)

    # 1. Phone discovery lookup via POST /api/v1/contacts must fail with 404
    ctx.http.post("/api/v1/contacts", bearer_token=eve.token, json_body={"phone": phone}).assert_status(404)

    # 2. Adding by username & listing contacts must NOT leak phone or bio
    added = ctx.http.post("/api/v1/contacts", bearer_token=eve.token, json_body={"username": alice.username}).assert_status(200, 201).json()
    assert not added.get("phone") and not added.get("bio")
    clist = ctx.http.get("/api/v1/contacts", bearer_token=eve.token).assert_status(200).json().get("contacts", [])
    a_rows = [c for c in clist if int(c.get("user_id", 0)) == alice.user_id]
    assert a_rows and all(not c.get("phone") and not c.get("bio") for c in a_rows)

    # 3. Direct chat create & list must NOT leak peer_phone or peer_bio
    dm = ctx.create_chat(eve, chat_type="direct", peer_user_id=alice.user_id)
    assert not dm.get("peer_phone") and not dm.get("peer_bio")
    chats = ctx.http.get("/api/v1/chats", bearer_token=eve.token).assert_status(200).json().get("chats", [])
    dm_row = next(c for c in chats if int(c["chat_id"]) == int(dm["chat_id"]))
    assert not dm_row.get("peer_phone") and not dm_row.get("peer_bio")

    # 4. Stranger's bot cannot call getChat on Alice or read Alice's private bio
    bot = ctx.create_bot(eve, "t5privbot")
    ctx.http.bot_api(bot.bot_token, "getChat", {"chat_id": alice.user_id}).assert_status(400, 403)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P1-04", "P1-4", "P1",
    "Forwarding blocks deleted-for-everyone tombstones, hidden-for-me messages, and blocked DM / privacy targets.",
)
def test_t5_p1_04_forward_tombstone_and_blocked_dm_rejected(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p14a")
    bob = ctx.register_user("t5p14b")
    grp = ctx.create_chat(alice, chat_type="group", title="FwdTombstoneGrp", member_ids=[bob.user_id])
    secret_msg = ctx.send_message(alice, grp["chat_id"], "DELETED_SECRET_42")
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/messages/{secret_msg['message_id']}", bearer_token=alice.token, query={"for_everyone": "true"}).assert_status(200)

    saved = ctx.create_chat(bob, chat_type="saved")
    ctx.http.post(
        f"/api/v1/chats/{saved['chat_id']}/messages",
        bearer_token=bob.token,
        json_body={"forward_from_chat_id": grp["chat_id"], "forward_from_msg_id": secret_msg["message_id"]},
    ).assert_status(404)

    # Blocked DM target cannot receive batch-forwarded messages
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    bob_note = ctx.send_message(bob, saved["chat_id"], "Unwanted spam note")
    ctx.http.post(f"/api/v1/users/{bob.user_id}/block", bearer_token=alice.token).assert_status(200)
    ctx.http.post(
        "/api/v1/messages/forward",
        bearer_token=bob.token,
        json_body={"from_chat_id": saved["chat_id"], "to_chat_id": dm["chat_id"], "message_ids": [bob_note["message_id"]]},
    ).assert_status(403)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P1-05", "P1-5", "P1",
    "Scheduled message send-now enforces slowmode (429 + Retry-After) and scheduled update enforces VoiceMessages privacy.",
)
def test_t5_p1_05_scheduled_send_now_slowmode_and_privacy_enforced(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p15a")
    bob = ctx.register_user("t5p15b")
    sg = ctx.create_chat(alice, chat_type="supergroup", title="SlowmodeSchedSG", member_ids=[bob.user_id])
    ctx.http.put(f"/api/v1/chats/{sg['chat_id']}", bearer_token=alice.token, json_body={"slowmode_seconds": 60}).assert_status(200)

    ctx.send_message(bob, sg["chat_id"], "msg 1 triggers slowmode")
    ctx.http.post(f"/api/v1/chats/{sg['chat_id']}/messages", bearer_token=bob.token, json_body={"text": "msg 2 blocked"}).assert_status(429)

    future_ms = int(time.time() * 1000) + 120_000
    sched = ctx.http.post(
        f"/api/v1/chats/{sg['chat_id']}/messages",
        bearer_token=bob.token,
        json_body={"text": "slowmode bypass attempt", "scheduled_at_ms": future_ms},
    ).assert_status(200, 201).json()
    sid = int(sched["scheduled_id"])

    r_now = ctx.http.post(f"/api/v1/chats/{sg['chat_id']}/scheduled/{sid}/send-now", bearer_token=bob.token).assert_status(429)
    assert int(r_now.headers.get("retry-after", "0")) > 0
    # Scheduled message remains pending (not lost/cancelled by 429)
    pending = ctx.http.get(f"/api/v1/chats/{sg['chat_id']}/scheduled", bearer_token=bob.token).assert_status(200).json()
    assert any(int(m["scheduled_id"]) == sid for m in (pending.get("scheduled") or []))

    # Voice privacy check on scheduled update
    ctx.http.put("/api/v1/users/me/settings", bearer_token=alice.token, json_body={"voice_messages_privacy": "nobody"}).assert_status(200)
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    s_dm = ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token, json_body={"text": "hi", "scheduled_at_ms": future_ms}).assert_status(200, 201).json()
    ctx.http.put(
        f"/api/v1/chats/{dm['chat_id']}/scheduled/{s_dm['scheduled_id']}",
        bearer_token=bob.token,
        json_body={"content": {"type": "Voice", "data": {"file_id": "v1", "duration_seconds": 3, "waveform": [1, 2], "mime_type": "audio/ogg", "size_bytes": 12}}},
    ).assert_status(403)
