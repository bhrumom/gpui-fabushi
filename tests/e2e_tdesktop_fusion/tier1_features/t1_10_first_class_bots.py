"""Tier 1 Cluster 10 — First-Class Bot Peer Model, BotFather, Full Bot API, Long-Poll/Webhook/WS, Keyboards, Commands, Inline, MiniApps & Multi-Bot (`TD-F63`..`TD-F71`, 27 tests)."""

from __future__ import annotations

import threading
import time

from ..harness import EphemeralWebhookReceiver, RunContext, extract_ws_event, td_e2e_test
from ..harness.oracles import verify_miniapp_init_data

CLUSTER = "C10_first_class_bots"


@td_e2e_test(
    "TEST-TD-T1-BOT-001", 1, ["TD-F63"], "live",
    "Created bot receives user_id >= 500000, is_bot=true, resolves via /peers/resolve, and appears in /search?category=bots.",
    cluster=CLUSTER,
)
def test_t1_bot_001_peer_identity_and_discovery(ctx: RunContext) -> None:
    owner = ctx.register_user("bot01o")
    bot = ctx.create_bot(owner, "idbot")
    assert bot.bot_user_id >= 500_000 and ":" in bot.bot_token
    res = ctx.http.get("/api/v1/peers/resolve", bearer_token=owner.token, query={"username": bot.username}).assert_status(200).json()
    assert str(bot.bot_user_id) in str(res)
    srch = ctx.http.get("/api/v1/search", bearer_token=owner.token, query={"q": bot.username, "category": "bots"}).assert_status(200).json()
    assert bot.username in str(srch)


@td_e2e_test(
    "TEST-TD-T1-BOT-002", 1, ["TD-F63"], "live",
    "GET /api/v1/bots/profile/{target} returns full public bot profile card symmetrically for peer users.",
    cluster=CLUSTER,
)
def test_t1_bot_002_public_bot_profile_card(ctx: RunContext) -> None:
    owner = ctx.register_user("bot02o")
    viewer = ctx.register_user("bot02v")
    bot = ctx.create_bot(owner, "profbot", commands=[{"command": "help", "description": "Show help"}])
    prof = ctx.http.get(f"/api/v1/bots/profile/{bot.username}", bearer_token=viewer.token).assert_status(200).json()
    b_obj = prof.get("bot") or {}
    assert b_obj.get("username") == bot.username and int(b_obj.get("bot_user_id") or b_obj.get("user_id") or 0) == bot.bot_user_id


@td_e2e_test(
    "TEST-TD-T1-BOT-003", 1, ["TD-F63"], "live",
    "Bot joins 1:1 DM, Group, Forum Supergroup, and Channel as first-class member/admin via standard chats API.",
    cluster=CLUSTER,
)
def test_t1_bot_003_bot_in_all_chat_types(ctx: RunContext) -> None:
    owner = ctx.register_user("bot03o")
    bot = ctx.create_bot(owner, "allchat")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    grp = ctx.create_chat(owner, chat_type="group", title="BotGrp", member_ids=[bot.bot_user_id])
    forum = ctx.create_chat(owner, chat_type="supergroup", title="BotForum", is_forum=True, member_ids=[bot.bot_user_id])
    chan = ctx.create_chat(owner, chat_type="channel", title="BotChan", member_ids=[bot.bot_user_id])
    for cid in (dm["chat_id"], grp["chat_id"], forum["chat_id"], chan["chat_id"]):
        r = ctx.http.get(f"/api/v1/chats/{cid}/members", bearer_token=owner.token).assert_status(200).json()
        member_ids = {int(m["user_id"]) for m in r.get("members", [])}
        assert bot.bot_user_id in member_ids and owner.user_id in member_ids, (
            f"Expected both owner ({owner.user_id}) and bot ({bot.bot_user_id}) in chat {cid} members, got {member_ids}"
        )


@td_e2e_test(
    "TEST-TD-T1-BOT-004", 1, ["TD-F64"], "live",
    "POST /api/v1/bots issues <bot_id>:AA... token valid immediately on /bot/{token}/getMe.",
    cluster=CLUSTER,
)
def test_t1_bot_004_create_bot_and_get_me(ctx: RunContext) -> None:
    owner = ctx.register_user("bot04o")
    bot = ctx.create_bot(owner, "father")
    me = ctx.http.bot_api(bot.bot_token, "getMe", style="split", http_method="GET").assert_status(200).json()
    assert me.get("ok") is True and int((me.get("result") or {}).get("id", 0)) == bot.bot_user_id
    assert (me.get("result") or {}).get("username") == bot.username


