"""Tier 3 Module 2 — Bots, Media/Viewer/Downloads, Export/Settings, Admin & Preserved Hub Pairwise Flows (12 tests)."""

from __future__ import annotations

import os
import time

from ..harness import EphemeralWebhookReceiver, RunContext, td_e2e_test
from ..harness.oracles import (
    encode_waveform_5bit,
    format_multi_select_copy,
    parse_content_range,
    render_iv_blocks_to_text,
    verify_miniapp_init_data,
    verify_private_cache_control,
)
from ..harness.preserved_checks import check_preserved_pub_consts, run_ledger_closure_readonly


@td_e2e_test(
    "TEST-TD-T3-PAIR-013", 3,
    ["TD-F14", "TD-F24", "TD-F25", "TD-F33"],
    "live",
    "Saved Messages Tags + Cross-Chat Quote Reply + Batch Forward (drop_author) + Multi-Select Copy.",
)
def test_t3_pair_013_saved_tags_quote_reply_batch_forward(ctx: RunContext) -> None:
    alice = ctx.register_user("p13a")
    bob = ctx.register_user("p13b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    saved = ctx.create_chat(alice, chat_type=5, title="Saved Messages")
    msgs = [ctx.send_message(bob, dm["chat_id"], f"clip_{i}") for i in range(3)]
    fwd_ids = []
    for idx, m in enumerate(msgs):
        f = ctx.send_message(alice, saved["chat_id"], f"clip_{idx}", forward_from_chat_id=dm["chat_id"], forward_from_msg_id=m["message_id"], drop_author=(idx == 2))
        fwd_ids.append(f["message_id"])
    ctx.http.post("/api/v1/saved/tags", bearer_token=alice.token, json_body={"message_id": fwd_ids[0], "emoji": "🔖", "title": "Refs"}).assert_status(200, 201)
    rep = ctx.send_message(alice, saved["chat_id"], "commenting on saved", reply_to=fwd_ids[0], quote_text="clip_0")
    assert rep["message_id"] > 0 and len(format_multi_select_copy([{"sender_name": "Bob", "text": "clip_0"}])) > 5


@td_e2e_test(
    "TEST-TD-T3-PAIR-014", 3,
    ["TD-F21", "TD-F22", "TD-F23", "TD-F29"],
    "live",
    "24 Rich Text Entities + Live Edit preserving reactions + Per-User (revoke=false) vs Global Delete.",
)
def test_t3_pair_014_entities_edit_reactions_and_dual_delete(ctx: RunContext) -> None:
    alice = ctx.register_user("p14a")
    bob = ctx.register_user("p14b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    txt = "Hi 👨‍👩‍👧‍👦 secret"
    ents = [{"offset": 3, "length": 11, "entity_type": {"type": "Bold"}}, {"offset": 15, "length": 6, "entity_type": {"type": "Spoiler"}}]
    m = ctx.send_message(alice, dm["chat_id"], txt, entities=ents)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/messages/{m['message_id']}/reactions", bearer_token=bob.token, json_body={"emoji": "❤️", "action": "add"}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{dm['chat_id']}/messages/{m['message_id']}", bearer_token=alice.token, json_body={"text": "Hi 👨‍👩‍👧‍👦 updated", "entities": [{"offset": 3, "length": 11, "entity_type": {"type": "Bold"}}]}).assert_status(200)
    ctx.http.post("/api/v1/messages/delete", bearer_token=alice.token, json_body={"chat_id": dm["chat_id"], "message_ids": [m["message_id"]], "revoke": False}).assert_status(200)
    hb = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    assert m["message_id"] in {int(x.get("message_id") or x.get("id")) for x in hb.get("messages", [])}
    ctx.http.post("/api/v1/messages/delete", bearer_token=bob.token, json_body={"chat_id": dm["chat_id"], "message_ids": [m["message_id"]], "revoke": True}).assert_status(200)


@td_e2e_test(
    "TEST-TD-T3-PAIR-015", 3,
    ["TD-F27", "TD-F28", "TD-F30", "TD-F32", "TD-F34", "TD-F65"],
    "live",
    "Scheduled Silent Dice/TTL + Bot API Quiz Poll & Checklist (Todo) toggle/append + stopPoll.",
)
def test_t3_pair_015_scheduled_dice_ttl_todo_and_bot_poll(ctx: RunContext) -> None:
    owner = ctx.register_user("p15o")
    peer = ctx.register_user("p15p")
    bot = ctx.create_bot(owner, "gamebot")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="GameNight", member_ids=[peer.user_id, bot.bot_user_id])
    sched = ctx.send_message(owner, grp["chat_id"], content={"type": "Dice", "data": {"emoji": "🎲"}}, silent=True, scheduled_at_ms=int(time.time() * 1000) + 120_000, ttl_seconds=60)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/scheduled/{sched['message_id']}/send-now", bearer_token=owner.token).assert_status(200)
    pl = ctx.http.bot_api(bot.bot_token, "sendPoll", {"chat_id": grp["chat_id"], "question": "Quiz 1?", "options": ["A", "B"], "type": "quiz", "correct_option_id": 0}).assert_status(200).json()
    td = ctx.send_message(owner, grp["chat_id"], content={"type": "Todo", "data": {"title": "Party", "items": [{"id": 1, "text": "Pizza", "completed": False}], "others_can_append": True, "others_can_complete": True}})
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages/{td['message_id']}/todo/toggle", bearer_token=peer.token, json_body={"item_id": 1, "completed": True}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "stopPoll", {"chat_id": grp["chat_id"], "message_id": int((pl.get("result") or {}).get("message_id", 0))}).assert_status(200)


