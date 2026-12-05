"""Unified Fabushi Harness, Canonical `/api/v1/fabushi/*` API, Legacy Prefix Deprecation & CLI Smoke E2E."""

from __future__ import annotations

import os
import sys
import unittest
from pathlib import Path

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from harness import (  # noqa: E402
    CANONICAL_API_PREFIX,
    FabushiE2eHarness,
    assert_deprecation_headers,
    assert_no_deprecation,
)


class TestFabushiHarnessAndCompat(unittest.TestCase):
    harness: FabushiE2eHarness
    user: dict[str, object]

    @classmethod
    def setUpClass(cls) -> None:
        cls.harness = FabushiE2eHarness()
        try:
            cls.harness.start()
        except RuntimeError as exc:
            raise unittest.SkipTest(str(exc)) from exc
        cls.user = cls.harness.register_user("harness")

    @classmethod
    def tearDownClass(cls) -> None:
        cls.harness.stop()

    @property
    def token(self) -> str:
        return str(self.user["token"])

    def test_health_ready_and_status(self) -> None:
        st_h, _, _ = self.harness.http.request("GET", "/health")
        self.assertEqual(st_h, 200)
        st_r, _, _ = self.harness.http.request("GET", "/ready")
        self.assertEqual(st_r, 200)
        st_s, body, _ = self.harness.http.json("GET", "/api/v1/status")
        self.assertEqual(st_s, 200)
        self.assertIsInstance(body, dict)

    def test_canonical_harness_status_overview_and_tools(self) -> None:
        st, health, hdrs = self.harness.http.json("GET", "/api/v1/fabushi/harness/status", token=self.token)
        self.assertEqual(st, 200, f"harness status failed: {health}")
        assert_no_deprecation(hdrs, "/api/v1/fabushi/harness/status")
        self.assertTrue(health.get("healthy"))
        self.assertEqual(health.get("brand"), "Fabushi")
        self.assertEqual(health.get("canonical_api_prefix"), CANONICAL_API_PREFIX)

        st_ov, ov, hdrs_ov = self.harness.http.json("GET", "/api/v1/fabushi/harness/overview", token=self.token)
        self.assertEqual(st_ov, 200, f"harness overview failed: {ov}")
        assert_no_deprecation(hdrs_ov, "/api/v1/fabushi/harness/overview")
        approvals = ov.get("approvals") or {}
        self.assertTrue(approvals.get("single_use_policy_enforced"))
        self.assertTrue(approvals.get("shell_prefix_generalization_blocked"))

        st_t, tools, hdrs_t = self.harness.http.json(
            "GET", "/api/v1/fabushi/harness/tools?q=terminal&limit=5", token=self.token
        )
        self.assertEqual(st_t, 200, f"harness tools failed: {tools}")
        assert_no_deprecation(hdrs_t, "/api/v1/fabushi/harness/tools")
        self.assertGreater(len(tools.get("search_hits") or []), 0)

    def test_canonical_core_capability_routes_and_rpc(self) -> None:
        for path in (
            "/api/v1/fabushi/orchestration/runs",
            "/api/v1/fabushi/worktrees",
            "/api/v1/fabushi/webhooks",
            "/api/v1/fabushi/automations",
            "/api/v1/fabushi/artifacts",
            "/api/v1/fabushi/bots",
        ):
            st, body, hdrs = self.harness.http.json("GET", path, token=self.token)
            self.assertEqual(st, 200, f"canonical route {path} failed: {st} {body}")
            assert_no_deprecation(hdrs, path)

        rpc_payload = {
            "method": "bots.list",
            "params": {},
            "protocol_version": 3,
            "caller_scope": "desktop",
        }
        st_rpc, rpc_body, rpc_hdrs = self.harness.http.json(
            "POST", "/api/v1/fabushi/rpc", rpc_payload, token=self.token
        )
        self.assertEqual(st_rpc, 200, f"canonical rpc failed: {rpc_body}")
        assert_no_deprecation(rpc_hdrs, "/api/v1/fabushi/rpc")

    def test_honest_provider_unavailable_and_explicit_tidy_up(self) -> None:
        st_c, created, _ = self.harness.http.json(
            "POST",
            "/api/v1/fabushi/bots",
            {"name": "FabushiSmokeBot", "agent": "claude"},
            token=self.token,
        )
        self.assertIn(st_c, (200, 201), f"create bot failed: {st_c} {created}")
        bot_id = created.get("id") or (created.get("bot") or {}).get("id")
        self.assertTrue(bot_id, f"missing bot id in {created}")

        if not os.environ.get("FABUSHI_E2E_HAS_LLM_PROVIDER"):
            st_f, unavail, _ = self.harness.http.json(
                "POST",
                f"/api/v1/fabushi/bots/{bot_id}/tidy-up",
                {"force": True},
                token=self.token,
            )
            self.assertEqual(st_f, 503, f"expected honest 503 without LLM provider: {st_f} {unavail}")
            self.assertEqual(unavail.get("outcome"), "unavailable")

        st_d, applied, _ = self.harness.http.json(
            "POST",
            f"/api/v1/fabushi/bots/{bot_id}/tidy-up",
            {"draft": {"learned": ["- 2026-12-04 Fact: Fabushi unified E2E verified."]}},
            token=self.token,
        )
        self.assertEqual(st_d, 200, f"explicit tidy-up draft failed: {st_d} {applied}")
        self.assertEqual(applied.get("outcome"), "applied")

    def test_legacy_prefix_compatibility_and_deprecation_headers(self) -> None:
        for legacy_path in (
            "/api/v1/hermes/status",
            "/api/v1/orca/bots",
            "/api/v1/orca/orchestration/runs",
            "/api/v1/magpie/v1/models",
        ):
            st, body, hdrs = self.harness.http.json("GET", legacy_path, token=self.token)
            self.assertEqual(st, 200, f"legacy compat route {legacy_path} failed: {st} {body}")
            assert_deprecation_headers(hdrs, legacy_path)

    def test_unauthenticated_harness_routes_rejected(self) -> None:
        for path in ("/api/v1/fabushi/harness/status", "/api/v1/fabushi/harness/overview"):
            st, _, _ = self.harness.http.request("GET", path)
            self.assertEqual(st, 401, f"expected 401 for unauthenticated {path}, got {st}")

    def test_cli_help_and_version_smoke(self) -> None:
        res = self.harness.run_cli(["--help"])
        if res is None:
            self.skipTest("fabushi CLI binary not built")
        self.assertEqual(res.returncode, 0, f"fabushi --help failed: {res.stderr}")
        self.assertIn("fabushi", res.stdout.lower())


if __name__ == "__main__":
    unittest.main()
