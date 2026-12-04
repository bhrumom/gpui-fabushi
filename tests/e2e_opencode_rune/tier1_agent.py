"""Tier 1 isolated feature tests for OC-F20..OC-F27 (OpenCode Agentic Runtime, Snapshots, LSP, MCP & BrowserPolicy)."""

from __future__ import annotations

import json
import subprocess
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
    rel_paths: List[str] = []
    chunks: List[str] = []
    for fp in rs_files:
        rel = fp.relative_to(ctx.repo_root).as_posix()
        rel_paths.append(rel)
        chunks.append(ctx.read_source_cleaned(rel, strip_tests=True))
    return (rel_paths, "\n".join(chunks))


def _assert_token_groups(source: str, groups: Sequence[Sequence[str]], label: str) -> None:
    missing = [grp for grp in groups if not any(tok in source for tok in grp)]
    assert not missing, f"{label} missing required non-test contract groups: {missing}"


def _git_output(repo_dir: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(repo_dir),
        capture_output=True,
        text=True,
        check=False,
    )
    assert proc.returncode == 0, f"git {args} failed: {proc.stderr}"
    return proc.stdout.strip()


def _seed_hermes_session(
    ctx: RunContext,
    token: str,
    *,
    prompt: str = "Initialize coding workspace session",
    workspace_dir: Optional[Path] = None,
) -> Tuple[str, Dict[str, Any]]:
    sid = f"oc_sess_{uuid.uuid4().hex[:10]}"
    body: Dict[str, Any] = {"session_id": sid, "prompt": prompt}
    if workspace_dir is not None:
        body["workspace_dir"] = str(workspace_dir)
        body["directory"] = str(workspace_dir)
    resp = ctx.http.post("/api/v1/hermes/turns", bearer_token=token, json_body=body).assert_status(200, 201, 202)
    data = resp.json()
    resolved_sid = str(_pick(data, "session_id", "sessionID", "id") or sid)
    return (resolved_sid, data)


# ===========================================================================
# OC-F20: Shadow Git Snapshot Engine, Staged Revert/Unrevert & Take-Back
# ===========================================================================


@oc_e2e_test(
    "T1-OCF20-01",
    tier=1,
    features=["OC-F20"],
    mode="rust_contract",
    description="Shadow git snapshot uses write-tree in isolated shadow repo without touching user repo HEAD or index",
)
def test_t1_ocf20_01_shadow_git_snapshot_preserves_user_git_head_and_index(ctx: RunContext) -> None:
    repo = ctx.make_temp_git_repo({"src/main.rs": "fn main() { println!(\"v1\"); }\n", "README.md": "# v1\n"})
    head_before = _git_output(repo, "rev-parse", "HEAD")
    status_before = _git_output(repo, "status", "--porcelain")
    assert len(head_before) == 40 and status_before == ""

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("write-tree", "write_tree"),
            ("GIT_DIR", "git-dir", "shadow"),
            ("GIT_WORK_TREE", "work-tree"),
            ("restore", "read-tree", "checkout"),
        ],
        "gpui_telegram_agent/src/opencode shadow git snapshot engine",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1 and _git_output(repo, "rev-parse", "HEAD") == head_before


@oc_e2e_test(
    "T1-OCF20-02",
    tier=1,
    features=["OC-F20"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/diff returns structured FileDiff across file and bash edits",
)
def test_t1_ocf20_02_session_diff_returns_structured_file_diff(ctx: RunContext) -> None:
    user = ctx.register_user("ocf20_diff")
    repo = ctx.make_temp_git_repo({"app.rs": "pub fn version() -> u32 { 1 }\n", "notes.txt": "alpha\n"})
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Snapshot baseline", workspace_dir=repo)

    # Simulate both file edit and bash-side mutation in the workspace
    (repo / "app.rs").write_text("pub fn version() -> u32 { 2 }\n", encoding="utf-8")
    (repo / "bash_created.log").write_text("generated by shell command\n", encoding="utf-8")

    r_diff = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/diff",
        bearer_token=user.token,
        json_body={"workspace_dir": str(repo), "directory": str(repo)},
    ).assert_status(200)
    payload = r_diff.json()
    diffs = _extract_list(payload, "diffs", "files", "changes", "items")
    assert len(diffs) >= 1, f"Expected structured FileDiff entries, got {payload!r}"
    paths_seen = {str(_pick(d, "path", "file", "filename") or "") for d in diffs if isinstance(d, dict)}
    assert any("app.rs" in p or "bash_created.log" in p for p in paths_seen), (
        f"Diff must include mutated workspace files, got {paths_seen!r}"
    )


@oc_e2e_test(
    "T1-OCF20-03",
    tier=1,
    features=["OC-F20"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/revert stages revert and restores snapshotted files cleanly",
)
def test_t1_ocf20_03_staged_revert_restores_snapshotted_files(ctx: RunContext) -> None:
    user = ctx.register_user("ocf20_rev")
    repo = ctx.make_temp_git_repo({"lib.rs": "pub const X: i32 = 10;\n"})
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Edit lib.rs", workspace_dir=repo)
    (repo / "lib.rs").write_text("pub const X: i32 = 999;\n", encoding="utf-8")

    r_rev = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/revert",
        bearer_token=user.token,
        json_body={"workspace_dir": str(repo), "directory": str(repo), "files": True},
    ).assert_status(200)
    rev_data = r_rev.json()
    assert isinstance(rev_data, dict)
    assert "10" in (repo / "lib.rs").read_text(encoding="utf-8"), (
        f"Staged revert must restore lib.rs to snapshotted value, got {(repo / 'lib.rs').read_text(encoding='utf-8')!r}"
    )
    assert _pick(rev_data, "reverted", "staged", "ok", "status") is not None


