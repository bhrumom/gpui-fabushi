"""Authoritative constants, feature catalog, edge-case catalog, and immutable doc hashes."""

from __future__ import annotations

from pathlib import Path
from typing import Dict, Tuple

REPO_ROOT: Path = Path(__file__).resolve().parents[3]
SUITE_ROOT: Path = Path(__file__).resolve().parents[1]
RUNNER_PATH: Path = REPO_ROOT / "scripts" / "run_tdesktop_fusion_e2e.py"

ALL_FEATURES: Tuple[str, ...] = tuple(f"TD-F{i:02d}" for i in range(1, 74))
ALL_FEATURES_SET = frozenset(ALL_FEATURES)

ALL_EDGE_CASES: Tuple[str, ...] = tuple(f"EC-{i:02d}" for i in range(1, 19))
ALL_EDGE_CASES_SET = frozenset(ALL_EDGE_CASES)

VALID_TIERS: Tuple[int, ...] = (1, 2, 3, 4)
VALID_MODES: Tuple[str, ...] = ("static", "live")
VALID_FLOW_TAGS: Tuple[str, ...] = (
    "flow-a",
    "flow-b",
    "flow-c",
    "flow-d",
    "flow-e",
    "flow-f",
)

VALID_TIER1_CLUSTERS: Tuple[str, ...] = (
    "C01_auth_sessions",
    "C02_dialogs_folders",
    "C03_messaging_chats_actions_rich",
    "C04_media_audio_downloads",
    "C05_search_shared_media",
    "C06_contacts_admin_moderation",
    "C07_calls_webrtc_talk",
    "C08_e2ee_privacy",
    "C09_stories_export_settings",
    "C10_first_class_bots",
    "C11_purity_packaging_preserved",
)
VALID_TIER1_CLUSTERS_SET = frozenset(VALID_TIER1_CLUSTERS)

# Exact verified append-only prefix invariants for TEST_INFRA.md and TEST_READY.md.
TEST_INFRA_PREFIXES: Tuple[Tuple[int, str], ...] = (
    (152875, "daa96e4165085964ccd552ca1d6213166e70d7a5bd43f4d3f37dc573711ce8ff"),
    (224319, "543ac94ed88e4d1536f9e94a0e632463bb5de28300fb0f2c134196d7ccb370e9"),
    (254968, "d7606dd498963f659307bd3d80b931193dec33de1573b31cdc481a72d0adc0ad"),
)
TEST_INFRA_PRE_S13_LEN = 254968
TEST_INFRA_S13_HEADING_RE = r"^## 13\.\s+Full tdesktop Fusion"

TEST_READY_PREFIX_LEN = 43891
TEST_READY_PREFIX_SHA256 = (
    "2df6cb2717142c4524dee784f116ae753359af1b0d6c7b187765c72f62ef2f9c"
)
TEST_READY_MARKER = "TDESKTOP_FULL_FUSION_E2E: READY"

TIER_PACKAGE_DIRS: Tuple[Tuple[int, str], ...] = (
    (1, "tier1_features"),
    (2, "tier2_boundaries"),
    (3, "tier3_pairwise"),
    (4, "tier4_scenarios"),
)

