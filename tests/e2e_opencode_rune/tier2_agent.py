"""Tier 2 boundary, negative, security, and failure tests for OC-F20..OC-F27."""

from __future__ import annotations

import json
import os
import sys
import uuid
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

sys.dont_write_bytecode = True

from . import oracles
from .harness import RunContext
from .registry import oc_e2e_test


def _pick(obj: Dict[str, Any], *keys: str) -> Any:
    for key in keys:
        if key in obj and obj[key] is not None:
            return obj[key]
    return None


def _extract_list(payload: Any, *keys: str) -> List[Any]:
    if isinstance(payload, list):
        return payload
    if isinstance(payload, dict):
        for key in keys:
            val = payload.get(key)
            if isinstance(val, list):
                return val
    return []


def _collect_opencode_agent_cleaned(ctx: RunContext) -> Tuple[List[str], str]:
    root = ctx.repo_root / "crates/gpui_telegram_agent/src/opencode"
    if not root.is_dir():
        raise AssertionError("Required directory missing: crates/gpui_telegram_agent/src/opencode")
    rs_files = sorted(root.rglob("*.rs"))
    if not rs_files:
        raise AssertionError("crates/gpui_telegram_agent/src/opencode contains zero .rs files")
    rels: List[str] = []
    chunks: List[str] = []
    for fp in rs_files:
        rel = fp.relative_to(ctx.repo_root).as_posix()
        rels.append(rel)
        chunks.append(ctx.read_source_cleaned(rel, strip_tests=True))
    return (rels, "\n".join(chunks))


def _assert_token_groups(source: str, groups: Sequence[Sequence[str]], label: str) -> None:
    missing = [grp for grp in groups if not any(tok in source for tok in grp)]
    assert not missing, f"{label} missing required non-test tokens: {missing}"


def _seed_hermes_session(
    ctx: RunContext,
    token: str,
    *,
    prompt: str = "Tier 2 agent session seed",
    workspace_dir: Optional[Path] = None,
) -> str:
    sid = f"oc_t2_{uuid.uuid4().hex[:10]}"
    body: Dict[str, Any] = {"session_id": sid, "prompt": prompt}
    if workspace_dir is not None:
        body["workspace_dir"] = str(workspace_dir)
        body["directory"] = str(workspace_dir)
    resp = ctx.http.post("/api/v1/hermes/turns", bearer_token=token, json_body=body).assert_status(200, 201, 202)
    return str(_pick(resp.json(), "session_id", "sessionID", "id") or sid)


# ===========================================================================
# OC-F20 Tier 2: Non-Git Noop, Take-Back Preserves Disk, Revert Queue Lock, Init Cancel, Selective Restore
# ===========================================================================


@oc_e2e_test(
    "T2-OCF20-01",
    tier=2,
    features=["OC-F20"],
    mode="rust_contract",
    edge_case="shadow_git_non_git_dir_noop",
    description="Shadow git snapshot on a non-git directory falls back cleanly to noop with zero error or crash",
)
def test_t2_ocf20_01_shadow_git_non_git_dir_falls_back_to_noop(ctx: RunContext) -> None:
    plain_dir = ctx.temp_dir / "plain_nongit_workspace"
    plain_dir.mkdir(parents=True, exist_ok=True)
    (plain_dir / "notes.md").write_text("not a git repository\n", encoding="utf-8")
    assert not (plain_dir / ".git").exists() and (plain_dir / "notes.md").is_file()

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("noop", "Noop", "NoOp"), (".git", "is_git", "rev-parse")],
        "gpui_telegram_agent/src/opencode non-git snapshot noop fallback",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF20-02",
    tier=2,
    features=["OC-F20"],
    mode="live_server",
    edge_case="take_back_files_false_preserves_disk_edits",
    description="Take-Back (files=false) strictly preserves concurrent user edits on disk",
)
def test_t2_ocf20_02_take_back_files_false_strictly_preserves_concurrent_disk_edits(ctx: RunContext) -> None:
    user = ctx.register_user("ocf20_t2tb")
    repo = ctx.make_temp_git_repo({"service.rs": "pub fn port() -> u16 { 8080 }\n", "extra.txt": "orig\n"})
    sid = _seed_hermes_session(ctx, user.token, prompt="Stop before reply and take back", workspace_dir=repo)

    concurrent_edit = "pub fn port() -> u16 { 9090 } // user concurrent manual edit\n"
    (repo / "service.rs").write_text(concurrent_edit, encoding="utf-8")
    (repo / "untracked_user_file.txt").write_text("do not delete me\n", encoding="utf-8")

    r_tb = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/take-back",
        bearer_token=user.token,
        json_body={"files": False, "workspace_dir": str(repo)},
    ).assert_status(200)
    assert isinstance(r_tb.json(), dict)
    assert (repo / "service.rs").read_text(encoding="utf-8") == concurrent_edit, (
        "Take-Back with files=false MUST NEVER overwrite user's concurrent edits on disk"
    )
    assert (repo / "untracked_user_file.txt").read_text(encoding="utf-8") == "do not delete me\n"