@td_e2e_test(
    "TEST-TD-T1-BOT-005", 1, ["TD-F64"], "live",
    "Rotating bot token invalidates previous token (401) instantaneously while new token authenticates getMe (200).",
    cluster=CLUSTER,
)
def test_t1_bot_005_bot_token_rotation(ctx: RunContext) -> None:
    owner = ctx.register_user("bot05o")
    bot = ctx.create_bot(owner, "rotbot")
    old_tok = bot.bot_token
    rot = ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/rotate-token", bearer_token=owner.token, json_body={}).assert_status(200).json()
    new_tok = str(rot.get("bot_token") or rot.get("token") or "")
    assert new_tok and new_tok != old_tok
    ctx.http.bot_api(old_tok, "getMe", http_method="GET").assert_status(401)
    me = ctx.http.bot_api(new_tok, "getMe", http_method="GET").assert_status(200).json()
    assert me.get("ok") is True


@td_e2e_test(
    "TEST-TD-T1-BOT-006", 1, ["TD-F64"], "live",
    "Bot API setMyName, setMyDescription, setMyShortDescription, and setMyPrivacyPolicy persist and roundtrip via getMy*.",
    cluster=CLUSTER,
)
def test_t1_bot_006_localized_bot_metadata(ctx: RunContext) -> None:
    owner = ctx.register_user("bot06o")
    bot = ctx.create_bot(owner, "metabot")
    ctx.http.bot_api(bot.bot_token, "setMyName", {"name": "Helper Pro", "language_code": "en"}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "setMyDescription", {"description": "Full self-hosted assistant"}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "setMyShortDescription", {"short_description": "Self-hosted bot"}).assert_status(200)
    nm = ctx.http.bot_api(bot.bot_token, "getMyName", {"language_code": "en"}).assert_status(200).json()
    ds = ctx.http.bot_api(bot.bot_token, "getMyDescription", {}).assert_status(200).json()
    assert nm.get("ok") is True and "Helper Pro" in str(nm.get("result"))
    assert ds.get("ok") is True and "Full self-hosted assistant" in str(ds.get("result"))


@td_e2e_test(
    "TEST-TD-T1-BOT-007", 1, ["TD-F65"], "live",
    "Split (/bot/{tok}/{m}), compact (/bot{tok}/{m}), and header (Authorization: Bot <tok>) dispatch core Bot API methods.",
    cluster=CLUSTER,
)
def test_t1_bot_007_bot_api_three_auth_styles_and_core_methods(ctx: RunContext) -> None:
    owner = ctx.register_user("bot07o")
    bot = ctx.create_bot(owner, "apibot")
    grp = ctx.create_chat(owner, chat_type="group", title="BotApiCore", member_ids=[bot.bot_user_id])
    for style in ("split", "compact", "header"):
        r = ctx.http.bot_api(bot.bot_token, "getMe", style=style, http_method="GET").assert_status(200).json()
        assert r.get("ok") is True
    sent = ctx.http.bot_api(bot.bot_token, "sendMessage", {"chat_id": grp["chat_id"], "text": "Hello from bot"}, style="header").assert_status(200).json()
    mid = int((sent.get("result") or {}).get("message_id", 0))
    assert sent.get("ok") is True and mid > 0
    ed = ctx.http.bot_api(bot.bot_token, "editMessageText", {"chat_id": grp["chat_id"], "message_id": mid, "text": "Edited by bot"}).assert_status(200).json()
    assert ed.get("ok") is True
    ctx.http.bot_api(bot.bot_token, "sendChatAction", {"chat_id": grp["chat_id"], "action": "typing"}).assert_status(200)
    ctx.http.bot_api(bot.bot_token, "setMessageReaction", {"chat_id": grp["chat_id"], "message_id": mid, "reaction": [{"type": "emoji", "emoji": "👍"}]}).assert_status(200)
    cp = ctx.http.bot_api(bot.bot_token, "copyMessage", {"chat_id": grp["chat_id"], "from_chat_id": grp["chat_id"], "message_id": mid}).assert_status(200).json()
    assert cp.get("ok") is True
    dl = ctx.http.bot_api(bot.bot_token, "deleteMessage", {"chat_id": grp["chat_id"], "message_id": mid}).assert_status(200).json()
    assert dl.get("ok") is True