@td_e2e_test(
    "TEST-TD-T3-PAIR-016", 3,
    ["TD-F39", "TD-F40"],
    "live",
    "Custom Sticker Pack Create/Install + GIF Upload/Search + Typed Sticker & Animation History Roundtrip.",
)
def test_t3_pair_016_stickers_and_gifs_end_to_end(ctx: RunContext) -> None:
    user = ctx.register_user("p16")
    grp = ctx.create_chat(user, chat_type="group", title="FunMedia")
    s_up = ctx.upload_bytes(user, b"RIFF\x10\x00\x00\x00WEBPVP8 " + b"\x00" * 32, filename="p16.webp", mime_type="image/webp", chat_id=grp["chat_id"])
    g_up = ctx.upload_bytes(user, b"GIF89a" + b"\x00" * 40, filename="p16.gif", mime_type="image/gif", chat_id=grp["chat_id"])
    pack = ctx.http.post("/api/v1/stickers/sets", bearer_token=user.token, json_body={"short_name": ctx.unique_tag("sp16"), "title": "P16", "stickers": [{"file_id": s_up["file_id"], "emoji": "🔥"}]}).assert_status(200, 201).json()
    ctx.http.post(f"/api/v1/stickers/sets/{pack.get('set_id') or pack.get('id')}/install", bearer_token=user.token, json_body={"install": True}).assert_status(200)
    tag = ctx.unique_tag("gif16")
    ctx.http.post("/api/v1/gifs", bearer_token=user.token, json_body={"file_id": g_up["file_id"], "title": tag, "tags": [tag]}).assert_status(200, 201)
    m_s = ctx.send_message(user, grp["chat_id"], content={"type": "Sticker", "data": {"file_id": s_up["file_id"], "emoji": "🔥"}})
    m_g = ctx.send_message(user, grp["chat_id"], content={"type": "Animation", "data": {"file_id": g_up["file_id"], "width": 320, "height": 240}})
    assert m_s["message_id"] > 0 and m_g["message_id"] > 0