FEATURE_TITLES: Dict[str, str] = {
    "TD-F01": "Phone/Email Registration & Login",
    "TD-F02": "QR Code Device Pairing Login",
    "TD-F03": "Cloud 2FA Password & Recovery",
    "TD-F04": "Real WebAuthn Passkeys (FIDO2)",
    "TD-F05": "Local Passcode Lock & Auto-Lock",
    "TD-F06": "Multi-Account Pool & Generation Fencing",
    "TD-F07": "Active Sessions & Remote Termination",
    "TD-F08": "Self-Hosted Server Discovery & HTTPS Default",
    "TD-F09": "Virtualized Dialog List & Unread Badges",
    "TD-F10": "Chat Folders / Filters & Shareable Links",
    "TD-F11": "Archive Folder & Unarchive",
    "TD-F12": "Pin, Mute, Mark Read/Unread",
    "TD-F13": "Cloud-Synced Drafts (Per-Chat & Per-Topic)",
    "TD-F14": "Saved Messages & Message Tags",
    "TD-F15": "1:1 Direct Chats (Human-Human & Human-Bot)",
    "TD-F16": "Basic Groups & Supergroups",
    "TD-F17": "Broadcast Channels & View Counters",
    "TD-F18": "Linked Discussion Groups & Channel Comments",
    "TD-F19": "Forum Topics, General Topic & Bot Forums",
    "TD-F20": "PTS Sequence Sync & Gap Catch-Up",
    "TD-F21": "Rich Text Entities (All 24 Upstream Types)",
    "TD-F22": "Message Edit & Edit History Indicator",
    "TD-F23": "Delete Messages (For Me / For Everyone)",
    "TD-F24": "Reply & Cross-Chat Quote Reply",
    "TD-F25": "Forward Messages (Hide Sender / Captions)",
    "TD-F26": "Pin / Unpin Messages & Pinned Banner",
    "TD-F27": "Scheduled Messages, Send When Online & Repeating",
    "TD-F28": "Silent Send & Auto-Delete Timer (TTL)",
    "TD-F29": "Reactions, Custom Emoji & Who-Reacted List",
    "TD-F30": "Polls & Quizzes (Full 11 Flags)",
    "TD-F31": "Albums / Grouped Media (Mosaic Layout)",
    "TD-F32": "Checklists / Todo Lists",
    "TD-F33": "Message Selection & Multi-Action Bar",
    "TD-F34": "Text Flight, Effects & Typed Dice/Slot",
    "TD-F35": "Photos (Compression, Spoiler, Invert Caption)",
    "TD-F36": "Videos & Round Video Notes (240px)",
    "TD-F37": "Voice Messages (Cross-Platform Record, 5-Bit Waveform, Play)",
    "TD-F38": "Files/Documents & Resumable Chunked Transfer",
    "TD-F39": "Stickers (Static/Animated/Packs) & Pack Upload",
    "TD-F40": "GIFs & Emoji Picker (Unicode + Custom Emoji)",
    "TD-F41": "Contacts, Location, Live Location & Venue Cards",
    "TD-F42": "Web Link Previews (OpenGraph) & Real Instant View",
    "TD-F43": "Built-In Photo, Video & Story Media Editor",
    "TD-F44": "Global Universal Search (Peers, Channels, Bots, Hashtags)",
    "TD-F45": "In-Chat Search (Text, Sender, Date, Voice Filter)",
    "TD-F46": "Shared Media Tabs (All 13 Types + Members + Common)",
    "TD-F47": "Contacts Roster CRUD & Blocklist",
    "TD-F48": "Usernames, Bio, Profile Photos & QR Card",
    "TD-F49": "Invite Links & Join Requests Queue",
    "TD-F50": "Admin Rights (20 Flags), Custom Titles & Ownership Transfer",
    "TD-F51": "Member Permissions (18 Flags), Slow Mode & Bans",
    "TD-F52": "Recent Actions (Admin Event Log) & Channel Stats/Boosts",
    "TD-F53": "1:1 WebRTC Voice & Video Calls + 333-Emoji Fingerprint",
    "TD-F54": "Group Voice/Video Chats (SFU), Raise Hand & Screen Share",
    "TD-F55": "Secret Chats / E2EE (X25519 + Double Ratchet + Sender Keys)",
    "TD-F56": "Granular Privacy Controls (14 Categories Server-Enforced)",
    "TD-F57": "Stories (Privacy-Scoped Tray, Viewer, Creator, Replies)",
    "TD-F58": "Media Viewer Lightbox & Video PiP",
    "TD-F59": "Global Floating Audio Player & Playlist",
    "TD-F60": "Downloads Manager & Local Storage / Auto-Download",
    "TD-F61": "Chat & Account Data Export (JSON & HTML)",
    "TD-F62": "Complete Settings Tree, Translation, Reports, Wallet & CI Fix",
    "TD-F63": "Unified Human + Bot Peer Model & Discovery",
    "TD-F64": "BotFather-Grade Creation, Token Rotate & Localized Info",
    "TD-F65": "Full Self-Hosted Telegram Bot API (/bot/{token}/{method})",
    "TD-F66": "Bot Event Delivery: Long-Poll, SSRF-Safe Webhooks & Bot WS",
    "TD-F67": "Interactive Inline Keyboards, Callbacks, ReplyKeyboards & ForceReply",
    "TD-F68": "Slash Command / Autocomplete & Bot Menu Button",
    "TD-F69": "Inline @bot query Picker (All 13 Result Types)",
    "TD-F70": "Sandboxed WebApps / Mini Apps & HTML Widgets (Tgw)",
    "TD-F71": "Multi-Human + Multi-Bot Group Orchestration & Real Talk Mode",
    "TD-F72": "Zero-Telegram Purity, Self-Hosted Production Packaging & Live Deploy",
    "TD-F73": "Preserved OpenBot Shell, Apple ContentHub & Ledger Closure",
}
