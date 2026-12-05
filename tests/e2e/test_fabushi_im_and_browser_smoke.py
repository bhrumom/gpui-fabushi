"""Fabushi Core IM, Media Access Isolation, Search & Browser/Computer Security Smoke E2E Suite."""

from __future__ import annotations

import secrets
import sys
import unittest
from pathlib import Path

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from _e2e_telegram_flows import make_png_2x2  # noqa: E402
from harness import FabushiE2eHarness  # noqa: E402


class TestFabushiImAndBrowserSmoke(unittest.TestCase):
    harness: FabushiE2eHarness
    alice: dict[str, object]
    bob: dict[str, object]
    outsider: dict[str, object]

    @classmethod
    def setUpClass(cls) -> None:
        cls.harness = FabushiE2eHarness()
        try:
            cls.harness.start()
        except RuntimeError as exc:
            raise unittest.SkipTest(str(exc)) from exc
        cls.alice = cls.harness.register_user("alice")
        cls.bob = cls.harness.register_user("bob")
        cls.outsider = cls.harness.register_user("outsider")

    @classmethod
    def tearDownClass(cls) -> None:
        cls.harness.stop()

    def test_group_messaging_media_and_member_isolation(self) -> None:
        alice_tok = str(self.alice["token"])
        bob_tok = str(self.bob["token"])
        out_tok = str(self.outsider["token"])
        bob_uid = self.bob["user_id"]

        st_g, group, _ = self.harness.http.json(
            "POST",
            "/api/v1/chats",
            {"title": "Fabushi E2E Group", "kind": "group", "member_ids": [bob_uid]},
            token=alice_tok,
        )
        self.assertIn(st_g, (200, 201), f"create group failed: {st_g} {group}")
        chat_id = group.get("chat_id") or (group.get("chat") or {}).get("chat_id")
        self.assertTrue(chat_id, f"missing chat_id in {group}")

        marker = f"FabushiMsg_{secrets.token_hex(4)}"
        st_m, msg, _ = self.harness.http.json(
            "POST", f"/api/v1/chats/{chat_id}/messages", {"text": marker}, token=alice_tok
        )
        self.assertIn(st_m, (200, 201), f"send message failed: {st_m} {msg}")

        # Member Bob can read chats and search; outsider cannot leak private group message.
        st_chats, chats_body, _ = self.harness.http.json("GET", "/api/v1/chats", token=bob_tok)
        self.assertEqual(st_chats, 200, f"GET /api/v1/chats failed: {st_chats} {chats_body}")

        st_out, out_search, _ = self.harness.http.json("GET", f"/api/v1/search?q={marker}", token=out_tok)
        self.assertEqual(st_out, 200, f"outsider search failed: {st_out} {out_search}")
        self.assertEqual(out_search.get("total", 0), 0, f"outsider leaked private chat message: {out_search}")

        # Media upload + member range download + outsider 403 isolation.
        png = make_png_2x2()
        st_i, init, _ = self.harness.http.json(
            "POST",
            "/api/v1/media/upload/init",
            {"filename": "fabushi.png", "size_bytes": len(png), "chunk_size": 1024},
            token=alice_tok,
        )
        self.assertIn(st_i, (200, 201), f"media init failed: {st_i} {init}")
        uid = init["upload_id"]
        st_p, _, _ = self.harness.http.request(
            "PUT", f"/api/v1/media/upload/{uid}/part/0", body=png, token=alice_tok
        )
        self.assertEqual(st_p, 200)
        st_c, comp, _ = self.harness.http.json(
            "POST",
            f"/api/v1/media/upload/{uid}/complete",
            {"filename": "fabushi.png", "mime_type": "image/png", "chat_id": chat_id},
            token=alice_tok,
        )
        self.assertEqual(st_c, 200, f"media complete failed: {st_c} {comp}")
        file_id = comp["file_id"]

        st_dl, _, chunk = self.harness.http.request(
            "GET", f"/api/v1/media/{file_id}", headers={"Range": "bytes=0-15"}, token=bob_tok
        )
        self.assertEqual(st_dl, 206)
        self.assertEqual(chunk, png[:16])

        st_deny, _, _ = self.harness.http.request("GET", f"/api/v1/media/{file_id}", token=out_tok)
        self.assertEqual(st_deny, 403, f"outsider must receive 403 for private media, got {st_deny}")

    def test_browser_tool_catalog_and_computer_auth_boundary(self) -> None:
        alice_tok = str(self.alice["token"])
        st, body, _ = self.harness.http.json(
            "GET", "/api/v1/fabushi/harness/tools?q=browser&limit=5", token=alice_tok
        )
        self.assertEqual(st, 200, f"browser tool discovery failed: {st} {body}")
        self.assertIsInstance(body.get("search_hits"), list)

        st_unauth, _, _ = self.harness.http.request("GET", "/api/v1/computers")
        self.assertEqual(st_unauth, 401, f"expected 401 on unauthenticated /api/v1/computers, got {st_unauth}")


if __name__ == "__main__":
    unittest.main()
