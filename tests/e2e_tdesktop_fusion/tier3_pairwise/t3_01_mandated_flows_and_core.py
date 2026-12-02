"""Tier 3 Module 1 — Mandated Pairwise Flows (a)-(f) & Core Cross-Feature Interactions (12 tests)."""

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
    p256_keypair_from_seed,
    parse_content_range,
    passcode_backoff_seconds,
    rotate_dimensions,
    sha256_hex,
    sign_e2ee_signed_prekey,
    verify_private_cache_control,
    verify_turn_credentials_payload,
)
from ..harness.preserved_checks import read_source_cleaned


@td_e2e_test(
    "TEST-TD-T3-PAIR-001", 3,
    ["TD-F16", "TD-F19", "TD-F51", "TD-F63", "TD-F65", "TD-F66", "TD-F67", "TD-F68", "TD-F71"],
    "live",
    "Flow (a): Human + External Bot API Bot + OpenBot Agent in Forum Supergroup with topics, privacy mode, inline keyboards, answerCallbackQuery, and slow mode.",
    flow_tag="flow-a",
)
def test_t3_pair_001_flow_a_forum_humans_bots_callbacks_slowmode(ctx: RunContext) -> None:
    owner = ctx.register_user("flwa_o")
    member = ctx.register_user("flwa_m")
    bot_ext = ctx.create_bot(owner, "extbot")
    bot_agent = ctx.create_bot(owner, "openagent")
    ctx.http.put(f"/api/v1/bots/{bot_ext.bot_user_id}/privacy", bearer_token=owner.token, json_body={"can_read_all_group_messages": False}).assert_status(200)
    ctx.http.put(f"/api/v1/bots/{bot_agent.bot_user_id}/privacy", bearer_token=owner.token, json_body={"can_read_all_group_messages": True}).assert_status(200)
    forum = ctx.create_chat(
        owner,
        chat_type="supergroup",
        title="CollabForum",
        is_forum=True,
        member_ids=[member.user_id, bot_ext.bot_user_id, bot_agent.bot_user_id],
    )
    tp = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=owner.token, json_body={"title": "OpsTopic"}).assert_status(200, 201).json()
    tid = int(tp.get("topic_id") or tp.get("id"))
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}", bearer_token=owner.token, json_body={"slowmode_seconds": 15}).assert_status(200)
    plain = ctx.unique_tag("plain_ops")
    ctx.send_message(member, forum["chat_id"], plain, topic_id=tid, skip_server_bot_reply=True)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/messages", bearer_token=member.token, json_body={"text": "slow burst", "topic_id": tid}).assert_status(429)
    cmd = f"/deploy@{bot_ext.username}"
    ctx.send_message(owner, forum["chat_id"], cmd, topic_id=tid, skip_server_bot_reply=True)
    u_ext = ctx.http.bot_api(bot_ext.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    u_ag = ctx.http.bot_api(bot_agent.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    assert plain not in str(u_ext.get("result")) and cmd in str(u_ext.get("result")) and plain in str(u_ag.get("result"))
    sent_kb = ctx.http.bot_api(
        bot_ext.bot_token,
        "sendMessage",
        {
            "chat_id": forum["chat_id"],
            "message_thread_id": tid,
            "text": "Confirm deploy?",
            "reply_markup": {"inline_keyboard": [[{"text": "Ship", "callback_data": "ship:now"}]]},
        },
    ).assert_status(200).json()
    kb_mid = int((sent_kb.get("result") or {}).get("message_id", 0))
    with ctx.ws_connect("/api/v1/ws", token=owner.token) as ws_o:
        ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/callback", bearer_token=owner.token, json_body={"message_id": kb_mid, "callback_data": "ship:now"}).assert_status(200)
        cb_u = ctx.http.bot_api(bot_ext.bot_token, "getUpdates", {"timeout": 2}).assert_status(200).json()
        cb_q = next((u.get("callback_query") for u in (cb_u.get("result") or []) if u.get("callback_query")), None)
        assert cb_q is not None
        ctx.http.bot_api(bot_ext.bot_token, "answerCallbackQuery", {"callback_query_id": cb_q["id"], "text": "Deploying!"}).assert_status(200)
        hit, _ = ws_o.recv_json_until(lambda f: extract_ws_event(f)[0] == "CallbackQueryAnswered", timeout=5.0)
        assert "Deploying!" in str(hit)


@td_e2e_test(
    "TEST-TD-T3-PAIR-002", 3,
    ["TD-F44", "TD-F45", "TD-F55"],
    "live",
    "Flow (b): E2EE Secret Chat messages excluded from Tantivy search while normal messages are indexed and searchable by sender/date/hashtag.",
    flow_tag="flow-b",
)
def test_t3_pair_002_flow_b_e2ee_excluded_vs_normal_indexed_search(ctx: RunContext) -> None:
    alice = ctx.register_user("flwb_a")
    bob = ctx.register_user("flwb_b")
    sig_seed, sig_pub = ed25519_keypair_from_seed(b"flwb-spk")
    spk_pub = os.urandom(32)
    ctx.http.post(
        "/api/v1/e2ee/prekeys",
        bearer_token=alice.token,
        json_body={
            "device_id": "d_flwb",
            "identity_key": base64.b64encode(os.urandom(32)).decode("ascii"),
            "identity_signing_key": base64.b64encode(sig_pub).decode("ascii"),
            "signed_prekey": {"key_id": 1, "public_key": base64.b64encode(spk_pub).decode("ascii"), "signature": base64.b64encode(sign_e2ee_signed_prekey(sig_seed, spk_pub)).decode("ascii"), "created_at_ms": int(time.time() * 1000)},
            "one_time_prekeys": [],
        },
    ).assert_status(200, 201)
    grp = ctx.create_chat(alice, chat_type="group", title="SearchableRoom", member_ids=[bob.user_id])
    sc = ctx.http.post("/api/v1/secret-chats/init", bearer_token=alice.token, json_body={"peer_user_id": bob.user_id, "public_key_b64": base64.b64encode(os.urandom(32)).decode("ascii")}).assert_status(200, 201).json()
    sc_id = int(sc.get("chat_id") or sc.get("secret_chat_id"))
    ctx.http.post("/api/v1/secret-chats/accept", bearer_token=bob.token, json_body={"chat_id": sc_id, "public_key_b64": base64.b64encode(os.urandom(32)).decode("ascii")}).assert_status(200)
    t_start = int(time.time() * 1000) - 3000
    pub_tag = f"#{ctx.unique_tag('pubtag')}"
    e2ee_canary = ctx.unique_tag("e2ee_hidden_canary")
    ctx.send_message(bob, grp["chat_id"], f"Normal indexed note {pub_tag}")
    ctx.send_message(
        alice,
        sc_id,
        content={
            "type": "Encrypted",
            "data": {
                "version": 1,
                "sender_user_id": alice.user_id,
                "sender_device_id": "d_flwb",
                "sender_identity_key": base64.b64encode(os.urandom(32)).decode("ascii"),
                "sender_signing_key": base64.b64encode(sig_pub).decode("ascii"),
                "kind": {"kind": "PairwiseFanout", "payload": {"recipients": [{"recipient_user_id": bob.user_id, "recipient_device_id": "d2", "ephemeral_key": base64.b64encode(os.urandom(32)).decode("ascii"), "used_signed_prekey_id": 1, "used_one_time_prekey_id": None, "header": {"dh_pub": base64.b64encode(os.urandom(32)).decode("ascii"), "prev_chain_len": 0, "msg_num": 0}, "ciphertext": base64.b64encode(e2ee_canary.encode()).decode("ascii")}]}},
            },
        },
    )
    t_end = int(time.time() * 1000) + 3000
    r_pub = ctx.http.get("/api/v1/search", bearer_token=alice.token, query={"q": pub_tag}).assert_status(200).json()
    r_in = ctx.http.get("/api/v1/search/messages", bearer_token=alice.token, query={"chat_id": grp["chat_id"], "sender_id": bob.user_id, "from_date": t_start, "to_date": t_end}).assert_status(200).json()
    r_e2e = ctx.http.get("/api/v1/search", bearer_token=alice.token, query={"q": e2ee_canary}).assert_status(200).json()
    assert pub_tag in str(r_pub) and pub_tag in str(r_in)
    assert int(r_e2e.get("total", len(r_e2e.get("hits", [])))) == 0


@td_e2e_test(
    "TEST-TD-T3-PAIR-003", 3,
    ["TD-F22", "TD-F24", "TD-F25", "TD-F26", "TD-F27", "TD-F28", "TD-F29", "TD-F52"],
    "live",
    "Flow (c): Scheduled message -> delivery -> edit -> reaction -> reply quote -> forward -> pin -> TTL expiry -> Admin Log audit.",
    flow_tag="flow-c",
)
def test_t3_pair_003_flow_c_scheduled_edit_react_quote_fwd_pin_ttl_audit(ctx: RunContext) -> None:
    owner = ctx.register_user("flwc_o")
    peer = ctx.register_user("flwc_p")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="LifecycleAudit", member_ids=[peer.user_id])
    dst = ctx.create_chat(owner, chat_type="group", title="FwdSink")
    sched = ctx.send_message(owner, grp["chat_id"], "scheduled draft v1", scheduled_at_ms=int(time.time() * 1000) + 300_000)
    sent = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/scheduled/{sched['message_id']}/send-now", bearer_token=owner.token).assert_status(200).json()
    mid = int(sent.get("message_id") or sent.get("id") or sched["message_id"])
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/messages/{mid}", bearer_token=owner.token, json_body={"text": "scheduled delivered v2"}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages/{mid}/reactions", bearer_token=peer.token, json_body={"emoji": "🚀", "action": "add"}).assert_status(200)
    rep = ctx.send_message(peer, grp["chat_id"], "quoting v2", reply_to=mid, quote_text="delivered v2")
    fwd = ctx.send_message(owner, dst["chat_id"], "scheduled delivered v2", forward_from_chat_id=grp["chat_id"], forward_from_msg_id=mid)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=owner.token, json_body={"message_id": mid}).assert_status(200)
    burn_tok = ctx.unique_tag("ttl_burn")
    ctx.send_message(owner, grp["chat_id"], burn_tok, ttl_seconds=2)
    purged = False
    ttl_deadline = time.monotonic() + 6.5
    while time.monotonic() < ttl_deadline:
        time.sleep(0.5)
        h_ttl = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
        if all(burn_tok not in str(m.get("text", "")) for m in h_ttl.get("messages", [])):
            purged = True
            break
    assert purged is True, f"Flow (c) TTL message ({burn_tok}) was NOT purged from chat history within 6.5s!"
    log = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/admin-log", bearer_token=owner.token).assert_status(200).json()
    assert rep["message_id"] > 0 and fwd["message_id"] > 0
    assert len(log.get("entries") or log.get("events") or log.get("items") or []) >= 1