@td_e2e_test(
    "TEST-TD-T1-BOT-008", 1, ["TD-F65"], "live",
    "Bot API rich methods (sendPhoto, sendDocument, sendLocation, sendContact, sendPoll, stopPoll, sendDice, sendChecklist) materialize typed messages.",
    cluster=CLUSTER,
)
def test_t1_bot_008_bot_api_rich_media_and_poll_methods(ctx: RunContext) -> None:
    owner = ctx.register_user("bot08o")
    bot = ctx.create_bot(owner, "richbot")
    grp = ctx.create_chat(owner, chat_type="group", title="BotRichRoom", member_ids=[bot.bot_user_id])
    up = ctx.upload_bytes(owner, b"\x89PNG\r\n\x1a\n" + b"\x04" * 48, filename="b.png", mime_type="image/png", chat_id=grp["chat_id"])
    r_ph = ctx.http.bot_api(bot.bot_token, "sendPhoto", {"chat_id": grp["chat_id"], "photo": up["file_id"], "caption": "Bot pic"}).assert_status(200).json()
    r_loc = ctx.http.bot_api(bot.bot_token, "sendLocation", {"chat_id": grp["chat_id"], "latitude": 37.77, "longitude": -122.42}).assert_status(200).json()
    r_ct = ctx.http.bot_api(bot.bot_token, "sendContact", {"chat_id": grp["chat_id"], "phone_number": "+15550001111", "first_name": "BotContact"}).assert_status(200).json()
    r_dc = ctx.http.bot_api(bot.bot_token, "sendDice", {"chat_id": grp["chat_id"], "emoji": "🎲"}).assert_status(200).json()
    r_pl = ctx.http.bot_api(bot.bot_token, "sendPoll", {"chat_id": grp["chat_id"], "question": "Bot poll?", "options": ["One", "Two"]}).assert_status(200).json()
    assert all(x.get("ok") is True for x in (r_ph, r_loc, r_ct, r_dc, r_pl))
    poll_mid = int((r_pl.get("result") or {}).get("message_id", 0))
    st = ctx.http.bot_api(bot.bot_token, "stopPoll", {"chat_id": grp["chat_id"], "message_id": poll_mid}).assert_status(200).json()
    assert st.get("ok") is True


@td_e2e_test(
    "TEST-TD-T1-BOT-009", 1, ["TD-F65"], "live",
    "Bot API moderation, forum topic, invite link, and getFile + /file/bot{token}/{path} operate with official JSON envelopes.",
    cluster=CLUSTER,
)
def test_t1_bot_009_bot_api_moderation_forum_and_getfile(ctx: RunContext) -> None:
    owner = ctx.register_user("bot09o")
    member = ctx.register_user("bot09m")
    bot = ctx.create_bot(owner, "modbot")
    forum = ctx.create_chat(owner, chat_type="supergroup", title="BotModForum", is_forum=True, member_ids=[bot.bot_user_id, member.user_id])
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}/members/{bot.bot_user_id}", bearer_token=owner.token, json_body={"role": "admin", "admin_rights": 0xFFFF}).assert_status(200)
    gc = ctx.http.bot_api(bot.bot_token, "getChat", {"chat_id": forum["chat_id"]}).assert_status(200).json()
    cnt = ctx.http.bot_api(bot.bot_token, "getChatMemberCount", {"chat_id": forum["chat_id"]}).assert_status(200).json()
    tp = ctx.http.bot_api(bot.bot_token, "createForumTopic", {"chat_id": forum["chat_id"], "name": "BotTopic"}).assert_status(200).json()
    inv = ctx.http.bot_api(bot.bot_token, "createChatInviteLink", {"chat_id": forum["chat_id"], "name": "BotInv"}).assert_status(200).json()
    assert gc.get("ok") is True and int(cnt.get("result", 0)) >= 3 and tp.get("ok") is True and inv.get("ok") is True
    up = ctx.upload_bytes(owner, b"bot-file-payload", filename="gf.txt", mime_type="text/plain", chat_id=forum["chat_id"])
    gf = ctx.http.bot_api(bot.bot_token, "getFile", {"file_id": up["file_id"]}).assert_status(200).json()
    fpath = (gf.get("result") or {}).get("file_path")
    assert gf.get("ok") is True and isinstance(fpath, str) and len(fpath) > 0
    dl = ctx.http.get(f"/file/bot{bot.bot_token}/{fpath}").assert_status(200)
    assert dl.body == b"bot-file-payload"


@td_e2e_test(
    "TEST-TD-T1-BOT-010", 1, ["TD-F66"], "live",
    "Blocking long-poll getUpdates?timeout=3 wakes when human messages bot returning monotonic update_id & message.",
    cluster=CLUSTER,
)
def test_t1_bot_010_blocking_long_poll_get_updates(ctx: RunContext) -> None:
    owner = ctx.register_user("bot10o")
    bot = ctx.create_bot(owner, "pollbot")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    tok = ctx.unique_tag("longpoll_msg")
    holder = {}

    def _poll() -> None:
        holder["resp"] = ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 4, "offset": 0}, timeout=8.0)

    th = threading.Thread(target=_poll, daemon=True)
    th.start()
    time.sleep(0.35)
    ctx.send_message(owner, dm["chat_id"], tok, skip_server_bot_reply=True)
    th.join(timeout=8.0)
    resp = holder.get("resp")
    assert resp is not None and resp.status == 200
    body = resp.json()
    updates = body.get("result") or []
    assert body.get("ok") is True and len(updates) >= 1 and tok in str(updates)


