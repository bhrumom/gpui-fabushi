"""Tier 5 Adversarial Hardening Suite: Client SDK, Desktop UI, Hermes Agent & Community Crate.

100% Python 3.12 standard library + tests.e2e_bluesky.harness.BlueskyE2EEnv.
Exercises every Challenger #2 P0/P1 finding (F-01..F-08) and P2 hardening item (P2-1..P2-5)
with genuine compiled Rust regression suites and live XRPC protocol probes.
Dual-mode safe: honors BLUESKY_E2E_BASE_URL for read-only probes while isolating mutating
PDS writes inside an ephemeral local BlueskyE2EEnv instance.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import datetime
import json
import os
import re
import subprocess
import tomllib
import unittest
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e_bluesky.harness import (  # noqa: E402
    BlueskyE2EEnv,
    CargoTestResult,
    _RUST_CRASH_RCS,
    _parse_libtest_output,
    _prepare_cargo_env,
)


def _utc_iso_now() -> str:
    return (
        datetime.datetime.now(datetime.timezone.utc)
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def _parse_semver_tuple(ver: str) -> Tuple[int, int, int]:
    parts = ver.strip().lstrip("v").split(".")
    if len(parts) < 3:
        raise AssertionError(f"Invalid semver string: {ver!r}")
    return (int(parts[0]), int(parts[1]), int(parts[2].split("-")[0]))


class TestTier5ClientUiAgentAdversarial(unittest.TestCase):
    """12 adversarial security & robustness regression tests for Client/UI/Agent/Community."""

    local_env: Optional[BlueskyE2EEnv] = None
    probe_env: Optional[BlueskyE2EEnv] = None
    _batch_cache: Dict[Tuple[str, str, str], CargoTestResult] = {}

    @classmethod
    def setUpClass(cls) -> None:
        cls._batch_cache = {}
        cls.local_env = BlueskyE2EEnv(mode="local", verbose=False)
        explicit_base = os.environ.get("BLUESKY_E2E_BASE_URL", "").strip()
        if explicit_base:
            cls.probe_env = BlueskyE2EEnv(
                mode="live",
                base_url=explicit_base,
                live_url=explicit_base,
                verbose=False,
            )
        else:
            cls.probe_env = cls.local_env

        # Pre-resolve both desktop integration test executables in a single cargo invocation.
        def _warm_desktop(run_env: Dict[str, str]) -> None:
            proc = subprocess.run(
                [
                    "cargo",
                    "test",
                    "--no-run",
                    "-p",
                    "gpui_telegram_desktop",
                    "--test",
                    "bluesky_desktop_ui_e2e",
                    "--test",
                    "desktop_autoupdate_e2e_tests",
                    "--message-format=json",
                ],
                cwd=str(REPO_ROOT),
                env=run_env,
                capture_output=True,
                text=True,
                timeout=600,
                check=False,
            )
            if proc.returncode != 0:
                raise AssertionError(
                    f"cargo test --no-run for gpui_telegram_desktop exited rc={proc.returncode}: "
                    f"{(proc.stderr or proc.stdout)[-600:]}"
                )
            for line in proc.stdout.splitlines():
                if not line.startswith("{"):
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if msg.get("reason") == "compiler-artifact":
                    tgt_name = (msg.get("target") or {}).get("name")
                    exe = msg.get("executable")
                    if tgt_name in ("bluesky_desktop_ui_e2e", "desktop_autoupdate_e2e_tests") and exe:
                        cls.local_env._cargo_bin_cache[("gpui_telegram_desktop", tgt_name)] = Path(exe)

        cls.local_env._with_cargo_lock(_warm_desktop)

    @classmethod
    def tearDownClass(cls) -> None:
        cls._batch_cache = {}
        if cls.probe_env is not None and cls.probe_env is not cls.local_env:
            cls.probe_env.close()
        if cls.local_env is not None:
            cls.local_env.close()

    def _local(self) -> BlueskyE2EEnv:
        assert self.local_env is not None
        return self.local_env

    def _probe(self) -> BlueskyE2EEnv:
        assert self.probe_env is not None
        return self.probe_env

    def _assert_rust_tests_passed(
        self,
        package: str,
        test_target: str,
        batch_filter: str,
        required_names: Tuple[str, ...],
    ) -> CargoTestResult:
        """Run a target's batch once per class, then strictly assert every required test name passed."""
        key = (package, test_target, batch_filter)
        res = self._batch_cache.get(key)
        if res is None:
            res = self._local().run_cargo_test(
                package,
                test_target,
                batch_filter,
                min_passed=len(required_names),
                timeout=600,
            )
            self._batch_cache[key] = res
        self.assertEqual(len(res.failed_tests), 0)
        self.assertEqual(len(res.ignored_tests), 0)
        for req in required_names:
            self.assertTrue(
                any(req in name for name in res.passed_tests),
                f"Expected Rust test {req!r} in passed_tests for {package}::{test_target}, got {res.passed_tests!r}",
            )
        return res

    def _run_lib_unit_test(self, package: str, exact_test_name: str) -> CargoTestResult:
        """Compile only the --lib test binary for `package` and run `exact_test_name`."""
        env = self._local()

        def _compile_lib(run_env: Dict[str, str]) -> Path:
            proc = subprocess.run(
                [
                    "cargo",
                    "test",
                    "--no-run",
                    "-p",
                    package,
                    "--lib",
                    "--message-format=json",
                ],
                cwd=str(REPO_ROOT),
                env=run_env,
                capture_output=True,
                text=True,
                timeout=600,
                check=False,
            )
            if proc.returncode != 0:
                raise AssertionError(
                    f"cargo test --no-run --lib for {package} exited rc={proc.returncode}: "
                    f"{(proc.stderr or proc.stdout)[-600:]}"
                )
            for line in proc.stdout.splitlines():
                if not line.startswith("{"):
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if msg.get("reason") == "compiler-artifact":
                    kinds = (msg.get("target") or {}).get("kind") or []
                    exe = msg.get("executable")
                    if "lib" in kinds and exe and Path(exe).is_file():
                        return Path(exe)
            raise AssertionError(f"Could not locate --lib test binary for {package}")

        exe_path = env._with_cargo_lock(_compile_lib)
        proc = subprocess.run(
            [str(exe_path), exact_test_name, "--nocapture", "--test-threads=2"],
            cwd=str(REPO_ROOT),
            env=_prepare_cargo_env(),
            capture_output=True,
            text=True,
            timeout=600,
            check=False,
        )
        combined = proc.stdout + "\n" + proc.stderr
        if proc.returncode in _RUST_CRASH_RCS or "panicked at" in combined:
            raise AssertionError(f"Rust panic/crash in {package} --lib: {combined[-600:]}")
        passed, failed, ignored, tot_p, tot_f, tot_i = _parse_libtest_output(
            proc.stdout, proc.stderr
        )
        self.assertEqual(proc.returncode, 0, f"{package} --lib exited rc={proc.returncode}")
        self.assertEqual(tot_f, 0)
        self.assertEqual(tot_i, 0)
        self.assertGreaterEqual(tot_p, 1)
        self.assertTrue(
            any(exact_test_name in name for name in passed),
            f"Expected {exact_test_name!r} in {passed!r}",
        )
        return CargoTestResult(
            package=package,
            target="lib",
            passed_tests=passed,
            failed_tests=failed,
            ignored_tests=ignored,
            total_passed=tot_p,
            stdout=proc.stdout,
        )

    def test_t5_cua_01_hermes_tools_utf8_cjk_emoji_no_panic(self) -> None:
        """F-01 + P2-2: Multi-byte UTF-8 payloads across all 9 Hermes tools never panic; traversal/NUL/bounds rejected."""
        self._assert_rust_tests_passed(
            "gpui_telegram_agent",
            "community_tools_tests",
            "test_hermes_tools_utf8_cjk_emoji_no_panic_and_input_hardening",
            ("test_hermes_tools_utf8_cjk_emoji_no_panic_and_input_hardening",),
        )

    def test_t5_cua_02_canonical_bot_thread_key_utf8_no_panic(self) -> None:
        """F-01: canonical_bot_thread_key handles multi-byte CJK/emoji keys cleanly without char-boundary panic."""
        res = self._run_lib_unit_test(
            "gpui_telegram_community",
            "canonical_bot_thread_key_multibyte_utf8_cjk_emoji_no_panic",
        )
        self.assertGreaterEqual(res.total_passed, 1)

    def test_t5_cua_03_content_hider_multi_label_takedown_and_show_pref(self) -> None:
        """F-02 + P1-NEW-7: Multi-label precedence, forced !takedown/!suspend/!hide immunity to ignore/show, and toggle_reveal guard."""
        self._assert_rust_tests_passed(
            "gpui_telegram_desktop",
            "bluesky_desktop_ui_e2e",
            "t5_",
            ("t5_f02_content_hider_multi_label_takedown_and_show_pref",),
        )

    def test_t5_cua_04_compact_density_respects_content_hider_takedown(self) -> None:
        """F-02 + P1-NEW-7: Compact feed density evaluates ContentHider and masks !takedown and !suspend post titles/bodies."""
        self._assert_rust_tests_passed(
            "gpui_telegram_desktop",
            "bluesky_desktop_ui_e2e",
            "t5_",
            ("t5_f02_compact_density_masks_content_hider_takedown",),
        )

        post_card_src = (
            REPO_ROOT
            / "crates"
            / "gpui_telegram_desktop"
            / "src"
            / "views"
            / "community"
            / "post_card.rs"
        ).read_text(encoding="utf-8")
        idx_eval = post_card_src.find("evaluate_bsky_content_hider(")
        idx_compact = post_card_src.find("if density == FeedDensity::Compact")
        self.assertGreater(idx_eval, 0)
        self.assertGreater(idx_compact, idx_eval)

    def test_t5_cua_05_client_midflight_session_epoch_isolation(self) -> None:
        """F-03 + P1-NEW-5: Mid-flight Account A fetches, createSession, and createAccount never hijack Account B."""
        self._assert_rust_tests_passed(
            "gpui_telegram_client",
            "bluesky_atproto_client_e2e",
            "t5_",
            (
                "t5_f03_midflight_session_epoch_isolation",
                "t5_f03_midflight_create_session_and_create_account_no_hijack",
            ),
        )

    def test_t5_cua_06_client_concurrent_refresh_no_cross_account_hijack(self) -> None:
        """F-04: Concurrent ExpiredToken refresh and refresh_session never overwrite a switched session."""
        self._assert_rust_tests_passed(
            "gpui_telegram_client",
            "bluesky_atproto_client_e2e",
            "t5_",
            ("t5_f04_concurrent_refresh_no_cross_account_hijack",),
        )

    def test_t5_cua_07_client_logout_purges_bsky_sessions_and_blocks_logged_out_reads(self) -> None:
        """F-05: Logout deletes bsky_sessions (no resurrection on re-bind) and blocks logged-out local cache reads."""
        self._assert_rust_tests_passed(
            "gpui_telegram_client",
            "bluesky_atproto_client_e2e",
            "t5_",
            ("t5_f05_logout_purges_bsky_sessions_and_blocks_logged_out_reads",),
        )

    def test_t5_cua_08_preferences_read_modify_write_preserves_siblings(self) -> None:
        """F-06: Client upsert helper and Desktop UI callers preserve sibling ATProto preferences on live PDS."""
        self._assert_rust_tests_passed(
            "gpui_telegram_client",
            "bluesky_atproto_client_e2e",
            "t5_",
            ("t5_f06_preferences_upsert_preserves_siblings",),
        )

        # Verify zero single-element bsky_put_preferences(vec![...]) calls remain in Desktop UI views.
        for rel in (
            "crates/gpui_telegram_desktop/src/views/community/bookmarks_lists_view.rs",
            "crates/gpui_telegram_desktop/src/views/community/mod_queue_view.rs",
        ):
            src = (REPO_ROOT / rel).read_text(encoding="utf-8")
            self.assertNotIn("bsky_put_preferences(", src, f"Direct full-array wipe call left in {rel}")
            self.assertIn("bsky_upsert_preference_entry(", src, f"Expected merged upsert helper in {rel}")

        # Live local PDS read-modify-write roundtrip proving sibling preservation over XRPC.
        env = self._local()
        acct = env.create_pds_account("t5pref")
        initial_prefs: List[Dict[str, Any]] = [
            {
                "$type": "app.bsky.actor.defs#savedFeedsPrefV2",
                "items": [
                    {
                        "id": "t5-following",
                        "type": "timeline",
                        "value": "following",
                        "pinned": True,
                    }
                ],
            },
            {
                "$type": "app.bsky.actor.defs#mutedWordsPref",
                "items": [
                    {
                        "id": "mw-t5",
                        "value": "spoilers",
                        "targets": ["content", "tag"],
                        "actorTarget": "all",
                    }
                ],
            },
        ]
        env.xrpc_post(
            "app.bsky.actor.putPreferences",
            {"preferences": initial_prefs},
            token=acct.access_jwt,
            expected_status=200,
        )
        got_before = env.xrpc_get(
            "app.bsky.actor.getPreferences",
            token=acct.access_jwt,
            expected_status=200,
        ).require_json()["preferences"]
        merged = [p for p in got_before if p.get("$type") != "app.bsky.actor.defs#adultContentPref"]
        merged.append({"$type": "app.bsky.actor.defs#adultContentPref", "enabled": True})
        env.xrpc_post(
            "app.bsky.actor.putPreferences",
            {"preferences": merged},
            token=acct.access_jwt,
            expected_status=200,
        )
        got_after = env.xrpc_get(
            "app.bsky.actor.getPreferences",
            token=acct.access_jwt,
            expected_status=200,
        ).require_json()["preferences"]
        types_after = {p.get("$type") for p in got_after}
        self.assertIn("app.bsky.actor.defs#savedFeedsPrefV2", types_after)
        self.assertIn("app.bsky.actor.defs#mutedWordsPref", types_after)
        self.assertIn("app.bsky.actor.defs#adultContentPref", types_after)

    def test_t5_cua_09_composer_and_profile_utf8_3000b_640b_parity_with_pds(self) -> None:
        """F-07: Desktop Composer (3000B/10000B) & Profile (640B/2560B/200B) byte limits match live PDS enforcement."""
        self._assert_rust_tests_passed(
            "gpui_telegram_desktop",
            "bluesky_desktop_ui_e2e",
            "t5_",
            ("t5_f07_composer_and_profile_utf8_byte_limits",),
        )

        env = self._local()
        acct = env.create_pds_account("t5utf8")
        zwj = "\U0001f468\u200d\U0001f469\u200d\U0001f467\u200d\U0001f466"

        # 150 ZWJ graphemes = 3750 UTF-8 bytes (> 3000B) -> PDS rejects HTTP 400
        r_zwj_over = env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {
                    "$type": "app.bsky.feed.post",
                    "text": zwj * 150,
                    "createdAt": _utc_iso_now(),
                },
            },
            token=acct.access_jwt,
        )
        self.assertEqual(r_zwj_over.status, 400)

        # Combining-mark 1-grapheme bomb = 4001 UTF-8 bytes (> 3000B) -> PDS rejects HTTP 400
        r_comb_over = env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {
                    "$type": "app.bsky.feed.post",
                    "text": "a" + ("\u0301" * 2000),
                    "createdAt": _utc_iso_now(),
                },
            },
            token=acct.access_jwt,
        )
        self.assertEqual(r_comb_over.status, 400)

        # 100 ZWJ graphemes = 2500 UTF-8 bytes (<= 3000B) -> PDS accepts HTTP 200
        env.xrpc_post(
            "com.atproto.repo.createRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.feed.post",
                "record": {
                    "$type": "app.bsky.feed.post",
                    "text": zwj * 100,
                    "createdAt": _utc_iso_now(),
                },
            },
            token=acct.access_jwt,
            expected_status=200,
        )

        # Profile displayName 30 ZWJ = 750B (> 640B) -> PDS rejects HTTP 400; 25 ZWJ = 625B -> HTTP 200
        r_dn_over = env.xrpc_post(
            "com.atproto.repo.putRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.actor.profile",
                "rkey": "self",
                "record": {
                    "$type": "app.bsky.actor.profile",
                    "displayName": zwj * 30,
                },
            },
            token=acct.access_jwt,
        )
        self.assertEqual(r_dn_over.status, 400)

        env.xrpc_post(
            "com.atproto.repo.putRecord",
            {
                "repo": acct.did,
                "collection": "app.bsky.actor.profile",
                "rkey": "self",
                "record": {
                    "$type": "app.bsky.actor.profile",
                    "displayName": zwj * 25,
                },
            },
            token=acct.access_jwt,
            expected_status=200,
        )

    def test_t5_cua_10_nested_record_with_media_recursion_blocked(self) -> None:
        """F-08 + P2-4: RecordWithMedia.media recursion blocked, depth capped, and labeler DIDs strictly validated."""
        self._assert_rust_tests_passed(
            "gpui_telegram_desktop",
            "bluesky_desktop_ui_e2e",
            "t5_",
            ("t5_f08_nested_record_with_media_recursion_and_p2_4_labeler_did",),
        )

    def test_t5_cua_11_bot_auth_whitespace_and_live_xrpc_fuzz_safety(self) -> None:
        """P2-1 + P2-3 + P2-5: Bot auth trimming/fail-closed, 32 MiB cap, LIKE escape, is_bot preservation, and read-only XRPC fuzzing."""
        self._assert_rust_tests_passed(
            "gpui_telegram_client",
            "bluesky_atproto_client_e2e",
            "t5_",
            ("t5_p2_bot_auth_whitespace_response_cap_like_escape_and_is_bot",),
        )

        # Dual-mode safe read-only malformed/UTF-8 XRPC fuzzing (uses BLUESKY_E2E_BASE_URL if set, else local server).
        probe = self._probe()
        bad_thread_queries = [
            "中文",
            "ab\U0001f680",
            "at://../etc/passwd",
            "at://did:plc:invalid/app.bsky.feed.post/..",
        ]
        for uri in bad_thread_queries:
            r = probe.xrpc_get("app.bsky.feed.getPostThread", params={"uri": uri})
            self.assertIn(r.status, (400, 404), f"Unexpected status {r.status} for malformed uri={uri!r}")

        r_prof = probe.xrpc_get("app.bsky.actor.getProfile", params={"actor": "中文..bad"})
        self.assertIn(r_prof.status, (400, 404))

        r_search = probe.xrpc_get("app.bsky.feed.searchPosts", params={"q": "100% 中文_\U0001f680"})
        self.assertEqual(r_search.status, 200)
        self.assertIsInstance(r_search.require_json().get("posts"), list)

    def test_t5_cua_12_release_surface_whats_new_and_self_audit_invariants(self) -> None:
        """P1-NEW-4: Dynamic workspace version whats_new schema, desktop bundled catalog test, UI probe determinism, and 7/7 --self-audit."""
        cargo_toml = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        workspace_version = str(cargo_toml["workspace"]["package"]["version"])
        self.assertGreaterEqual(_parse_semver_tuple(workspace_version), (2, 2, 0))

        whats_new_path = (
            REPO_ROOT
            / "crates"
            / "gpui_telegram_desktop"
            / "assets"
            / "whats_new_releases.json"
        )
        releases = json.loads(whats_new_path.read_text(encoding="utf-8"))
        self.assertIsInstance(releases, list)
        self.assertGreaterEqual(len(releases), 1)
        self.assertEqual(releases[0].get("version"), workspace_version)
        self.assertIn("2.2.0", {r.get("version") for r in releases})

        allowed_types = {"added", "changed", "fixed"}
        for rel in releases:
            for locale in ("en", "zh"):
                loc_obj = rel.get(locale)
                self.assertIsInstance(loc_obj, dict, f"Missing locale {locale} in release {rel.get('version')}")
                groups = loc_obj.get("groups")
                self.assertIsInstance(groups, list)
                self.assertGreaterEqual(len(groups), 1)
                for grp in groups:
                    self.assertIn(
                        grp.get("type"),
                        allowed_types,
                        f"Invalid whats_new group type {grp.get('type')!r} in {rel.get('version')}.{locale}",
                    )
                    items = grp.get("items")
                    self.assertIsInstance(items, list)
                    self.assertGreaterEqual(len(items), 1)

        # Verify compiled Desktop bundled_whats_new_releases() parses cleanly (non-empty zh/en catalog).
        self._assert_rust_tests_passed(
            "gpui_telegram_desktop",
            "desktop_autoupdate_e2e_tests",
            "test_whats_new_multi_version_selection_merge_and_bundled_catalog",
            ("test_whats_new_multi_version_selection_merge_and_bundled_catalog",),
        )

        # Verify UI probe snapshot determinism, 0 panics, and 27 shell bridge methods.
        ui_probe = self._local().probe_ui_full()
        self.assertEqual(ui_probe.get("panics"), 0)
        self.assertIs(ui_probe.get("replay_deterministic"), True)
        bridge_cnt = (
            ui_probe.get("settings_bot_studio_compat", {})
            .get("shell_bridge_methods_verified_count")
        )
        self.assertEqual(bridge_cnt, 27)

        # Verify 0 forbidden #![allow(dead_code|unused)] in our 4 workspace crates.
        forbidden_re = re.compile(r"#!\s*\[\s*allow\s*\([^)]*(?:dead_code|unused)[^)]*\)\s*\]")
        for crate in (
            "gpui_telegram_agent",
            "gpui_telegram_community",
            "gpui_telegram_client",
            "gpui_telegram_desktop",
        ):
            src_dir = REPO_ROOT / "crates" / crate / "src"
            for rs_file in src_dir.rglob("*.rs"):
                txt = rs_file.read_text(encoding="utf-8", errors="ignore")
                self.assertIsNone(
                    forbidden_re.search(txt),
                    f"Forbidden crate-level allow attribute in {rs_file}",
                )

        # Verify 7/7 E2E self-audit gates pass cleanly.
        sa = self._local().run_script(
            [sys.executable, "-B", "scripts/run_bluesky_e2e.py", "--self-audit"],
            timeout=120,
        )
        self.assertEqual(sa.returncode, 0, f"--self-audit exited with rc={sa.returncode}")


if __name__ == "__main__":
    unittest.main()
