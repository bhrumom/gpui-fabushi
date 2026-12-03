"""Tier 5 white-box adversarial test package (strictly isolated from Tiers 1-4 registry)."""

from __future__ import annotations

import dataclasses
from typing import Callable, Dict, List, Sequence

from tests.e2e_tdesktop_fusion.harness import RunContext


@dataclasses.dataclass(frozen=True)
class Tier5TestCase:
    test_id: str
    finding_id: str
    severity: str
    description: str
    fn: Callable[[RunContext], None]
    module: str


TIER5_REGISTRY: List[Tier5TestCase] = []
_TIER5_BY_ID: Dict[str, Tier5TestCase] = {}


def t5_adversarial_test(
    test_id: str,
    finding_id: str,
    severity: str,
    description: str,
) -> Callable[[Callable[[RunContext], None]], Callable[[RunContext], None]]:
    def _wrap(fn: Callable[[RunContext], None]) -> Callable[[RunContext], None]:
        if test_id in _TIER5_BY_ID:
            raise ValueError(f"Duplicate Tier 5 test ID: {test_id}")
        tc = Tier5TestCase(
            test_id=test_id,
            finding_id=finding_id,
            severity=severity,
            description=description,
            fn=fn,
            module=fn.__module__,
        )
        TIER5_REGISTRY.append(tc)
        _TIER5_BY_ID[test_id] = tc
        return fn

    return _wrap


def get_tier5_registry() -> Sequence[Tier5TestCase]:
    return tuple(TIER5_REGISTRY)