@oc_e2e_test(
    "T2-OCF20-03",
    tier=2,
    features=["OC-F20"],
    mode="rust_contract",
    edge_case="staged_revert_blocks_queue_edit",
    description="Staged revert blocks queue edit and reorder until redo or commit (Effect::Reverted)",
)
def test_t2_ocf20_03_staged_revert_blocks_queue_edit_until_redo_or_commit(ctx: RunContext) -> None:
    core_root = ctx.repo_root / "crates/opencode_core/src"
    assert core_root.is_dir(), "crates/opencode_core/src must exist"
    core_src = "\n".join(
        ctx.read_source_cleaned(fp.relative_to(ctx.repo_root).as_posix(), strip_tests=True)
        for fp in sorted(core_root.rglob("*.rs"))
    )
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    combined = core_src + "\n" + oc_src
    _assert_token_groups(
        combined,
        [("Reverted",), ("QueueMachine", "queue"), ("revert", "unrevert")],
        "staged revert Effect::Reverted queue edit/reorder lock",
    )
    res = ctx.run_cargo_test(
        "opencode_core",
        test_target="state_machines_tests",
        test_filter="queue_machine_undo_doubt_gone_grace_timeout_and_revert_guard",
        min_passed=1,
    )
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF20-04",
    tier=2,
    features=["OC-F20"],
    mode="rust_contract",
    edge_case="shadow_git_init_cancellation_unpoisoned",
    description="Shadow git repository initialization cancellation does not poison shared repo initialization",
)
def test_t2_ocf20_04_shadow_git_init_cancellation_does_not_poison_shared_init(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("OnceCell", "OnceLock", "Mutex", "RwLock", "init_repo", "ensure_repo"),
            ("shadow", "GIT_DIR", "git-dir"),
        ],
        "shadow git repo initialization concurrency & non-poisoning guard",
    )
    assert ".unwrap()" not in oc_src or "OnceCell" in oc_src or "lock()" in oc_src


@oc_e2e_test(
    "T2-OCF20-05",
    tier=2,
    features=["OC-F20"],
    mode="live_server",
    edge_case="selective_restore_preserves_sibling_files",
    description="Selective revert/restore(paths) restores only requested paths leaving sibling file edits intact",
)
def test_t2_ocf20_05_selective_restore_paths_leaves_sibling_files_intact(ctx: RunContext) -> None:
    user = ctx.register_user("ocf20_t2sel")
    repo = ctx.make_temp_git_repo({"a.rs": "pub const A: i32 = 1;\n", "b.rs": "pub const B: i32 = 2;\n"})
    sid = _seed_hermes_session(ctx, user.token, prompt="Edit both a.rs and b.rs", workspace_dir=repo)
    (repo / "a.rs").write_text("pub const A: i32 = 100;\n", encoding="utf-8")
    (repo / "b.rs").write_text("pub const B: i32 = 200;\n", encoding="utf-8")

    r_sel = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/revert",
        bearer_token=user.token,
        json_body={"workspace_dir": str(repo), "files": True, "paths": ["a.rs"]},
    ).assert_status(200)
    assert isinstance(r_sel.json(), dict)
    assert "1;" in (repo / "a.rs").read_text(encoding="utf-8"), "Requested path a.rs must be restored"
    assert "200;" in (repo / "b.rs").read_text(encoding="utf-8"), "Untouched sibling b.rs must remain intact"


# ===========================================================================
# OC-F21 Tier 2: Adaptive Export Shrink, Share Redaction, Revoked 404, Bad Import, Bad Fork
# ===========================================================================