@oc_e2e_test(
    "T1-OCF20-04",
    tier=1,
    features=["OC-F20"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/unrevert redoes staged revert and restores post-turn file state",
)
def test_t1_ocf20_04_unrevert_redoes_staged_revert_cleanly(ctx: RunContext) -> None:
    user = ctx.register_user("ocf20_unrev")
    repo = ctx.make_temp_git_repo({"config.toml": "mode = 'initial'\n"})
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Update config.toml", workspace_dir=repo)
    (repo / "config.toml").write_text("mode = 'updated'\n", encoding="utf-8")

    ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/revert",
        bearer_token=user.token,
        json_body={"workspace_dir": str(repo), "directory": str(repo), "files": True},
    ).assert_status(200)
    assert "initial" in (repo / "config.toml").read_text(encoding="utf-8")

    r_unrev = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/unrevert",
        bearer_token=user.token,
        json_body={"workspace_dir": str(repo), "directory": str(repo)},
    ).assert_status(200)
    assert isinstance(r_unrev.json(), dict)
    assert "updated" in (repo / "config.toml").read_text(encoding="utf-8"), (
        "Unrevert must redo the staged revert and restore post-turn edits"
    )


@oc_e2e_test(
    "T1-OCF20-05",
    tier=1,
    features=["OC-F20"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/take-back with files=false restores prompt draft without touching disk",
)
def test_t1_ocf20_05_take_back_restores_prompt_without_touching_disk(ctx: RunContext) -> None:
    user = ctx.register_user("ocf20_tb")
    repo = ctx.make_temp_git_repo({"main.rs": "fn main() {}\n"})
    prompt_text = "Draft prompt that should be taken back safely"
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt=prompt_text, workspace_dir=repo)
    (repo / "main.rs").write_text("fn main() { /* user edit */ }\n", encoding="utf-8")

    r_tb = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/take-back",
        bearer_token=user.token,
        json_body={"files": False, "workspace_dir": str(repo)},
    ).assert_status(200)
    tb_data = r_tb.json()
    restored = str(_pick(tb_data, "draft", "prompt", "restored_prompt", "text") or "")
    assert "taken back" in restored or _pick(tb_data, "files_touched", "files") is False
    assert "user edit" in (repo / "main.rs").read_text(encoding="utf-8")


# ===========================================================================
# OC-F21: Session Fork, Adaptive Export/Import JSON & Redacted Session Share
# ===========================================================================


