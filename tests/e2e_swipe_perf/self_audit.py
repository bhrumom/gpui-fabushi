"""Genuine Mutation Self-Audit (`--self-audit`) and Test Inventory Validator.

Proves every gate and evaluator in the Fabushi v2.69.0 Swipe Performance E2E suite is
falsifiable: each mutation check verifies that a clean reference PASSES, injects a real
defect in memory or inside `tempfile.TemporaryDirectory()` (zero repo edits), and asserts
the real evaluator/verifier/probe catches and FAILS the mutation.
"""

from __future__ import annotations

import copy
import hashlib
import io
import json
import tempfile
import time
import warnings
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from .baseline_compare import (
    compare_before_after,
    make_synthetic_passing_after,
    validate_baseline_json,
)
from .common import (
    BASELINE_BEFORE_PATH,
    FEATURE_IDS,
    REPO_ROOT,
    REQUIRED_GATE6_PASS,
    SIGNING_KEY_ID,
    TestCase,
    check_h1_r1_dir,
    expected_linux_dist_ledger_violations,
    extract_fn_body,
    extract_rust_let_stmt,
    parse_git_numstat_append_only,
    parse_ledger_closure_output,
    verify_single_fapp,
)
from .vm_probe import run_node_vm_probe


@dataclass
class AuditResult:
    audit_id: str
    title: str
    passed: bool
    duration_ms: float
    detail: str


def validate_suite_inventory(tests: list[TestCase]) -> list[str]:
    """Validate 4-Tier inventory requirements: T1>=80 (>=5/feature), T2>=80 (>=5/feature), T3>=16, T4>=8, unique IDs."""
    errors: list[str] = []
    seen_ids: set[str] = set()
    by_tier: dict[int, list[TestCase]] = {1: [], 2: [], 3: [], 4: []}
    t1_per_feat = {f: 0 for f in FEATURE_IDS}
    t2_per_feat = {f: 0 for f in FEATURE_IDS}

    for tc in tests:
        if tc.test_id in seen_ids:
            errors.append(f"duplicate test_id `{tc.test_id}`")
        seen_ids.add(tc.test_id)
        if tc.tier not in by_tier:
            errors.append(f"invalid tier {tc.tier} on `{tc.test_id}`")
        else:
            by_tier[tc.tier].append(tc)
        if tc.feature not in FEATURE_IDS:
            errors.append(f"unknown feature `{tc.feature}` on `{tc.test_id}`")
        elif tc.tier == 1:
            t1_per_feat[tc.feature] += 1
        elif tc.tier == 2:
            t2_per_feat[tc.feature] += 1

    if len(by_tier[1]) < 80:
        errors.append(f"Tier 1 count {len(by_tier[1])} < 80")
    if len(by_tier[2]) < 80:
        errors.append(f"Tier 2 count {len(by_tier[2])} < 80")
    if len(by_tier[3]) < 16:
        errors.append(f"Tier 3 count {len(by_tier[3])} < 16")
    if len(by_tier[4]) < 8:
        errors.append(f"Tier 4 count {len(by_tier[4])} < 8")

    for fid in FEATURE_IDS:
        if t1_per_feat[fid] < 5:
            errors.append(f"Tier 1 feature `{fid}` has {t1_per_feat[fid]} < 5 tests")
        if t2_per_feat[fid] < 5:
            errors.append(f"Tier 2 feature `{fid}` has {t2_per_feat[fid]} < 5 tests")

    return errors