@td_e2e_test(
    "TEST-TD-T3-PAIR-004", 3,
    ["TD-F49", "TD-F50", "TD-F51"],
    "live",
    "Flow (d): Invite link with request_needed=true -> join request -> admin approve -> restrict member -> ban -> unban.",
    flow_tag="flow-d",
)
def test_t3_pair_004_flow_d_join_request_approve_restrict_ban_unban(ctx: RunContext) -> None:
    owner = ctx.register_user("flwd_o")
    mod = ctx.register_user("flwd_m")
    applicant = ctx.register_user("flwd_a")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="ModPipeline", member_ids=[mod.user_id])
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{mod.user_id}", bearer_token=owner.token, json_body={"role": "admin", "admin_rights": 0xFFFF}).assert_status(200)
    inv = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/invites", bearer_token=mod.token, json_body={"request_needed": True, "title": "Gated"}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/invites/join", bearer_token=applicant.token, json_body={"code": inv["code"]}).assert_status(200, 202)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/join-requests/{applicant.user_id}/approve", bearer_token=mod.token).assert_status(200)
    ctx.send_message(applicant, grp["chat_id"], "joined successfully")
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{applicant.user_id}", bearer_token=mod.token, json_body={"role": "restricted", "banned_rights": 1}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=applicant.token, json_body={"text": "restricted"}).assert_status(403)
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{applicant.user_id}", bearer_token=mod.token, json_body={"role": "banned"}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{applicant.user_id}", bearer_token=mod.token, json_body={"role": "left", "banned_rights": 0}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=mod.token, json_body={"user_ids": [applicant.user_id]}).assert_status(200)
    ctx.send_message(applicant, grp["chat_id"], "restored after unban")