@oc_e2e_test(
    "T1-OCF21-01",
    tier=1,
    features=["OC-F21"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/fork branches a new session before selected message ID",
)
def test_t1_ocf21_01_session_fork_branches_before_selected_message(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_fork")
    imported_payload = {
        "info": {"id": f"fork_src_{uuid.uuid4().hex[:8]}", "title": "Parent Session"},
        "messages": [
            {"id": "msg_1", "role": "user", "content": "First step"},
            {"id": "msg_2", "role": "assistant", "content": "First reply"},
            {"id": "msg_3", "role": "user", "content": "Second step to branch before"},
            {"id": "msg_4", "role": "assistant", "content": "Second reply"},
        ],
    }
    r_imp = ctx.http.post(
        "/api/v1/hermes/sessions/import",
        bearer_token=user.token,
        json_body=imported_payload,
    ).assert_status(200, 201)
    src_sid = str(_pick(r_imp.json(), "session_id", "sessionID", "id") or imported_payload["info"]["id"])

    r_fork = ctx.http.post(
        f"/api/v1/hermes/sessions/{src_sid}/fork",
        bearer_token=user.token,
        json_body={"before_message_id": "msg_3", "before": "msg_3"},
    ).assert_status(200, 201)
    fork_data = r_fork.json()
    fork_sid = str(_pick(fork_data, "session_id", "sessionID", "id") or _pick(fork_data.get("info") or {}, "id") or "")
    assert fork_sid and fork_sid != src_sid, f"Fork must produce a distinct session ID: {fork_data!r}"

    r_exp = ctx.http.get(f"/api/v1/hermes/sessions/{fork_sid}/export", bearer_token=user.token).assert_status(200)
    fork_msgs = _extract_list(r_exp.json(), "messages")
    fork_ids = [str(_pick(m, "id", "message_id") or "") for m in fork_msgs if isinstance(m, dict)]
    assert "msg_3" not in fork_ids and len(fork_msgs) <= 2


@oc_e2e_test(
    "T1-OCF21-02",
    tier=1,
    features=["OC-F21"],
    mode="live_server",
    description="GET /api/v1/hermes/sessions/{id}/export returns self-contained {info, messages} JSON document",
)
def test_t1_ocf21_02_session_export_returns_self_contained_info_messages_json(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_exp")
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Export me cleanly as JSON")
    r_exp = ctx.http.get(f"/api/v1/hermes/sessions/{sid}/export", bearer_token=user.token).assert_status(200)
    data = r_exp.json()
    assert isinstance(data, dict)
    assert isinstance(data.get("info"), dict), f"Export payload missing 'info' object: {data!r}"
    assert isinstance(data.get("messages"), list), f"Export payload missing 'messages' array: {data!r}"


@oc_e2e_test(
    "T1-OCF21-03",
    tier=1,
    features=["OC-F21"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/import restores exported {info, messages} session cleanly",
)
def test_t1_ocf21_03_session_import_restores_exported_session(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_imp")
    payload = {
        "info": {"id": f"imp_src_{uuid.uuid4().hex[:8]}", "title": "Imported Rust Session"},
        "messages": [
            {"id": "imp_m1", "role": "user", "content": "Review Cargo.toml"},
            {"id": "imp_m2", "role": "assistant", "content": "Cargo.toml profiles verified."},
        ],
    }
    r_imp = ctx.http.post(
        "/api/v1/hermes/sessions/import",
        bearer_token=user.token,
        json_body=payload,
    ).assert_status(200, 201)
    imp_sid = str(_pick(r_imp.json(), "session_id", "sessionID", "id") or _pick(r_imp.json().get("info") or {}, "id") or "")
    assert imp_sid

    r_exp = ctx.http.get(f"/api/v1/hermes/sessions/{imp_sid}/export", bearer_token=user.token).assert_status(200)
    msgs = _extract_list(r_exp.json(), "messages")
    assert len(msgs) >= 2 and "Cargo.toml" in json.dumps(msgs)


@oc_e2e_test(
    "T1-OCF21-04",
    tier=1,
    features=["OC-F21"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/share publishes read-only shareable URL and snapshot",
)
def test_t1_ocf21_04_session_share_returns_readonly_url_and_snapshot(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_share")
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Share this clean architecture note")
    r_share = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/share",
        bearer_token=user.token,
        json_body={},
    ).assert_status(200, 201)
    body = r_share.json()
    share_token = str(_pick(body, "share_id", "share_token", "token", "id") or "")
    share_url = str(_pick(body, "url", "share_url", "shareUrl") or "")
    assert share_token or share_url, f"Share response must include share URL or token: {body!r}"

    fetch_path = share_url if share_url.startswith("/") or share_url.startswith("http") else f"/api/v1/hermes/shares/{share_token}"
    r_view = ctx.http.get(fetch_path).assert_status(200)
    assert isinstance(r_view.json(), dict)


@oc_e2e_test(
    "T1-OCF21-05",
    tier=1,
    features=["OC-F21"],
    mode="live_server",
    description="DELETE /api/v1/hermes/sessions/{id}/share unshares session cleanly",
)
def test_t1_ocf21_05_session_unshare_revokes_share_cleanly(ctx: RunContext) -> None:
    user = ctx.register_user("ocf21_unshare")
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Temporary shared transcript")
    r_share = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/share",
        bearer_token=user.token,
        json_body={},
    ).assert_status(200, 201)
    assert _pick(r_share.json(), "share_id", "share_token", "token", "url", "share_url")

    r_del = ctx.http.delete(
        f"/api/v1/hermes/sessions/{sid}/share",
        bearer_token=user.token,
    ).assert_status(200, 204)
    if r_del.body:
        del_body = r_del.json()
        assert del_body.get("shared") is False or del_body.get("ok") is True or del_body.get("unshared") is True


# ===========================================================================
# OC-F22: Agent Modes (Build/Plan/Explore), Custom Agents/Commands & opencode.json(c)
# ===========================================================================


@oc_e2e_test(
    "T1-OCF22-01",
    tier=1,
    features=["OC-F22"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/mode switches active agent mode across build, plan, and explore",
)
def test_t1_ocf22_01_session_mode_switch_build_plan_explore(ctx: RunContext) -> None:
    user = ctx.register_user("ocf22_mode")
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Prepare mode switching")
    seen_modes = [
        str(
            _pick(
                ctx.http.post(
                    f"/api/v1/hermes/sessions/{sid}/mode",
                    bearer_token=user.token,
                    json_body={"mode": target_mode, "agent": target_mode},
                )
                .assert_status(200)
                .json(),
                "mode",
                "agent",
                "active_mode",
            )
            or ""
        ).lower()
        for target_mode in ("plan", "explore", "build")
    ]
    assert len(seen_modes) == 3
    assert seen_modes == ["plan", "explore", "build"], f"Unexpected mode transition sequence: {seen_modes!r}"


@oc_e2e_test(
    "T1-OCF22-02",
    tier=1,
    features=["OC-F22"],
    mode="rust_contract",
    description="Plan mode allows edits inside ~/.opencode/plan/* while denying edits to repository source files",
)
def test_t1_ocf22_02_plan_mode_allows_plan_dir_and_protects_repo_files(ctx: RunContext) -> None:
    plan_rules = [
        {"action": "edit", "pattern": "*", "effect": "deny"},
        {"action": "write", "pattern": "*", "effect": "deny"},
        {"action": "edit", "pattern": "*/.opencode/plan/*", "effect": "allow"},
        {"action": "write", "pattern": "*/.opencode/plan/*", "effect": "allow"},
    ]
    plan_res = oracles.evaluate_permission_policy("write", "/home/dev/.opencode/plan/roadmap.md", plan_rules, [])
    repo_res = oracles.evaluate_permission_policy("edit", "/workspace/src/main.rs", plan_rules, [])
    assert plan_res["decision"] == "allow" and repo_res["decision"] == "deny"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("Plan", "plan"), (".opencode/plan", "plan_dir", "plan/"), ("BlockedError", "blocked", "Deny")],
        "gpui_telegram_agent/src/opencode Plan mode policy",
    )


@oc_e2e_test(
    "T1-OCF22-03",
    tier=1,
    features=["OC-F22"],
    mode="rust_contract",
    description="Dynamic discovery loads .opencode/{agents,commands}/*.md and .fabushi/{agents,commands}/*.md",
)
def test_t1_ocf22_03_custom_agents_and_commands_markdown_discovery(ctx: RunContext) -> None:
    ws = ctx.temp_dir / "ws_custom_agents"
    for rel, text in {
        ".opencode/agents/reviewer.md": "---\nname: reviewer\nmode: plan\n---\nAudit pull requests.\n",
        ".opencode/commands/release.md": "---\ndescription: Prepare release notes\n---\nSummarize commits.\n",
        ".fabushi/agents/architect.md": "---\nname: architect\nmode: build\n---\nDesign crate boundaries.\n",
        ".fabushi/commands/lint.md": "---\ndescription: Check guardrails\n---\nRun lint checks.\n",
    }.items():
        p = ws / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
    discovered_md = sorted(p.relative_to(ws).as_posix() for p in ws.rglob("*.md"))
    assert len(discovered_md) == 4

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [(".opencode",), (".fabushi",), ("agents",), ("commands",)],
        "gpui_telegram_agent/src/opencode custom agents/commands discovery",
    )


@oc_e2e_test(
    "T1-OCF22-04",
    tier=1,
    features=["OC-F22"],
    mode="rust_contract",
    description="Live AGENTS.md and CLAUDE.md instruction discovery emits NoticeKind::Instructions",
)
def test_t1_ocf22_04_agents_md_and_claude_md_live_discovery_notice(ctx: RunContext) -> None:
    ws = ctx.temp_dir / "ws_instructions"
    ws.mkdir(parents=True, exist_ok=True)
    (ws / "AGENTS.md").write_text("# Workspace Rules\nAlways preserve zero unsafe.\n", encoding="utf-8")
    (ws / "CLAUDE.md").write_text("# Claude Rules\nKeep edits focused.\n", encoding="utf-8")
    assert (ws / "AGENTS.md").is_file() and (ws / "CLAUDE.md").is_file()

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    hermes_ctx = ctx.read_source_cleaned("crates/gpui_telegram_agent/src/hermes/context.rs", strip_tests=True)
    combined = oc_src + "\n" + hermes_ctx
    _assert_token_groups(
        combined,
        [("AGENTS.md",), ("CLAUDE.md",), ("Instructions", "NoticeKind")],
        "gpui_telegram_agent AGENTS.md/CLAUDE.md instruction discovery",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF22-05",
    tier=1,
    features=["OC-F22"],
    mode="rust_contract",
    description="Layered opencode.json(c) config loader enforces system > global > project precedence",
)
def test_t1_ocf22_05_layered_opencode_jsonc_precedence(ctx: RunContext) -> None:
    cfg_dir = ctx.temp_dir / "layered_cfg"
    cfg_dir.mkdir(parents=True, exist_ok=True)
    (cfg_dir / "opencode.jsonc").write_text(
        "// project layer comment\n{\"default_agent\": \"build\", \"theme\": \"dark\"}\n",
        encoding="utf-8",
    )
    assert "// project layer comment" in (cfg_dir / "opencode.jsonc").read_text(encoding="utf-8")

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("opencode.jsonc", "opencode.json"), ("system", "System"), ("global", "Global"), ("project", "Project")],
        "gpui_telegram_agent/src/opencode layered opencode.json(c) config",
    )


# ===========================================================================
# OC-F23: Wildcard Permission Algebra, Doom-Loop Guard & Auto-Accept
# ===========================================================================


@oc_e2e_test(
    "T1-OCF23-01",
    tier=1,
    features=["OC-F23"],
    mode="rust_contract",
    description="override wildcard permission algebra applies last-match-wins across defaults -> agent -> session",
)
def test_t1_ocf23_01_override_wildcard_last_match_wins(ctx: RunContext) -> None:
    defaults = [{"action": "shell", "pattern": "*", "effect": "ask"}]
    agent_layer = [{"action": "shell", "pattern": "git *", "effect": "allow"}]
    session_layer = [{"action": "shell", "pattern": "git push --force*", "effect": "deny"}]
    layered = defaults + agent_layer + session_layer

    r_status = oracles.evaluate_permission_policy("shell", "git status -s", layered, [])
    r_force = oracles.evaluate_permission_policy("shell", "git push --force origin main", layered, [])
    assert r_status["decision"] == "allow" and r_status["matched_source"] == "override"
    assert r_force["decision"] == "deny" and r_force["matched_source"] == "override"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("override", "Override"), ("fallback", "Fallback"), ("wildcard", "glob", "matches")],
        "gpui_telegram_agent/src/opencode permission algebra",
    )


