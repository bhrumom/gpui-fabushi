"""Deterministic test registry and strict metadata validator for OC-E2E."""

from __future__ import annotations

import dataclasses
import importlib
import re
import sys
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

sys.dont_write_bytecode = True

from .config import (
    ALL_FEATURES,
    SUITE_ROOT,
    TIER_MODULES,
    VALID_MODES,
    VALID_TIERS,
)

TIER1_ID_RE = re.compile(r"^T1-OCF(0[1-9]|[12][0-9]|3[0-6])-\d{2}$")
TIER2_ID_RE = re.compile(r"^T2-OCF(0[1-9]|[12][0-9]|3[0-6])-\d{2}$")
TIER3_ID_RE = re.compile(r"^T3-OCXF-\d{2}$")
TIER4_ID_RE = re.compile(r"^T4-OCSC-\d{2}$")

_ALL_FEATURES_SET = frozenset(ALL_FEATURES)
_VALID_TIERS_SET = frozenset(VALID_TIERS)
_VALID_MODES_SET = frozenset(VALID_MODES)

_REGISTRY: Dict[str, "OcTestCase"] = {}


@dataclasses.dataclass(frozen=True)
class OcTestCase:
    """Immutable metadata record for a registered OC-E2E test case."""

    test_id: str
    tier: int
    features: Tuple[str, ...]
    mode: str
    description: str
    func: Callable[..., Any]
    module: str
    qualname: str
    scenario_tag: Optional[str] = None
    edge_case: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            "test_id": self.test_id,
            "tier": self.tier,
            "features": list(self.features),
            "mode": self.mode,
            "description": self.description,
            "module": self.module,
            "qualname": self.qualname,
            "scenario_tag": self.scenario_tag,
            "edge_case": self.edge_case,
        }


def validate_test_id_for_tier(test_id: str, tier: int, features: Tuple[str, ...]) -> None:
    """Validate strict OC-E2E test ID regex and primary-feature alignment."""
    if not isinstance(test_id, str) or not test_id:
        raise ValueError(f"test_id must be a non-empty string, got {test_id!r}")
    if tier == 1:
        m = TIER1_ID_RE.fullmatch(test_id)
        if m is None:
            raise ValueError(
                f"Tier 1 test_id {test_id!r} must match ^T1-OCF(0[1-9]|[12][0-9]|3[0-6])-\\d{{2}}$"
            )
        expected_primary = f"OC-F{m.group(1)}"
        if not features or features[0] != expected_primary:
            raise ValueError(
                f"Tier 1 test {test_id!r} primary feature must be {expected_primary!r}, got {features!r}"
            )
    elif tier == 2:
        m = TIER2_ID_RE.fullmatch(test_id)
        if m is None:
            raise ValueError(
                f"Tier 2 test_id {test_id!r} must match ^T2-OCF(0[1-9]|[12][0-9]|3[0-6])-\\d{{2}}$"
            )
        expected_primary = f"OC-F{m.group(1)}"
        if not features or features[0] != expected_primary:
            raise ValueError(
                f"Tier 2 test {test_id!r} primary feature must be {expected_primary!r}, got {features!r}"
            )
    elif tier == 3:
        if TIER3_ID_RE.fullmatch(test_id) is None:
            raise ValueError(f"Tier 3 test_id {test_id!r} must match ^T3-OCXF-\\d{{2}}$")
        if len(features) < 2:
            raise ValueError(
                f"Tier 3 test {test_id!r} must cover >= 2 features, got {features!r}"
            )
    elif tier == 4:
        if TIER4_ID_RE.fullmatch(test_id) is None:
            raise ValueError(f"Tier 4 test_id {test_id!r} must match ^T4-OCSC-\\d{{2}}$")
        if len(features) < 3:
            raise ValueError(
                f"Tier 4 test {test_id!r} must cover >= 3 features, got {features!r}"
            )
    else:
        raise ValueError(f"Unsupported tier {tier!r}; valid tiers are {VALID_TIERS}")


def oc_e2e_test(
    test_id: str,
    tier: int,
    features: Sequence[str],
    mode: str,
    description: str,
    *,
    scenario_tag: Optional[str] = None,
    edge_case: Optional[str] = None,
) -> Callable[[Callable[..., Any]], Callable[..., Any]]:
    """Register an opaque-box OC-E2E test case with strict import-time validation."""
    if tier not in _VALID_TIERS_SET:
        raise ValueError(f"Invalid tier {tier!r} on {test_id!r}; expected one of {VALID_TIERS}")
    if mode not in _VALID_MODES_SET:
        raise ValueError(f"Invalid mode {mode!r} on {test_id!r}; expected one of {VALID_MODES}")
    if not isinstance(description, str) or len(description.strip()) < 10:
        raise ValueError(
            f"Description on {test_id!r} must be a non-empty string (>= 10 chars)"
        )
    if isinstance(features, (str, bytes)) or not features:
        raise ValueError(f"features on {test_id!r} must be a non-empty sequence of OC-Fxx IDs")

    dedup_features: List[str] = []
    for feat in features:
        if feat not in _ALL_FEATURES_SET:
            raise ValueError(f"Unknown feature ID {feat!r} on {test_id!r}")
        if feat not in dedup_features:
            dedup_features.append(feat)
    feat_tuple = tuple(dedup_features)

    validate_test_id_for_tier(test_id, tier, feat_tuple)

    if scenario_tag is not None and (not isinstance(scenario_tag, str) or not scenario_tag.strip()):
        raise ValueError(f"scenario_tag on {test_id!r} must be None or non-empty str")
    if edge_case is not None and (not isinstance(edge_case, str) or not edge_case.strip()):
        raise ValueError(f"edge_case on {test_id!r} must be None or non-empty str")

    def _decorator(fn: Callable[..., Any]) -> Callable[..., Any]:
        if test_id in _REGISTRY:
            existing = _REGISTRY[test_id]
            if existing.func is fn:
                return fn
            raise ValueError(
                f"Duplicate OC-E2E test_id {test_id!r} ({existing.module}.{existing.qualname} "
                f"vs {fn.__module__}.{fn.__qualname__})"
            )
        tc = OcTestCase(
            test_id=test_id,
            tier=tier,
            features=feat_tuple,
            mode=mode,
            description=description.strip(),
            func=fn,
            module=fn.__module__,
            qualname=fn.__qualname__,
            scenario_tag=scenario_tag.strip() if scenario_tag else None,
            edge_case=edge_case.strip() if edge_case else None,
        )
        _REGISTRY[test_id] = tc
        setattr(fn, "_oc_e2e_test_case", tc)
        return fn

    return _decorator


def get_registered_tests() -> List[OcTestCase]:
    """Return all currently registered tests sorted deterministically by (tier, test_id)."""
    return sorted(_REGISTRY.values(), key=lambda tc: (tc.tier, tc.test_id))


def discover_all_tests(*, require_all_modules: bool = False) -> List[OcTestCase]:
    """Import all present tier modules deterministically and return sorted test cases."""
    missing: List[str] = []
    for mod_short in TIER_MODULES:
        mod_file = SUITE_ROOT / f"{mod_short}.py"
        mod_pkg = SUITE_ROOT / mod_short / "__init__.py"
        if not mod_file.is_file() and not mod_pkg.is_file():
            missing.append(mod_short)
            continue
        full_name = f"tests.e2e_opencode_rune.{mod_short}"
        importlib.import_module(full_name)
    if require_all_modules and missing:
        raise ImportError(f"Missing required OC-E2E tier modules: {missing}")
    return get_registered_tests()
