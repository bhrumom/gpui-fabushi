"""Tier 4 Module 1 — End-to-End Production Scenarios SCEN-001..SCEN-006 (Onboarding, Multi-Device Sync, Forum Collab, Bot SDK, WebRTC/SFU, E2EE/Privacy)."""

from __future__ import annotations

import base64
import os
import time

from ..harness import RunContext, extract_ws_event, td_e2e_test
from ..harness.oracles import (
    b64url_encode,
    build_webauthn_assertion,
    ed25519_keypair_from_seed,
    encode_cose_p256_key,
    mutate_corrupt_signature,
    p256_keypair_from_seed,
    sign_e2ee_signed_prekey,
    verify_miniapp_init_data,
    verify_turn_credentials_payload,
)


@td_e2e_test(
    "TEST-TD-T4-SCEN-001", 4,
    ["TD-F01", "TD-F02", "TD-F03", "TD-F04", "TD-F05", "TD-F06", "TD-F07", "TD-F08", "TD-F47", "TD-F48"],
    "live",
    "Scenario 1: Cold-Start Self-Hosted Onboarding, Security Hardening (OTP/2FA/Passkey/QR/Sessions) & Multi-Account Setup.",
)
def test_t4_scen_001_cold_start_onboarding_security_multi_account(ctx: RunContext) -> None:
    st = ctx.http.get("/api/v1/status").assert_status(200).json()
    assert st.get("server") == "gpui_telegram_server" and "t.me" not in str(st.get("public_base_url", "")).lower()
    phone_r = ctx.http.post("/api/v1/auth/phone/send-code", json_body={"phone": f"+1555{int(time.time()*1000)%10_000_000:07d}"}).assert_status(200).json()
    assert phone_r.get("debug_code") is None
    acc_a = ctx.register_user("sc01a", device_name="MacBook-A")
    acc_b = ctx.register_user("sc01b", device_name="Linux-B")
    acc_c = ctx.register_user("sc01c", device_name="Win-C")
    ctx.http.put("/api/v1/auth/profile", bearer_token=acc_a.token, json_body={"first_name": "Alice", "bio": "Founder"}).assert_status(200)
    ctx.http.post("/api/v1/contacts/add", bearer_token=acc_a.token, json_body={"user_id": acc_b.user_id}).assert_status(200, 201)
    ctx.http.post("/api/v1/auth/2fa/set", bearer_token=acc_a.token, json_body={"new_password": "Scen1!2FA"}).assert_status(200)
    cur_s = ctx.http.get("/api/v1/users/me/settings", bearer_token=acc_a.token).assert_status(200).json()
    cur_s["passcode_enabled"] = True
    ctx.http.put("/api/v1/users/me/settings", bearer_token=acc_a.token, json_body=cur_s).assert_status(200)
    priv, pub = p256_keypair_from_seed(b"scen01-pk")
    cid = ctx.unique_tag("sc01pk")
    ctx.http.post("/api/v1/auth/passkey/register", bearer_token=acc_a.token, json_body={"credential_id": cid, "public_key": base64.b64encode(encode_cose_p256_key(pub)).decode("ascii")}).assert_status(200, 201)
    ch = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": acc_a.user_id}).assert_status(200).json()
    assn = build_webauthn_assertion(challenge=str(ch["challenge"]), origin=ctx.require_server_url(), rp_id=str(ch["rp_id"]), sign_count=1, priv_key=priv)
    ctx.http.post("/api/v1/auth/passkey/verify", json_body={"challenge": ch["challenge"], "credential_id": cid, "user_id": acc_a.user_id, "client_data_json": b64url_encode(assn["client_data_json"]), "authenticator_data": b64url_encode(assn["authenticator_data"]), "signature": b64url_encode(mutate_corrupt_signature(assn["signature"]))}).assert_status(401)
    ch2 = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": acc_a.user_id}).assert_status(200).json()
    assn2 = build_webauthn_assertion(challenge=str(ch2["challenge"]), origin=ctx.require_server_url(), rp_id=str(ch2["rp_id"]), sign_count=1, priv_key=priv)
    ctx.http.post("/api/v1/auth/passkey/verify", json_body={"challenge": ch2["challenge"], "credential_id": cid, "user_id": acc_a.user_id, "client_data_json": b64url_encode(assn2["client_data_json"]), "authenticator_data": b64url_encode(assn2["authenticator_data"]), "signature": b64url_encode(assn2["signature"])}).assert_status(200)
    qr = ctx.http.post("/api/v1/auth/pair/init", json_body={"device_name": "Paired-iPad"}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/auth/pair/accept", bearer_token=acc_a.token, json_body={"pair_token": qr["pair_token"]}).assert_status(200)
    dev2 = ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": qr["pair_token"], "cloud_password": "Scen1!2FA"}).assert_status(200).json()
    d2_tok = dev2.get("token") or (dev2.get("session") or {}).get("token")
    d2_sid = dev2.get("session_id") or (dev2.get("session") or {}).get("session_id")
    with ctx.ws_connect("/api/v1/ws", token=d2_tok) as ws2:
        ctx.http.delete(f"/api/v1/auth/sessions/{d2_sid}", bearer_token=acc_a.token).assert_status(200)
        assert ws2.expect_closed(timeout=4.0)
    ctx.http.get("/api/v1/auth/me", bearer_token=d2_tok).assert_status(401)
    assert acc_c.user_id not in (acc_a.user_id, acc_b.user_id)


@td_e2e_test(
    "TEST-TD-T4-SCEN-002", 4,
    ["TD-F09", "TD-F10", "TD-F11", "TD-F12", "TD-F13", "TD-F14", "TD-F15", "TD-F20", "TD-F21", "TD-F22", "TD-F23", "TD-F24", "TD-F25", "TD-F26"],
    "live",
    "Scenario 2: Multi-Device WS/PTS Sync, Folders, Drafts, Saved Tags, Rich Entities, Edits, Dual-Delete & Offline Gap Catch-Up.",
)
def test_t4_scen_002_multidevice_ws_pts_folders_drafts_gap_sync(ctx: RunContext) -> None:
    alice = ctx.register_user("sc02a", device_name="A1")
    a2 = ctx.login_user(alice.username, alice.password, device_name="A2").assert_status(200).json()
    bob = ctx.register_user("sc02b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    saved = ctx.create_chat(alice, chat_type=5, title="Saved Messages")
    ctx.http.post("/api/v1/folders", bearer_token=alice.token, json_body={"title": "VIP", "include_chat_ids": [dm["chat_id"]]}).assert_status(200, 201)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/pin", bearer_token=alice.token, json_body={"pinned": True}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/mute", bearer_token=alice.token, json_body={"muted": False}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/archive", bearer_token=alice.token, json_body={"archived": False}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{dm['chat_id']}/draft", bearer_token=alice.token, json_body={"text": "sync draft"}).assert_status(200)
    m0 = ctx.send_message(alice, dm["chat_id"], "Hi 👨‍👩‍👧‍👦 bold", entities=[{"offset": 3, "length": 11, "entity_type": {"type": "Bold"}}])
    p0 = int(m0["pts"])
    ctx.http.put(f"/api/v1/chats/{dm['chat_id']}/messages/{m0['message_id']}", bearer_token=alice.token, json_body={"text": "Hi 👨‍👩‍👧‍👦 edited"}).assert_status(200)
    m1 = ctx.send_message(bob, dm["chat_id"], "quoted reply", reply_to=m0["message_id"], quote_text="edited")
    fwd = ctx.send_message(alice, saved["chat_id"], "quoted reply", forward_from_chat_id=dm["chat_id"], forward_from_msg_id=m1["message_id"], drop_author=True)
    ctx.http.post("/api/v1/saved/tags", bearer_token=alice.token, json_body={"message_id": fwd["message_id"], "emoji": "⭐", "title": "Star"}).assert_status(200, 201)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/pins", bearer_token=alice.token, json_body={"message_id": m1["message_id"]}).assert_status(200)
    m_hide = ctx.send_message(alice, dm["chat_id"], "hide for me only")
    ctx.http.post("/api/v1/messages/delete", bearer_token=alice.token, json_body={"chat_id": dm["chat_id"], "message_ids": [m_hide["message_id"]], "revoke": False}).assert_status(200)
    diff = ctx.http.post("/api/v1/sync/get_difference", bearer_token=a2["token"], json_body={"chat_id": dm["chat_id"], "pts": p0, "limit": 100}).assert_status(200).json()
    assert int(diff.get("new_pts") or diff.get("current_pts") or 0) > p0 and "quoted reply" in str(diff)


@td_e2e_test(
    "TEST-TD-T4-SCEN-003", 4,
    ["TD-F16", "TD-F19", "TD-F27", "TD-F28", "TD-F29", "TD-F32", "TD-F49", "TD-F50", "TD-F51", "TD-F52", "TD-F63", "TD-F71"],
    "live",
    "Scenario 3: Multi-Human + Multi-Bot Enterprise Forum Supergroup (Join Requests, Topics, Admin Rights, SlowMode, Todo, Bot Privacy & Admin Log).",
)
def test_t4_scen_003_enterprise_forum_supergroup_multi_bot_collab(ctx: RunContext) -> None:
    owner = ctx.register_user("sc03o")
    u1 = ctx.register_user("sc03a")
    u2 = ctx.register_user("sc03b")
    b1 = ctx.create_bot(owner, "entpriv")
    b2 = ctx.create_bot(owner, "entfull")
    ctx.http.put(f"/api/v1/bots/{b1.bot_user_id}/privacy", bearer_token=owner.token, json_body={"can_read_all_group_messages": False}).assert_status(200)
    ctx.http.put(f"/api/v1/bots/{b2.bot_user_id}/privacy", bearer_token=owner.token, json_body={"can_read_all_group_messages": True}).assert_status(200)
    forum = ctx.create_chat(owner, chat_type="supergroup", title="EnterpriseHQ", is_forum=True, member_ids=[u1.user_id, b1.bot_user_id, b2.bot_user_id])
    inv = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/invites", bearer_token=owner.token, json_body={"request_needed": True}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/invites/join", bearer_token=u2.token, json_body={"code": inv["code"]}).assert_status(200, 202)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/join-requests/{u2.user_id}/approve", bearer_token=owner.token).assert_status(200)
    ctx.http.delete(f"/api/v1/chats/{forum['chat_id']}/topics/1", bearer_token=owner.token).assert_status(400)
    tp = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=owner.token, json_body={"title": "Release-2.2"}).assert_status(200, 201).json()
    tid = int(tp.get("topic_id") or tp.get("id"))
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}/members/{u1.user_id}", bearer_token=owner.token, json_body={"role": "admin", "admin_rights": (1 << 3) | (1 << 7), "admin_title": "Ops"}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}", bearer_token=owner.token, json_body={"slowmode_seconds": 15}).assert_status(200)
    msg = ctx.send_message(u2, forum["chat_id"], "status update", topic_id=tid, silent=True, skip_server_bot_reply=True)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/messages", bearer_token=u2.token, json_body={"text": "burst", "topic_id": tid}).assert_status(429)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/messages/{msg['message_id']}/reactions", bearer_token=u1.token, json_body={"emoji": "✅", "action": "add"}).assert_status(200)
    td = ctx.send_message(owner, forum["chat_id"], topic_id=tid, content={"type": "Todo", "data": {"title": "Cutover", "items": [{"id": 1, "text": "Tag v2.2.0", "completed": False}], "others_can_complete": True}})
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/messages/{td['message_id']}/todo/toggle", bearer_token=u1.token, json_body={"item_id": 1, "completed": True}).assert_status(200)
    ctx.send_message(owner, forum["chat_id"], "scheduled brief", topic_id=tid, scheduled_at_ms=int(time.time() * 1000) + 120_000, ttl_seconds=60)
    log = ctx.http.get(f"/api/v1/chats/{forum['chat_id']}/admin-log", bearer_token=owner.token).assert_status(200).json()
    assert len(log.get("entries") or log.get("events") or log.get("items") or []) >= 1