@td_e2e_test(
    "TEST-TD-T3-PAIR-005", 3,
    ["TD-F31", "TD-F35", "TD-F36", "TD-F38", "TD-F46"],
    "live",
    "Flow (e): Chunked media upload -> album message -> RFC 7233 range stream -> private Cache-Control -> shared media pagination.",
    flow_tag="flow-e",
)
def test_t3_pair_005_flow_e_chunked_album_range_cache_shared_media(ctx: RunContext) -> None:
    user = ctx.register_user("flwe")
    grp = ctx.create_chat(user, chat_type="group", title="MediaFlowRoom")
    vid_blob = b"\x00\x00\x00\x18ftypmp42" + os.urandom(2048)
    init = ctx.http.post("/api/v1/media/upload/init", bearer_token=user.token, json_body={"size_bytes": len(vid_blob), "filename": "clip.mp4", "chunk_size": 1024, "expected_sha256": sha256_hex(vid_blob)}).assert_status(200, 201).json()
    uid = init["upload_id"]
    for idx in range((len(vid_blob) + 1023) // 1024):
        ctx.http.put(f"/api/v1/media/upload/{uid}/part/{idx}", bearer_token=user.token, raw_body=vid_blob[idx * 1024 : (idx + 1) * 1024]).assert_status(200)
    vid = ctx.http.post(f"/api/v1/media/upload/{uid}/complete", bearer_token=user.token, json_body={"filename": "clip.mp4", "mime_type": "video/mp4", "chat_id": grp["chat_id"]}).assert_status(200, 201).json()
    ph = ctx.upload_bytes(user, b"\x89PNG\r\n\x1a\n" + os.urandom(128), filename="al1.png", mime_type="image/png", chat_id=grp["chat_id"])
    gid = int(time.time() * 1000) + 505
    m1 = ctx.send_message(user, grp["chat_id"], "Album video", media_id=vid["file_id"], grouped_id=gid)
    m2 = ctx.send_message(user, grp["chat_id"], "Album photo", media_id=ph["file_id"], grouped_id=gid)
    rng = ctx.http.get(f"/api/v1/media/stream/{vid['file_id']}", bearer_token=user.token, byte_range="bytes=0-511").assert_status(206)
    assert parse_content_range(rng.header("content-range")) == (0, 511, len(vid_blob)) and rng.body == vid_blob[:512]
    verify_private_cache_control(rng.header("cache-control"))
    sm = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query={"type": "media", "limit": 2}).assert_status(200).json()
    assert str(m1["message_id"]) in str(sm) and str(m2["message_id"]) in str(sm)