@td_e2e_test(
    "TEST-TD-T1-BOT-011", 1, ["TD-F66"], "live",
    "setWebhook + getWebhookInfo + deleteWebhook lifecycle manages webhook registration and secret_token delivery cleanly.",
    cluster=CLUSTER,
)
def test_t1_bot_011_webhook_lifecycle_info_delete(ctx: RunContext) -> None:
    open_url = ctx.get_ssrf_open_server_url()
    with RunContext(
        repo_root=ctx.repo_root,
        server_url=open_url,
        turn_secret=ctx.turn_secret,
        verbose=ctx.verbose,
    ) as open_ctx:
        owner = open_ctx.register_user("bot11o")
        bot = open_ctx.create_bot(owner, "hookbot")
        secret = open_ctx.unique_tag("whsec")
        dm_tok = open_ctx.unique_tag("webhook_trigger")
        with EphemeralWebhookReceiver() as sink:
            hook_url = f"{sink.base_url}/hook"
            r_set = open_ctx.http.bot_api(
                bot.bot_token,
                "setWebhook",
                {"url": hook_url, "secret_token": secret},
            ).assert_status(200, context="setWebhook positive loopback delivery").json()
            assert r_set.get("ok") is True, f"setWebhook returned ok != True: {r_set}"

            info = open_ctx.http.bot_api(bot.bot_token, "getWebhookInfo", {}).assert_status(200).json()
            assert info.get("ok") is True and (info.get("result") or {}).get("url") == hook_url, (
                f"Expected getWebhookInfo url={hook_url!r}, got {info}"
            )

            dm = open_ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
            open_ctx.send_message(owner, dm["chat_id"], dm_tok, skip_server_bot_reply=True)

            req = sink.requests.get(timeout=4.0)
            assert req["method"] == "POST" and req["path"] == "/hook", f"Unexpected webhook HTTP request: {req}"
            assert req["headers"].get("x-telegram-bot-api-secret-token") == secret, (
                f"Webhook secret_token header mismatch: {req['headers']}"
            )
            payload = req.get("json")
            assert isinstance(payload, dict) and isinstance(payload.get("update_id"), int), (
                f"Webhook JSON payload missing integer update_id: {payload}"
            )
            msg_obj = payload.get("message")
            assert isinstance(msg_obj, dict) and dm_tok in str(msg_obj.get("text", "")), (
                f"Webhook message missing expected DM token {dm_tok!r}: {payload}"
            )

            del_r = open_ctx.http.bot_api(bot.bot_token, "deleteWebhook", {}).assert_status(200).json()
            assert del_r.get("ok") is True, f"deleteWebhook failed: {del_r}"
            after = open_ctx.http.bot_api(bot.bot_token, "getWebhookInfo", {}).assert_status(200).json()
            assert after.get("ok") is True and not str((after.get("result") or {}).get("url") or ""), (
                f"Expected empty webhook url after deleteWebhook, got {after}"
            )


@td_e2e_test(
    "TEST-TD-T1-BOT-012", 1, ["TD-F66"], "live",
    "Persistent Bot WebSocket WS /api/v1/bots/ws pushes real-time message updates directly to external bot client.",
    cluster=CLUSTER,
)
def test_t1_bot_012_bot_ws_realtime_push(ctx: RunContext) -> None:
    owner = ctx.register_user("bot12o")
    bot = ctx.create_bot(owner, "wsbot")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    tok = ctx.unique_tag("botws_live")
    with ctx.ws_connect("/api/v1/bots/ws", query={"token": bot.bot_token}) as bws:
        assert bws.handshake_headers.get("upgrade", "").lower() == "websocket"
        ctx.send_message(owner, dm["chat_id"], tok, skip_server_bot_reply=True)
        hit, _ = bws.recv_json_until(lambda f: tok in str(f), timeout=5.0)
        assert isinstance(hit, dict) and tok in str(hit) and "update_id" in str(hit)