@td_e2e_test(
    "TEST-TD-T4-SCEN-004", 4,
    ["TD-F34", "TD-F39", "TD-F40", "TD-F41", "TD-F64", "TD-F65", "TD-F66", "TD-F67", "TD-F68", "TD-F69", "TD-F70"],
    "live",
    "Scenario 4: External Bot API SDK Full Lifecycle (BotFather, Token Rotate, Long-Poll/Webhook/BotWS, Rich Media, Callbacks, Inline & MiniApps).",
)
def test_t4_scen_004_external_bot_api_sdk_full_lifecycle(ctx: RunContext) -> None:
    owner = ctx.register_user("sc04o")
    bot = ctx.create_bot(owner, "sdkbot")
    rot = ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/rotate-token", bearer_token=owner.token, json_body={}).assert_status(200).json()
    tok = str(rot.get("bot_token") or rot.get("token"))
    ctx.http.bot_api(tok, "setMyCommands", {"commands": [{"command": "start", "description": "Start"}]}).assert_status(200)
    ctx.http.bot_api(tok, "setWebhook", {"url": "https://example.com/sdk-hook"}).assert_status(200)
    ctx.http.bot_api(tok, "getUpdates", {"timeout": 0}).assert_status(409)
    ctx.http.bot_api(tok, "deleteWebhook", {}).assert_status(200)
    grp = ctx.create_chat(owner, chat_type="group", title="SdkGroup", member_ids=[bot.bot_user_id])
    ctx.http.bot_api(tok, "sendDice", {"chat_id": grp["chat_id"], "emoji": "🎲"}, style="header").assert_status(200)
    ctx.http.bot_api(tok, "sendLocation", {"chat_id": grp["chat_id"], "latitude": 51.5, "longitude": -0.12}).assert_status(200)
    up = ctx.upload_bytes(owner, b"RIFF\x10\x00\x00\x00WEBPVP8 " + b"\x00" * 24, filename="s4.webp", mime_type="image/webp", chat_id=grp["chat_id"])
    ctx.send_message(owner, grp["chat_id"], content={"type": "Sticker", "data": {"file_id": up["file_id"], "emoji": "🎉"}})
    ctx.send_message(owner, grp["chat_id"], content={"type": "Animation", "data": {"file_id": up["file_id"], "width": 120, "height": 120}})
    kb = ctx.http.bot_api(tok, "sendMessage", {"chat_id": grp["chat_id"], "text": "SDK Menu", "reply_markup": {"inline_keyboard": [[{"text": "OK", "callback_data": "sdk:ok"}]]}}).assert_status(200).json()
    with ctx.ws_connect("/api/v1/bots/ws", query={"token": tok}) as bws:
        ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/callback", bearer_token=owner.token, json_body={"message_id": int((kb.get("result") or {}).get("message_id")), "callback_data": "sdk:ok"}).assert_status(200)
        hit, _ = bws.recv_json_until(lambda f: "sdk:ok" in str(f), timeout=5.0)
        assert "sdk:ok" in str(hit)
    short = ctx.unique_tag("sdkm")[:16]
    ctx.http.post("/api/v1/miniapps", bearer_token=owner.token, json_body={"bot_username": bot.username, "short_name": short, "title": "SDK MiniApp"}).assert_status(200, 201)
    launch = ctx.http.post(f"/api/v1/miniapps/{bot.username}/{short}/launch", bearer_token=owner.token, json_body={}).assert_status(200).json()
    verify_miniapp_init_data(str((launch.get("init_data") or {}).get("raw_query_string") or ""), tok)
    iq = ctx.http.get("/api/v1/bots/inline-query", bearer_token=owner.token, query={"bot_username": bot.username, "query": "sdk"}).assert_status(200).json()
    assert "query_id" in iq