@td_e2e_test(
    "TEST-TD-T3-PAIR-006", 3,
    ["TD-F17", "TD-F18", "TD-F30", "TD-F57", "TD-F69", "TD-F73"],
    "live",
    "Flow (f): Channel + Linked Discussion Group + Poll + Story + Bot inline @bot query + Apple Content Hub recommendContent regression.",
    flow_tag="flow-f",
)
def test_t3_pair_006_flow_f_channel_disc_poll_story_inline_apple_hub(ctx: RunContext) -> None:
    owner = ctx.register_user("flwf_o")
    sub = ctx.register_user("flwf_s")
    bot = ctx.create_bot(owner, "hubflwf")
    chan = ctx.create_chat(owner, chat_type="channel", title="HubChannel", member_ids=[sub.user_id])
    disc = ctx.create_chat(owner, chat_type="supergroup", title="HubDiscussion", member_ids=[sub.user_id])
    ctx.http.put(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token, json_body={"linked_chat_id": disc["chat_id"]}).assert_status(200)
    ctx.send_message(owner, chan["chat_id"], "Channel release post")
    poll = ctx.http.post(f"/api/v1/chats/{disc['chat_id']}/polls", bearer_token=owner.token, json_body={"question": "Enjoying v2.2?", "options": ["Yes", "Love it"]}).assert_status(200, 201).json()
    pid = (poll.get("poll") or {}).get("poll_id") or (poll.get("poll") or {}).get("id")
    ctx.http.post(f"/api/v1/polls/{pid}/vote", bearer_token=sub.token, json_body={"option_ids": [1]}).assert_status(200)
    st_up = ctx.upload_bytes(owner, b"\x89PNG\r\n\x1a\n" + b"\x77" * 48, filename="flwf.png", mime_type="image/png")
    ctx.http.post("/api/v1/stories", bearer_token=owner.token, json_body={"media_id": st_up["file_id"], "caption": "Launch story", "privacy": "everybody", "ttl_hours": 24}).assert_status(200, 201)
    iq = ctx.http.get("/api/v1/bots/inline-query", bearer_token=sub.token, query={"bot_username": bot.username, "query": "book"}).assert_status(200).json()
    rec = ctx.http.bot_api(bot.bot_token, "recommendContent", {"kind": "book", "limit": 5}).assert_status(200).json()
    assert "query_id" in iq and rec.get("ok") is True