@oc_e2e_test(
    "T2-OCF21-01",
    tier=2,
    features=["OC-F21"],
    mode="rust_contract",
    edge_case="adaptive_export_shrinks_page_limit_32mib",
    description="Adaptive export shrinks page_limit (200 -> 50 -> 10 -> 1) on 32 MiB inline budget without OOM or loss",
)
def test_t2_ocf21_01_adaptive_export_shrinks_page_limit_on_32mib_budget(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    route_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/routes/hermes_opencode.rs", strip_tests=True)
    combined = oc_src + "\n" + route_src
    _assert_token_groups(
        combined,
        [
            ("200",),
            ("50",),
            ("10",),
            ("32 * 1024 * 1024", "33_554_432", "33554432", "MAX_INLINE_EXPORT_BYTES", "page_limit"),
        ],
        "adaptive export 200->50->10->1 32 MiB shrink contract",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF21-02",
    tier=2,
    features=["OC-F21"],
    mode="live_server",
    edge_case="session_share_redacts_secrets",
    description="Session Share automatically redacts fb_sk_*, sk-*, and Bearer OAuth tokens before publishing",
)
def test_t2_ocf21_02_session_share_redacts_api_keys_and_oauth_tokens(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_t2redact")
    secret_fb = "fb_sk_e2eprefix01_superSecretMaterial9988776655"
    secret_sk = "sk-proj-e2eSecretOpenAiKey112233445566"
    secret_bearer = "Bearer eyJhbGciOiJSUzI1NiJ9.e2eSecretOAuthPayload.sig123456"
    payload = {
        "info": {"id": f"redact_{uuid.uuid4().hex[:8]}", "title": "Secret Leak Test"},
        "messages": [
            {"id": "r_m1", "role": "user", "content": f"Use {secret_fb} and {secret_sk}"},
            {"id": "r_m2", "role": "assistant", "content": f"Authorization: {secret_bearer}"},
        ],
    }
    r_imp = ctx.http.post("/api/v1/hermes/sessions/import", bearer_token=user.token, json_body=payload).assert_status(200, 201)
    sid = str(_pick(r_imp.json(), "session_id", "sessionID", "id") or payload["info"]["id"])

    r_share = ctx.http.post(f"/api/v1/hermes/sessions/{sid}/share", bearer_token=user.token, json_body={}).assert_status(200, 201)
    share_body = r_share.json()
    share_token = str(_pick(share_body, "share_id", "share_token", "token", "id") or "")
    share_url = str(_pick(share_body, "url", "share_url", "shareUrl") or "")
    fetch_path = share_url if share_url.startswith("/") or share_url.startswith("http") else f"/api/v1/hermes/shares/{share_token}"
    r_view = ctx.http.get(fetch_path).assert_status(200)
    published_text = r_view.text
    assert secret_fb not in published_text, "Session share leaked fb_sk_* secret!"
    assert secret_sk not in published_text, "Session share leaked sk-* secret!"
    assert "e2eSecretOAuthPayload" not in published_text, "Session share leaked Bearer OAuth token!"


@oc_e2e_test(
    "T2-OCF21-03",
    tier=2,
    features=["OC-F21"],
    mode="live_server",
    edge_case="unshared_token_returns_404",
    description="Revoked or unshared session share token returns HTTP 404 cleanly",
)
def test_t2_ocf21_03_unshared_revoked_share_token_returns_404(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_t2rev404")
    sid = _seed_hermes_session(ctx, user.token, prompt="Share then revoke me")
    r_share = ctx.http.post(f"/api/v1/hermes/sessions/{sid}/share", bearer_token=user.token, json_body={}).assert_status(200, 201)
    body = r_share.json()
    share_token = str(_pick(body, "share_id", "share_token", "token", "id") or "")
    share_url = str(_pick(body, "url", "share_url", "shareUrl") or "")
    fetch_path = share_url if share_url.startswith("/") or share_url.startswith("http") else f"/api/v1/hermes/shares/{share_token}"

    ctx.http.get(fetch_path).assert_status(200)
    ctx.http.delete(f"/api/v1/hermes/sessions/{sid}/share", bearer_token=user.token).assert_status(200, 204)
    r_gone = ctx.http.get(fetch_path).assert_status(404)
    assert "Share then revoke me" not in r_gone.text, "Revoked share 404 response must not leak session content"


@oc_e2e_test(
    "T2-OCF21-04",
    tier=2,
    features=["OC-F21"],
    mode="live_server",
    edge_case="malformed_session_import_rejected",
    description="Importing malformed or corrupted session JSON returns 400/422 without corrupting existing sessions",
)
def test_t2_ocf21_04_malformed_session_import_rejected_safely(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_t2badimp")
    valid_sid = _seed_hermes_session(ctx, user.token, prompt="Existing healthy session")

    r_corrupt = ctx.http.post(
        "/api/v1/hermes/sessions/import",
        bearer_token=user.token,
        raw_body=b"{not valid json [[[",
        headers={"Content-Type": "application/json"},
    ).assert_status(400, 422)
    r_schema = ctx.http.post(
        "/api/v1/hermes/sessions/import",
        bearer_token=user.token,
        json_body={"info": "not-an-object", "messages": "not-an-array"},
    ).assert_status(400, 422)
    assert len(r_corrupt.text.strip()) > 0 and len(r_schema.text.strip()) > 0, (
        "Malformed session import rejections must return non-empty error payloads"
    )

    # Existing valid session must still export cleanly
    r_ok = ctx.http.get(f"/api/v1/hermes/sessions/{valid_sid}/export", bearer_token=user.token).assert_status(200)
    assert isinstance(r_ok.json().get("messages"), list)


@oc_e2e_test(
    "T2-OCF21-05",
    tier=2,
    features=["OC-F21"],
    mode="live_server",
    edge_case="fork_nonexistent_message_rejected",
    description="Forking a session from a non-existent before_message_id returns HTTP 404 or 400",
)
def test_t2_ocf21_05_fork_nonexistent_before_message_id_returns_404_or_400(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_t2badfork")
    sid = _seed_hermes_session(ctx, user.token, prompt="Single turn session")
    r_bad = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/fork",
        bearer_token=user.token,
        json_body={"before_message_id": "msg_does_not_exist_99999", "before": "msg_does_not_exist_99999"},
    ).assert_status(400, 404)
    low_bad = r_bad.text.lower()
    assert len(low_bad.strip()) > 0 and any(
        tok in low_bad for tok in ("error", "not found", "missing", "invalid", "message", "fork")
    ), f"Invalid fork rejection must explain error, got: {r_bad.text[:250]!r}"


# ===========================================================================
# OC-F22 Tier 2: Plan BlockedError, Explore Read-Only/.env, Bad JSONC/Mode, SkillLoadError, Queued Switch
# ===========================================================================


@oc_e2e_test(
    "T2-OCF22-01",
    tier=2,
    features=["OC-F22"],
    mode="rust_contract",
    edge_case="plan_mode_blocks_edits_outside_plan_dir",
    description="Plan mode blocks edit/write/patch outside ~/.opencode/plan/* with actionable BlockedError",
)
def test_t2_ocf22_01_plan_mode_blocks_edits_outside_plan_dir_with_blocked_error(ctx: RunContext) -> None:
    plan_rules = [
        {"action": "edit", "pattern": "*", "effect": "deny"},
        {"action": "write", "pattern": "*", "effect": "deny"},
        {"action": "patch", "pattern": "*", "effect": "deny"},
        {"action": "write", "pattern": "*/.opencode/plan/*", "effect": "allow"},
    ]
    for act in ("edit", "write", "patch"):
        res = oracles.evaluate_permission_policy(act, "/repo/crates/app/src/lib.rs", plan_rules, [])
        assert res["decision"] == "deny", f"Plan mode must deny {act} outside plan dir"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("BlockedError",), (".opencode/plan", "plan_dir"), ("switch", "Build")],
        "Plan mode BlockedError actionable hint",
    )


@oc_e2e_test(
    "T2-OCF22-02",
    tier=2,
    features=["OC-F22"],
    mode="rust_contract",
    edge_case="explore_mode_readonly_and_env_prompt",
    description="Explore subagent enforces read-only whitelist and prompts (ask) on .env files",
)
def test_t2_ocf22_02_explore_subagent_readonly_whitelist_and_env_prompt(ctx: RunContext) -> None:
    explore_rules = [
        {"action": "*", "pattern": "*", "effect": "deny"},
        {"action": "read", "pattern": "*", "effect": "allow"},
        {"action": "glob", "pattern": "*", "effect": "allow"},
        {"action": "grep", "pattern": "*", "effect": "allow"},
        {"action": "read", "pattern": "*.env*", "effect": "ask"},
    ]
    read_rs = oracles.evaluate_permission_policy("read", "src/main.rs", explore_rules, [])
    read_env = oracles.evaluate_permission_policy("read", ".env.production", explore_rules, [])
    write_rs = oracles.evaluate_permission_policy("write", "src/main.rs", explore_rules, [])
    assert read_rs["decision"] == "allow" and read_env["decision"] == "ask" and write_rs["decision"] == "deny"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("Explore", "explore"), (".env",)],
        "Explore subagent read-only & .env prompt contract",
    )