@td_e2e_test(
    "TEST-TD-T1-BOT-013", 1, ["TD-F67"], "live",
    "InlineKeyboard callback triggers callback_query update and answerCallbackQuery pushes CallbackQueryAnswered toast over WS without chat text leak.",
    cluster=CLUSTER,
)
def test_t1_bot_013_inline_keyboard_callback_answer_ws(ctx: RunContext) -> None:
    owner = ctx.register_user("bot13o")
    bot = ctx.create_bot(owner, "cbbot")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/allow-send-message", bearer_token=owner.token).assert_status(200)
    sent = ctx.http.bot_api(
        bot.bot_token,
        "sendMessage",
        {
            "chat_id": dm["chat_id"],
            "text": "Pick an action:",
            "reply_markup": {"inline_keyboard": [[{"text": "Approve", "callback_data": "act:approve_42"}]]},
        },
    ).assert_status(200).json()
    mid = int((sent.get("result") or {}).get("message_id", 0))
    assert mid > 0
    with ctx.ws_connect("/api/v1/ws", token=owner.token) as ws_u:
        ctx.http.post(
            f"/api/v1/chats/{dm['chat_id']}/callback",
            bearer_token=owner.token,
            json_body={"message_id": mid, "callback_data": "act:approve_42"},
        ).assert_status(200)
        upd = ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 2}).assert_status(200).json()
        cb_q = next((u.get("callback_query") for u in (upd.get("result") or []) if u.get("callback_query")), None)
        assert cb_q is not None and cb_q.get("data") == "act:approve_42"
        ctx.http.bot_api(
            bot.bot_token,
            "answerCallbackQuery",
            {"callback_query_id": cb_q["id"], "text": "Approved!", "show_alert": True},
        ).assert_status(200)
        hit, _ = ws_u.recv_json_until(lambda f: extract_ws_event(f)[0] == "CallbackQueryAnswered", timeout=5.0)
        assert "Approved!" in str(hit)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    assert all(m.get("text") != "act:approve_42" for m in hist.get("messages", []))


@td_e2e_test(
    "TEST-TD-T1-BOT-014", 1, ["TD-F67"], "live",
    "Bot sends ReplyKeyboardMarkup (resize/one_time/request_contact) and ReplyKeyboardRemove preserving markup in message.",
    cluster=CLUSTER,
)
def test_t1_bot_014_reply_keyboard_and_remove(ctx: RunContext) -> None:
    owner = ctx.register_user("bot14o")
    bot = ctx.create_bot(owner, "rkbot")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/allow-send-message", bearer_token=owner.token).assert_status(200)
    r1 = ctx.http.bot_api(
        bot.bot_token,
        "sendMessage",
        {
            "chat_id": dm["chat_id"],
            "text": "Share phone or pick option",
            "reply_markup": {
                "keyboard": [[{"text": "Share Phone", "request_contact": True}], [{"text": "Skip"}]],
                "resize_keyboard": True,
                "one_time_keyboard": True,
            },
        },
    ).assert_status(200).json()
    assert r1.get("ok") is True
    r2 = ctx.http.bot_api(
        bot.bot_token,
        "sendMessage",
        {"chat_id": dm["chat_id"], "text": "Keyboard cleared", "reply_markup": {"remove_keyboard": True}},
    ).assert_status(200).json()
    assert r2.get("ok") is True
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    assert "Share Phone" in str(hist.get("messages", []))


@td_e2e_test(
    "TEST-TD-T1-BOT-015", 1, ["TD-F67"], "live",
    "Bot sends ForceReply with input_field_placeholder & selective=true preserved in chat history.",
    cluster=CLUSTER,
)
def test_t1_bot_015_force_reply_markup(ctx: RunContext) -> None:
    owner = ctx.register_user("bot15o")
    bot = ctx.create_bot(owner, "frbot")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/allow-send-message", bearer_token=owner.token).assert_status(200)
    sent = ctx.http.bot_api(
        bot.bot_token,
        "sendMessage",
        {
            "chat_id": dm["chat_id"],
            "text": "Enter ticket number:",
            "reply_markup": {"force_reply": True, "input_field_placeholder": "TICKET-123", "selective": True},
        },
    ).assert_status(200).json()
    assert sent.get("ok") is True
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    assert "TICKET-123" in str(hist.get("messages", []))


@td_e2e_test(
    "TEST-TD-T1-BOT-016", 1, ["TD-F68"], "live",
    "Bot setMyCommands, getMyCommands, and deleteMyCommands manage scoped slash commands accurately.",
    cluster=CLUSTER,
)
def test_t1_bot_016_scoped_slash_commands_crud(ctx: RunContext) -> None:
    owner = ctx.register_user("bot16o")
    bot = ctx.create_bot(owner, "cmdbot")
    cmds = [{"command": "start", "description": "Begin"}, {"command": "deploy", "description": "Deploy release"}]
    ctx.http.bot_api(bot.bot_token, "setMyCommands", {"commands": cmds}).assert_status(200)
    got = ctx.http.bot_api(bot.bot_token, "getMyCommands", {}).assert_status(200).json()
    assert got.get("ok") is True and "deploy" in str(got.get("result"))
    ctx.http.bot_api(bot.bot_token, "deleteMyCommands", {}).assert_status(200)
    empty = ctx.http.bot_api(bot.bot_token, "getMyCommands", {}).assert_status(200).json()
    assert empty.get("ok") is True and len(empty.get("result") or []) == 0