@td_e2e_test(
    "TEST-TD-T3-PAIR-007", 3,
    ["TD-F01", "TD-F02", "TD-F03", "TD-F04", "TD-F07", "TD-F20"],
    "live",
    "Multi-Device Auth, Cloud 2FA, WebAuthn Passkey, QR Pairing, Active Sessions & Live WS/PTS Sync with remote session revoke.",
)
def test_t3_pair_007_multidevice_auth_2fa_passkey_qr_sessions_pts(ctx: RunContext) -> None:
    dev_a = ctx.register_user("p07a", device_name="DevA")
    ctx.http.post("/api/v1/auth/2fa/set", bearer_token=dev_a.token, json_body={"new_password": "Pair2FA!07"}).assert_status(200)
    priv, pub = p256_keypair_from_seed(b"pair07-pk")
    cred_id = ctx.unique_tag("p07pk")
    ctx.http.post("/api/v1/auth/passkey/register", bearer_token=dev_a.token, json_body={"credential_id": cred_id, "public_key": base64.b64encode(encode_cose_p256_key(pub)).decode("ascii")}).assert_status(200, 201)
    ch = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": dev_a.user_id}).assert_status(200).json()
    assn = build_webauthn_assertion(challenge=str(ch["challenge"]), origin=ctx.require_server_url(), rp_id=str(ch["rp_id"]), sign_count=1, priv_key=priv)
    ctx.http.post("/api/v1/auth/passkey/verify", json_body={"challenge": ch["challenge"], "credential_id": cred_id, "user_id": dev_a.user_id, "client_data_json": b64url_encode(assn["client_data_json"]), "authenticator_data": b64url_encode(assn["authenticator_data"]), "signature": b64url_encode(assn["signature"])}).assert_status(200)
    qr = ctx.http.post("/api/v1/auth/pair/init", json_body={"device_name": "DevB"}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/auth/pair/accept", bearer_token=dev_a.token, json_body={"pair_token": qr["pair_token"]}).assert_status(200)
    dev_b = ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": qr["pair_token"], "cloud_password": "Pair2FA!07"}).assert_status(200).json()
    b_tok = dev_b.get("token") or (dev_b.get("session") or {}).get("token")
    b_sid = dev_b.get("session_id") or (dev_b.get("session") or {}).get("session_id")
    grp = ctx.create_chat(dev_a, chat_type="group", title="SyncPair07")
    with ctx.ws_connect("/api/v1/ws", token=b_tok) as ws_b:
        m = ctx.send_message(dev_a, grp["chat_id"], "live sync check")
        hit, _ = ws_b.recv_json_until(lambda f: "live sync check" in str(f), timeout=5.0)
        assert int(m["pts"]) >= 1 and hit is not None
        ctx.http.delete(f"/api/v1/auth/sessions/{b_sid}", bearer_token=dev_a.token).assert_status(200)
        assert ws_b.expect_closed(timeout=4.0)
    ctx.http.get("/api/v1/auth/me", bearer_token=b_tok).assert_status(401)


@td_e2e_test(
    "TEST-TD-T3-PAIR-008", 3,
    ["TD-F53", "TD-F54", "TD-F71", "TD-F72"],
    "live",
    "Self-Hosted WebRTC 1:1 & Group SFU Calls + RFC 5389 HMAC-SHA1 TURN + AI Talk Mode.",
)
def test_t3_pair_008_webrtc_1to1_sfu_turn_and_ai_talk(ctx: RunContext) -> None:
    alice = ctx.register_user("p08a")
    bob = ctx.register_user("p08b")
    bot = ctx.create_bot(alice, "talkp08")
    creds = ctx.http.get("/api/v1/webrtc/turn_credentials", bearer_token=alice.token).assert_status(200).json()
    verify_turn_credentials_payload(creds, user_id=alice.user_id, turn_secret=ctx.turn_secret)
    inv = ctx.http.post("/api/v1/calls/invite", bearer_token=alice.token, json_body={"callee_id": bob.user_id, "is_video": True}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/calls/signal", bearer_token=bob.token, json_body={"call_id": inv["call_id"], "signal_type": "accept"}).assert_status(200)
    ctx.http.post("/api/v1/calls/signal", bearer_token=alice.token, json_body={"call_id": inv["call_id"], "signal_type": "hangup"}).assert_status(200)
    grp = ctx.create_chat(alice, chat_type="supergroup", title="SfuPair08", member_ids=[bob.user_id])
    ctx.http.post("/api/v1/calls/group/create", bearer_token=alice.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200, 201)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=bob.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/leave", bearer_token=bob.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    talk = ctx.http.post("/api/v1/calls/invite", bearer_token=alice.token, json_body={"callee_id": bot.bot_user_id}).assert_status(200, 201).json()
    assert talk.get("mode") == "ai_talk" or bool(talk.get("talk_session_id"))


@td_e2e_test(
    "TEST-TD-T3-PAIR-009", 3,
    ["TD-F28", "TD-F56", "TD-F57"],
    "live",
    "14-Category Server-Enforced Privacy + Stories Audience Isolation + Self-Destruct TTL working together.",
)
def test_t3_pair_009_privacy_stories_and_ttl(ctx: RunContext) -> None:
    alice = ctx.register_user("p09a")
    friend = ctx.register_user("p09f")
    stranger = ctx.register_user("p09s")
    ctx.http.post("/api/v1/contacts/add", bearer_token=alice.token, json_body={"user_id": friend.user_id}).assert_status(200, 201)
    phone = f"+1555{int.from_bytes(os.urandom(4), 'big') % 10_000_000:07d}"
    ctx.http.put("/api/v1/auth/profile", bearer_token=alice.token, json_body={"phone": phone}).assert_status(200)
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=alice.token).assert_status(200).json()
    cur["phone_privacy"] = "Contacts"
    ctx.http.put("/api/v1/users/me/settings", bearer_token=alice.token, json_body=cur).assert_status(200)
    up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + b"\x09" * 48, filename="p09.png", mime_type="image/png")
    cap = ctx.unique_tag("p09_contacts_story")
    ctx.http.post("/api/v1/stories", bearer_token=alice.token, json_body={"media_id": up["file_id"], "caption": cap, "privacy": "contacts", "ttl_hours": 24}).assert_status(200, 201)
    assert cap in str(ctx.http.get("/api/v1/stories", bearer_token=friend.token).assert_status(200).json())
    assert cap not in str(ctx.http.get("/api/v1/stories", bearer_token=stranger.token).assert_status(200).json())
    assert not ctx.http.get(f"/api/v1/users/{alice.user_id}", bearer_token=stranger.token).assert_status(200).json().get("phone")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=friend.user_id)
    m = ctx.send_message(alice, dm["chat_id"], "burn soon", ttl_seconds=2)
    assert int(m.get("ttl_seconds") or 0) == 2