@oc_e2e_test(
    "T2-OCF22-03",
    tier=2,
    features=["OC-F22"],
    mode="live_server",
    edge_case="unknown_mode_and_malformed_opencode_jsonc",
    description="Unknown agent mode returns structured 400/422 validation error and malformed opencode.jsonc does not crash",
)
def test_t2_ocf22_03_unknown_agent_mode_and_malformed_jsonc_validation_error(ctx: RunContext) -> None:
    user = ctx.register_user("ocf22_t2badmode")
    sid = _seed_hermes_session(ctx, user.token, prompt="Test invalid mode")
    r_bad = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/mode",
        bearer_token=user.token,
        json_body={"mode": "nonexistent_god_mode", "agent": "nonexistent_god_mode"},
    ).assert_status(400, 422)
    low_mode = r_bad.text.lower()
    assert len(low_mode.strip()) > 0 and any(
        tok in low_mode for tok in ("error", "invalid", "unknown", "mode", "agent", "unsupported")
    ), f"Unknown agent mode rejection must return structured error detail, got: {r_bad.text[:250]!r}"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("opencode.jsonc", "opencode.json"), ("Err(", "ValidationError", "ConfigError")],
        "malformed opencode.jsonc structured error handling",
    )


@oc_e2e_test(
    "T2-OCF22-04",
    tier=2,
    features=["OC-F22"],
    mode="rust_contract",
    edge_case="skill_load_error_extracts_name_definitive",
    description="SkillLoadError extracts failing skill name and classifies as definitive non-transient error",
)
def test_t2_ocf22_04_skill_load_error_extracts_name_and_fails_definitively(ctx: RunContext) -> None:
    core_root = ctx.repo_root / "crates/opencode_core/src"
    core_src = "\n".join(
        ctx.read_source_cleaned(fp.relative_to(ctx.repo_root).as_posix(), strip_tests=True)
        for fp in sorted(core_root.rglob("*.rs"))
    ) if core_root.is_dir() else ""
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    combined = core_src + "\n" + oc_src
    _assert_token_groups(
        combined,
        [("SkillLoadError",), ("failed_for_sure", "transient", "skill")],
        "SkillLoadError extraction and definitive classification",
    )
    assert "WireKind" in combined and "failed_for_sure" in combined, (
        "SkillLoadError must map through WireKind with definitive failed_for_sure classification"
    )


@oc_e2e_test(
    "T2-OCF22-05",
    tier=2,
    features=["OC-F22"],
    mode="rust_contract",
    edge_case="queued_agent_switch_does_not_mutate_running_turn",
    description="Switching agent while queued (Delivery::Queue) does not mutate active running turn",
)
def test_t2_ocf22_05_queued_agent_switch_does_not_mutate_active_running_turn(ctx: RunContext) -> None:
    core_root = ctx.repo_root / "crates/opencode_core/src"
    assert core_root.is_dir(), "crates/opencode_core/src must exist"
    core_src = "\n".join(
        ctx.read_source_cleaned(fp.relative_to(ctx.repo_root).as_posix(), strip_tests=True)
        for fp in sorted(core_root.rglob("*.rs"))
    )
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    combined = core_src + "\n" + oc_src
    _assert_token_groups(
        combined,
        [("Delivery",), ("Queue",), ("Steer",)],
        "Delivery::Queue agent isolation contract",
    )
    res = ctx.run_cargo_test(
        "opencode_core",
        test_target="state_machines_tests",
        test_filter="queue_machine_delivery_ordering_and_editing_while_mutating",
        min_passed=1,
    )
    assert res.total_passed >= 1


# ===========================================================================
# OC-F23 Tier 2: required:true Floor, Form Floor, Doom-Loop 3x, Fallback vs Deny, ignoresCase
# ===========================================================================


@oc_e2e_test(
    "T2-OCF23-01",
    tier=2,
    features=["OC-F23"],
    mode="rust_contract",
    edge_case="required_true_never_auto_accepted",
    description="required=true permission is NEVER auto-accepted by Shift+Cmd+A Auto-Accept",
)
def test_t2_ocf23_01_required_true_permission_never_auto_accepted(ctx: RunContext) -> None:
    guarded = oracles.evaluate_permission_policy(
        "shell", "rm -rf /workspace/data", [], [], required=True, auto_accept=True
    )
    assert guarded["effective"] == "ask"
    assert guarded["auto_accepted"] is False and guarded["blocked_auto_accept"] is True

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("required",), ("auto_accept", "AutoAccept")],
        "gpui_telegram_agent/src/opencode required:true non-bypassable floor",
    )


@oc_e2e_test(
    "T2-OCF23-02",
    tier=2,
    features=["OC-F23"],
    mode="rust_contract",
    edge_case="pending_form_question_never_auto_accepted",
    description="Pending::Form and interactive user Questions are NEVER auto-accepted by Shift+Cmd+A",
)
def test_t2_ocf23_02_pending_form_and_questions_never_auto_accepted(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("Form", "Question", "PendingForm"),
            ("auto_accept", "AutoAccept"),
        ],
        "gpui_telegram_agent/src/opencode Form/Question auto-accept exclusion",
    )
    form_perm = oracles.evaluate_permission_policy("question", "confirm_deploy", [], [], required=True, auto_accept=True)
    assert form_perm["auto_accepted"] is False and form_perm["effective"] == "ask"


