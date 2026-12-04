"""Central configuration, feature inventory, and immutable prefix locks for OC-E2E."""

from __future__ import annotations

import sys
from pathlib import Path
from typing import Dict, Tuple

sys.dont_write_bytecode = True

SUITE_ROOT: Path = Path(__file__).resolve().parent
REPO_ROOT: Path = SUITE_ROOT.parent.parent
RUNNER_PATH: Path = REPO_ROOT / "scripts" / "run_opencode_rune_e2e.py"

ALL_FEATURES: Tuple[str, ...] = tuple(f"OC-F{i:02d}" for i in range(1, 37))

FEATURE_TITLES: Dict[str, str] = {
    "OC-F01": "P0 Billing & Privilege Security Lockdown",
    "OC-F02": "P0 Desktop & Server Stability Hardening",
    "OC-F03": "Explicit State Machines & Attempt Fencing (opencode_core)",
    "OC-F04": "Shell Kernel Primitives (OverlayStack, CommandRegistry, Keymap, DialogSize)",
    "OC-F05": "Priority WriteLane::{Session, Control} & WireError Taxonomy",
    "OC-F06": "Causal Adaptive Drip (LineReveal), CodeModeFlattener & Accurate Turn TPS",
    "OC-F07": "Crash-Safe Draft Journal & Owner-Only 0600 Storage Hygiene",
    "OC-F08": "V51 Paid Subscription Schema & Tiered Plan Engine (Free/Go/Go Plus/Go Teams/Credits)",
    "OC-F09": "Atomic 2-Phase Reserve/Capture Quota Engine & 3-Window Go Allowance",
    "OC-F10": "Production Multi-Rail Payments & Webhooks (Stripe, Alipay RSA2, WeChat Pay v3, Pay-with-Credit, Redeem)",
    "OC-F11": "Metered Hosted AI Inference Gateway & Real-Time Cost Telemetry",
    "OC-F12": "Scoped Personal & Service Account API Keys (fb_sk_*), Multi-Level Budgets & CSV Export",
    "OC-F13": "Workspace BYOK Gateway & Signed x-opencode-actor ES256 Identity JWT",
    "OC-F14": "Unified 5-Method Integration & Credential Server/Gateway API (/api/v1/integrations/*, /api/v1/credentials/*)",
    "OC-F15": "Native Link-Subscription Drivers: OpenCode/Fabushi, ChatGPT Token Sharing & Codex",
    "OC-F16": "Native Link-Subscription Drivers: GitHub Copilot, Google AI Ultra (RFC 9449 DPoP) & Claude Agent",
    "OC-F17": "Extended Link-Subscription Drivers, Cloud Chains, Local Auto-Discovery & /.well-known/opencode",
    "OC-F18": "Cross-Process Flock Single-Flight Refresh, E2EE user_vault Sync & models.dev v2 Catalog",
    "OC-F19": "Client SDK Billing, Integrations & Priority Control Lane (gpui_telegram_client)",
    "OC-F20": "Content-Addressed Shadow Git Snapshot Engine, Staged Revert/Unrevert & Take-Back",
    "OC-F21": "Session Fork, Adaptive Export/Import JSON & Redacted Session Share",
    "OC-F22": "Agent Modes (Build/Plan/Explore), Custom Agents/Commands & Layered opencode.json(c)",
    "OC-F23": "Composable override/fallback Wildcard Permission Algebra, Doom-Loop Guard & Auto-Accept",
    "OC-F24": "ToolInputRepair, 2k-Line/50 KiB ToolOutput Spill-to-Disk & 2-Stage Context Pruner",
    "OC-F25": "Built-In Stdio JSON-RPC LSP Diagnostics Manager & Post-Edit Auto-Formatter",
    "OC-F26": "Side Questions (/btw), Autonomous /goal Judge Loop & Managed Git Worktrees",
    "OC-F27": "Reverse Desktop MCP Tool Bridge & BrowserPolicy Confinement (#![forbid(unsafe_code)])",
    "OC-F28": "GPUI Unified Connect Provider Modal & Multi-Account Manager (views/connect/)",
    "OC-F29": "GPUI Live Subscription & Billing Center (settings_billing.rs + upgraded settings_premium/settings_credits)",
    "OC-F30": "GPUI Usage & Quotas Dialog, SessionGoLimitTray, SessionFreeLimitPanel & Unpaid Onboarding Picker",
    "OC-F31": "128-Line Chunked Syntax/Diff Renderer, ui Cards & SidePanel Review/Changes Tab",
    "OC-F32": "Silky Streaming (LineReveal), Follow/Anchored Scroll, SessionRunState, Activity Capsule & Live Session HUD",
    "OC-F33": "Prompt Queue/Steer Bar, @ Workspace Fuzzy Autocomplete, Dynamic / Commands & !cmd Shell Mode",
    "OC-F34": "Unified Cmd+K Command/Session/File Palette & Upgraded Interactive Permission/Question Dock",
    "OC-F35": "Multi-Theme Registry, Settings Search Reveal Flash, DialogSize Consistency & MemorySweep",
    "OC-F36": "Automated Architectural Guardrails, Zero-Regression Preservation & Ledger Closure",
}