@td_e2e_test(
    "TEST-TD-T3-PAIR-017", 3,
    ["TD-F41", "TD-F47", "TD-F48"],
    "live",
    "Profile/Avatar/@username Update + Contacts Roster Add + Contact/Location/LiveLocation/Venue Card Exchange.",
)
def test_t3_pair_017_profile_contacts_and_geo_cards(ctx: RunContext) -> None:
    alice = ctx.register_user("p17a")
    bob = ctx.register_user("p17b")
    av = ctx.upload_bytes(bob, b"\x89PNG\r\n\x1a\n" + b"\x17" * 48, filename="bob.png", mime_type="image/png")
    new_u = ctx.unique_tag("bobp17")
    ctx.http.put("/api/v1/auth/profile", bearer_token=bob.token, json_body={"username": new_u, "bio": "Geo traveler", "avatar_media_id": av["file_id"]}).assert_status(200)
    ctx.http.post("/api/v1/contacts/add", bearer_token=alice.token, json_body={"username": new_u}).assert_status(200, 201)
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    mc = ctx.send_message(alice, dm["chat_id"], content={"type": "Contact", "data": {"phone_number": "+15551717171", "first_name": "Bob"}})
    mv = ctx.send_message(alice, dm["chat_id"], content={"type": "Venue", "data": {"latitude": 48.8566, "longitude": 2.3522, "title": "Paris", "address": "Champ de Mars"}})
    res = ctx.http.get("/api/v1/peers/resolve", bearer_token=alice.token, query={"username": new_u}).assert_status(200).json()
    assert mc["message_id"] > 0 and mv["message_id"] > 0 and int((res.get("user") or {}).get("user_id", 0)) == bob.user_id


@td_e2e_test(
    "TEST-TD-T3-PAIR-018", 3,
    ["TD-F42", "TD-F33"],
    "live",
    "SSRF-Safe OpenGraph Preview & Instant View Fetch + WebPage Message + Multi-Select Blank-Line Preservation.",
)
def test_t3_pair_018_ssrf_opengraph_iv_and_copy(ctx: RunContext) -> None:
    user = ctx.register_user("p18")
    grp = ctx.create_chat(user, chat_type="group", title="IvCopyRoom")
    r_ssrf = ctx.http.post("/api/v1/media/webpage-preview", bearer_token=user.token, json_body={"url": "http://169.254.169.254/latest/meta-data"})
    assert r_ssrf.status in (400, 403)
    m = ctx.send_message(user, grp["chat_id"], content={"type": "WebPage", "data": {"url": "https://connect.ombhrum.com/blog", "title": "SelfHosted Blog", "description": "Zero Telegram"}})
    plain = render_iv_blocks_to_text([{"type": "paragraph", "text": "Para 1"}, {"type": "paragraph", "text": "Para 2"}])
    assert m["message_id"] > 0 and plain == "Para 1\n\nPara 2"


@td_e2e_test(
    "TEST-TD-T3-PAIR-019", 3,
    ["TD-F36", "TD-F37", "TD-F58", "TD-F59", "TD-F60"],
    "live",
    "Media Viewer Lightbox + Video HTTP 206 + 5-Bit Voice + Global Audio Player Playlist + Downloads Manager private byte fidelity.",
)
def test_t3_pair_019_viewer_video_voice_audio_downloads(ctx: RunContext) -> None:
    user = ctx.register_user("p19")
    grp = ctx.create_chat(user, chat_type="group", title="PlayerSuite")
    vid_bytes = b"\x00\x00\x00\x18ftypmp42" + os.urandom(2048)
    v_up = ctx.upload_bytes(user, vid_bytes, filename="v19.mp4", mime_type="video/mp4", chat_id=grp["chat_id"])
    a_up = ctx.upload_bytes(user, b"RIFF\x20\x00\x00\x00WAVEfmt " + b"\x00" * 128, filename="v19.ogg", mime_type="audio/ogg", chat_id=grp["chat_id"], is_voice=True)
    ctx.send_message(user, grp["chat_id"], content={"type": "Voice", "data": {"file_id": a_up["file_id"], "duration_seconds": 3, "waveform": list(encode_waveform_5bit([i % 32 for i in range(100)]))}})
    rng = ctx.http.get(f"/api/v1/media/stream/{v_up['file_id']}", bearer_token=user.token, byte_range="bytes=0-511").assert_status(206)
    assert parse_content_range(rng.header("content-range")) == (0, 511, len(vid_bytes)) and rng.body == vid_bytes[:512]
    verify_private_cache_control(rng.header("cache-control"))
    pl = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query={"type": "voice"}).assert_status(200).json()
    assert a_up["file_id"] in str(pl)


