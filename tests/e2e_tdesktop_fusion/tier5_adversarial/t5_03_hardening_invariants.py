"""Tier 5 live adversarial tests for P1-6, P1-7, Server T5-FE-03 (NoForwards export), and P2-3/P2-4."""

from __future__ import annotations

import http.server
import socketserver
import threading

from tests.e2e_tdesktop_fusion.harness import RunContext
from tests.e2e_tdesktop_fusion.tier5_adversarial import t5_adversarial_test


@t5_adversarial_test(
    "TEST-TD-T5-BE-P1-06", "P1-6", "P1",
    "Hostile Unicode case-expanding prompts ('İİİİ咖啡bot', 'İİ咖啡机器人') on nl-create never panic the server.",
)
def test_t5_p1_06_unicode_lowercase_no_server_panic(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p16a")
    for prompt in ("İİİİ咖啡bot", "İİ咖啡机器人", "İİİİmini app", "İai机器人"):
        resp = ctx.http.post(
            "/api/v1/botfather/nl-create",
            bearer_token=alice.token,
            json_body={"prompt": prompt},
        )
        assert resp.status in (200, 201, 400), f"Unexpected status {resp.status} for {prompt}: {resp.text}"
    # Server remains healthy and responsive
    ctx.http.get("/health").assert_status(200)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P1-07", "P1-7", "P1",
    "Granular admin rights enforced on edit (REST+WS), pin, invites (list+create+revoke), and topics CRUD.",
)
def test_t5_p1_07_granular_admin_rights_and_invite_listing_enforced(ctx: RunContext) -> None:
    alice = ctx.register_user("t5p17a")
    bob = ctx.register_user("t5p17b")
    eve = ctx.register_user("t5p17e")
    forum = ctx.create_chat(alice, chat_type="supergroup", title="GranularRightsSG", is_forum=True, member_ids=[bob.user_id, eve.user_id])
    cid = forum["chat_id"]

    # Bob is admin with ONLY manage_call (1<<11 = 2048) — NO edit, pin, invite, or manage_topics rights
    ctx.http.put(
        f"/api/v1/chats/{cid}/members/{bob.user_id}",
        bearer_token=alice.token,
        json_body={"role": "admin", "admin_rights": 1 << 11},
    ).assert_status(200)

    alice_msg = ctx.send_message(alice, cid, "Owner announcement")
    inv = ctx.http.post(f"/api/v1/chats/{cid}/invites", bearer_token=alice.token, json_body={"title": "PrivateInv"}).assert_status(201).json()
    tp = ctx.http.post(f"/api/v1/chats/{cid}/topics", bearer_token=alice.token, json_body={"title": "Release"}).assert_status(201).json()

    # Non-admin Eve & under-privileged Admin Bob cannot list/create/revoke invites
    ctx.http.get(f"/api/v1/chats/{cid}/invites", bearer_token=eve.token).assert_status(403)
    ctx.http.get(f"/api/v1/chats/{cid}/invites", bearer_token=bob.token).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{cid}/invites", bearer_token=bob.token, json_body={"title": "Unauth"}).assert_status(403)
    ctx.http.delete(f"/api/v1/chats/{cid}/invites/{inv['invite_id']}", bearer_token=bob.token).assert_status(403)

    # Under-privileged Admin Bob cannot edit owner's message (REST or WS), pin, or manage topics
    ctx.http.put(f"/api/v1/chats/{cid}/messages/{alice_msg['message_id']}", bearer_token=bob.token, json_body={"text": "Hacked"}).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{cid}/pins", bearer_token=bob.token, json_body={"message_id": alice_msg["message_id"]}).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{cid}/topics", bearer_token=bob.token, json_body={"title": "UnauthTopic"}).assert_status(403)
    ctx.http.put(f"/api/v1/chats/{cid}/topics/{tp['topic_id']}", bearer_token=bob.token, json_body={"title": "Renamed"}).assert_status(403)
    ctx.http.delete(f"/api/v1/chats/{cid}/topics/{tp['topic_id']}", bearer_token=bob.token).assert_status(403)

    # WebSocket EditMessage must also reject under-privileged Admin Bob with 403
    with ctx.ws_connect("/api/v1/ws", token=bob.token) as ws:
        ws.send_json({
            "type": "EditMessage",
            "payload": {
                "chat_id": cid,
                "message_id": alice_msg["message_id"],
                "content": {"type": "Text", "data": {"text": "WS Hacked", "entities": []}},
            },
        })
        frame = ws.recv_json(timeout=4.0)
        assert frame.get("type") == "Error" and int((frame.get("payload") or {}).get("code", 0)) == 403