FEATURE_MILESTONES: Dict[str, str] = {
    "OC-F01": "OC-M1",
    "OC-F02": "OC-M1",
    "OC-F03": "OC-M1",
    "OC-F04": "OC-M1",
    "OC-F05": "OC-M1",
    "OC-F06": "OC-M1",
    "OC-F07": "OC-M1",
    "OC-F08": "OC-M2",
    "OC-F09": "OC-M2",
    "OC-F10": "OC-M2",
    "OC-F11": "OC-M2",
    "OC-F12": "OC-M2",
    "OC-F13": "OC-M2",
    "OC-F14": "OC-M3",
    "OC-F15": "OC-M3",
    "OC-F16": "OC-M3",
    "OC-F17": "OC-M3",
    "OC-F18": "OC-M3",
    "OC-F19": "OC-M3",
    "OC-F20": "OC-M4",
    "OC-F21": "OC-M4",
    "OC-F22": "OC-M4",
    "OC-F23": "OC-M4",
    "OC-F24": "OC-M4",
    "OC-F25": "OC-M4",
    "OC-F26": "OC-M4",
    "OC-F27": "OC-M4",
    "OC-F28": "OC-M5",
    "OC-F29": "OC-M5",
    "OC-F30": "OC-M5",
    "OC-F31": "OC-M6",
    "OC-F32": "OC-M6",
    "OC-F33": "OC-M6",
    "OC-F34": "OC-M6",
    "OC-F35": "OC-M6",
    "OC-F36": "OC-M1,OC-M7",
}

VALID_TIERS: Tuple[int, ...] = (1, 2, 3, 4)
VALID_MODES: Tuple[str, ...] = ("live_server", "rust_contract", "static")

TIER_MODULES: Tuple[str, ...] = (
    "tier1_core",
    "tier1_billing",
    "tier1_integrations",
    "tier1_agent",
    "tier1_desktop",
    "tier2_core",
    "tier2_billing",
    "tier2_integrations",
    "tier2_agent",
    "tier2_desktop",
    "tier3_pairwise",
    "tier4_scenarios",
)

# Immutable append-only SHA-256 byte-prefix locks for TEST_INFRA.md
TEST_INFRA_PREFIXES: Tuple[Tuple[int, str], ...] = (
    (152875, "daa96e4165085964ccd552ca1d6213166e70d7a5bd43f4d3f37dc573711ce8ff"),
    (224319, "543ac94ed88e4d1536f9e94a0e632463bb5de28300fb0f2c134196d7ccb370e9"),
    (254968, "d7606dd498963f659307bd3d80b931193dec33de1573b31cdc481a72d0adc0ad"),
    (299629, "e6affc72a941411f6a98863a71caac2c7a4a99991d5f022c834b02f94dcb887c"),
)
TEST_INFRA_PRE_S14_LEN: int = 299629
TEST_INFRA_S14_HEADING_RE: str = r"^## 14\. OpenCode-Rune Absorption"

# Immutable append-only lock & honesty marker for TEST_READY.md (published only by OC-M7)
TEST_READY_PREFIX_LEN: int = 80281
TEST_READY_PREFIX_SHA256: str = "06c71d65e7ee8726832005da55821084914a7cd9e9bd2f87a1efebf4df6d23de"
TEST_READY_MARKER: str = "OPENCODE_RUNE_E2E: READY"

TIER3_PAIRWISE_IDS: Tuple[str, ...] = tuple(f"T3-OCXF-{i:02d}" for i in range(1, 37))
TIER4_SCENARIO_IDS: Tuple[str, ...] = tuple(f"T4-OCSC-{i:02d}" for i in range(1, 19))

# Quantitative coverage floors enforced by --self-audit SA-4
MIN_TOTAL_TESTS: int = 414
MIN_TIER1_TESTS: int = 180
MIN_TIER2_TESTS: int = 180
MIN_TIER3_TESTS: int = 36
MIN_TIER4_TESTS: int = 18
MIN_PER_FEATURE_T1: int = 5
MIN_PER_FEATURE_T2: int = 5