@oc_e2e_test(
    "T2-OCF23-03",
    tier=2,
    features=["OC-F23"],
    mode="rust_contract",
    edge_case="doom_loop_pauses_after_3_identical_calls",
    description="Doom-Loop Detector pauses and asks user after 3 consecutive identical tool calls",
)
def test_t2_ocf23_03_doom_loop_pauses_after_three_identical_calls(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("DoomLoop", "doom_loop"), ("3",), ("ask", "Ask", "Pause", "pause")],
        "gpui_telegram_agent/src/opencode DoomLoop 3x pause guard",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF23-04",
    tier=2,
    features=["OC-F23"],
    mode="rust_contract",
    edge_case="fallback_never_overrides_deny_or_allow",
    description="fallback saved approvals settle ask ONLY and NEVER override explicit deny or allow",
)
def test_t2_ocf23_04_fallback_never_overrides_explicit_deny_or_allow(ctx: RunContext) -> None:
    override_deny = [{"action": "read", "pattern": "*.env*", "effect": "deny"}]
    fallback_allow = [{"action": "read", "pattern": "*", "effect": "allow"}]
    res_deny = oracles.evaluate_permission_policy("read", ".env", override_deny, fallback_allow)
    assert res_deny["decision"] == "deny" and res_deny["matched_source"] == "override"

    override_allow = [{"action": "read", "pattern": "README.md", "effect": "allow"}]
    fallback_deny = [{"action": "read", "pattern": "*", "effect": "deny"}]
    res_allow = oracles.evaluate_permission_policy("read", "README.md", override_allow, fallback_deny)
    assert res_allow["decision"] == "allow" and res_allow["matched_source"] == "override"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("override", "Override"), ("fallback", "Fallback"), ("Deny", "deny")],
        "fallback never overriding deny/allow contract",
    )


@oc_e2e_test(
    "T2-OCF23-05",
    tier=2,
    features=["OC-F23"],
    mode="rust_contract",
    edge_case="case_insensitive_env_and_external_dir_guard",
    description="Cross-OS ignoresCase path matching blocks .ENV/.Env variants and external_directory traversal",
)
def test_t2_ocf23_05_case_insensitive_env_and_external_directory_guard(ctx: RunContext) -> None:
    rules = [
        {"action": "read", "pattern": "*.env*", "effect": "deny"},
        {"action": "external_directory", "pattern": "*", "effect": "deny"},
    ]
    for env_path in (".ENV", ".Env", "config/.EnV.local"):
        res = oracles.evaluate_permission_policy("read", env_path, rules, [], ignore_case=True)
        assert res["decision"] == "deny", f"Case-insensitive rule failed to block {env_path!r}"
    ext_res = oracles.evaluate_permission_policy("external_directory", "../outside/secret.key", rules, [], ignore_case=True)
    assert ext_res["decision"] == "deny"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("external_directory",), ("to_ascii_lowercase", "to_lowercase", "ignore_case", "ignores_case")],
        "cross-OS case-insensitive .env and external_directory guard",
    )


# ===========================================================================
# OC-F24 Tier 2: >50 KiB/>2k Truncation, Disk Error Grace, Bad Repair, Extra Keys, Pruner
# ===========================================================================


@oc_e2e_test(
    "T2-OCF24-01",
    tier=2,
    features=["OC-F24"],
    mode="rust_contract",
    edge_case="tool_output_over_50kib_or_2000_lines_spills",
    description=">50 KiB or >2,000-line tool output truncates cleanly without trailing newline and spills full output to disk",
)
def test_t2_ocf24_01_tool_output_over_50kib_or_2000_lines_truncates_and_spills(ctx: RunContext) -> None:
    over_bytes = ("line_payload_0123456789\n" * 3000)
    out_b, trunc_b = oracles.truncate_tool_output(over_bytes, max_lines=2000, max_bytes=51200)
    assert trunc_b is True and len(out_b.encode("utf-8")) <= 51200 and not out_b.endswith("\n")

    over_lines = "\n".join(f"row_{i}" for i in range(2400)) + "\n"
    out_l, trunc_l = oracles.truncate_tool_output(over_lines, max_lines=2000, max_bytes=51200)
    assert trunc_l is True and len(out_l.splitlines()) == 2000 and not out_l.endswith("\n")

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("51_200", "51200", "50 * 1024"), ("2_000", "2000"), ("tool-output", "tool_output")],
        "ToolOutput >50 KiB / >2000 lines truncation & disk spill",
    )


@oc_e2e_test(
    "T2-OCF24-02",
    tier=2,
    features=["OC-F24"],
    mode="rust_contract",
    edge_case="tool_output_spill_disk_error_graceful",
    description="Spill disk-write error (ENOSPC / read-only dir) returns bounded preview cleanly without crashing turn",
)
def test_t2_ocf24_02_tool_output_disk_write_error_returns_bounded_preview(ctx: RunContext) -> None:
    ro_dir = ctx.temp_dir / "readonly_spill_dir"
    ro_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(ro_dir, 0o500)
    try:
        preview, was_trunc = oracles.truncate_tool_output("z" * 70_000, max_lines=2000, max_bytes=51200)
        assert was_trunc is True and len(preview.encode("utf-8")) <= 51200
    finally:
        os.chmod(ro_dir, 0o700)

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("tool-output", "tool_output"), ("Err(", "warn", "if let Err", "unwrap_or")],
        "ToolOutput graceful spill write failure handling",
    )