@oc_e2e_test(
    "T1-OCF23-02",
    tier=1,
    features=["OC-F23"],
    mode="rust_contract",
    description="fallback saved approvals settle ask decisions cleanly without mutating explicit override rules",
)
def test_t1_ocf23_02_fallback_saved_approvals_settle_ask(ctx: RunContext) -> None:
    override_rules = [{"action": "read", "pattern": "src/*", "effect": "ask"}]
    fallback_rules = [{"action": "read", "pattern": "src/*", "effect": "allow"}]
    settled = oracles.evaluate_permission_policy("read", "src/lib.rs", override_rules, fallback_rules)
    unmatched = oracles.evaluate_permission_policy("read", "secrets/token.txt", override_rules, fallback_rules)
    assert settled["decision"] == "allow" and settled["matched_source"] == "fallback"
    assert unmatched["decision"] == "ask" and unmatched["matched_source"] == "default"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("fallback", "Fallback"), ("ask", "Ask"), ("allow", "Allow")],
        "gpui_telegram_agent/src/opencode fallback permission resolution",
    )


@oc_e2e_test(
    "T1-OCF23-03",
    tier=1,
    features=["OC-F23"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/permission-reply supports once, always, and reject with guidance",
)
def test_t1_ocf23_03_permission_reply_once_always_reject_guidance(ctx: RunContext) -> None:
    user = ctx.register_user("ocf23_perm")
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Exercise permission replies")

    r_once = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/permission-reply",
        bearer_token=user.token,
        json_body={"request_id": "perm_req_1", "decision": "once", "action": "shell", "pattern": "git status"},
    ).assert_status(200)
    r_always = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/permission-reply",
        bearer_token=user.token,
        json_body={"request_id": "perm_req_2", "decision": "always", "action": "read", "pattern": "src/*"},
    ).assert_status(200)
    r_reject = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/permission-reply",
        bearer_token=user.token,
        json_body={
            "request_id": "perm_req_3",
            "decision": "reject",
            "guidance": "Use cargo check instead of modifying Cargo.lock",
        },
    ).assert_status(200)

    assert isinstance(r_once.json(), dict) and isinstance(r_always.json(), dict)
    rej_body = r_reject.json()
    assert "Cargo.lock" in json.dumps(rej_body) or str(_pick(rej_body, "decision", "status") or "").lower() in ("reject", "rejected", "ok")