@td_e2e_test(
    "TEST-TD-T3-PAIR-010", 3,
    ["TD-F05", "TD-F35", "TD-F43"],
    "static",
    "Passcode Auto-Lock + Media Editor Pending Stash (EC-08) + Photo Spoiler/Invert Caption contracts.",
)
def test_t3_pair_010_passcode_editor_stash_and_spoiler_static(ctx: RunContext) -> None:
    modals = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_modals.rs")
    arm_marker = "ModalActionOutcome::SendEditedMedia"
    arm_idx = modals.find(arm_marker)
    assert arm_idx != -1, "Missing SendEditedMedia match arm in shell_modals.rs"
    arrow_idx = modals.find("=>", arm_idx + len(arm_marker))
    next_arm = modals.find("ModalActionOutcome::", arrow_idx + 2)
    arm_body = modals[arrow_idx + 2 : next_arm if next_arm != -1 else arrow_idx + 8000]
    assert ("upload_media_with_token" in arm_body or "upload_file_resumable" in arm_body) and "send_message" in arm_body
    assert "media_spoiler" in arm_body, "SendEditedMedia arm missing media_spoiler propagation"
    cap_box = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/boxes/edit_caption_box.rs")
    med_bg = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/boxes/modal_render_media_bg.rs")
    assert "invert_caption" in cap_box and "media_spoiler" in med_bg
    shell_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/shell.rs")
    lock_idx = shell_src.find("pub fn lock_app_now(")
    unlock_idx = shell_src.find("pub fn try_unlock_with_passcode(", max(lock_idx, 0))
    assert lock_idx != -1 and unlock_idx != -1, "Missing passcode lock/unlock methods in views/shell.rs"
    lock_body = shell_src[lock_idx:unlock_idx].lower()
    assert any(tok in lock_body for tok in ("stash", "stashed_pending_media", "stashed_attachments", "pending_media_stash")), (
        "TD-F05/EC-08 desktop gap: lock_app_now does not stash pending media editor/attachment state before lock overlay"
    )
    w, h = rotate_dimensions(1600, 900, 90)
    assert (w, h) == (900, 1600) and passcode_backoff_seconds(4) == 10