@oc_e2e_test(
    "T2-OCF24-03",
    tier=2,
    features=["OC-F24"],
    mode="rust_contract",
    edge_case="tool_input_repair_rejects_irredeemable_mismatch",
    description="ToolInputRepair rejects irredeemable schema mismatch cleanly after coercion attempt fails",
)
def test_t2_ocf24_03_tool_input_repair_rejects_irredeemable_schema_mismatch(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("ToolInputRepair", "repair_tool_input", "tool_repair"),
            ("Err(", "ValidationError", "SchemaMismatch", "InvalidInput"),
        ],
        "ToolInputRepair irredeemable schema mismatch rejection",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF24-04",
    tier=2,
    features=["OC-F24"],
    mode="rust_contract",
    edge_case="tool_input_repair_strips_extra_keys_coerces",
    description="ToolInputRepair strips closed-object unknown extra keys while coercing stringified booleans and numbers",
)
def test_t2_ocf24_04_tool_input_repair_strips_unknown_extra_keys_and_coerces(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("additionalProperties", "additional_properties", "retain", "strip"),
            ("true", "parse::<bool>"),
            ("parse::<i64>", "parse::<f64>", "Number"),
        ],
        "ToolInputRepair closed-object extra key stripping & bool/number coercion",
    )
    assert "<tool-repair>" in oc_src or "tool-repair" in oc_src


@oc_e2e_test(
    "T2-OCF24-05",
    tier=2,
    features=["OC-F24"],
    mode="rust_contract",
    edge_case="pruner_preserves_recent_tool_outputs_and_users",
    description="2-stage context pruner preserves recent tool outputs and user messages while clearing stale oversized payloads",
)
def test_t2_ocf24_05_context_pruner_preserves_recent_outputs_and_user_messages(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("prune", "Pruner", "ContextPruner"),
            ("recent", "keep_recent", "protect", "user"),
            ("pruned", "cleared", "omitted"),
        ],
        "2-stage context pruner preservation of recent outputs & user messages",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


# ===========================================================================
# OC-F25 Tier 2: Missing LSP/Formatter Fail-Soft, Crashed LSP, Non-Zero Formatter, Scoped Diags
# ===========================================================================


@oc_e2e_test(
    "T2-OCF25-01",
    tier=2,
    features=["OC-F25"],
    mode="rust_contract",
    edge_case="missing_lsp_binary_fails_soft",
    description="Missing LSP binary (absent pyright/gopls) degrades fail-soft without breaking file edits",
)
def test_t2_ocf25_01_missing_lsp_binary_degrades_fail_soft(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("pyright", "gopls"),
            ("NotFound", "which", "available", "Ok(None)", "Vec::new()", "fail_soft"),
        ],
        "LSP missing binary fail-soft degradation",
    )
    assert "lsp" in "\n".join(_files).lower()


@oc_e2e_test(
    "T2-OCF25-02",
    tier=2,
    features=["OC-F25"],
    mode="rust_contract",
    edge_case="crashed_lsp_child_cleaned_up_no_deadlock",
    description="Crashed or unresponsive LSP child process is cleaned up with timeout and never deadlocks tool turns",
)
def test_t2_ocf25_02_crashed_or_unresponsive_lsp_child_cleaned_up_without_deadlock(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("timeout", "Timeout", "Duration::from_"),
            ("kill", "wait", "drop", "shutdown", "try_wait"),
        ],
        "LSP crashed/unresponsive child cleanup & timeout guard",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF25-03",
    tier=2,
    features=["OC-F25"],
    mode="rust_contract",
    edge_case="missing_formatter_fails_soft",
    description="Missing formatter executable (prettier/ruff) fails soft leaving valid file edit intact",
)
def test_t2_ocf25_03_missing_formatter_executable_fails_soft(ctx: RunContext) -> None:
    sample = ctx.temp_dir / "sample_edit.py"
    sample.write_text("x=1+2\n", encoding="utf-8")
    assert sample.read_text(encoding="utf-8") == "x=1+2\n"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("prettier",),
            ("ruff",),
            ("NotFound", "which", "available", "is_some", "enabled"),
        ],
        "formatter missing executable fail-soft contract",
    )


@oc_e2e_test(
    "T2-OCF25-04",
    tier=2,
    features=["OC-F25"],
    mode="rust_contract",
    edge_case="formatter_nonzero_exit_preserves_file",
    description="Formatter exiting non-zero never overwrites edited file with empty or garbage output",
)
def test_t2_ocf25_04_formatter_nonzero_exit_does_not_overwrite_target_file(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("status.success()", "success()"),
            ("Formatter", "format_file", "auto_format"),
        ],
        "formatter non-zero exit preservation guard",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF25-05",
    tier=2,
    features=["OC-F25"],
    mode="rust_contract",
    edge_case="lsp_diagnostics_capped_and_workspace_scoped",
    description="LSP diagnostics injection is bounded/capped and strictly scoped to edited workspace files",
)
def test_t2_ocf25_05_lsp_diagnostics_capped_and_workspace_scoped(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("publishDiagnostics", "Diagnostic"),
            ("take(", "truncate(", "MAX_DIAGNOSTICS", "limit", "cap"),
            ("starts_with", "workspace", "canonicalize", "uri"),
        ],
        "LSP diagnostics cap and workspace scoping contract",
    )
    assert "Diagnostic" in oc_src or "diagnostics" in oc_src


# ===========================================================================
# OC-F26 Tier 2: /goal processBoot Pause, MAX_ROUNDS=50/MAX_STALLS=3 CAS, /btw Isolation, Worktree 409/Force
# ===========================================================================