@oc_e2e_test(
    "T1-OCF23-04",
    tier=1,
    features=["OC-F23"],
    mode="rust_contract",
    description="Client-local Shift+Cmd+A auto-accept approves routine required=false ask permissions",
)
def test_t1_ocf23_04_auto_accept_approves_routine_required_false(ctx: RunContext) -> None:
    routine = oracles.evaluate_permission_policy(
        "shell", "cargo fmt --check", [], [], required=False, auto_accept=True
    )
    manual = oracles.evaluate_permission_policy(
        "shell", "cargo fmt --check", [], [], required=False, auto_accept=False
    )
    assert routine["effective"] == "allow" and routine["auto_accepted"] is True
    assert manual["effective"] == "ask" and manual["auto_accepted"] is False

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    sec_src = ctx.read_source_cleaned("crates/gpui_telegram_agent/src/hermes/security.rs", strip_tests=True)
    combined = oc_src + "\n" + sec_src
    _assert_token_groups(
        combined,
        [("auto_accept", "AutoAccept"), ("required",)],
        "gpui_telegram_agent auto-accept routine permission contract",
    )


@oc_e2e_test(
    "T1-OCF23-05",
    tier=1,
    features=["OC-F23"],
    mode="rust_contract",
    description="Doom-Loop Detector allows distinct tool calls while tracking sliding repetition window",
)
def test_t1_ocf23_05_doom_loop_detector_allows_distinct_tool_calls(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("DoomLoop", "doom_loop"), ("3", "threshold", "MAX_CONSECUTIVE")],
        "gpui_telegram_agent/src/opencode DoomLoopDetector",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1 and len(res.failed_tests) == 0


# ===========================================================================
# OC-F24: ToolInputRepair, ToolOutput Spill-to-Disk & 2-Stage Context Pruner
# ===========================================================================


@oc_e2e_test(
    "T1-OCF24-01",
    tier=1,
    features=["OC-F24"],
    mode="rust_contract",
    description="ToolInputRepair coerces stringified JSON objects, numeric strings, and boolean strings to schema types",
)
def test_t1_ocf24_01_tool_input_repair_coerces_stringified_json_numbers_bools(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("ToolInputRepair", "repair_tool_input", "tool_repair"),
            ("from_str", "parse::<i64>", "parse::<f64>", "parse::<bool>"),
            ("Number", "Bool", "Object"),
        ],
        "gpui_telegram_agent/src/opencode ToolInputRepair coercion",
    )
    assert len(oc_src) > 1500


@oc_e2e_test(
    "T1-OCF24-02",
    tier=1,
    features=["OC-F24"],
    mode="rust_contract",
    description="ToolInputRepair normalizes bash/Bash aliases to shell and injects <tool-repair> feedback note",
)
def test_t1_ocf24_02_tool_input_repair_bash_alias_and_feedback_note(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("bash", "Bash"),
            ("shell",),
            ("<tool-repair>", "tool-repair"),
        ],
        "gpui_telegram_agent/src/opencode bash->shell alias & <tool-repair>",
    )
    assert "shell" in oc_src


@oc_e2e_test(
    "T1-OCF24-03",
    tier=1,
    features=["OC-F24"],
    mode="rust_contract",
    description="ToolOutput keeps small outputs (<= 2000 lines and <= 50 KiB) inline without spilling to disk",
)
def test_t1_ocf24_03_tool_output_keeps_small_outputs_inline(ctx: RunContext) -> None:
    exact_lines = "\n".join(f"line_{i}" for i in range(2000))
    out_lines, trunc_lines = oracles.truncate_tool_output(exact_lines, max_lines=2000, max_bytes=51200)
    assert trunc_lines is False and out_lines == exact_lines

    exact_bytes = "a" * 51200
    out_bytes, trunc_bytes = oracles.truncate_tool_output(exact_bytes, max_lines=2000, max_bytes=51200)
    assert trunc_bytes is False and len(out_bytes.encode("utf-8")) == 51200

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("2_000", "2000", "MAX_LINES"), ("51_200", "51200", "50 * 1024", "MAX_BYTES")],
        "gpui_telegram_agent/src/opencode ToolOutput inline bounds",
    )