@td_e2e_test(
    "TEST-TD-T3-PAIR-011", 3,
    ["TD-F06", "TD-F09", "TD-F10", "TD-F11", "TD-F12", "TD-F13"],
    "live",
    "Multi-Account Isolation + Dialog Ordering + Custom Folders + Archive + Pin/Mute/Mark-Unread + Per-Topic Cloud Drafts.",
)
def test_t3_pair_011_multi_account_dialogs_folders_archive_drafts(ctx: RunContext) -> None:
    acc1 = ctx.register_user("p11a")
    acc2 = ctx.register_user("p11b")
    forum = ctx.create_chat(acc1, chat_type="supergroup", title="Acc1Forum", is_forum=True)
    ctx.http.post("/api/v1/folders", bearer_token=acc1.token, json_body={"title": "Acc1Work", "include_chat_ids": [forum["chat_id"]]}).assert_status(200, 201)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/pin", bearer_token=acc1.token, json_body={"pinned": True}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/mute", bearer_token=acc1.token, json_body={"muted": True}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/archive", bearer_token=acc1.token, json_body={"archived": True}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/mark-unread", bearer_token=acc1.token, json_body={"unread": True}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}/draft", bearer_token=acc1.token, json_body={"text": "acc1 draft", "topic_id": 1}).assert_status(200)
    c1 = ctx.http.get("/api/v1/chats", bearer_token=acc1.token).assert_status(200).json()
    c2 = ctx.http.get("/api/v1/chats", bearer_token=acc2.token).assert_status(200).json()
    assert str(forum["chat_id"]) in str(c1) and str(forum["chat_id"]) not in str(c2)


@td_e2e_test(
    "TEST-TD-T3-PAIR-012", 3,
    ["TD-F08", "TD-F49", "TD-F72"],
    "live",
    "Server Discovery /api/v1/status + Self-Hosted Invite Link Generation (zero t.me) + Peer Join.",
)
def test_t3_pair_012_discovery_and_self_hosted_invite_join(ctx: RunContext) -> None:
    owner = ctx.register_user("p12o")
    joiner = ctx.register_user("p12j")
    st = ctx.http.get("/api/v1/status").assert_status(200).json()
    pub_base = str(st.get("public_base_url", "")).rstrip("/")
    assert pub_base.startswith(("http://", "https://")) and "t.me" not in pub_base.lower()
    grp = ctx.create_chat(owner, chat_type="supergroup", title="SelfHostInvite")
    inv = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/invites", bearer_token=owner.token, json_body={"title": "CleanJoin"}).assert_status(200, 201).json()
    assert str(inv.get("link", "")).startswith(pub_base) and "t.me/" not in str(inv.get("link", "")).lower()
    joined = ctx.http.post("/api/v1/invites/join", bearer_token=joiner.token, json_body={"link": inv["link"]}).assert_status(200).json()
    assert int(joined.get("chat_id") or joined.get("id") or 0) == grp["chat_id"]