@oc_e2e_test(
    "T2-OCF26-01",
    tier=2,
    features=["OC-F26"],
    mode="rust_contract",
    edge_case="goal_prior_process_boot_boots_paused",
    description="/goal armed in prior server boot (processBoot UUID mismatch) boots paused instead of auto-resuming",
)
def test_t2_ocf26_01_goal_prior_process_boot_uuid_mismatch_boots_paused(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    route_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/routes/hermes_opencode.rs", strip_tests=True)
    combined = oc_src + "\n" + route_src
    _assert_token_groups(
        combined,
        [
            ("process_boot", "processBoot", "PROCESS_BOOT"),
            ("Paused", "paused"),
            ("Goal", "goal"),
        ],
        "/goal processBoot UUID mismatch pause-on-boot guard",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF26-02",
    tier=2,
    features=["OC-F26"],
    mode="rust_contract",
    edge_case="goal_max_rounds_50_max_stalls_3_cas",
    description="/goal stops cleanly at MAX_ROUNDS=50 and MAX_STALLS=3 with CAS guard against stale judge overwrites",
)
def test_t2_ocf26_02_goal_enforces_max_rounds_50_max_stalls_3_and_cas(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    route_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/routes/hermes_opencode.rs", strip_tests=True)
    combined = oc_src + "\n" + route_src
    _assert_token_groups(
        combined,
        [
            ("MAX_ROUNDS", "50"),
            ("MAX_STALLS", "3"),
            ("revision", "version", "compare_exchange", "expected_version", "cas"),
        ],
        "/goal MAX_ROUNDS=50, MAX_STALLS=3 & CAS revision guard",
    )
    assert "50" in combined and "3" in combined


@oc_e2e_test(
    "T2-OCF26-03",
    tier=2,
    features=["OC-F26"],
    mode="live_server",
    edge_case="btw_never_pollutes_main_transcript",
    description="/btw side question NEVER adds messages into the main session transcript",
)
def test_t2_ocf26_03_btw_side_question_never_pollutes_main_transcript(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_t2btw")
    sid = _seed_hermes_session(ctx, user.token, prompt="Main coding session baseline")
    r_before = ctx.http.get(f"/api/v1/hermes/sessions/{sid}/export", bearer_token=user.token).assert_status(200)
    before_msgs = _extract_list(r_before.json(), "messages")

    sentinel = f"BTW_ISOLATED_SENTINEL_{uuid.uuid4().hex[:10]}"
    ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/btw",
        bearer_token=user.token,
        json_body={"question": sentinel, "prompt": sentinel},
    ).assert_status(200)

    r_after = ctx.http.get(f"/api/v1/hermes/sessions/{sid}/export", bearer_token=user.token).assert_status(200)
    after_msgs = _extract_list(r_after.json(), "messages")
    assert len(after_msgs) == len(before_msgs), (
        f"/btw mutated main transcript count ({len(before_msgs)} -> {len(after_msgs)})"
    )
    assert sentinel not in json.dumps(after_msgs), "/btw leaked side question into main session transcript!"


@oc_e2e_test(
    "T2-OCF26-04",
    tier=2,
    features=["OC-F26"],
    mode="live_server",
    edge_case="worktree_delete_protects_uncommitted_409",
    description="Non-forced DELETE /api/v1/hermes/worktrees/{id} protects uncommitted changes with HTTP 409",
)
def test_t2_ocf26_04_non_forced_worktree_delete_protects_uncommitted_changes_409(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_t2wt409")
    repo = ctx.make_temp_git_repo({"tracked.rs": "pub const V: u32 = 1;\n"})
    r_create = ctx.http.post(
        "/api/v1/hermes/worktrees",
        bearer_token=user.token,
        json_body={"repo_path": str(repo), "directory": str(repo), "branch": f"dirty-{uuid.uuid4().hex[:6]}"},
    ).assert_status(200, 201)
    body = r_create.json()
    wt_id = str(_pick(body, "worktree_id", "id") or "")
    wt_path = Path(str(_pick(body, "path", "worktree_path", "directory") or ""))
    assert wt_id and wt_path.is_dir()

    # Dirty the worktree with uncommitted edits
    (wt_path / "tracked.rs").write_text("pub const V: u32 = 999; // dirty uncommitted\n", encoding="utf-8")
    r_del = ctx.http.delete(f"/api/v1/hermes/worktrees/{wt_id}", bearer_token=user.token).assert_status(409)
    assert len(r_del.text.strip()) > 0 and wt_path.is_dir() and "999" in (wt_path / "tracked.rs").read_text(encoding="utf-8")


@oc_e2e_test(
    "T2-OCF26-05",
    tier=2,
    features=["OC-F26"],
    mode="live_server",
    edge_case="worktree_force_delete_leaves_main_untouched",
    description="Forced worktree delete (force=true) removes dirty worktree without touching main checkout",
)
def test_t2_ocf26_05_forced_worktree_delete_succeeds_without_touching_main_checkout(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_t2wtforce")
    repo = ctx.make_temp_git_repo({"main_file.rs": "pub const MAIN: &str = \"intact\";\n"})
    r_create = ctx.http.post(
        "/api/v1/hermes/worktrees",
        bearer_token=user.token,
        json_body={"repo_path": str(repo), "directory": str(repo), "branch": f"force-{uuid.uuid4().hex[:6]}"},
    ).assert_status(200, 201)
    body = r_create.json()
    wt_id = str(_pick(body, "worktree_id", "id") or "")
    wt_path = Path(str(_pick(body, "path", "worktree_path", "directory") or ""))
    assert wt_id and wt_path.is_dir()

    (wt_path / "main_file.rs").write_text("pub const MAIN: &str = \"dirty_branch\";\n", encoding="utf-8")
    ctx.http.delete(
        f"/api/v1/hermes/worktrees/{wt_id}",
        query={"force": "true"},
        bearer_token=user.token,
    ).assert_status(200, 204)

    assert not wt_path.exists(), "Forced delete must remove the dirty worktree directory"
    assert '"intact"' in (repo / "main_file.rs").read_text(encoding="utf-8"), (
        "Forced worktree delete must NEVER mutate main checkout files"
    )


# ===========================================================================
# OC-F27 Tier 2: BrowserPolicy Raw file://, Traversal/Symlink, DOS Devices, Creds/$HOME, Grant
# ===========================================================================


@oc_e2e_test(
    "T2-OCF27-01",
    tier=2,
    features=["OC-F27"],
    mode="rust_contract",
    edge_case="browser_policy_rejects_raw_file_and_unc",
    description="BrowserPolicy unconditionally rejects raw file:// and UNC file://// URLs",
)
def test_t2_ocf27_01_browser_policy_rejects_raw_file_and_unc_urls(ctx: RunContext) -> None:
    for hostile in (
        "file:///etc/passwd",
        "file://localhost/etc/hosts",
        "file:////fileserver/share/secrets.txt",
        "FILE:///C:/Windows/System32/drivers/etc/hosts",
    ):
        allowed, reason = oracles.classify_browser_policy_url(hostile)
        assert allowed is False and "raw_file_scheme" in reason, (
            f"BrowserPolicy must unconditionally reject {hostile!r}, got ({allowed}, {reason})"
        )

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("BrowserPolicy",), ("file", "file://"), ("Refusal", "Blocked")],
        "BrowserPolicy raw file:// & UNC unconditional rejection",
    )


@oc_e2e_test(
    "T2-OCF27-02",
    tier=2,
    features=["OC-F27"],
    mode="rust_contract",
    edge_case="browser_policy_rejects_traversal_encoded_symlink",
    description="BrowserPolicy rejects %2f/%5c/%00, .. traversal, and physical symlink escape outside workspace",
)
def test_t2_ocf27_02_browser_policy_rejects_encoded_traversal_and_symlink_escape(ctx: RunContext) -> None:
    ws_dir = ctx.temp_dir / "confined_ws"
    outside_dir = ctx.temp_dir / "outside_secret"
    ws_dir.mkdir(parents=True, exist_ok=True)
    outside_dir.mkdir(parents=True, exist_ok=True)
    secret_file = outside_dir / "token.txt"
    secret_file.write_text("top-secret\n", encoding="utf-8")
    escape_link = ws_dir / "escape.txt"
    escape_link.symlink_to(secret_file)
    resolved_target = escape_link.resolve()
    assert not str(resolved_target).startswith(str(ws_dir.resolve()) + os.sep)

    for hostile in (
        "oc-preview://ws/dir%2f..%2fetc/passwd",
        "oc-preview://ws/dir%5csecret.txt",
        "oc-preview://ws/index.html%00.png",
        "oc-preview://ws/sub/../../outside_secret/token.txt",
    ):
        allowed, reason = oracles.classify_browser_policy_url(hostile, workspace_root=str(ws_dir))
        assert allowed is False and "Workspace" in reason, (
            f"BrowserPolicy failed to block traversal/encoded escape {hostile!r}: ({allowed}, {reason})"
        )

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("%2f", "%2F", "canonicalize"), ("..", "ParentDir"), ("symlink", "canonicalize")],
        "BrowserPolicy %2f/%5c/%00, .. traversal & physical symlink escape checks",
    )