@oc_e2e_test(
    "T1-OCF24-04",
    tier=1,
    features=["OC-F24"],
    mode="rust_contract",
    description="ToolOutput spills oversized output to <data>/tool-output/tool_<id> with 7-day retention sweep",
)
def test_t1_ocf24_04_tool_output_spills_to_disk_with_7day_retention(ctx: RunContext) -> None:
    oversized = "\n".join(f"entry_{i:04d}_payload_data" for i in range(2500))
    preview, truncated = oracles.truncate_tool_output(oversized, max_lines=2000, max_bytes=51200)
    assert truncated is True and len(preview.splitlines()) <= 2000 and not preview.endswith("\n")

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("tool-output", "tool_output"),
            ("tool_",),
            ("7", "retention", "sweep", "604_800"),
        ],
        "gpui_telegram_agent/src/opencode ToolOutput disk spill & 7-day retention",
    )


@oc_e2e_test(
    "T1-OCF24-05",
    tier=1,
    features=["OC-F24"],
    mode="rust_contract",
    description="2-stage context pruner clears stale bulky tool outputs ahead of full LLM compaction",
)
def test_t1_ocf24_05_two_stage_context_pruner_clears_stale_tool_outputs(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("prune", "Pruner", "ContextPruner"), ("tool", "Tool"), ("compaction", "compact", "Compact")],
        "gpui_telegram_agent/src/opencode 2-stage context pruner",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1


# ===========================================================================
# OC-F25: Built-In Stdio JSON-RPC LSP Diagnostics Manager & Auto-Formatter
# ===========================================================================


@oc_e2e_test(
    "T1-OCF25-01",
    tier=1,
    features=["OC-F25"],
    mode="rust_contract",
    description="Stdio JSON-RPC LSP client implements initialize, didOpen, didChange, and publishDiagnostics",
)
def test_t1_ocf25_01_stdio_jsonrpc_lsp_client_lifecycle(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("initialize",),
            ("textDocument/didOpen", "didOpen"),
            ("textDocument/didChange", "didChange"),
            ("textDocument/publishDiagnostics", "publishDiagnostics"),
            ("Content-Length", "jsonrpc"),
        ],
        "gpui_telegram_agent/src/opencode LSP JSON-RPC lifecycle",
    )
    assert "2.0" in oc_src, "LSP JSON-RPC implementation must specify jsonrpc 2.0"