def _clean_ref_js() -> tuple[str, str, str]:
    """Minimal authentic JS shim/governor/bridge satisfying contracts for controlled mutation audit."""
    shim = r"""
    (function() {
      const nativeRaf = window.requestAnimationFrame.bind(window);
      let frozen = false;
      const queued = [];
      window.requestAnimationFrame = function(cb) {
        if (frozen) { queued.push(cb); return queued.length; }
        return nativeRaf(function(ts) {
          if (frozen) { queued.push(cb); return; }
          cb(ts);
        });
      };
      window.__FABUSHI_RUNTIME_SHIM__ = {
        freezeRaf(f) {
          frozen = !!f;
          if (!frozen && queued.length) {
            const batch = queued.splice(0, queued.length);
            for (const cb of batch) window.requestAnimationFrame(cb);
          }
        },
        isRafFrozen() { return frozen; },
      };
    })();
    """
    gov = r"""
    (function() {
      const cfg = window.__FABUSHI_SHIM_CFG__ || {};
      const mode = String(cfg.dprMode || 'auto').toLowerCase();
      const active = mode !== 'crisp';
      function optimizeFragmentGlsl(src) {
        if (!active) return src;
        let out = src;
        out = out.replace(/for\s*\(\s*int\s+(\w+)\s*=\s*(?:0\s*\+\s*uZero|uZero|uN0)\s*;\s*\1\s*<\s*(\d+)\s*;/g,
          (f, v, n) => parseInt(n, 10) > 24 ? `for (int ${v} = uZero; ${v} < 24;` : f);
        out = out.replace(/for\s*\(\s*int\s+(\w+)\s*=\s*-(\d+)\s*;\s*\1\s*<=\s*\2\s*;/g,
          (f, v, n) => parseInt(n, 10) > 6 ? `for (int ${v} = -6; ${v} <= 6;` : f);
        return out;
      }
      window.__FABUSHI_WEBGL_GOVERNOR__ = {
        version: 'webgl-gov-v4-adaptive-120hz',
        isActive: () => active,
        optimizeFragmentGlsl,
        getStats: () => ({ version: 'webgl-gov-v4-adaptive-120hz', mode, active, drsScale: 1.0 })
      };
    })();
    """
    bridge = r"""
    (function() {
      const SHIM = window.__FABUSHI_RUNTIME_SHIM__;
      let suspended = false;
      window.__FABUSHI_SCENE_HOST__ = {
        suspendView() { suspended = true; SHIM.freezeRaf(true); },
        suspend() { suspended = true; SHIM.freezeRaf(true); },
        resumeView() { suspended = false; SHIM.freezeRaf(false); },
        getState() { return { suspended }; }
      };
    })();
    """
    return shim, gov, bridge


def _build_synthetic_fapp(
    dest: Path,
    index_html: bytes,
    tamper_after_sign: bool = False,
    duplicate_trojan_index: bytes | None = None,
) -> tuple[str, str]:
    """Create a real Ed25519-signed non-ZIP64 `.fapp` archive in `dest`; optionally tamper or prepend duplicate entry."""
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
    from PIL import Image

    sk = Ed25519PrivateKey.generate()
    pub_hex = sk.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()

    img_buf = io.BytesIO()
    Image.new("RGB", (64, 36), (12, 34, 56)).save(img_buf, format="JPEG")
    cover_bytes = img_buf.getvalue()

    manifest = {
        "schema": "fabushi.app/v1",
        "id": "io.fabushi.audit.synthetic",
        "name": "Synthetic Audit",
        "version": "1.0.0",
        "category": "entertainment",
        "entry": {"webIndex": "ui/web/index.html"},
        "interactive": {"hasUi": True, "coverAsset": "assets/cover.jpg"},
    }
    payload: dict[str, bytes] = {
        "manifest.json": json.dumps(manifest).encode("utf-8"),
        "ui/web/index.html": index_html,
        "assets/cover.jpg": cover_bytes,
    }
    integrity_lines = [
        f"{hashlib.sha256(payload[k]).hexdigest()}  {k}" for k in sorted(payload.keys())
    ]
    integrity_bytes = ("\n".join(integrity_lines) + "\n").encode("utf-8")
    sig_hex = sk.sign(integrity_bytes).hex()
    sig_env = json.dumps(
        {
            "algorithm": "ed25519",
            "keyId": SIGNING_KEY_ID,
            "signedTarget": "integrity.sha256",
            "publicKey": pub_hex,
            "signature": sig_hex,
        }
    ).encode("utf-8")

    if tamper_after_sign:
        payload["ui/web/index.html"] = payload["ui/web/index.html"] + b" "

    buf = io.BytesIO()
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", UserWarning)
        with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
            if duplicate_trojan_index is not None:
                zf.writestr("ui/web/index.html", duplicate_trojan_index)
            for k in sorted(payload.keys()):
                zf.writestr(k, payload[k])
            zf.writestr("integrity.sha256", integrity_bytes)
            zf.writestr("signature.ed25519", sig_env)
    raw = buf.getvalue()
    dest.write_bytes(raw)
    return pub_hex, hashlib.sha256(raw).hexdigest()


