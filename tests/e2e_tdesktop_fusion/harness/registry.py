"""Strict decorator-based test registry and dynamic module discovery."""

from __future__ import annotations

import dataclasses
import importlib
import re
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

from .config import (
    ALL_EDGE_CASES_SET,
    ALL_FEATURES_SET,
    SUITE_ROOT,
    TIER_PACKAGE_DIRS,
    VALID_FLOW_TAGS,
    VALID_MODES,
    VALID_TIER1_CLUSTERS_SET,
    VALID_TIERS,
)

TEST_ID_RE = re.compile(r"^TEST-TD-T[1-4]-[A-Z0-9]+-\d{3}$")


@dataclasses.dataclass(frozen=True)
class TdfTestCase:
    """Immutable metadata and callable for a registered tdesktop fusion E2E test."""

    test_id: str
    tier: int
    features: Tuple[str, ...]
    mode: str
    description: str
    cluster: Optional[str]
    edge_case: Optional[str]
    flow_tag: Optional[str]
    qualname: str
    module_name: str
    fn: Callable[[Any], None]

    def to_dict(self) -> Dict[str, Any]:
        return {
            "id": self.test_id,
            "tier": self.tier,
            "mode": self.mode,
            "features": list(self.features),
            "cluster": self.cluster,
            "edge_case": self.edge_case,
            "flow_tag": self.flow_tag,
            "description": self.description,
            "qualname": self.qualname,
            "module": self.module_name,
        }


TEST_REGISTRY: List[TdfTestCase] = []
_REGISTERED_IDS: Dict[str, TdfTestCase] = {}
_MODULES_DISCOVERED: bool = False


def td_e2e_test(
    test_id: str,
    tier: int,
    features: Sequence[str],
    mode: str,
    description: str,
    *,
    cluster: Optional[str] = None,
    edge_case: Optional[str] = None,
    flow_tag: Optional[str] = None,
) -> Callable[[Callable[[Any], None]], Callable[[Any], None]]:
    """Register an opaque-box E2E test with strict import-time validation."""
    if not isinstance(test_id, str) or not TEST_ID_RE.fullmatch(test_id):
        raise ValueError(
            f"Invalid test_id {test_id!r}; expected ^TEST-TD-T[1-4]-[A-Z0-9]+-\\d{{3}}$"
        )
    if tier not in VALID_TIERS:
        raise ValueError(f"Invalid tier {tier!r} for {test_id}; expected 1..4")
    expected_prefix = f"TEST-TD-T{tier}-"
    if not test_id.startswith(expected_prefix):
        raise ValueError(
            f"test_id {test_id!r} does not match tier {tier} (expected prefix {expected_prefix})"
        )
    if mode not in VALID_MODES:
        raise ValueError(f"Invalid mode {mode!r} for {test_id}; expected {VALID_MODES}")
    if not isinstance(description, str) or len(description.strip()) < 10:
        raise ValueError(f"Description for {test_id} must be >= 10 chars")
    feat_tuple = tuple(dict.fromkeys(features))
    if not feat_tuple:
        raise ValueError(f"Test {test_id} must declare at least one TD-Fxx feature")
    unknown = [f for f in feat_tuple if f not in ALL_FEATURES_SET]
    if unknown:
        raise ValueError(f"Test {test_id} declares unknown features: {unknown}")
    if tier == 1:
        if cluster is None or cluster not in VALID_TIER1_CLUSTERS_SET:
            raise ValueError(
                f"Tier 1 test {test_id} requires valid cluster in VALID_TIER1_CLUSTERS, got {cluster!r}"
            )
    elif cluster is not None and cluster not in VALID_TIER1_CLUSTERS_SET:
        raise ValueError(f"Unknown cluster {cluster!r} on {test_id}")
    if edge_case is not None and edge_case not in ALL_EDGE_CASES_SET:
        raise ValueError(f"Invalid edge_case {edge_case!r} on {test_id}; expected EC-01..EC-18")
    if flow_tag is not None and flow_tag not in VALID_FLOW_TAGS:
        raise ValueError(f"Invalid flow_tag {flow_tag!r} on {test_id}; expected flow-a..flow-f")
    if tier == 3 and len(feat_tuple) < 2:
        raise ValueError(f"Tier 3 pairwise test {test_id} must cover >= 2 features")

    def decorator(fn: Callable[[Any], None]) -> Callable[[Any], None]:
        if test_id in _REGISTERED_IDS:
            existing = _REGISTERED_IDS[test_id]
            raise ValueError(
                f"Duplicate test_id {test_id!r}: {existing.module_name}.{existing.qualname} "
                f"vs {fn.__module__}.{fn.__qualname__}"
            )
        tc = TdfTestCase(
            test_id=test_id,
            tier=tier,
            features=feat_tuple,
            mode=mode,
            description=description.strip(),
            cluster=cluster,
            edge_case=edge_case,
            flow_tag=flow_tag,
            qualname=fn.__qualname__,
            module_name=fn.__module__,
            fn=fn,
        )
        TEST_REGISTRY.append(tc)
        _REGISTERED_IDS[test_id] = tc
        setattr(fn, "_tdf_test_case", tc)
        return fn

    return decorator


def discover_all_tests(*, force_reload: bool = False) -> List[TdfTestCase]:
    """Import all tier modules in deterministic sorted order and return TEST_REGISTRY."""
    global _MODULES_DISCOVERED
    if _MODULES_DISCOVERED and not force_reload:
        return list(TEST_REGISTRY)
    for _tier, pkg_dir in TIER_PACKAGE_DIRS:
        dir_path = SUITE_ROOT / pkg_dir
        if not dir_path.is_dir():
            continue
        for py_file in sorted(dir_path.glob("*.py")):
            if py_file.name == "__init__.py" or py_file.name.startswith("_"):
                continue
            mod_name = f"tests.e2e_tdesktop_fusion.{pkg_dir}.{py_file.stem}"
            importlib.import_module(mod_name)
    _MODULES_DISCOVERED = True
    return list(TEST_REGISTRY)


def get_test_by_id(test_id: str) -> Optional[TdfTestCase]:
    discover_all_tests()
    return _REGISTERED_IDS.get(test_id)
