"""Bluesky (AT Protocol) Rust Rewrite & First-Class AI Bot E2E Test Suite.

100% Python 3.12 standard library. Zero external pip packages.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

from tests.e2e_bluesky.registry import (
    ALL_FEATURES,
    TEST_INFRA_PREFIX_152875_SHA256,
    TEST_INFRA_PREFIX_224319_SHA256,
    TEST_INFRA_PREFIX_254968_SHA256,
    TEST_READY_PREFIX_43891_SHA256,
    TEST_REGISTRY,
    VALID_MODES,
    BlueskyE2ETestCase,
    bluesky_e2e_test,
)

__all__ = [
    "ALL_FEATURES",
    "TEST_INFRA_PREFIX_152875_SHA256",
    "TEST_INFRA_PREFIX_224319_SHA256",
    "TEST_INFRA_PREFIX_254968_SHA256",
    "TEST_READY_PREFIX_43891_SHA256",
    "TEST_REGISTRY",
    "VALID_MODES",
    "BlueskyE2ETestCase",
    "bluesky_e2e_test",
]
