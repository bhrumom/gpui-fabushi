"""Tier 5 live adversarial tests for Backend P0-1 through P0-6."""

from __future__ import annotations

from tests.e2e_tdesktop_fusion.harness import RunContext
from tests.e2e_tdesktop_fusion.tier5_adversarial import t5_adversarial_test


@t5_adversarial_test(
    "TEST-TD-T5-BE-P0-01", "P0-1", "P0",
    "Shareable folder links block unauthorized private group, approval-only supergroup, and 1:1 DM auto-joins.",
)
def test_t5_p0_01_folder_links_private_and_dm_bypass_blocked(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p01a")
    bob = ctx.register_user("t5p01b")
    eve = ctx.register_user("t5p01e")

    pgrp = ctx.create_chat(alice, chat_type="group", title="PrivateSecretGrp")
    psg = ctx.create_chat(alice, chat_type="supergroup", title="ApprovalOnlySG")
    inv = ctx.http.post(
        f"/api/v1/chats/{psg['chat_id']}/invites",
        bearer_token=alice.token,
        json_body={"title": "ApprovalGate", "request_needed": True},
    ).assert_status(200, 201).json()
    ctx.http.post("/api/v1/invites/join", bearer_token=eve.token, json_body={"code": inv["code"]}).assert_status(202)

    ct_dm = ctx.http.post(
        "/api/v1/contacts",
        bearer_token=alice.token,
        json_body={"user_id": bob.user_id, "first_name": "Bob"},
    ).assert_status(200, 201).json()
    dm_cid = int(ct_dm["chat_id"])

    ctx.send_message(alice, pgrp["chat_id"], "CONFIDENTIAL_GROUP_MSG_999")
    ctx.send_message(alice, psg["chat_id"], "CONFIDENTIAL_SG_MSG_888")
    ctx.send_message(alice, dm_cid, "PRIVATE_DM_ALICE_BOB_777")

    for cid in (pgrp["chat_id"], psg["chat_id"], dm_cid):
        ctx.http.get(f"/api/v1/chats/{cid}/messages", bearer_token=eve.token).assert_status(403)

    # Eve creates her own folder and attempts to include Alice's private chats & DM
    ef = ctx.http.post("/api/v1/folders", bearer_token=eve.token, json_body={"title": "AttackFolder"}).assert_status(200, 201).json()
    fid = int(ef["id"])
    for target_cid in (pgrp["chat_id"], psg["chat_id"], dm_cid):
        ctx.http.post(
            f"/api/v1/folders/{fid}/links",
            bearer_token=eve.token,
            json_body={"title": "Hijack", "chat_ids": [target_cid]},
        ).assert_status(403)

    # Even if Alice creates a link for her approval-only SG, joining via link must NOT bypass approval gate
    af = ctx.http.post("/api/v1/folders", bearer_token=alice.token, json_body={"title": "AliceFolder", "include_chats": [psg["chat_id"]]}).assert_status(200, 201).json()
    a_link = ctx.http.post(
        f"/api/v1/folders/{af['id']}/links",
        bearer_token=alice.token,
        json_body={"chat_ids": [psg["chat_id"]]},
    ).assert_status(201).json()
    j_res = ctx.http.post(f"/api/v1/folders/links/{a_link['slug']}/join", bearer_token=eve.token).assert_status(200).json()
    assert psg["chat_id"] not in (j_res.get("joined_chat_ids") or [])
    ctx.http.get(f"/api/v1/chats/{psg['chat_id']}/messages", bearer_token=eve.token).assert_status(403)

    # Sharing 1:1 DM by Alice herself must also be forbidden
    ctx.http.post(
        f"/api/v1/folders/{af['id']}/links",
        bearer_token=alice.token,
        json_body={"chat_ids": [dm_cid]},
    ).assert_status(403)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P0-02", "P0-2", "P0",
    "Non-admin group/channel members and admins without delete_messages cannot wipe chat history.",
)
def test_t5_p0_02_non_admin_global_clear_history_blocked(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p02a")
    bob = ctx.register_user("t5p02b")
    mod = ctx.register_user("t5p02m")
    ch = ctx.create_chat(alice, chat_type="channel", title="BroadcastNews", member_ids=[bob.user_id, mod.user_id])
    ctx.send_message(alice, ch["chat_id"], "Broadcast #1")
    ctx.send_message(alice, ch["chat_id"], "Broadcast #2")

    # Promote mod with ONLY pin_messages (bit 7), NO delete_messages (bit 3)
    ctx.http.put(
        f"/api/v1/chats/{ch['chat_id']}/members/{mod.user_id}",
        bearer_token=alice.token,
        json_body={"role": "admin", "admin_rights": 1 << 7},
    ).assert_status(200)

    ctx.http.post(f"/api/v1/chats/{ch['chat_id']}/clear", bearer_token=bob.token).assert_status(403)
    ctx.http.delete(f"/api/v1/chats/{ch['chat_id']}/messages", bearer_token=bob.token).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{ch['chat_id']}/clear", bearer_token=mod.token).assert_status(403)

    msgs = ctx.http.get(f"/api/v1/chats/{ch['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    assert len(msgs.get("messages") or []) == 2

    # Creator CAN clear history
    clr = ctx.http.post(f"/api/v1/chats/{ch['chat_id']}/clear", bearer_token=alice.token).assert_status(200).json()
    assert clr.get("cleared") is True and int(clr.get("deleted_count", 0)) == 2


@t5_adversarial_test(
    "TEST-TD-T5-BE-P0-03", "P0-3", "P0",
    "POST /chats/{id}/members blocks restricted/channel/DM adds and never overwrites admins, restricted, or banned rows.",
)
def test_t5_p0_03_members_add_overwrite_and_restriction_blocked(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p03a")
    bob = ctx.register_user("t5p03b")
    eve = ctx.register_user("t5p03e")
    dave = ctx.register_user("t5p03d")
    frank = ctx.register_user("t5p03f")
    mgrp = ctx.create_chat(
        alice, chat_type="supergroup", title="MemberGuardSG",
        member_ids=[bob.user_id, eve.user_id, dave.user_id, frank.user_id],
    )
    cid = mgrp["chat_id"]
    ctx.http.put(f"/api/v1/chats/{cid}/members/{bob.user_id}", bearer_token=alice.token, json_body={"role": "admin", "admin_rights": 31}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{cid}/members/{eve.user_id}", bearer_token=alice.token, json_body={"role": "restricted", "banned_rights": {"send_messages": True, "add_participants": True}}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{cid}/members/{dave.user_id}", bearer_token=alice.token, json_body={"role": "banned"}).assert_status(200)

    # Restricted Eve cannot add anyone (or self-unmute)
    ctx.http.post(f"/api/v1/chats/{cid}/members", bearer_token=eve.token, json_body={"user_ids": [eve.user_id, bob.user_id, dave.user_id]}).assert_status(403)
    # Unrestricted Frank cannot unban Dave
    ctx.http.post(f"/api/v1/chats/{cid}/members", bearer_token=frank.token, json_body={"user_ids": [dave.user_id]}).assert_status(403)
    # Unrestricted Frank passing existing admin Bob + restricted Eve must NOT demote Bob or unmute Eve
    ctx.http.post(f"/api/v1/chats/{cid}/members", bearer_token=frank.token, json_body={"user_ids": [bob.user_id, eve.user_id]}).assert_status(200)

    roster = ctx.http.get(f"/api/v1/chats/{cid}/members", bearer_token=alice.token).assert_status(200).json().get("members", [])
    by_uid = {int(m["user_id"]): m for m in roster}
    assert by_uid[bob.user_id]["role"] in ("admin", "administrator") and int(by_uid[bob.user_id]["admin_rights"]) == 31
    assert by_uid[eve.user_id]["role"] == "restricted"
    ctx.http.post(f"/api/v1/chats/{cid}/messages", bearer_token=eve.token, json_body={"text": "still muted"}).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{cid}/messages", bearer_token=dave.token, json_body={"text": "still banned"}).assert_status(403)

    # Channel non-admin subscriber & DM peer cannot add members
    ch = ctx.create_chat(alice, chat_type="channel", title="ChAddGuard", member_ids=[frank.user_id])
    ctx.http.post(f"/api/v1/chats/{ch['chat_id']}/members", bearer_token=frank.token, json_body={"user_ids": [bob.user_id]}).assert_status(403)
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/members", bearer_token=alice.token, json_body={"user_ids": [frank.user_id]}).assert_status(403)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P0-04", "P0-4", "P0",
    "Private chat media cannot be exfiltrated via GIFs, Sticker Sets, Stories, Send, Bot Media Previews, or Bot API.",
)
def test_t5_p0_04_private_media_acl_bypass_blocked(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p04a")
    eve = ctx.register_user("t5p04e")
    pgrp = ctx.create_chat(alice, chat_type="group", title="VaultMediaGrp")
    up = ctx.upload_bytes(alice, b"SECRET_PRIVATE_PDF_BYTES_4040", filename="secret.bin", mime_type="application/octet-stream", chat_id=pgrp["chat_id"])
    mid = up["file_id"]

    ctx.http.get(f"/api/v1/media/{mid}", bearer_token=eve.token).assert_status(403)
    ctx.http.post("/api/v1/gifs", bearer_token=eve.token, json_body={"file_id": mid, "title": "StealGif"}).assert_status(403)
    ctx.http.post("/api/v1/stickers/sets", bearer_token=eve.token, json_body={"short_name": ctx.unique_tag("stealpack"), "title": "Steal", "stickers": [{"emoji": "😀", "file_id": mid}]}).assert_status(403)
    ctx.http.post("/api/v1/stories", bearer_token=eve.token, json_body={"media_id": mid, "caption": "StealStory", "privacy": "everyone"}).assert_status(403)

    eve_grp = ctx.create_chat(eve, chat_type="group", title="EveDump")
    ctx.http.post(f"/api/v1/chats/{eve_grp['chat_id']}/messages", bearer_token=eve.token, json_body={"media_id": mid}).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{eve_grp['chat_id']}/messages", bearer_token=eve.token, json_body={"content": {"type": "Photo", "data": {"file_id": mid}}}).assert_status(403)

    bot = ctx.create_bot(eve, "stealbot")
    ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/media-previews", bearer_token=eve.token, json_body={"file_id": mid, "kind": "photo"}).assert_status(403)
    b_grp = ctx.create_chat(eve, chat_type="group", title="BotDump", member_ids=[bot.bot_user_id])
    ctx.http.bot_api(bot.bot_token, "sendDocument", {"chat_id": b_grp["chat_id"], "document": mid}).assert_status(403)

    # Media remains strictly 403 for Eve
    ctx.http.get(f"/api/v1/media/{mid}", bearer_token=eve.token).assert_status(403)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P0-05", "P0-5", "P0",
    "QR pairing with Cloud 2FA never exposes a live Bearer token in pair/poll and blocks pair/verify without password.",
)
def test_t5_p0_05_qr_pair_2fa_bypass_blocked(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p05a")
    ctx.http.post("/api/v1/auth/2fa/set", bearer_token=alice.token, json_body={"new_password": "QR2FA!Password", "hint": "myhint"}).assert_status(200)
    sessions_before = len(ctx.http.get("/api/v1/auth/sessions", bearer_token=alice.token).assert_status(200).json().get("sessions", []))

    # Invalid pair_accept must not create orphaned session
    ctx.http.post("/api/v1/auth/pair/accept", bearer_token=alice.token, json_body={"pair_token": "pair_does_not_exist"}).assert_status(400)
    assert len(ctx.http.get("/api/v1/auth/sessions", bearer_token=alice.token).assert_status(200).json().get("sessions", [])) == sessions_before

    init = ctx.http.post("/api/v1/auth/pair/init", json_body={"device_name": "QR-2FA-Test"}).assert_status(200).json()
    ptok = init["pair_token"]
    ctx.http.post("/api/v1/auth/pair/accept", bearer_token=alice.token, json_body={"pair_token": ptok}).assert_status(200)

    poll = ctx.http.get(f"/api/v1/auth/pair/poll/{ptok}").assert_status(200).json()
    assert poll.get("status") == "confirmed" and poll.get("requires_2fa") is True
    assert not poll.get("token") and not poll.get("session")

    ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": ptok}).assert_status(401)
    ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": ptok, "cloud_password": "wrong"}).assert_status(401)
    ver = ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": ptok, "cloud_password": "QR2FA!Password"}).assert_status(200).json()
    assert isinstance(ver.get("token"), str) and len(ver["token"]) >= 16
    ctx.http.get("/api/v1/users/me", bearer_token=ver["token"]).assert_status(200)
    ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": ptok, "cloud_password": "QR2FA!Password"}).assert_status(410)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P0-06", "P0-6", "P0",
    "Regular authenticated users receive 403 Forbidden on POST /api/admin/create-redeem-code.",
)
def test_t5_p0_06_regular_user_cannot_mint_redeem_codes(ctx: RunContext) -> None:
    eve = ctx.register_user("t5p06e")
    r = ctx.http.post(
        "/api/admin/create-redeem-code",
        bearer_token=eve.token,
        json_body={"plan": "yearly", "code": "FREE_YEAR_BYPASS"},
    ).assert_status(403).json()
    assert r.get("success") is False
    ctx.http.post("/api/admin/use-redeem-code", bearer_token=eve.token, json_body={"code": "FREE_YEAR_BYPASS"}).assert_status(400, 404, 409)