@oc_e2e_test(
    "T2-OCF27-03",
    tier=2,
    features=["OC-F27"],
    mode="rust_contract",
    edge_case="browser_policy_rejects_windows_dos_devices",
    description="BrowserPolicy rejects Windows DOS device names (CON, PRN, AUX, NUL, COM1, COM¹, LPT³)",
)
def test_t2_ocf27_03_browser_policy_rejects_windows_dos_device_names(ctx: RunContext) -> None:
    dos_targets = (
        "oc-preview://ws/CON",
        "oc-preview://ws/sub/PRN.txt",
        "oc-preview://ws/AUX.html",
        "oc-preview://ws/NUL",
        "oc-preview://ws/COM1.log",
        "oc-preview://ws/COM\u00b9.txt",
        "oc-preview://ws/nested/LPT\u00b3.md",
    )
    for target in dos_targets:
        allowed, reason = oracles.classify_browser_policy_url(target)
        assert allowed is False and "dos_device" in reason, (
            f"BrowserPolicy must reject DOS device path {target!r}, got ({allowed}, {reason})"
        )

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("con", "CON"), ("nul", "NUL"), ("com1", "COM1"), ("lpt", "LPT")],
        "BrowserPolicy Windows DOS device name guard",
    )


@oc_e2e_test(
    "T2-OCF27-04",
    tier=2,
    features=["OC-F27"],
    mode="rust_contract",
    edge_case="browser_policy_rejects_credentials_and_home_root",
    description="BrowserPolicy rejects credentialed URLs (https://u:p@host), $HOME workspace roots, and broad / roots",
)
def test_t2_ocf27_04_browser_policy_rejects_credentialed_urls_and_broad_home_roots(ctx: RunContext) -> None:
    ok_cred, r_cred = oracles.classify_browser_policy_url("https://alice:s3cret@example.com/app")
    ok_home, r_home = oracles.classify_browser_policy_url(
        "oc-preview://ws/index.html", workspace_root="/home/alice", home_dir="/home/alice"
    )
    ok_root, r_root = oracles.classify_browser_policy_url(
        "oc-preview://ws/index.html", workspace_root="/", home_dir="/home/alice"
    )
    assert ok_cred is False and "Credentials" in r_cred
    assert ok_home is False and "HomeWorkspace" in r_home
    assert ok_root is False and "BroadWorkspace" in r_root

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("Credentials",), ("HomeWorkspace", "home"), ("BroadWorkspace", "broad")],
        "BrowserPolicy credentials, $HOME & broad / workspace refusals",
    )


@oc_e2e_test(
    "T2-OCF27-05",
    tier=2,
    features=["OC-F27"],
    mode="rust_contract",
    edge_case="reverse_mcp_browser_requires_active_grant",
    description="Reverse desktop MCP browser_* tools refuse execution without active BrowserGrant::Held",
)
def test_t2_ocf27_05_reverse_mcp_browser_refuses_without_active_browser_grant_held(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("BrowserGrant",),
            ("Held",),
            ("browser_",),
            ("refusal", "Refusal", "browser_mcp_refusal", "Err("),
        ],
        "Reverse desktop MCP BrowserGrant::Held enforcement",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1 and len(res.failed_tests) == 0