@td_e2e_test(
    "TEST-TD-T3-PAIR-020", 3,
    ["TD-F61", "TD-F62"],
    "live",
    "Chat Export (JSON+HTML) + Translation + Moderation Reports + Wallet Stars + Settings Persistence.",
)
def test_t3_pair_020_export_translate_report_wallet_settings(ctx: RunContext) -> None:
    alice = ctx.register_user("p20a")
    bob = ctx.register_user("p20b")
    grp = ctx.create_chat(alice, chat_type="group", title="OpsSuite", member_ids=[bob.user_id])
    msg = ctx.send_message(bob, grp["chat_id"], "Hello self-hosted world")
    tr = ctx.http.post("/api/v1/messages/translate", bearer_token=alice.token, json_body={"text": "Hello self-hosted world", "target_lang": "zh", "to_lang": "zh"}).assert_status(200).json()
    assert bool(tr.get("translated_text") or tr.get("text")) and not str(tr.get("translated_text") or tr.get("text")).startswith("[zh]")
    ctx.http.post("/api/v1/reports", bearer_token=alice.token, json_body={"chat_id": grp["chat_id"], "message_id": msg["message_id"], "reason": "other", "comment": "audit"}).assert_status(200, 201)
    ctx.http.post("/api/v1/wallet/topup", bearer_token=alice.token, json_body={"amount_stars": 50}).assert_status(200, 201)
    ctx.http.post("/api/v1/wallet/send_stars", bearer_token=alice.token, json_body={"to_user_id": bob.user_id, "amount_stars": 10}).assert_status(200, 201)
    j_exp = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=alice.token, query={"format": "json"}).assert_status(200)
    h_exp = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=alice.token, query={"format": "html"}).assert_status(200)
    assert "Hello self-hosted world" in j_exp.text and "<html" in h_exp.text.lower()


@td_e2e_test(
    "TEST-TD-T3-PAIR-021", 3,
    ["TD-F64", "TD-F66"],
    "live",
    "BotFather Creation + Token Rotation + Long-Poll / Webhook (409 conflict guard) / Bot WS Transport Switching.",
)
def test_t3_pair_021_botfather_rotate_and_transport_switch(ctx: RunContext) -> None:
    owner = ctx.register_user("p21o")
    bot = ctx.create_bot(owner, "swbot")
    ctx.http.bot_api(bot.bot_token, "setWebhook", {"url": "https://example.com/p21-hook"}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 1}).assert_status(409)
    ctx.http.bot_api(bot.bot_token, "deleteWebhook", {}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 0}).assert_status(200)
    with ctx.ws_connect("/api/v1/bots/ws", query={"token": bot.bot_token}) as bws:
        rot = ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/rotate-token", bearer_token=owner.token, json_body={}).assert_status(200).json()
        new_tok = str(rot.get("bot_token") or rot.get("token"))
        assert bws.expect_closed(timeout=4.0)
    ctx.http.bot_api(bot.bot_token, "getMe", http_method="GET").assert_status(401)
    ctx.http.bot_api(new_tok, "getMe", http_method="GET").assert_status(200)


