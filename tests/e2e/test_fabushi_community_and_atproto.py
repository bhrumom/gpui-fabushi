"""Fabushi Community Social & Federated ATProto/Bluesky XRPC Live E2E Smoke Suite."""

from __future__ import annotations

import secrets
import sys
import unittest
from pathlib import Path

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from harness import FabushiE2eHarness  # noqa: E402


class TestFabushiCommunityAndAtproto(unittest.TestCase):
    harness: FabushiE2eHarness
    user: dict[str, object]

    @classmethod
    def setUpClass(cls) -> None:
        cls.harness = FabushiE2eHarness()
        try:
            cls.harness.start()
        except RuntimeError as exc:
            raise unittest.SkipTest(str(exc)) from exc
        cls.user = cls.harness.register_user("community")

    @classmethod
    def tearDownClass(cls) -> None:
        cls.harness.stop()

    @property
    def token(self) -> str:
        return str(self.user["token"])

    def test_community_identities_feed_and_post_roundtrip(self) -> None:
        st_id, ids, _ = self.harness.http.json("GET", "/api/v1/community/identities", token=self.token)
        self.assertEqual(st_id, 200, f"GET /api/v1/community/identities failed: {st_id} {ids}")

        st_feed, feed, _ = self.harness.http.json("GET", "/api/v1/community/feed?limit=10", token=self.token)
        self.assertEqual(st_feed, 200, f"GET /api/v1/community/feed failed: {st_feed} {feed}")

        tag = f"fabushi_{secrets.token_hex(3)}"
        st_comm, created_comm, _ = self.harness.http.json(
            "POST",
            "/api/v1/community/communities",
            {
                "slug": tag,
                "name": f"Fabushi E2E {tag}",
                "description": "Unified community verification smoke community",
                "category": "tech",
            },
            token=self.token,
        )
        self.assertIn(st_comm, (200, 201), f"POST /api/v1/community/communities failed: {st_comm} {created_comm}")

        st_post, created, _ = self.harness.http.json(
            "POST",
            "/api/v1/community/posts",
            {
                "community_slug": tag,
                "title": f"Fabushi E2E Smoke {tag}",
                "body": f"Unified community verification payload {tag}",
                "tags": ["fabushi", "e2e"],
            },
            token=self.token,
        )
        self.assertIn(st_post, (200, 201), f"POST /api/v1/community/posts failed: {st_post} {created}")
        post_id = created.get("post_id") or created.get("id") or (created.get("post") or {}).get("post_id")
        self.assertTrue(post_id, f"missing post_id in created post: {created}")
        st_like, _, _ = self.harness.http.json(
            "POST", f"/api/v1/community/posts/{post_id}/like", {}, token=self.token
        )
        self.assertIn(st_like, (200, 201), f"like post failed: {st_like}")
        st_bm, _, _ = self.harness.http.json(
            "POST", f"/api/v1/community/posts/{post_id}/bookmark", {"folder": "default"}, token=self.token
        )
        self.assertIn(st_bm, (200, 201), f"bookmark post failed: {st_bm}")
        st_cmt, _, _ = self.harness.http.json(
            "POST",
            f"/api/v1/community/posts/{post_id}/comments",
            {"body": f"Reply on {tag}"},
            token=self.token,
        )
        self.assertIn(st_cmt, (200, 201), f"comment post failed: {st_cmt}")

    def test_atproto_xrpc_health_and_search(self) -> None:
        st_h, _, _ = self.harness.http.request("GET", "/xrpc/_health")
        self.assertEqual(st_h, 200, f"GET /xrpc/_health failed: {st_h}")

        st_s, search_body, _ = self.harness.http.json(
            "GET", "/xrpc/app.bsky.feed.searchPosts?q=fabushi&limit=5", token=self.token
        )
        self.assertEqual(st_s, 200, f"XRPC searchPosts failed: {st_s} {search_body}")
        self.assertIsInstance(search_body, dict)


if __name__ == "__main__":
    unittest.main()
