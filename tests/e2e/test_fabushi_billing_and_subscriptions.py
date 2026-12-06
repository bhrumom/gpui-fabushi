"""Fabushi Billing, Subscription, Budgets, Usage Limits & Webhook Security E2E Smoke Suite."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

E2E_DIR = Path(__file__).resolve().parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from harness import FabushiE2eHarness  # noqa: E402


class TestFabushiBillingAndSubscriptions(unittest.TestCase):
    harness: FabushiE2eHarness
    user: dict[str, object]

    @classmethod
    def setUpClass(cls) -> None:
        cls.harness = FabushiE2eHarness()
        try:
            cls.harness.start()
        except RuntimeError as exc:
            raise unittest.SkipTest(str(exc)) from exc
        cls.user = cls.harness.register_user("billing")

    @classmethod
    def tearDownClass(cls) -> None:
        cls.harness.stop()

    @property
    def token(self) -> str:
        return str(self.user["token"])

    def test_billing_plans_catalog(self) -> None:
        st, body, _ = self.harness.http.json("GET", "/api/v1/billing/plans", token=self.token)
        self.assertEqual(st, 200, f"GET /api/v1/billing/plans failed: {st} {body}")
        self.assertIsInstance(body, dict)
        plans = body.get("plans") or body.get("tiers") or []
        self.assertGreater(len(plans), 0, f"expected non-empty plan catalog: {body}")

    def test_billing_summary_and_usage_limits(self) -> None:
        st_s, summary, _ = self.harness.http.json("GET", "/api/v1/billing/summary", token=self.token)
        self.assertEqual(st_s, 200, f"GET /api/v1/billing/summary failed: {st_s} {summary}")
        self.assertIsInstance(summary, dict)

        st_u, limits, _ = self.harness.http.json("GET", "/api/v1/billing/usage/limits", token=self.token)
        self.assertEqual(st_u, 200, f"GET /api/v1/billing/usage/limits failed: {st_u} {limits}")
        self.assertIsInstance(limits, dict)

    def test_billing_budget_lifecycle(self) -> None:
        st_l, initial, _ = self.harness.http.json("GET", "/api/v1/billing/budgets", token=self.token)
        self.assertEqual(st_l, 200, f"GET /api/v1/billing/budgets failed: {st_l} {initial}")

        st_c, created, _ = self.harness.http.json(
            "POST",
            "/api/v1/billing/budgets",
            {
                "name": "Fabushi E2E Monthly Cap",
                "audience_type": "workspace",
                "monthly_limit_micros": 10_000_000,
                "enabled": True,
            },
            token=self.token,
        )
        self.assertIn(st_c, (200, 201), f"POST /api/v1/billing/budgets failed: {st_c} {created}")
        budget_id = (
            created.get("policy_id")
            or created.get("id")
            or (created.get("budget") or {}).get("policy_id")
            or (created.get("budget") or {}).get("id")
        )
        self.assertTrue(budget_id, f"missing policy_id/id in created budget: {created}")
        st_d, _, _ = self.harness.http.request(
            "DELETE", f"/api/v1/billing/budgets/{budget_id}", token=self.token
        )
        self.assertIn(st_d, (200, 204), f"DELETE budget {budget_id} failed: {st_d}")

    def test_billing_unauthenticated_and_forged_webhooks_rejected(self) -> None:
        st_unauth, _, _ = self.harness.http.request("GET", "/api/v1/billing/summary")
        self.assertEqual(st_unauth, 401)

        # Forged Stripe / Alipay / WeChat webhooks and invalid IAP receipts must fail closed (4xx/503).
        st_stripe, _, _ = self.harness.http.json(
            "POST",
            "/api/v1/billing/webhooks/stripe",
            {"id": "evt_forged", "type": "checkout.session.completed"},
            headers={"Stripe-Signature": "t=0,v1=deadbeef"},
        )
        self.assertIn(st_stripe, (400, 401, 403, 503), f"forged Stripe webhook accepted: {st_stripe}")

        st_iap, _, _ = self.harness.http.json(
            "POST",
            "/api/v1/billing/iap/verify",
            {"platform": "apple", "receipt_data": "not-a-valid-receipt"},
            token=self.token,
        )
        self.assertIn(st_iap, (400, 401, 403, 422, 503), f"invalid IAP receipt accepted: {st_iap}")


if __name__ == "__main__":
    unittest.main()