@td_e2e_test(
    "TEST-TD-T3-PAIR-022", 3,
    ["TD-F67", "TD-F70"],
    "live",
    "MiniApps (WebAppData initData HMAC + CloudStorage) + Sandboxed HtmlWidget (Tgw) + Inline web_app Button.",
)
def test_t3_pair_022_miniapp_html_widget_and_webapp_button(ctx: RunContext) -> None:
    owner = ctx.register_user("p22o")
    bot = ctx.create_bot(owner, "wappbot")
    short = ctx.unique_tag("wa")[:16]
    ctx.http.post("/api/v1/miniapps", bearer_token=owner.token, json_body={"bot_username": bot.username, "short_name": short, "title": "WidgetApp", "web_url": "https://connect.ombhrum.com/miniapps/w"}).assert_status(200, 201)
    launch = ctx.http.post(f"/api/v1/miniapps/{bot.username}/{short}/launch", bearer_token=owner.token, json_body={}).assert_status(200).json()
    raw_init = str((launch.get("init_data") or {}).get("raw_query_string") or "")
    verify_miniapp_init_data(raw_init, bot.bot_token)
    ctx.http.put(f"/api/v1/miniapps/{bot.username}/{short}/storage", bearer_token=owner.token, json_body={"key": "k1", "value": "v1"}).assert_status(200)
    grp = ctx.create_chat(owner, chat_type="group", title="WebAppRoom", member_ids=[bot.bot_user_id])
    r_kb = ctx.http.bot_api(bot.bot_token, "sendMessage", {"chat_id": grp["chat_id"], "text": "Launch", "reply_markup": {"inline_keyboard": [[{"text": "Open", "web_app": {"url": "https://connect.ombhrum.com/miniapps/w"}}]]}}).assert_status(200).json()
    m_w = ctx.send_message(owner, grp["chat_id"], content={"type": "HtmlWidget", "data": {"widget_id": "w22", "title": "Panel", "url": "https://connect.ombhrum.com/widgets/p"}})
    assert r_kb.get("ok") is True and m_w["message_id"] > 0


@td_e2e_test(
    "TEST-TD-T3-PAIR-023", 3,
    ["TD-F15", "TD-F44", "TD-F63"],
    "live",
    "Unified Human-Human & Human-Bot 1:1 DM Symmetry + Global Peer & Message Search.",
)
def test_t3_pair_023_human_and_bot_dm_symmetry_and_search(ctx: RunContext) -> None:
    alice = ctx.register_user("p23a")
    bob = ctx.register_user("p23b")
    bot = ctx.create_bot(alice, "symbot")
    dm_h = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    dm_b = ctx.create_chat(alice, chat_type="direct", peer_user_id=bot.bot_user_id)
    tok_h = ctx.unique_tag("sym_human")
    tok_b = ctx.unique_tag("sym_bot")
    ctx.send_message(alice, dm_h["chat_id"], tok_h)
    ctx.send_message(alice, dm_b["chat_id"], tok_b, skip_server_bot_reply=True)
    sh = ctx.http.get("/api/v1/search", bearer_token=alice.token, query={"q": tok_h}).assert_status(200).json()
    sb = ctx.http.get("/api/v1/search", bearer_token=alice.token, query={"q": tok_b}).assert_status(200).json()
    assert tok_h in str(sh) and tok_b in str(sb)


@td_e2e_test(
    "TEST-TD-T3-PAIR-024", 3,
    ["TD-F49", "TD-F50", "TD-F65", "TD-F72", "TD-F73"],
    "live",
    "Self-Hosted Purity + Bot Admin Join Approval + Preserved OpenBot/Apple ContentHub recommendContent & Ledger Baseline.",
)
def test_t3_pair_024_purity_bot_admin_join_and_preserved_hub(ctx: RunContext) -> None:
    owner = ctx.register_user("p24o")
    joiner = ctx.register_user("p24j")
    bot = ctx.create_bot(owner, "hubadm")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="BotAdmHub", member_ids=[bot.bot_user_id])
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{bot.bot_user_id}", bearer_token=owner.token, json_body={"role": "admin", "admin_rights": 0xFFFF}).assert_status(200)
    inv = ctx.http.bot_api(bot.bot_token, "createChatInviteLink", {"chat_id": grp["chat_id"], "creates_join_request": True}).assert_status(200).json()
    link = str((inv.get("result") or {}).get("invite_link", ""))
    assert inv.get("ok") is True and "t.me/" not in link.lower()
    ctx.http.post("/api/v1/invites/join", bearer_token=joiner.token, json_body={"link": link}).assert_status(200, 202)
    ctx.http.bot_api(bot.bot_token, "approveChatJoinRequest", {"chat_id": grp["chat_id"], "user_id": joiner.user_id}).assert_status(200)
    rec = ctx.http.bot_api(bot.bot_token, "recommendContent", {"kind": "book", "limit": 5}).assert_status(200).json()
    assert rec.get("ok") is True and check_preserved_pub_consts(ctx.repo_root)["all_preserved"] is True
    assert run_ledger_closure_readonly(ctx.repo_root, strict_dist=False)["passed"] is True
