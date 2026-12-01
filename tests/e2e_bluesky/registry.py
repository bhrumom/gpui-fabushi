"""Test registry and strict metadata validation for the Bluesky E2E suite."""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import re
from dataclasses import dataclass
from typing import Any, Callable, Dict, List, Sequence, Tuple

ALL_FEATURES: Tuple[str, ...] = tuple(f"BSKY-F{idx:02d}" for idx in range(1, 32))
ALL_FEATURES_SET = frozenset(ALL_FEATURES)
VALID_MODES: Tuple[str, ...] = ("local", "live")
VALID_MODES_SET = frozenset(VALID_MODES)

TEST_ID_RE = re.compile(r"^TEST-BSKY-T([1-4])-[A-Z0-9-]+$")

# Immutable append-only prefix locks for governance files
TEST_INFRA_PREFIX_152875_LEN = 152875
TEST_INFRA_PREFIX_152875_SHA256 = (
    "daa96e4165085964ccd552ca1d6213166e70d7a5bd43f4d3f37dc573711ce8ff"
)
TEST_INFRA_PREFIX_224319_LEN = 224319
TEST_INFRA_PREFIX_224319_SHA256 = (
    "543ac94ed88e4d1536f9e94a0e632463bb5de28300fb0f2c134196d7ccb370e9"
)
TEST_INFRA_PREFIX_254968_LEN = 254968
TEST_INFRA_PREFIX_254968_SHA256 = (
    "d7606dd498963f659307bd3d80b931193dec33de1573b31cdc481a72d0adc0ad"
)
TEST_READY_PREFIX_43891_LEN = 43891
TEST_READY_PREFIX_43891_SHA256 = (
    "2df6cb2717142c4524dee784f116ae753359af1b0d6c7b187765c72f62ef2f9c"
)

SUITE_NAME = "bluesky-rust-community-e2e-v1"
SUITE_SCHEMA_VERSION = 1


@dataclass(frozen=True)
class BlueskyE2ETestCase:
    """Registered opaque-box Bluesky E2E test case metadata."""

    id: str
    tier: int
    features: Tuple[str, ...]
    modes: Tuple[str, ...]
    description: str
    fn: Callable[[Any], None]
    qualname: str
    module_name: str


TEST_REGISTRY: List[BlueskyE2ETestCase] = []
_REGISTERED_IDS: Dict[str, str] = {}


def bluesky_e2e_test(
    test_id: str,
    tier: int,
    features: Sequence[str],
    modes: Sequence[str] = ("local", "live"),
    description: str = "",
) -> Callable[[Callable[[Any], None]], Callable[[Any], None]]:
    """Register a synchronous opaque-box Bluesky E2E test with strict metadata checks."""
    if not isinstance(test_id, str):
        raise ValueError(f"test_id must be str, got {type(test_id).__name__}")
    m = TEST_ID_RE.fullmatch(test_id)
    if not m:
        raise ValueError(
            f"Invalid test_id {test_id!r}; expected pattern ^TEST-BSKY-T[1-4]-[A-Z0-9-]+$"
        )
    if not isinstance(tier, int) or isinstance(tier, bool) or tier not in (1, 2, 3, 4):
        raise ValueError(f"Invalid tier {tier!r} on {test_id}; expected 1, 2, 3, or 4")
    if int(m.group(1)) != tier:
        raise ValueError(
            f"Tier mismatch on {test_id}: ID indicates T{m.group(1)} but tier={tier}"
        )

    feat_tuple = tuple(features)
    if not feat_tuple:
        raise ValueError(f"Test {test_id} must declare at least one feature")
    for fid in feat_tuple:
        if fid not in ALL_FEATURES_SET:
            raise ValueError(f"Unknown feature {fid!r} on {test_id}")
    if len(set(feat_tuple)) != len(feat_tuple):
        raise ValueError(f"Duplicate feature IDs in {feat_tuple!r} on {test_id}")
    if tier == 3 and len(feat_tuple) < 2:
        raise ValueError(f"Tier 3 test {test_id} must tag >= 2 distinct features")

    mode_tuple = tuple(modes)
    if not mode_tuple:
        raise ValueError(f"Test {test_id} must declare at least one mode ('local' or 'live')")
    for mode in mode_tuple:
        if mode not in VALID_MODES_SET:
            raise ValueError(f"Invalid mode {mode!r} on {test_id}; expected 'local' or 'live'")
    if len(set(mode_tuple)) != len(mode_tuple):
        raise ValueError(f"Duplicate modes in {mode_tuple!r} on {test_id}")

    desc = description.strip()
    if len(desc) < 12:
        raise ValueError(
            f"Test {test_id} description too short ({len(desc)} < 12 chars): {desc!r}"
        )

    def _decorator(fn: Callable[[Any], None]) -> Callable[[Any], None]:
        qualname = f"{fn.__module__}.{fn.__qualname__}"
        if test_id in _REGISTERED_IDS:
            prev = _REGISTERED_IDS[test_id]
            if prev != qualname:
                raise ValueError(
                    f"Duplicate Bluesky E2E test_id {test_id!r} ({prev} vs {qualname})"
                )
            return fn
        _REGISTERED_IDS[test_id] = qualname
        TEST_REGISTRY.append(
            BlueskyE2ETestCase(
                id=test_id,
                tier=tier,
                features=feat_tuple,
                modes=mode_tuple,
                description=desc,
                fn=fn,
                qualname=qualname,
                module_name=fn.__module__,
            )
        )
        return fn

    return _decorator