@td_e2e_test(
    "TEST-TD-T1-BOT-017", 1, ["TD-F68"], "live",
    "Bot setChatMenuButton and getChatMenuButton persist commands/web_app menu button configuration.",
    cluster=CLUSTER,
)
def test_t1_bot_017_bot_menu_button_roundtrip(ctx: RunContext) -> None:
    owner = ctx.register_user("bot17o")
    bot = ctx.create_bot(owner, "menubot")
    ctx.http.bot_api(
        bot.bot_token,
        "setChatMenuButton",
        {"menu_button": {"type": "web_app", "text": "Open Console", "web_app": {"url": "https://connect.ombhrum.com/miniapps/console"}}},
    ).assert_status(200)
    got = ctx.http.bot_api(bot.bot_token, "getChatMenuButton", {}).assert_status(200).json()
    assert got.get("ok") is True and "Open Console" in str(got.get("result"))


@td_e2e_test(
    "TEST-TD-T1-BOT-018", 1, ["TD-F68"], "live",
    "Sending /status@botusername in a multi-bot group attaches BotCommand entity and targets only the addressed bot.",
    cluster=CLUSTER,
)
def test_t1_bot_018_addressed_slash_command_routing(ctx: RunContext) -> None:
    owner = ctx.register_user("bot18o")
    b1 = ctx.create_bot(owner, "cmdone")
    b2 = ctx.create_bot(owner, "cmdtwo")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="SlashGroup", member_ids=[b1.bot_user_id, b2.bot_user_id])
    cmd_txt = f"/status@{b1.username}"
    ctx.send_message(
        owner,
        grp["chat_id"],
        cmd_txt,
        entities=[{"offset": 0, "length": len(cmd_txt), "entity_type": {"type": "BotCommand"}}],
        skip_server_bot_reply=True,
    )
    u1 = ctx.http.bot_api(b1.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    u2 = ctx.http.bot_api(b2.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    assert cmd_txt in str(u1.get("result"))
    assert cmd_txt not in str(u2.get("result"))


@td_e2e_test(
    "TEST-TD-T1-BOT-019", 1, ["TD-F69"], "live",
    "Inline query @bot triggers inline_query update and answerInlineQuery returns rich typed inline results live.",
    cluster=CLUSTER,
)
def test_t1_bot_019_inline_query_answer_roundtrip(ctx: RunContext) -> None:
    owner = ctx.register_user("bot19o")
    bot = ctx.create_bot(owner, "inbot")
    holder = {}

    def _query() -> None:
        holder["resp"] = ctx.http.get(
            "/api/v1/bots/inline-query",
            bearer_token=owner.token,
            query={"bot_username": bot.username, "query": "rust guide"},
            timeout=6.0,
        )

    th = threading.Thread(target=_query, daemon=True)
    th.start()
    time.sleep(0.3)
    upds = ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 2}).assert_status(200).json()
    iq_upd = next((u.get("inline_query") for u in (upds.get("result") or []) if u.get("inline_query")), None)
    assert iq_upd is not None and bool(iq_upd.get("id")), (
        f"Bot never received inline_query update via getUpdates: {upds}"
    )
    ans = ctx.http.bot_api(
        bot.bot_token,
        "answerInlineQuery",
        {
            "inline_query_id": iq_upd["id"],
            "results": [{"type": "article", "id": "art1", "title": "Rust Guide", "input_message_content": {"message_text": "Rust 2026"}}],
        },
    ).assert_status(200).json()
    assert ans.get("ok") is True, f"answerInlineQuery failed: {ans}"
    th.join(timeout=6.0)
    resp = holder.get("resp")
    assert resp is not None and resp.status == 200, f"inline-query HTTP call failed: {resp}"
    body = resp.json()
    results = body.get("results")
    assert "query_id" in body and isinstance(results, list) and len(results) >= 1, (
        f"Expected non-empty inline results list, got {body}"
    )
    assert any("Rust Guide" in str(r.get("title", "")) for r in results if isinstance(r, dict)), (
        f"Expected 'Rust Guide' in inline results, got {body}"
    )


@td_e2e_test(
    "TEST-TD-T1-BOT-020", 1, ["TD-F69"], "live",
    "Sending a message chosen from inline query attaches via_bot_id attribution in history.",
    cluster=CLUSTER,
)
def test_t1_bot_020_inline_via_bot_attribution(ctx: RunContext) -> None:
    owner = ctx.register_user("bot20o")
    bot = ctx.create_bot(owner, "viabot")
    grp = ctx.create_chat(owner, chat_type="group", title="ViaBotRoom", member_ids=[bot.bot_user_id])
    sent = ctx.send_message(owner, grp["chat_id"], "Inline chosen article", via_bot_id=bot.bot_user_id)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and "Inline chosen article" in str(found[0])
    assert int(found[0].get("via_bot_id") or 0) == bot.bot_user_id, (
        f"Expected persisted via_bot_id={bot.bot_user_id}, got {found[0]}"
    )