@t5_adversarial_test(
    "TEST-TD-T5-BE-FE03", "T5-FE-03", "P0",
    "Server GET /api/v1/chats/{id}/export rejects chats with no_forwards=true (403 chat_forwards_restricted).",
)
def test_t5_fe03_server_chat_export_blocked_on_no_forwards(ctx: RunContext) -> None:
    alice = ctx.register_user("t5fe03a")
    bob = ctx.register_user("t5fe03b")
    grp = ctx.create_chat(alice, chat_type="supergroup", title="ProtectedExportSG", member_ids=[bob.user_id])
    ctx.send_message(alice, grp["chat_id"], "Protected content do not export")
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}", bearer_token=alice.token, json_body={"no_forwards": True}).assert_status(200)

    r_json = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=bob.token, query={"format": "json"}).assert_status(403).json()
    assert r_json.get("error") == "chat_forwards_restricted"
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=alice.token, query={"format": "html"}).assert_status(403)

    # Disabling no_forwards restores export
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}", bearer_token=alice.token, json_body={"no_forwards": False}).assert_status(200)
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=alice.token, query={"format": "json"}).assert_status(200)


@t5_adversarial_test(
    "TEST-TD-T5-BE-P2-04", "P2-4", "P2",
    "Non-creator admin setting custom_title='Lead' cannot demote another existing Lead admin.",
)
def test_t5_p2_04_lead_title_cannot_demote_peer_admin(ctx: RunContext) -> None:
    owner = ctx.register_user("t5p24o")
    lead_a = ctx.register_user("t5p24a")
    admin_b = ctx.register_user("t5p24b")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="LeadGuardSG", member_ids=[lead_a.user_id, admin_b.user_id])
    cid = grp["chat_id"]

    ctx.http.put(f"/api/v1/chats/{cid}/members/{lead_a.user_id}", bearer_token=owner.token, json_body={"role": "admin", "admin_rights": 0x1F, "custom_title": "Lead"}).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{cid}/members/{admin_b.user_id}", bearer_token=owner.token, json_body={"role": "admin", "admin_rights": 1 << 9, "custom_title": "Helper"}).assert_status(200)

    # Non-creator admin_b updates own title to "Lead" -> MUST NOT demote lead_a!
    ctx.http.put(f"/api/v1/chats/{cid}/members/{admin_b.user_id}", bearer_token=admin_b.token, json_body={"role": "admin", "admin_rights": 1 << 9, "custom_title": "Lead"}).assert_status(200)

    roster = ctx.http.get(f"/api/v1/chats/{cid}/members", bearer_token=owner.token).assert_status(200).json().get("members", [])
    lead_row = next(m for m in roster if int(m["user_id"]) == lead_a.user_id)
    assert lead_row["role"] in ("admin", "administrator") and int(lead_row["admin_rights"]) == 0x1F


@t5_adversarial_test(
    "TEST-TD-T5-BE-P2-03", "P2-3", "P2",
    "Instant View link-preview strips <script> blocks even when preceded by prefix-colliding <scripture> tags.",
)
def test_t5_p2_03_instant_view_prefix_tag_script_strip(ctx: RunContext) -> None:
    open_url = ctx.get_ssrf_open_server_url()
    payload_html = (
        "<!doctype html><html><head><title>SafeArticle</title></head>"
        "<body><article><scripture>VerseOne</scripture>"
        "<script>window.__EVIL_XSS__ = 'PWNED_999';</script>"
        "<p>Clean readable paragraph body text for instant view parsing.</p>"
        "</article></body></html>"
    ).encode("utf-8")

    class _Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(payload_html)))
            self.end_headers()
            self.wfile.write(payload_html)

        def log_message(self, _fmt: str, *_args: object) -> None:
            pass

    with socketserver.TCPServer(("127.0.0.1", 0), _Handler) as httpd:
        port = httpd.server_address[1]
        th = threading.Thread(target=httpd.serve_forever, daemon=True)
        th.start()
        try:
            with RunContext(repo_root=ctx.repo_root, server_url=open_url, turn_secret=ctx.turn_secret) as open_ctx:
                u = open_ctx.register_user("t5ivxss")
                resp = open_ctx.http.get(
                    "/api/v1/iv/fetch",
                    bearer_token=u.token,
                    query={"url": f"http://127.0.0.1:{port}/article"},
                ).assert_status(200).json()
                serialized = str(resp)
                assert "PWNED_999" not in serialized and "__EVIL_XSS__" not in serialized
                assert "Clean readable paragraph" in serialized
        finally:
            httpd.shutdown()