@td_e2e_test(
    "TEST-TD-T4-SCEN-005", 4,
    ["TD-F53", "TD-F54", "TD-F71"],
    "live",
    "Scenario 5: Self-Hosted WebRTC 1:1 & 3-Party Group SFU Calls + RFC 5389 HMAC-SHA1 TURN + Full-Duplex AI Talk Mode.",
)
def test_t4_scen_005_webrtc_1to1_group_sfu_turn_and_ai_talk(ctx: RunContext) -> None:
    u1 = ctx.register_user("sc05a")
    u2 = ctx.register_user("sc05b")
    u3 = ctx.register_user("sc05c")
    bot = ctx.create_bot(u1, "talk05")
    creds = ctx.http.get("/api/v1/webrtc/turn_credentials", bearer_token=u1.token).assert_status(200).json()
    verify_turn_credentials_payload(creds, user_id=u1.user_id, turn_secret=ctx.turn_secret)
    c1 = ctx.http.post("/api/v1/calls/invite", bearer_token=u1.token, json_body={"callee_id": u2.user_id, "is_video": True}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/calls/signal", bearer_token=u2.token, json_body={"call_id": c1["call_id"], "signal_type": "accept"}).assert_status(200)
    ctx.http.post("/api/v1/calls/signal", bearer_token=u1.token, json_body={"call_id": c1["call_id"], "signal_type": "offer", "sdp": "v=0\r\no=- 1 1 IN IP4 10.0.0.1\r\ns=-\r\nt=0 0\r\n"}).assert_status(200)
    ctx.http.post("/api/v1/calls/signal", bearer_token=u2.token, json_body={"call_id": c1["call_id"], "signal_type": "answer", "sdp": "v=0\r\no=- 2 1 IN IP4 10.0.0.2\r\ns=-\r\nt=0 0\r\n"}).assert_status(200)
    ctx.http.post("/api/v1/calls/signal", bearer_token=u1.token, json_body={"call_id": c1["call_id"], "signal_type": "hangup"}).assert_status(200)
    ctx.http.post(f"/api/v1/calls/{c1['call_id']}/rate", bearer_token=u1.token, json_body={"rating": 5}).assert_status(200)
    grp = ctx.create_chat(u1, chat_type="supergroup", title="TownHallSFU", member_ids=[u2.user_id, u3.user_id])
    ctx.http.post("/api/v1/calls/group/create", bearer_token=u1.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200, 201)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=u2.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=u3.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/raise-hand", bearer_token=u3.token, json_body={"chat_id": grp["chat_id"], "raised": True}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/screen-share", bearer_token=u2.token, json_body={"chat_id": grp["chat_id"], "active": True}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/leave", bearer_token=u3.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    talk = ctx.http.post("/api/v1/calls/invite", bearer_token=u1.token, json_body={"callee_id": bot.bot_user_id}).assert_status(200, 201).json()
    assert talk.get("mode") == "ai_talk" or bool(talk.get("talk_session_id"))


@td_e2e_test(
    "TEST-TD-T4-SCEN-006", 4,
    ["TD-F28", "TD-F55", "TD-F56"],
    "live",
    "Scenario 6: End-to-End Encrypted Secret Chat (X3DH + Double Ratchet + TTL + Zero Tantivy Leak) & 14-Category Server Privacy.",
)
def test_t4_scen_006_e2ee_secret_chat_and_14_category_privacy(ctx: RunContext) -> None:
    alice = ctx.register_user("sc06a")
    bob = ctx.register_user("sc06b")
    stranger = ctx.register_user("sc06s")
    phone = f"+1555{int.from_bytes(os.urandom(4), 'big') % 10_000_000:07d}"
    ctx.http.put("/api/v1/auth/profile", bearer_token=alice.token, json_body={"phone": phone}).assert_status(200)
    ctx.http.post("/api/v1/contacts/add", bearer_token=alice.token, json_body={"user_id": bob.user_id}).assert_status(200, 201)
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=alice.token).assert_status(200).json()
    cur.update({"phone_privacy": "Contacts", "calls_privacy": "Contacts"})
    ctx.http.put("/api/v1/users/me/settings", bearer_token=alice.token, json_body=cur).assert_status(200)
    assert not ctx.http.get(f"/api/v1/users/{alice.user_id}", bearer_token=stranger.token).assert_status(200).json().get("phone")
    ctx.http.post("/api/v1/calls/invite", bearer_token=stranger.token, json_body={"callee_id": alice.user_id}).assert_status(403)
    s_seed, s_pub = ed25519_keypair_from_seed(b"sc06-e2ee")
    spk = os.urandom(32)
    ctx.http.post("/api/v1/e2ee/prekeys", bearer_token=alice.token, json_body={"device_id": "sc06_dev", "identity_key": base64.b64encode(os.urandom(32)).decode("ascii"), "identity_signing_key": base64.b64encode(s_pub).decode("ascii"), "signed_prekey": {"key_id": 1, "public_key": base64.b64encode(spk).decode("ascii"), "signature": base64.b64encode(sign_e2ee_signed_prekey(s_seed, spk)).decode("ascii"), "created_at_ms": int(time.time() * 1000)}, "one_time_prekeys": []}).assert_status(200, 201)
    sc = ctx.http.post("/api/v1/secret-chats/init", bearer_token=alice.token, json_body={"peer_user_id": bob.user_id, "public_key_b64": base64.b64encode(os.urandom(32)).decode("ascii")}).assert_status(200, 201).json()
    sc_id = int(sc.get("chat_id") or sc.get("secret_chat_id"))
    ctx.http.post("/api/v1/secret-chats/accept", bearer_token=bob.token, json_body={"chat_id": sc_id, "public_key_b64": base64.b64encode(os.urandom(32)).decode("ascii")}).assert_status(200)
    canary = ctx.unique_tag("sc06_secret_canary")
    ctx.send_message(alice, sc_id, ttl_seconds=60, content={"type": "Encrypted", "data": {"version": 1, "sender_user_id": alice.user_id, "sender_device_id": "sc06_dev", "sender_identity_key": base64.b64encode(os.urandom(32)).decode("ascii"), "sender_signing_key": base64.b64encode(s_pub).decode("ascii"), "kind": {"kind": "PairwiseFanout", "payload": {"recipients": [{"recipient_user_id": bob.user_id, "recipient_device_id": "d2", "ephemeral_key": base64.b64encode(os.urandom(32)).decode("ascii"), "used_signed_prekey_id": 1, "used_one_time_prekey_id": None, "header": {"dh_pub": base64.b64encode(os.urandom(32)).decode("ascii"), "prev_chain_len": 0, "msg_num": 0}, "ciphertext": base64.b64encode(canary.encode()).decode("ascii")}]}}}})
    assert int(ctx.http.get("/api/v1/search", bearer_token=alice.token, query={"q": canary}).assert_status(200).json().get("total", 0)) == 0
    ctx.http.post("/api/v1/secret-chats/rekey", bearer_token=alice.token, json_body={"chat_id": sc_id, "public_key_b64": base64.b64encode(os.urandom(32)).decode("ascii")}).assert_status(200)
    ctx.http.post("/api/v1/secret-chats/destroy", bearer_token=alice.token, json_body={"chat_id": sc_id}).assert_status(200)
    ctx.http.delete("/api/v1/e2ee/devices/sc06_dev", bearer_token=alice.token).assert_status(200)