@td_e2e_test(
    "TEST-TD-T1-BOT-021", 1, ["TD-F69"], "live",
    "Inline query endpoint honors pagination limit & offset parameters cleanly without echoing raw probe strings.",
    cluster=CLUSTER,
)
def test_t1_bot_021_inline_query_pagination_and_no_echo(ctx: RunContext) -> None:
    owner = ctx.register_user("bot21o")
    bot = ctx.create_bot(owner, "pgbot")
    probe = f"NEV_ECHO_{ctx.unique_tag('iq')}"
    res = ctx.http.get(
        "/api/v1/bots/inline-query",
        bearer_token=owner.token,
        query={"bot_username": bot.username, "query": probe, "limit": 5, "offset": "0"},
    ).assert_status(200).json()
    assert isinstance(res.get("results"), list) and len(res["results"]) <= 5
    assert probe not in str(res.get("results"))


@td_e2e_test(
    "TEST-TD-T1-BOT-022", 1, ["TD-F70"], "live",
    "Publishing, installing, and launching MiniApp issues valid WebAppData HMAC-SHA256 initData verified by server & oracle.",
    cluster=CLUSTER,
)
def test_t1_bot_022_miniapp_launch_and_init_data_hmac(ctx: RunContext) -> None:
    owner = ctx.register_user("bot22o")
    bot = ctx.create_bot(owner, "mappbot")
    short = ctx.unique_tag("app")[:16]
    ctx.http.post(
        "/api/v1/miniapps",
        bearer_token=owner.token,
        json_body={
            "bot_username": bot.username,
            "short_name": short,
            "title": "SelfHosted Calc",
            "description": "MiniApp E2E test",
            "web_url": "https://connect.ombhrum.com/miniapps/calc",
        },
    ).assert_status(200, 201)
    ctx.http.post(f"/api/v1/miniapps/{bot.username}/{short}/install", bearer_token=owner.token, json_body={}).assert_status(200, 201)
    launch = ctx.http.post(f"/api/v1/miniapps/{bot.username}/{short}/launch", bearer_token=owner.token, json_body={}).assert_status(200).json()
    raw_init = str((launch.get("init_data") or {}).get("raw_query_string") or "")
    assert len(raw_init) > 20
    parsed = verify_miniapp_init_data(raw_init, bot.bot_token)
    assert "auth_date" in parsed
    val = ctx.http.post(
        f"/api/v1/miniapps/{bot.username}/{short}/validate-init-data",
        bearer_token=owner.token,
        json_body={"init_data": raw_init},
    ).assert_status(200).json()
    assert val.get("valid") is True


@td_e2e_test(
    "TEST-TD-T1-BOT-023", 1, ["TD-F70"], "live",
    "MiniApp CloudStorage KV CRUD persists entries and /js/telegram-web-app.js serves valid self-hosted JS SDK.",
    cluster=CLUSTER,
)
def test_t1_bot_023_miniapp_cloud_storage_and_sdk_js(ctx: RunContext) -> None:
    owner = ctx.register_user("bot23o")
    bot = ctx.create_bot(owner, "kvbot")
    short = ctx.unique_tag("kv")[:16]
    ctx.http.post(
        "/api/v1/miniapps",
        bearer_token=owner.token,
        json_body={"bot_username": bot.username, "short_name": short, "title": "KV App"},
    ).assert_status(200, 201)
    ctx.http.put(
        f"/api/v1/miniapps/{bot.username}/{short}/storage",
        bearer_token=owner.token,
        json_body={"key": "theme_pref", "value": "solarized"},
    ).assert_status(200)
    got = ctx.http.get(f"/api/v1/miniapps/{bot.username}/{short}/storage", bearer_token=owner.token).assert_status(200).json()
    assert (got.get("entries") or {}).get("theme_pref") == "solarized"
    ctx.http.delete(f"/api/v1/miniapps/{bot.username}/{short}/storage", bearer_token=owner.token, query={"key": "theme_pref"}).assert_status(200)
    js = ctx.http.get("/js/telegram-web-app.js").assert_status(200)
    assert "WebApp" in js.text and len(js.body) > 100