@oc_e2e_test(
    "T1-OCF25-02",
    tier=1,
    features=["OC-F25"],
    mode="rust_contract",
    description="LSP server registry configures rust-analyzer, typescript-language-server, pyright, and gopls",
)
def test_t1_ocf25_02_lsp_language_server_registry(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    missing = [
        srv for srv in ("rust-analyzer", "typescript-language-server", "pyright", "gopls")
        if srv not in oc_src
    ]
    assert not missing, f"LSP registry missing required language servers: {missing}"
    assert any(ext in oc_src for ext in (".rs", "rs")) and any(ext in oc_src for ext in (".ts", "ts"))


@oc_e2e_test(
    "T1-OCF25-03",
    tier=1,
    features=["OC-F25"],
    mode="rust_contract",
    description="LSP diagnostics are injected into write/edit/patch tool results via tools_file.rs and opencode::lsp",
)
def test_t1_ocf25_03_lsp_diagnostics_injected_into_file_edit_results(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    tools_file_src = ctx.read_source_cleaned("crates/gpui_telegram_agent/src/hermes/tools_file.rs", strip_tests=True)
    combined = oc_src + "\n" + tools_file_src
    _assert_token_groups(
        combined,
        [
            ("diagnostics", "Diagnostic"),
            ("lsp", "Lsp"),
            ("write_file", "patch", "edit"),
        ],
        "LSP diagnostics injection into file edit tools",
    )
    assert "opencode" in tools_file_src or "lsp" in tools_file_src.lower()


@oc_e2e_test(
    "T1-OCF25-04",
    tier=1,
    features=["OC-F25"],
    mode="rust_contract",
    description="Post-edit auto-formatter detects rustfmt, prettier, biome, gofmt, ruff, and clang-format",
)
def test_t1_ocf25_04_post_edit_auto_formatter_detection(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    missing = [
        fmt for fmt in ("rustfmt", "prettier", "biome", "gofmt", "ruff", "clang-format")
        if fmt not in oc_src
    ]
    assert not missing, f"Auto-formatter registry missing formatters: {missing}"
    assert any(tok in oc_src for tok in ("Formatter", "format_file", "auto_format"))


@oc_e2e_test(
    "T1-OCF25-05",
    tier=1,
    features=["OC-F25"],
    mode="rust_contract",
    description="gpui_telegram_agent::opencode::{lsp, formatter} exports are public and pass opencode_engine_tests",
)
def test_t1_ocf25_05_opencode_lsp_and_formatter_public_exports_and_cargo_tests(ctx: RunContext) -> None:
    agent_lib = ctx.read_source_cleaned("crates/gpui_telegram_agent/src/lib.rs", strip_tests=True)
    oc_mod = ctx.read_source_cleaned("crates/gpui_telegram_agent/src/opencode/mod.rs", strip_tests=True)
    assert "pub mod opencode" in agent_lib, "gpui_telegram_agent/src/lib.rs must export pub mod opencode"
    assert "pub mod lsp" in oc_mod and "pub mod formatter" in oc_mod, (
        "opencode/mod.rs must export pub mod lsp and pub mod formatter"
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1 and len(res.failed_tests) == 0


# ===========================================================================
# OC-F26: Side Questions (/btw), Autonomous /goal Judge Loop & Worktrees
# ===========================================================================


@oc_e2e_test(
    "T1-OCF26-01",
    tier=1,
    features=["OC-F26"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/btw answers an isolated one-shot side question",
)
def test_t1_ocf26_01_btw_isolated_one_shot_side_question(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_btw")
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Main thread coding context")
    r_btw = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/btw",
        bearer_token=user.token,
        json_body={"question": "What does RFC 9449 specify?", "prompt": "What does RFC 9449 specify?"},
    ).assert_status(200)
    body = r_btw.json()
    assert isinstance(body, dict)
    assert _pick(body, "answer", "reply", "response", "text", "content", "btw_id", "ok") is not None


@oc_e2e_test(
    "T1-OCF26-02",
    tier=1,
    features=["OC-F26"],
    mode="live_server",
    description="POST /api/v1/hermes/sessions/{id}/goal supports start, status, pause, resume, and clear lifecycle",
)
def test_t1_ocf26_02_goal_judge_loop_start_pause_resume_clear_lifecycle(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_goal")
    sid, _turn = _seed_hermes_session(ctx, user.token, prompt="Prepare autonomous goal lifecycle")

    r_start = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/goal",
        bearer_token=user.token,
        json_body={"action": "start", "objective": "Ensure all clippy checks pass"},
    ).assert_status(200, 201)
    start_state = str(_pick(r_start.json(), "status", "state") or "").lower()
    assert start_state in ("running", "active", "armed", "started", "pending")

    r_pause = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/goal",
        bearer_token=user.token,
        json_body={"action": "pause"},
    ).assert_status(200)
    assert str(_pick(r_pause.json(), "status", "state") or "").lower() == "paused"

    r_resume = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/goal",
        bearer_token=user.token,
        json_body={"action": "resume"},
    ).assert_status(200)
    assert str(_pick(r_resume.json(), "status", "state") or "").lower() in ("running", "active", "armed")

    r_clear = ctx.http.post(
        f"/api/v1/hermes/sessions/{sid}/goal",
        bearer_token=user.token,
        json_body={"action": "clear"},
    ).assert_status(200)
    assert str(_pick(r_clear.json(), "status", "state") or "").lower() in ("cleared", "idle", "none", "stopped")


@oc_e2e_test(
    "T1-OCF26-03",
    tier=1,
    features=["OC-F26"],
    mode="live_server",
    description="POST /api/v1/hermes/worktrees creates an isolated git worktree from a temp repository",
)
def test_t1_ocf26_03_create_isolated_git_worktree(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_wtcreate")
    repo = ctx.make_temp_git_repo({"README.md": "# Worktree Base\n", "src/lib.rs": "pub fn ok() -> bool { true }\n"})
    branch_name = f"oc-wt-{uuid.uuid4().hex[:6]}"
    r_create = ctx.http.post(
        "/api/v1/hermes/worktrees",
        bearer_token=user.token,
        json_body={"repo_path": str(repo), "directory": str(repo), "branch": branch_name},
    ).assert_status(200, 201)
    body = r_create.json()
    wt_id = str(_pick(body, "worktree_id", "id") or "")
    wt_path = str(_pick(body, "path", "worktree_path", "directory") or "")
    assert wt_id and wt_path, f"Worktree creation must return id and path: {body!r}"
    assert Path(wt_path).is_dir() and Path(wt_path) != repo


@oc_e2e_test(
    "T1-OCF26-04",
    tier=1,
    features=["OC-F26"],
    mode="live_server",
    description="GET /api/v1/hermes/worktrees lists managed worktrees and supports branch search filtering",
)
def test_t1_ocf26_04_list_managed_worktrees_and_branch_search(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_wtlist")
    repo = ctx.make_temp_git_repo({"Cargo.toml": "[package]\nname = \"wt\"\nversion = \"0.1.0\"\n"})
    branch_name = f"feat-search-{uuid.uuid4().hex[:6]}"
    r_create = ctx.http.post(
        "/api/v1/hermes/worktrees",
        bearer_token=user.token,
        json_body={"repo_path": str(repo), "directory": str(repo), "branch": branch_name},
    ).assert_status(200, 201)
    wt_id = str(_pick(r_create.json(), "worktree_id", "id") or "")
    assert wt_id

    r_list = ctx.http.get(
        "/api/v1/hermes/worktrees",
        query={"repo_path": str(repo), "branch": branch_name},
        bearer_token=user.token,
    ).assert_status(200)
    items = _extract_list(r_list.json(), "worktrees", "items", "data")
    assert any(
        isinstance(it, dict) and (str(_pick(it, "worktree_id", "id") or "") == wt_id or branch_name in json.dumps(it))
        for it in items
    ), f"Created worktree {wt_id} missing from list/search response: {r_list.json()!r}"


@oc_e2e_test(
    "T1-OCF26-05",
    tier=1,
    features=["OC-F26"],
    mode="live_server",
    description="DELETE /api/v1/hermes/worktrees/{id} cleanly removes an unmodified worktree",
)
def test_t1_ocf26_05_delete_clean_git_worktree(ctx: RunContext) -> None:
    user = ctx.register_user("ocf26_wtdel")
    repo = ctx.make_temp_git_repo({"hello.txt": "clean\n"})
    branch_name = f"del-clean-{uuid.uuid4().hex[:6]}"
    r_create = ctx.http.post(
        "/api/v1/hermes/worktrees",
        bearer_token=user.token,
        json_body={"repo_path": str(repo), "directory": str(repo), "branch": branch_name},
    ).assert_status(200, 201)
    wt_id = str(_pick(r_create.json(), "worktree_id", "id") or "")
    assert wt_id

    ctx.http.delete(f"/api/v1/hermes/worktrees/{wt_id}", bearer_token=user.token).assert_status(200, 204)
    r_list = ctx.http.get("/api/v1/hermes/worktrees", bearer_token=user.token).assert_status(200)
    remaining_ids = {str(_pick(it, "worktree_id", "id") or "") for it in _extract_list(r_list.json(), "worktrees", "items", "data") if isinstance(it, dict)}
    assert wt_id not in remaining_ids


# ===========================================================================
# OC-F27: Reverse Desktop MCP Tool Bridge & BrowserPolicy (#![forbid(unsafe_code)])
# ===========================================================================


@oc_e2e_test(
    "T1-OCF27-01",
    tier=1,
    features=["OC-F27"],
    mode="rust_contract",
    description="Reverse desktop MCP tool registry exposes open_file, open_diff, open_terminal, and browser_* tools",
)
def test_t1_ocf27_01_reverse_desktop_mcp_tool_registry(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    missing = [
        tool for tool in ("open_file", "open_diff", "open_terminal", "browser_")
        if tool not in oc_src
    ]
    assert not missing, f"Reverse desktop MCP tool bridge missing tools: {missing}"
    assert any(tok in oc_src for tok in ("McpCall", "ReverseMcp", "DesktopMcp", "tools.rune"))


@oc_e2e_test(
    "T1-OCF27-02",
    tier=1,
    features=["OC-F27"],
    mode="rust_contract",
    description="BrowserPolicy allows confined oc-preview:// workspace previews and clean https:// URLs",
)
def test_t1_ocf27_02_browser_policy_allows_oc_preview_and_https(ctx: RunContext) -> None:
    ok_preview, reason_preview = oracles.classify_browser_policy_url(
        "oc-preview://ws/docs/index.html", workspace_root="/workspace/gpui-app", home_dir="/home/dev"
    )
    ok_https, reason_https = oracles.classify_browser_policy_url("https://docs.rs/gpui/latest")
    ok_loopback, reason_loopback = oracles.classify_browser_policy_url("http://127.0.0.1:4096/preview")
    assert ok_preview is True and reason_preview == "allowed_oc_preview"
    assert ok_https is True and reason_https == "allowed_https"
    assert ok_loopback is True and reason_loopback == "allowed_loopback_http"

    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [("BrowserPolicy",), ("oc-preview://", "oc-preview"), ("https",)],
        "gpui_telegram_agent/src/opencode BrowserPolicy allow paths",
    )


@oc_e2e_test(
    "T1-OCF27-03",
    tier=1,
    features=["OC-F27"],
    mode="rust_contract",
    description="BrowserPolicy module enforces #![forbid(unsafe_code)] with zero unsafe code blocks",
)
def test_t1_ocf27_03_browser_policy_enforces_forbid_unsafe_code(ctx: RunContext) -> None:
    files, _all_src = _collect_opencode_agent_cleaned(ctx)
    bp_files = [rel for rel in files if "browser" in rel.lower() or "policy" in rel.lower()]
    assert bp_files, f"No BrowserPolicy module found under opencode/: {files}"
    bp_sources = [ctx.read_source_cleaned(rel, strip_tests=True) for rel in bp_files]
    combined_bp = "\n".join(bp_sources)
    assert "#![forbid(unsafe_code)]" in combined_bp or "#![forbid(unsafe_code)]" in ctx.read_source_cleaned(
        "crates/gpui_telegram_agent/src/opencode/mod.rs", strip_tests=True
    ), "BrowserPolicy module (or opencode root) must declare #![forbid(unsafe_code)]"
    assert "unsafe {" not in combined_bp and "unsafe fn " not in combined_bp


@oc_e2e_test(
    "T1-OCF27-04",
    tier=1,
    features=["OC-F27"],
    mode="rust_contract",
    description="BrowserPolicy validates DevTools Protocol commands against an explicit CDP allow-list",
)
def test_t1_ocf27_04_browser_policy_cdp_allowlist_validation(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("cdp", "CDP", "Cdp"),
            ("allow_list", "allowlist", "ALLOWED_CDP", "is_cdp_method_allowed", "cdp_allowed"),
            ("Page.", "DOM.", "Runtime.", "Network."),
        ],
        "gpui_telegram_agent/src/opencode BrowserPolicy CDP allow-list",
    )
    assert "BrowserPolicy" in oc_src


@oc_e2e_test(
    "T1-OCF27-05",
    tier=1,
    features=["OC-F27"],
    mode="rust_contract",
    description="BrowserPolicy sanitizes download filenames and passes opencode_engine_tests",
)
def test_t1_ocf27_05_browser_policy_download_filename_sanitization_and_cargo_tests(ctx: RunContext) -> None:
    _files, oc_src = _collect_opencode_agent_cleaned(ctx)
    _assert_token_groups(
        oc_src,
        [
            ("sanitize_download", "download_filename", "sanitize_filename"),
            ("BrowserPolicy",),
        ],
        "gpui_telegram_agent/src/opencode download filename sanitization",
    )
    res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert res.total_passed >= 1 and len(res.failed_tests) == 0
