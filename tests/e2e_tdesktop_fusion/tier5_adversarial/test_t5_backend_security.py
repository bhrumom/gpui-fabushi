"""Aggregated Tier 5 Backend White-Box Adversarial Security Suite."""

from __future__ import annotations

from typing import List

from tests.e2e_tdesktop_fusion.tier5_adversarial import Tier5TestCase, get_tier5_registry

# Import all backend adversarial test modules to register them in TIER5_REGISTRY
from tests.e2e_tdesktop_fusion.tier5_adversarial import t5_01_auth_acls  # noqa: F401
from tests.e2e_tdesktop_fusion.tier5_adversarial import t5_02_bot_privacy_forward  # noqa: F401
from tests.e2e_tdesktop_fusion.tier5_adversarial import t5_03_hardening_invariants  # noqa: F401


def discover_tier5_tests() -> List[Tier5TestCase]:
    """Return all registered Tier 5 backend adversarial tests in deterministic order."""
    return list(get_tier5_registry())