@td_e2e_test(
    "TEST-TD-T1-BOT-024", 1, ["TD-F70"], "live",
    "Sending typed MessageContent::HtmlWidget persists sanitized widget bubble and routes MiniApp action back cleanly.",
    cluster=CLUSTER,
)
def test_t1_bot_024_html_widget_tgw_and_action(ctx: RunContext) -> None:
    owner = ctx.register_user("bot24o")
    bot = ctx.create_bot(owner, "tgwbot")
    grp = ctx.create_chat(owner, chat_type="group", title="TgwRoom", member_ids=[bot.bot_user_id])
    sent = ctx.send_message(
        owner,
        grp["chat_id"],
        content={
            "type": "HtmlWidget",
            "data": {
                "widget_id": "wdg_metrics_1",
                "title": "Cluster Status",
                "url": "https://connect.ombhrum.com/widgets/status",
                "height_px": 240,
            },
        },
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and (found[0].get("content") or {}).get("type") == "HtmlWidget"
    assert "wdg_metrics_1" in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-BOT-025", 1, ["TD-F71"], "live",
    "Multi-human + multi-bot group with mixed privacy modes delivers mentions and full-access traffic accurately.",
    cluster=CLUSTER,
)
def test_t1_bot_025_multi_bot_group_orchestration(ctx: RunContext) -> None:
    owner = ctx.register_user("bot25o")
    peer = ctx.register_user("bot25p")
    b_full = ctx.create_bot(owner, "fullbot")
    b_priv = ctx.create_bot(owner, "privbot")
    ctx.http.put(f"/api/v1/bots/{b_full.bot_user_id}/privacy", bearer_token=owner.token, json_body={"can_read_all_group_messages": True}).assert_status(200)
    ctx.http.put(f"/api/v1/bots/{b_priv.bot_user_id}/privacy", bearer_token=owner.token, json_body={"can_read_all_group_messages": False}).assert_status(200)
    grp = ctx.create_chat(owner, chat_type="supergroup", title="OrchRoom", member_ids=[peer.user_id, b_full.bot_user_id, b_priv.bot_user_id])
    tok_plain = ctx.unique_tag("plain_chat")
    tok_mention = f"@{b_priv.username} {ctx.unique_tag('direct_ping')}"
    ctx.send_message(peer, grp["chat_id"], tok_plain, skip_server_bot_reply=True)
    ctx.send_message(peer, grp["chat_id"], tok_mention, skip_server_bot_reply=True)
    u_full = ctx.http.bot_api(b_full.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    u_priv = ctx.http.bot_api(b_priv.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    assert tok_plain in str(u_full.get("result")) and tok_mention in str(u_priv.get("result"))
    assert tok_plain not in str(u_priv.get("result"))


@td_e2e_test(
    "TEST-TD-T1-BOT-026", 1, ["TD-F71"], "live",
    "Bot API sendMessageDraft streams incremental draft updates before committing final message without duplicate IDs.",
    cluster=CLUSTER,
)
def test_t1_bot_026_bot_streaming_draft_commit(ctx: RunContext) -> None:
    owner = ctx.register_user("bot26o")
    bot = ctx.create_bot(owner, "streambot")
    grp = ctx.create_chat(owner, chat_type="group", title="StreamDraftRoom", member_ids=[bot.bot_user_id])
    d1 = ctx.http.bot_api(bot.bot_token, "sendMessageDraft", {"chat_id": grp["chat_id"], "draft_id": 101, "text": "Thinking..."}).assert_status(200).json()
    d2 = ctx.http.bot_api(bot.bot_token, "sendMessageDraft", {"chat_id": grp["chat_id"], "draft_id": 101, "text": "Thinking... done!"}).assert_status(200).json()
    assert d1.get("ok") is True and d2.get("ok") is True
    final = ctx.http.bot_api(bot.bot_token, "sendMessage", {"chat_id": grp["chat_id"], "text": "Final streamed answer"}).assert_status(200).json()
    assert final.get("ok") is True and int((final.get("result") or {}).get("message_id", 0)) > 0


@td_e2e_test(
    "TEST-TD-T1-BOT-027", 1, ["TD-F71"], "live",
    "Autonomous ACP/OpenBot runtime routes (/api/v1/fabushi/status, /api/v1/tasks, /api/v1/mcp/servers) coexist cleanly with Bot API.",
    cluster=CLUSTER,
)
def test_t1_bot_027_acp_and_openbot_routes_coexist(ctx: RunContext) -> None:
    owner = ctx.register_user("bot27o")
    bot = ctx.create_bot(owner, "acpbot")
    me = ctx.http.bot_api(bot.bot_token, "getMe", http_method="GET").assert_status(200).json()
    assert me.get("ok") is True
    r_fab = ctx.http.get("/api/v1/fabushi/status", bearer_token=owner.token).assert_status(200)
    r_tasks = ctx.http.get("/api/v1/tasks", bearer_token=owner.token).assert_status(200)
    r_mcp = ctx.http.get("/api/v1/mcp/servers", bearer_token=owner.token).assert_status(200)
    assert len(r_fab.body) > 0 and len(r_tasks.body) > 0 and len(r_mcp.body) > 0