def run_self_audit(all_tests: list[TestCase]) -> list[AuditResult]:
    before = json.loads(BASELINE_BEFORE_PATH.read_text(encoding="utf-8"))
    good_after = make_synthetic_passing_after(before)
    results: list[AuditResult] = []

    def run_check(audit_id: str, title: str, fn: Callable[[], str]) -> None:
        t0 = time.monotonic()
        try:
            detail = fn()
            results.append(AuditResult(audit_id, title, True, (time.monotonic() - t0) * 1000.0, detail))
        except Exception as exc:
            results.append(AuditResult(audit_id, title, False, (time.monotonic() - t0) * 1000.0, str(exc)))

    # SA-01: Drop 1 of 20 scenes -> validate_baseline_json MUST FAIL
    def sa_01() -> str:
        assert not validate_baseline_json(before, "clean"), "clean BEFORE must validate"
        mut = copy.deepcopy(before)
        mut["scenes"].pop()
        errs = validate_baseline_json(mut, "mut")
        assert errs, "dropped scene was NOT caught"
        return f"caught: {errs[0]}"

    # SA-02: DPR cheat (2 -> 1) -> compare_before_after MUST FAIL
    def sa_02() -> str:
        assert compare_before_after(before, good_after)["ok"], "clean synthetic AFTER must pass"
        mut = copy.deepcopy(good_after)
        mut["device_scale_factor"] = 1
        rep = compare_before_after(before, mut)
        assert not rep["ok"], "DPR=1 cheat was NOT caught"
        return f"caught: {rep['failures'][0]}"

    # SA-03: Inject 1 hung_gpu_killed: true -> compare_before_after MUST FAIL
    def sa_03() -> str:
        mut = copy.deepcopy(good_after)
        mut["scenes"][3]["hung_gpu_killed"] = True
        rep = compare_before_after(before, mut)
        assert not rep["ok"] and any("zero_watchdog_hangs" in f for f in rep["failures"]), "watchdog hang NOT caught"
        return f"caught: {rep['failures'][0]}"

    # SA-04: Regress lanternfall AOT score back to 14 -> compare_before_after MUST FAIL
    def sa_04() -> str:
        mut = copy.deepcopy(good_after)
        for s in mut["scenes"]:
            if s["slug"] == "lanternfall":
                s["aot_gpu_load_score"] = 14
        rep = compare_before_after(before, mut)
        assert not rep["ok"] and any("multifile_aot" in f for f in rep["failures"]), "lanternfall AOT regression NOT caught"
        return f"caught: {rep['failures'][0]}"

    # SA-05: Regress median WebGL frame_ms p50 -> compare_before_after MUST FAIL
    def sa_05() -> str:
        mut = copy.deepcopy(good_after)
        mut["summary"]["webgl_median_frame_ms_p50"] = 9500.0
        rep = compare_before_after(before, mut)
        assert not rep["ok"] and any("webgl_frametime" in f for f in rep["failures"]), "frame_ms regression NOT caught"
        return f"caught: {rep['failures'][0]}"

    # SA-06: Regress switch_cycle_summary to timeout / heap leak -> compare_before_after MUST FAIL
    def sa_06() -> str:
        mut1 = copy.deepcopy(good_after)
        mut1["switch_cycle_summary"]["status"] = "timeout"
        rep1 = compare_before_after(before, mut1)
        assert not rep1["ok"] and any("switch_cycle" in f for f in rep1["failures"]), "switch-cycle timeout NOT caught"
        mut2 = copy.deepcopy(good_after)
        mut2["switch_cycle_summary"]["js_heap_delta_bytes"] = 300 * 1024 * 1024
        rep2 = compare_before_after(before, mut2)
        assert not rep2["ok"] and any("switch_cycle" in f for f in rep2["failures"]), "switch-cycle heap leak NOT caught"
        return "caught both switch-cycle timeout and 300 MiB heap leak"

    # SA-07: Mutate lingering_chrome=1 or neon-snake control error -> compare_before_after MUST FAIL
    def sa_07() -> str:
        mut1 = copy.deepcopy(good_after)
        mut1["lingering_chrome"] = 1
        rep1 = compare_before_after(before, mut1)
        assert not rep1["ok"] and any("resource_hygiene" in f for f in rep1["failures"]), "lingering_chrome=1 NOT caught"
        mut2 = copy.deepcopy(good_after)
        for s in mut2["scenes"]:
            if s["slug"] == "neon-snake":
                s["status"] = "error"
        rep2 = compare_before_after(before, mut2)
        assert not rep2["ok"] and any("light_control" in f for f in rep2["failures"]), "neon-snake error NOT caught"
        return "caught both lingering_chrome=1 and neon-snake error"

    # SA-08: Mutate JS shim in Node vm so paused scene still ticks rAF -> vm_probe catches
    def sa_08() -> str:
        shim, gov, bridge = _clean_ref_js()
        clean = run_node_vm_probe("pause_zero_gpu_and_storm", shim_js=shim, gov_js=gov, bridge_js=bridge)
        assert clean["pausedRafTicks"] == 0, "clean ref must have 0 paused rAF ticks"
        bad_shim = shim.replace("if (frozen) { queued.push(cb); return; }", "/* MUTATED: ignore frozen */").replace("if (frozen) { queued.push(cb); return queued.length; }", "/* MUTATED: ignore frozen */")
        mut = run_node_vm_probe("pause_zero_gpu_and_storm", shim_js=bad_shim, gov_js=gov, bridge_js=bridge)
        assert mut["pausedRafTicks"] > 0 and mut["pausedGlDraws"] > 0, "mutated unpaused rAF NOT caught"
        return f"caught pausedRafTicks={mut['pausedRafTicks']}, pausedGlDraws={mut['pausedGlDraws']}"

    # SA-09: Mutate JS governor in Node vm so crisp wraps gl.bindFramebuffer -> vm_probe catches
    def sa_09() -> str:
        shim, gov, bridge = _clean_ref_js()
        clean = run_node_vm_probe("crisp_zero_overhead", shim_js=shim, gov_js=gov, bridge_js=bridge)
        assert clean["bindFramebufferUnwrapped"] is True, "clean ref crisp must leave bindFramebuffer unwrapped"
        bad_gov = gov + "\n(function(){ const orig = WebGL2RenderingContext.prototype.bindFramebuffer; WebGL2RenderingContext.prototype.bindFramebuffer = function(){ return orig.apply(this, arguments); }; })();"
        mut = run_node_vm_probe("crisp_zero_overhead", shim_js=shim, gov_js=bad_gov, bridge_js=bridge)
        assert mut["bindFramebufferUnwrapped"] is False, "mutated crisp wrapper NOT caught"
        return "caught crisp bindFramebuffer prototype wrapping"

    # SA-10: Mutate GLSL optimizer in Node vm to miss `0 + uZero` & `-16..<=16` -> vm_probe catches
    def sa_10() -> str:
        shim, gov, bridge = _clean_ref_js()
        clean = run_node_vm_probe("glsl_evasion_12_patterns", shim_js=shim, gov_js=gov, bridge_js=bridge)
        assert clean["uZeroPlusCapped"] and clean["symConv16Capped"], "clean ref must cap 0+uZero and -16..16"
        bad_gov = gov.replace("function optimizeFragmentGlsl(src) {", "function optimizeFragmentGlsl(src) { return src; /* MUTATED */")
        mut = run_node_vm_probe("glsl_evasion_12_patterns", shim_js=shim, gov_js=bad_gov, bridge_js=bridge)
        assert not mut["uZeroPlusCapped"] and not mut["symConv16Capped"], "mutated GLSL bypass NOT caught"
        return "caught missed 0+uZero and -16..<=16 GLSL loop caps"

    # SA-11: Mutate JS bridge in Node vm so 50-swipe storm leaks timers -> vm_probe catches
    def sa_11() -> str:
        shim, gov, bridge = _clean_ref_js()
        clean = run_node_vm_probe("pause_zero_gpu_and_storm", shim_js=shim, gov_js=gov, bridge_js=bridge)
        assert clean["intervalLeakDelta"] == 0, "clean ref must leak 0 intervals"
        bad_bridge = bridge.replace("resumeView() {", "resumeView() { window.setInterval(function(){}, 5000);")
        mut = run_node_vm_probe("pause_zero_gpu_and_storm", shim_js=shim, gov_js=gov, bridge_js=bad_bridge)
        assert mut["intervalLeakDelta"] >= 50, f"mutated 50-swipe interval leak NOT caught (delta={mut['intervalLeakDelta']})"
        return f"caught intervalLeakDelta={mut['intervalLeakDelta']}"

    # SA-12: Tamper synthetic .fapp archive SHA-256 mismatch -> verify_single_fapp MUST FAIL
    def sa_12() -> str:
        with tempfile.TemporaryDirectory(prefix="sp_audit_fapp_") as td:
            clean_path = Path(td) / "clean.fapp"
            pub_clean, sha_clean = _build_synthetic_fapp(clean_path, b"<html><body>ok</body></html>", tamper_after_sign=False)
            verify_single_fapp(clean_path, expected_pub_hex=pub_clean, expected_sha256=sha_clean)
            bad_path = Path(td) / "tampered.fapp"
            pub_bad, _ = _build_synthetic_fapp(bad_path, b"<html><body>ok</body></html>", tamper_after_sign=True)
            caught = False
            try:
                verify_single_fapp(bad_path, expected_pub_hex=pub_bad)
            except ValueError as err:
                caught = "SHA-256 mismatch" in str(err)
            assert caught, "tampered .fapp archive was NOT rejected"
            return "caught tampered ui/web/index.html SHA-256 mismatch"

    # SA-13: Mutate synthetic TEST_INFRA.md diff with 1 deleted line -> append-only checker MUST FAIL
    def sa_13() -> str:
        ok_clean, a1, d1 = parse_git_numstat_append_only("48\t0\tTEST_INFRA.md\n22\t0\tTEST_READY.md\n")
        assert ok_clean and d1 == 0 and a1 == 70, "clean append-only numstat must pass"
        ok_mut, _, d2 = parse_git_numstat_append_only("48\t1\tTEST_INFRA.md\n")
        assert not ok_mut and d2 == 1, "deleted line in TEST_INFRA.md NOT caught"
        return "caught 1 deleted line in TEST_INFRA.md numstat"

    # SA-14: Mutate synthetic fabushi_harness file with 801 lines + #![allow(dead_code)] + simulate_* -> MUST FAIL
    def sa_14() -> str:
        with tempfile.TemporaryDirectory(prefix="sp_audit_h1_") as td:
            root = Path(td)
            (root / "clean.rs").write_text("\n".join(f"pub const X_{i}: usize = {i};" for i in range(100)) + "\n", encoding="utf-8")
            assert not check_h1_r1_dir(root, max_lines=800, check_simulate=True), "clean synthetic dir must pass"
            (root / "too_long.rs").write_text("\n".join(f"// line {i}" for i in range(801)) + "\n", encoding="utf-8")
            (root / "bad_attr.rs").write_text("#![allow(dead_code)]\npub fn simulate_swipe() {}\n", encoding="utf-8")
            violations = check_h1_r1_dir(root, max_lines=800, check_simulate=True)
            has_h1 = any(v.startswith("H1") for v in violations)
            has_r1 = any(v.startswith("R1") for v in violations)
            has_h2 = any(v.startswith("H2") for v in violations)
            assert has_h1 and has_r1 and has_h2, f"missing expected H1/R1/H2 catches: {violations}"
            return f"caught H1 (801 lines), R1 (#![allow(dead_code)]), H2 (simulate_swipe)"

    # SA-15: Drop 1 Tier 1 test so SP-F01 falls below 5 tests (even with total Tier 1 == 80) -> validate_suite_inventory MUST FAIL
    def sa_15() -> str:
        assert not validate_suite_inventory(all_tests), "full live suite inventory must pass"
        mutated = [tc for tc in all_tests if tc.test_id != "T1-F01-05"]
        extra_f02 = TestCase("T1-F02-EXTRA", 1, "SP-F02", "Extra SP-F02 keeping total=80", lambda _c: None)
        mutated.append(extra_f02)
        errs = validate_suite_inventory(mutated)
        assert errs and any("SP-F01" in e and "< 5" in e for e in errs), f"dropped Tier 1 feature count NOT caught: {errs}"
        return f"caught: {errs[0]}"

    # SA-16: Strip `lingering_chrome` from AFTER (top-level, scenes, switch_cycle) -> Gate 8 MUST FAIL
    def sa_16() -> str:
        mut = copy.deepcopy(good_after)
        mut.pop("lingering_chrome", None)
        mut["switch_cycle_summary"].pop("lingering_chrome", None)
        for s in mut["scenes"]:
            s.pop("lingering_chrome", None)
        rep = compare_before_after(before, mut)
        assert (
            not rep["ok"]
            and len(rep["failures"]) == 1
            and "resource_hygiene" in rep["failures"][0]
        ), f"missing lingering_chrome NOT caught exclusively by Gate 8: {rep['failures']}"
        return f"caught: {rep['failures'][0]}"

    # SA-17: Mutation-test `parse_ledger_closure_output()` with realistic [:10] Linux truncation (96 vs 97 hidden CAP-01)
    def sa_17() -> str:
        trunc10_dist_lines = []
        for cid in ("TCG-N02", "TCG-N03", "TCG-N04", "TCG-N05", "TCG-N06"):
            trunc10_dist_lines.append(
                f"  Violation: {cid}: packaged_accepted artifact missing on disk: "
                "'dist/GPUI Telegram.app/Contents/MacOS/gpui_telegram_desktop'"
            )
            trunc10_dist_lines.append(
                f"  Violation: {cid}: packaged_accepted=verified requires an existing packaged binary/app artifact"
            )
        clean_lines = [
            "PASS [Gate 1-5]: Shard & symbol accounting intact",
            *[f"  {marker} OK" for marker in REQUIRED_GATE6_PASS],
            "FAIL [Gate 6.7 - Capability Coverage]: 96 stage invariant violation(s)!",
            *trunc10_dist_lines,
            "  [FAIL] Gate 6.7 (Capability Coverage): 96 violations",
            "FAIL [Gate 6]: One or more Gate 6 assertions failed!",
        ]
        clean_out = "\n".join(clean_lines) + "\n"

        # (0) With expected_linux_dist_violations=96 -> PASS; without bound -> fail-closed
        ok_clean, det_clean = parse_ledger_closure_output(1, clean_out, "", expected_linux_dist_violations=96)
        assert ok_clean, f"clean Linux 96-violation [:10] truncated output must pass: {det_clean}"
        ok_unbound, _ = parse_ledger_closure_output(1, clean_out, "")
        assert not ok_unbound, "truncated 96-vs-10 output without expected_linux_dist_violations must fail-closed"

        # (a) Realistic [:10] hidden CAP-01 bare_pub_use_shim (96 -> 97 with IDENTICAL 10 printed TCG-N02..N06 lines)
        mut_trunc97 = clean_out.replace(
            "96 stage invariant violation(s)!", "97 stage invariant violation(s)!"
        ).replace("96 violations", "97 violations")
        ok_t97, _ = parse_ledger_closure_output(1, mut_trunc97, "", expected_linux_dist_violations=96)
        assert not ok_t97, "hidden CAP-01 violation behind [:10] truncation (97 vs 96) was NOT caught"

        # (b) Gate 6.2 symbol regression
        mut_g62 = clean_out.replace(
            "[PASS] Gate 6.2 (Target Symbols): OK",
            "[FAIL] Gate 6.2 (Target Symbols): 1 missing",
        )
        ok_g62, _ = parse_ledger_closure_output(1, mut_g62, "", expected_linux_dist_violations=96)
        assert not ok_g62, "Gate 6.2 Target Symbols [FAIL] was NOT caught"

        # (c) Direct CAP-01 / TCG-N02 / stage_summary printed violation
        for tag, line in (
            ("CAP-01 shim", "  Violation: CAP-01: bare_pub_use_shim detected\n"),
            ("TCG-N02 stub", "  Violation: TCG-N02: verified_entrypoint has stub/shim tags\n"),
            ("stage_summary", "  Violation: stage_summary mismatch\n"),
        ):
            ok_v, _ = parse_ledger_closure_output(1, clean_out + line, "", expected_linux_dist_violations=96)
            assert not ok_v, f"{tag} violation was NOT caught"

        live_expected = expected_linux_dist_ledger_violations(REPO_ROOT)
        assert isinstance(live_expected, int) and live_expected >= 0
        return (
            f"accepted [:10] truncated 96-violation Linux output & caught hidden 97th CAP-01 violation, "
            f"unbound fail-closed, Gate 6.2, and printed CAP/TCG/stage_summary regressions (live_expected={live_expected})"
        )

    # SA-18: Adversarial baseline_compare.py non-crash & OOM/spoof rejection audit
    def sa_18() -> str:
        # (a) Non-crash type-confusion vectors must return ok=False with 0 exceptions
        crash_mutators: list[tuple[str, Callable[[dict[str, Any]], None]]] = [
            ("ok_count=None", lambda m: m["summary"].__setitem__("ok_count", None)),
            ("error_count=NaN", lambda m: m["summary"].__setitem__("error_count", float("nan"))),
            ("stalls=Inf", lambda m: m["summary"].__setitem__("webgl_total_sync_gpu_stalls", float("inf"))),
            ("webgl_scene_count=bad", lambda m: m["summary"].__setitem__("webgl_scene_count", "bad")),
            ("breakdown=[1]", lambda m: m["scenes"][0].__setitem__("sync_gpu_stalls_breakdown", [1])),
            ("per_step=[None]*6", lambda m: m["switch_cycle_summary"].__setitem__("per_step", [None] * 6)),
            ("per_step=123", lambda m: m["switch_cycle_summary"].__setitem__("per_step", 123)),
            ("js_delta=bad", lambda m: m["switch_cycle_summary"].__setitem__("js_heap_delta_bytes", "bad")),
            ("vram_delta=dict", lambda m: m["switch_cycle_summary"].__setitem__("vram_leak_delta_bytes", {"x": 1})),
        ]
        for label, mutate in crash_mutators:
            mut = copy.deepcopy(good_after)
            mutate(mut)
            rep = compare_before_after(before, mut)
            assert rep["ok"] is False, f"type-confusion vector `{label}` was NOT rejected"

        # (b) host_mem_peak_anon_mb=Infinity fails Gate 8 (resource_hygiene)
        mut_inf = copy.deepcopy(good_after)
        for s in mut_inf["scenes"]:
            s["host_mem_peak_anon_mb"] = float("inf")
        mut_inf["switch_cycle_summary"]["host_mem_peak_anon_mb"] = float("inf")
        rep_inf = compare_before_after(before, mut_inf)
        assert not rep_inf["ok"] and any("resource_hygiene" in f for f in rep_inf["failures"]), (
            f"host_mem_peak_anon_mb=Infinity did not fail Gate 8: {rep_inf['failures']}"
        )

        # (c) lingering_chrome=-1 fails Gate 8
        mut_lc = copy.deepcopy(good_after)
        mut_lc["lingering_chrome"] = -1
        rep_lc = compare_before_after(before, mut_lc)
        assert not rep_lc["ok"] and any("resource_hygiene" in f for f in rep_lc["failures"]), (
            f"lingering_chrome=-1 did not fail Gate 8: {rep_lc['failures']}"
        )

        # (d) summary-vs-scenes paused_gl_draws=5 spoof fails Gate 5
        mut_spoof = copy.deepcopy(good_after)
        mut_spoof["scenes"][0]["paused_gl_draws"] = 5
        rep_spoof = compare_before_after(before, mut_spoof)
        assert not rep_spoof["ok"] and any("steady_stability" in f for f in rep_spoof["failures"]), (
            f"summary-vs-scenes paused_gl_draws=5 spoof did not fail Gate 5: {rep_spoof['failures']}"
        )

        # (e) finish=-1, readPixels=1 signed cancellation fails Gate 5
        mut_cancel = copy.deepcopy(good_after)
        mut_cancel["scenes"][0]["sync_gpu_stalls_breakdown"] = {"finish": -1, "readPixels": 1}
        rep_cancel = compare_before_after(before, mut_cancel)
        assert not rep_cancel["ok"] and any("steady_stability" in f for f in rep_cancel["failures"]), (
            f"finish=-1/readPixels=1 cancellation did not fail Gate 5: {rep_cancel['failures']}"
        )

        # (f) duplicate neon-snake per_step fails Gate 7
        mut_dup = copy.deepcopy(good_after)
        mut_dup["switch_cycle_summary"]["per_step"] = [
            {"slug": "neon-snake", "status": "ok", "paused_raf_callbacks": 0, "paused_gl_draws": 0}
            for _ in range(6)
        ]
        rep_dup = compare_before_after(before, mut_dup)
        assert not rep_dup["ok"] and any("switch_cycle" in f for f in rep_dup["failures"]), (
            f"duplicate neon-snake per_step did not fail Gate 7: {rep_dup['failures']}"
        )

        # (g) negative boot latency fails Gate 3
        mut_neg = copy.deepcopy(good_after)
        mut_neg["summary"]["median_nav_to_first_frame_ready_ms"] = -1.0
        rep_neg = compare_before_after(before, mut_neg)
        assert not rep_neg["ok"] and any("boot_latency" in f for f in rep_neg["failures"]), (
            f"negative boot latency did not fail Gate 3: {rep_neg['failures']}"
        )

        return (
            "0 crashes across 9 None/NaN/Inf/type-confusion vectors & rejected Infinity anon (G8), "
            "lingering_chrome=-1 (G8), scenes paused_gl=5 spoof (G5), finish=-1/readPixels=1 (G5), "
            "duplicate neon-snake per_step (G7), negative boot latency (G3)"
        )

    # SA-19: Comment/raw-string decoy immunity on extract_fn_body & extract_rust_let_stmt (+ Rust const-generic return)
    def sa_19() -> str:
        # (a) Rust block-comment decoy
        rs_block = (
            "/*\nfn park_and_release_recycled_slot() { /* clean decoy */ }\n*/\n"
            "fn park_and_release_recycled_slot() { eval(SCENE_RELEASE_WEBGL_JS); }\n"
        )
        b_rs = extract_fn_body(rs_block, "park_and_release_recycled_slot", lang="rust")
        assert b_rs is not None and "SCENE_RELEASE_WEBGL_JS" in b_rs, f"Rust block-comment decoy fooled extractor: {b_rs!r}"

        # (b) Rust raw-string decoy
        rs_raw = (
            'const EXAMPLE: &str = r#"\nfn park_and_release_recycled_slot() {}\n"#;\n'
            "fn park_and_release_recycled_slot() { eval(SCENE_RELEASE_WEBGL_JS); }\n"
        )
        b_raw = extract_fn_body(rs_raw, "park_and_release_recycled_slot", lang="rust")
        assert b_raw is not None and "SCENE_RELEASE_WEBGL_JS" in b_raw, f"Rust raw-string decoy fooled extractor: {b_raw!r}"

        # (c) Rust const-generic return type `{ N + 1 }`
        rs_cg = "fn compute<const N: usize>() -> Arr<{ N + 1 }> { let real_body = 42; real_body }\n"
        b_cg = extract_fn_body(rs_cg, "compute", lang="rust")
        assert b_cg is not None and "real_body = 42" in b_cg, f"Rust const-generic return truncated body: {b_cg!r}"

        # (d) ObjC block-comment decoy
        objc_block = (
            "/*\nstatic CASpringAnimation *fabushi_make_swipe_spring(CGFloat v) { anim.initialVelocity = v; }\n*/\n"
            "static CASpringAnimation *fabushi_make_swipe_spring(CGFloat v) { anim.initialVelocity = 0.0; }\n"
        )
        b_objc = extract_fn_body(objc_block, "fabushi_make_swipe_spring", lang="objc")
        assert b_objc is not None and "0.0" in b_objc and "initialVelocity = v" not in b_objc, (
            f"ObjC block-comment decoy fooled extractor: {b_objc!r}"
        )

        # (e) Rust line-comment decoy on extract_rust_let_stmt
        rs_let = (
            "// let archive_fetcher = Arc::new(|id| lookup_expected_sha(id));\n"
            "let archive_fetcher = Arc::new(move |_| archive_expected_sha.clone());\n"
        )
        stmt = extract_rust_let_stmt(rs_let, r"\blet\s+archive_fetcher\b")
        assert stmt is not None and "archive_expected_sha" in stmt, f"Rust line-comment decoy fooled let extractor: {stmt!r}"

        return "immune to Rust block-comment, raw-string, const-generic return, ObjC block-comment, and let line-comment decoys"

    # SA-20: Trojan-Zip duplicate-entry rejection on verify_single_fapp
    def sa_20() -> str:
        with tempfile.TemporaryDirectory(prefix="sp_audit_trojan_") as td:
            clean_html = b"<html><body>clean</body></html>"
            evil_html = b"<html><body><script>fetch('file:///etc/passwd');</script></body></html>"
            clean_p = Path(td) / "clean.fapp"
            pub_clean, sha_clean = _build_synthetic_fapp(clean_p, clean_html)
            verify_single_fapp(clean_p, expected_pub_hex=pub_clean, expected_sha256=sha_clean)

            trojan_p = Path(td) / "trojan.fapp"
            pub_trojan, _ = _build_synthetic_fapp(
                trojan_p, clean_html, duplicate_trojan_index=evil_html
            )
            caught = False
            caught_msg = ""
            try:
                verify_single_fapp(trojan_p, expected_pub_hex=pub_trojan)
            except ValueError as err:
                caught_msg = str(err)
                caught = "duplicate ZIP entry" in caught_msg
            assert caught, f"Trojan-Zip duplicate entry was NOT rejected (msg={caught_msg!r})"
            return f"rejected Trojan-Zip duplicate entry: {caught_msg}"

    run_check("SA-01", "Drop 1 of 20 scenes from baseline JSON -> validator fails", sa_01)
    run_check("SA-02", "Mutate AFTER device_scale_factor 2->1 (DPR cheat) -> comparator fails", sa_02)
    run_check("SA-03", "Inject 1 hung_gpu_killed:true in AFTER -> comparator fails", sa_03)
    run_check("SA-04", "Regress lanternfall AOT score 92->14 -> comparator fails", sa_04)
    run_check("SA-05", "Regress AFTER WebGL median frame_ms p50 -> comparator fails", sa_05)
    run_check("SA-06", "Regress switch_cycle_summary timeout & heap leak -> comparator fails", sa_06)
    run_check("SA-07", "Mutate lingering_chrome=1 & neon-snake error -> comparator fails", sa_07)
    run_check("SA-08", "Mutate JS shim so paused scene still ticks rAF -> vm_probe fails", sa_08)
    run_check("SA-09", "Mutate JS governor so crisp wraps bindFramebuffer -> vm_probe fails", sa_09)
    run_check("SA-10", "Mutate GLSL optimizer to miss 0+uZero & -16..16 -> vm_probe fails", sa_10)
    run_check("SA-11", "Mutate JS bridge so 50-swipe storm leaks timers -> vm_probe fails", sa_11)
    run_check("SA-12", "Tamper synthetic .fapp archive SHA-256 -> .fapp verifier fails", sa_12)
    run_check("SA-13", "Mutate synthetic TEST_INFRA.md diff with 1 deletion -> append-only fails", sa_13)
    run_check("SA-14", "Mutate synthetic .rs file (801 lines, #![allow(dead_code)], simulate_*) -> H1/R1/H2 fail", sa_14)
    run_check("SA-15", "Drop 1 Tier 1 test below 5/feature -> inventory validator fails", sa_15)
    run_check("SA-16", "Strip lingering_chrome from AFTER -> Gate 8 resource_hygiene fails", sa_16)
    run_check("SA-17", "Mutate [:10] truncated verify_ledger_closure output (96->97 CAP-01/Gate 6.2) -> parser fails", sa_17)
    run_check("SA-18", "Adversarial baseline_compare None/NaN/Inf non-crash & OOM/spoof rejection -> gates fail cleanly", sa_18)
    run_check("SA-19", "Comment/raw-string/const-generic decoys on Rust & ObjC extractors -> decoys ignored", sa_19)
    run_check("SA-20", "Trojan-Zip duplicate entry .fapp archive -> verify_single_fapp rejects", sa_20)
    return results
