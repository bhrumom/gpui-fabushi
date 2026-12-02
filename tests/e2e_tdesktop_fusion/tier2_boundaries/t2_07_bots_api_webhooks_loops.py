"""Tier 2 Module 7 — Bot Profile Redaction, Auth/409 Webhook Guard, Webhook SSRF, Privacy Mode, Anti-Loop max_hops & MiniApp Security (14 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, WsHandshakeError, td_e2e_test
from ..harness.oracles import is_ssrf_blocked_url, tamper_miniapp_init_data


@td_e2e_test(
    "TEST-TD-T2-BOT-001", 2, ["TD-F63"], "live",
    "GET /api/v1/bots/profile/{target} requested by non-owner strips private fields (bot_token, ai_persona, webhook_secret).",
)
def test_t2_bot_001_profile_strips_private_secrets_for_non_owner(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b01o")
    stranger = ctx.register_user("t2b01s")
    secret_persona = f"PRIVATE_SYSTEM_PROMPT_{ctx.unique_tag('sec')}"
    created = ctx.http.post(
        "/api/v1/bots",
        bearer_token=owner.token,
        json_body={
            "display_name": "SecretBot",
            "username": f"sec_{ctx.unique_tag('b')[:8]}_bot",
            "ai_persona": secret_persona,
        },
    ).assert_status(200, 201).json()
    b_uname = (created.get("bot") or {}).get("username")
    tok = str(created.get("bot_token", ""))
    prof = ctx.http.get(f"/api/v1/bots/profile/{b_uname}", bearer_token=stranger.token).assert_status(200).json()
    raw = str(prof)
    assert secret_persona not in raw and tok not in raw


@td_e2e_test(
    "TEST-TD-T2-BOT-002", 2, ["TD-F64"], "live",
    "Invalid bot username returns 400, duplicate bot username returns 409, and non-owner token rotation returns 403.",
)
def test_t2_bot_002_bot_create_validation_and_owner_acl(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b02o")
    other = ctx.register_user("t2b02x")
    ctx.http.post(
        "/api/v1/bots",
        bearer_token=owner.token,
        json_body={"display_name": "BadName", "username": "missing_suffix_name"},
    ).assert_status(400)
    bot = ctx.create_bot(owner, "dupbot")
    ctx.http.post(
        "/api/v1/bots",
        bearer_token=other.token,
        json_body={"display_name": "Clone", "username": bot.username},
    ).assert_status(400, 409)
    ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/rotate-token", bearer_token=other.token, json_body={}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-BOT-003", 2, ["TD-F65"], "live",
    "Invalid Bot API token returns 401 on path and Authorization: Bot header, and unknown method returns 404.",
)
def test_t2_bot_003_bot_api_invalid_token_401_and_unknown_method_404(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b03o")
    bot = ctx.create_bot(owner, "errbot")
    r_bad_path = ctx.http.bot_api("600001:AAdeadbeefdeadbeefdeadbeefdeadbeef", "getMe", style="split").assert_status(401).json()
    assert r_bad_path.get("ok") is False and int(r_bad_path.get("error_code", 0)) == 401
    r_bad_hdr = ctx.http.bot_api("600001:AAdeadbeefdeadbeefdeadbeefdeadbeef", "getMe", style="header").assert_status(401).json()
    assert r_bad_hdr.get("ok") is False
    r_unk = ctx.http.bot_api(bot.bot_token, "nonExistentMethodXYZ", {}).assert_status(404).json()
    assert r_unk.get("ok") is False and int(r_unk.get("error_code", 0)) == 404


@td_e2e_test(
    "TEST-TD-T2-BOT-004", 2, ["TD-F66"], "live",
    "EC-10: Calling getUpdates while an active webhook is configured MUST return HTTP 409 Conflict until deleteWebhook clears it.",
    edge_case="EC-10",
)
def test_t2_bot_004_get_updates_409_when_webhook_active_ec10(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b04o")
    bot = ctx.create_bot(owner, "wh409")
    ctx.http.bot_api(bot.bot_token, "setWebhook", {"url": "https://example.com/bot-webhook-409"}).assert_status(200)
    r_conflict = ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 1})
    assert r_conflict.status == 409, f"Expected 409 Conflict on getUpdates with active webhook, got {r_conflict.status}: {r_conflict.text[:200]}"
    body = r_conflict.json()
    assert body.get("ok") is False and int(body.get("error_code", 0)) == 409
    ctx.http.bot_api(bot.bot_token, "deleteWebhook", {}).assert_status(200)
    r_ok = ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 0}).assert_status(200).json()
    assert r_ok.get("ok") is True


@td_e2e_test(
    "TEST-TD-T2-BOT-005", 2, ["TD-F66"], "live",
    "EC-15: setWebhook strictly rejects SSRF private/loopback/metadata/IPv6 URLs with 400/403.",
    edge_case="EC-15",
)
def test_t2_bot_005_set_webhook_ssrf_blocked_ec15(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b05o")
    bot = ctx.create_bot(owner, "ssrfbot")
    ssrf_targets = (
        "http://127.0.0.1:9999/hook",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.1/hook",
        "http://[::1]/hook",
        "http://0.0.0.0/hook",
        "http://0177.0.0.1/hook",
        "http://127.1/hook",
    )
    for url in ssrf_targets:
        assert is_ssrf_blocked_url(url)[0] is True
        r = ctx.http.bot_api(bot.bot_token, "setWebhook", {"url": url})
        assert r.status in (400, 403), f"CRITICAL SSRF BYPASS: setWebhook accepted {url} with HTTP {r.status}!"


@td_e2e_test(
    "TEST-TD-T2-BOT-006", 2, ["TD-F66"], "live",
    "Bot WebSocket /api/v1/bots/ws rejects invalid token with 401 and drops active socket immediately on token rotation.",
)
def test_t2_bot_006_bot_ws_invalid_token_and_rotation_drop(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b06o")
    bot = ctx.create_bot(owner, "wsrot")
    rejected_status = 0
    try:
        with ctx.ws_connect("/api/v1/bots/ws", query={"token": "600001:AAinvalidtoken00000000000000000000"}):
            pass
    except WsHandshakeError as exc:
        rejected_status = exc.status
    assert rejected_status == 401, f"Expected 401 on invalid Bot WS token, got {rejected_status}"
    with ctx.ws_connect("/api/v1/bots/ws", query={"token": bot.bot_token}) as bws:
        ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/rotate-token", bearer_token=owner.token, json_body={}).assert_status(200)
        assert bws.expect_closed(timeout=4.0), "Bot WS must disconnect immediately after token rotation"


@td_e2e_test(
    "TEST-TD-T2-BOT-007", 2, ["TD-F67"], "live",
    "Forged callback from non-member returns 403/404 and valid callback MUST NEVER leak raw callback_data as chat text.",
)
def test_t2_bot_007_callback_acl_and_no_plain_text_leak(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b07o")
    outsider = ctx.register_user("t2b07x")
    bot = ctx.create_bot(owner, "cbsec")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    ctx.http.post(f"/api/v1/bots/{bot.bot_user_id}/allow-send-message", bearer_token=owner.token).assert_status(200)
    cb_secret = f"cb_secret_{ctx.unique_tag('k')}"
    sent = ctx.http.bot_api(
        bot.bot_token,
        "sendMessage",
        {
            "chat_id": dm["chat_id"],
            "text": "Tap button",
            "reply_markup": {"inline_keyboard": [[{"text": "Run", "callback_data": cb_secret}]]},
        },
    ).assert_status(200).json()
    mid = int((sent.get("result") or {}).get("message_id", 0))
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/callback", bearer_token=outsider.token, json_body={"message_id": mid, "callback_data": cb_secret}).assert_status(403, 404)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/callback", bearer_token=owner.token, json_body={"message_id": mid, "callback_data": cb_secret}).assert_status(200)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    assert all(m.get("text") != cb_secret for m in hist.get("messages", [])), "Callback leaked raw callback_data as chat message!"


@td_e2e_test(
    "TEST-TD-T2-BOT-008", 2, ["TD-F68"], "live",
    "setMyCommands rejects invalid uppercase, whitespace, or >32-char command identifiers with 400.",
)
def test_t2_bot_008_invalid_slash_commands_400(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b08o")
    bot = ctx.create_bot(owner, "badcmd")
    for bad_cmd in ("Start", "my cmd", "a" * 35):
        r = ctx.http.bot_api(bot.bot_token, "setMyCommands", {"commands": [{"command": bad_cmd, "description": "Bad"}]})
        assert r.status == 400 and r.json().get("ok") is False, f"Invalid command {bad_cmd!r} got HTTP {r.status}"
    got = ctx.http.bot_api(bot.bot_token, "getMyCommands", {}).assert_status(200).json()
    assert got.get("ok") is True and len(got.get("result") or []) == 0


@td_e2e_test(
    "TEST-TD-T2-BOT-009", 2, ["TD-F69"], "live",
    "answerInlineQuery rejects unknown/expired inline_query_id with 400 and empty inline search fails gracefully without 5xx.",
)
def test_t2_bot_009_inline_query_invalid_id_400(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b09o")
    bot = ctx.create_bot(owner, "badin")
    r = ctx.http.bot_api(bot.bot_token, "answerInlineQuery", {"inline_query_id": "iq_nonexistent_999", "results": []})
    assert r.status in (400, 404) and r.json().get("ok") is False
    r2 = ctx.http.get("/api/v1/bots/inline-query", bearer_token=owner.token, query={"bot_username": "nonexistent_ghost_bot", "query": "hi"})
    assert r2.status in (200, 404) and r2.status != 500


@td_e2e_test(
    "TEST-TD-T2-BOT-010", 2, ["TD-F70"], "live",
    "MiniApp validate-init-data rejects 1-byte tampered HMAC-SHA256 hash cleanly (401 or valid=false).",
)
def test_t2_bot_010_miniapp_tampered_init_data_rejected(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b10o")
    bot = ctx.create_bot(owner, "tampbot")
    short = ctx.unique_tag("tp")[:16]
    ctx.http.post("/api/v1/miniapps", bearer_token=owner.token, json_body={"bot_username": bot.username, "short_name": short, "title": "TamperApp"}).assert_status(200, 201)
    launch = ctx.http.post(f"/api/v1/miniapps/{bot.username}/{short}/launch", bearer_token=owner.token, json_body={}).assert_status(200).json()
    raw_init = str((launch.get("init_data") or {}).get("raw_query_string") or "")
    tampered = tamper_miniapp_init_data(raw_init)
    assert tampered != raw_init
    r = ctx.http.post(f"/api/v1/miniapps/{bot.username}/{short}/validate-init-data", bearer_token=owner.token, json_body={"init_data": tampered})
    assert r.status == 401 or (r.status == 200 and r.json().get("valid") is False), f"Tampered initData accepted: {r.status} {r.text[:200]}"


@td_e2e_test(
    "TEST-TD-T2-BOT-011", 2, ["TD-F70"], "live",
    "MiniApp registration and HtmlWidget reject unsafe URIs (javascript:, file://, data:text/html) with 400.",
)
def test_t2_bot_011_miniapp_and_widget_unsafe_uri_400(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b11o")
    bot = ctx.create_bot(owner, "xssbot")
    grp = ctx.create_chat(owner, chat_type="group", title="XssWidgetRoom", member_ids=[bot.bot_user_id])
    for bad_uri in ("javascript:alert(1)", "file:///etc/passwd", "data:text/html,<script>alert(1)</script>"):
        r1 = ctx.http.post(
            "/api/v1/miniapps",
            bearer_token=owner.token,
            json_body={"bot_username": bot.username, "short_name": ctx.unique_tag("u")[:14], "title": "Bad", "web_url": bad_uri},
        )
        assert r1.status == 400, f"MiniApp accepted unsafe URI {bad_uri}: HTTP {r1.status}"
        r2 = ctx.http.post(
            f"/api/v1/chats/{grp['chat_id']}/messages",
            bearer_token=owner.token,
            json_body={"content": {"type": "HtmlWidget", "data": {"widget_id": "bad", "title": "XSS", "url": bad_uri}}},
        )
        assert r2.status == 400, f"HtmlWidget accepted unsafe URI {bad_uri}: HTTP {r2.status}"


@td_e2e_test(
    "TEST-TD-T2-BOT-012", 2, ["TD-F71", "TD-F66", "TD-F68"], "live",
    "EC-12: Bot with privacy mode (can_read_all_group_messages=false) receives @mentions, /cmd@bot, and replies to self, NEVER plain group chatter.",
    edge_case="EC-12",
)
def test_t2_bot_012_bot_privacy_mode_strict_filtering_ec12(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b12o")
    peer = ctx.register_user("t2b12p")
    bot = ctx.create_bot(owner, "privmod")
    ctx.http.put(f"/api/v1/bots/{bot.bot_user_id}/privacy", bearer_token=owner.token, json_body={"can_read_all_group_messages": False}).assert_status(200)
    grp = ctx.create_chat(owner, chat_type="supergroup", title="PrivModeGroup", member_ids=[peer.user_id, bot.bot_user_id])
    b_msg = ctx.http.bot_api(bot.bot_token, "sendMessage", {"chat_id": grp["chat_id"], "text": "bot anchor"}).assert_status(200).json()
    b_mid = int((b_msg.get("result") or {}).get("message_id", 0))
    plain_tok = ctx.unique_tag("secret_chatter")
    mention_tok = f"@{bot.username} {ctx.unique_tag('mention_ok')}"
    cmd_tok = f"/ping@{bot.username}"
    reply_tok = ctx.unique_tag("reply_ok")
    ctx.send_message(peer, grp["chat_id"], plain_tok, skip_server_bot_reply=True)
    ctx.send_message(peer, grp["chat_id"], mention_tok, skip_server_bot_reply=True)
    ctx.send_message(peer, grp["chat_id"], cmd_tok, skip_server_bot_reply=True)
    ctx.send_message(peer, grp["chat_id"], reply_tok, reply_to=b_mid, skip_server_bot_reply=True)
    upds = ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    raw = str(upds.get("result") or [])
    assert plain_tok not in raw, "PRIVACY MODE LEAK: bot received unaddressed plain group message!"
    assert mention_tok in raw and cmd_tok in raw and reply_tok in raw


@td_e2e_test(
    "TEST-TD-T2-BOT-013", 2, ["TD-F71"], "live",
    "EC-11: Multi-bot group cross-mentions halt cleanly at anti-bot-loop max_hops cap without unbounded recursion.",
    edge_case="EC-11",
)
def test_t2_bot_013_multi_bot_anti_loop_max_hops_ec11(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b13o")
    b1 = ctx.create_bot(owner, "loopa")
    b2 = ctx.create_bot(owner, "loopb")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="AntiLoopRoom", member_ids=[b1.bot_user_id, b2.bot_user_id])
    # Bot-to-bot DM is always 403, and group bot-to-bot chaining must respect max_hops
    r_dm = ctx.http.bot_api(b1.bot_token, "sendMessage", {"chat_id": b2.bot_user_id, "text": "ping bot2"})
    assert r_dm.status == 403
    sent_count = 0
    loop_capped = False
    cap_status = 0
    for hop in range(12):
        tok_sender = b1.bot_token if hop % 2 == 0 else b2.bot_token
        target_uname = b2.username if hop % 2 == 0 else b1.username
        r = ctx.http.bot_api(tok_sender, "sendMessage", {"chat_id": grp["chat_id"], "text": f"@{target_uname} hop {hop}"})
        if r.status == 200 and r.json().get("ok") is True:
            sent_count += 1
        elif r.status in (400, 403, 429):
            loop_capped = True
            cap_status = r.status
            break
    assert loop_capped is True and cap_status in (400, 403, 429), (
        f"EC-11 anti-bot-loop max_hops NEVER rejected bot-to-bot chaining across 12 hops (sent_count={sent_count})!"
    )
    assert 1 <= sent_count < 12, f"Expected max_hops cap strictly below 12 iterations, got sent_count={sent_count}"
    time.sleep(0.3)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    assert len(hist.get("messages", [])) == sent_count, (
        f"Expected exactly {sent_count} persisted messages before max_hops cap, got {len(hist.get('messages', []))}"
    )


@td_e2e_test(
    "TEST-TD-T2-BOT-014", 2, ["TD-F71"], "live",
    "Autonomous agent turn without configured LLM provider fails explicitly rather than fabricating canned fake reply text.",
)
def test_t2_bot_014_no_fabricated_agent_reply_without_provider(ctx: RunContext) -> None:
    owner = ctx.register_user("t2b14o")
    bot = ctx.create_bot(owner, "nofake")
    dm = ctx.create_chat(owner, chat_type="direct", peer_user_id=bot.bot_user_id)
    prompt_txt = f"Explain quantum gravity without a provider {ctx.unique_tag('np')}"
    prompt_msg = ctx.send_message(owner, dm["chat_id"], prompt_txt, skip_server_bot_reply=False)
    time.sleep(0.4)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=owner.token).assert_status(200).json()
    msgs = hist.get("messages", [])
    owner_msgs = [m for m in msgs if int(m.get("sender_id") or 0) == owner.user_id and prompt_txt in str(m.get("text", ""))]
    bot_replies = [
        m for m in msgs
        if int(m.get("sender_id") or 0) == bot.bot_user_id
        and int(m.get("message_id") or m.get("id") or 0) > prompt_msg["message_id"]
    ]
    assert len(owner_msgs) == 1, f"Owner prompt missing from DM history: {msgs}"
    for rep in bot_replies:
        txt = str(rep.get("text", "")).lower()
        assert "mock response" not in txt and "[fake" not in txt and "canned reply" not in txt, (
            f"Bot fabricated canned/mock reply text without LLM provider: {rep}"
        )
        assert any(kw in txt for kw in ("error", "provider", "config", "unavail", "fail", "配置", "失败")), (
            f"Unconfigured bot reply did not report an explicit error/unconfigured status: {rep}"
        )
    # Prompt must be delivered to bot's own getUpdates queue so an external runtime can handle it honestly
    upds = ctx.http.bot_api(bot.bot_token, "getUpdates", {"timeout": 1}).assert_status(200).json()
    assert prompt_txt in str(upds.get("result") or []), f"Bot never received DM prompt in getUpdates: {upds}"
