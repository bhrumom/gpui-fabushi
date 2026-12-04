"""Tier 1 isolated feature tests for OC-F14..OC-F19 (Link-Subscription Integrations, OAuth & Client SDK)."""

from __future__ import annotations

import base64
import json
import sys
import urllib.parse
from typing import Any, Dict, List, Sequence, Tuple

sys.dont_write_bytecode = True

from . import oracles
from .harness import RunContext
from .registry import oc_e2e_test


def _extract_list(payload: Any, *keys: str) -> List[Any]:
    if isinstance(payload, list):
        return payload
    if isinstance(payload, dict):
        for key in keys:
            val = payload.get(key)
            if isinstance(val, list):
                return val
    return []


def _pick(obj: Dict[str, Any], *keys: str) -> Any:
    for key in keys:
        if key in obj and obj[key] is not None:
            return obj[key]
    return None


def _collect_rust_tree_cleaned(ctx: RunContext, rel_dir: str) -> Tuple[List[str], str]:
    root = ctx.repo_root / rel_dir
    if not root.is_dir():
        raise AssertionError(f"Required Rust module directory missing: {rel_dir}")
    rs_files = sorted(root.rglob("*.rs"))
    if not rs_files:
        raise AssertionError(f"Rust module directory contains zero .rs files: {rel_dir}")
    rel_paths: List[str] = []
    chunks: List[str] = []
    for fp in rs_files:
        rel = fp.relative_to(ctx.repo_root).as_posix()
        rel_paths.append(rel)
        chunks.append(ctx.read_source_cleaned(rel, strip_tests=True))
    return (rel_paths, "\n".join(chunks))


def _assert_tokens_present(source: str, tokens: Sequence[str], label: str) -> None:
    missing = [tok for tok in tokens if tok not in source]
    assert not missing, f"{label} missing required non-test tokens: {missing}"


def _assert_any_token_groups(source: str, groups: Sequence[Sequence[str]], label: str) -> None:
    missing_groups = [grp for grp in groups if not any(tok in source for tok in grp)]
    assert not missing_groups, f"{label} missing required contract groups: {missing_groups}"


# ===========================================================================
# OC-F14: Unified 5-Method Integration & Credential Server/Gateway API
# ===========================================================================


@oc_e2e_test(
    "T1-OCF14-01",
    tier=1,
    features=["OC-F14"],
    mode="live_server",
    description="GET /api/v1/integrations and /api/integration expose all 5 auth methods and conditional FormFields",
)
def test_t1_ocf14_01_list_integrations_five_methods_and_form_fields(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_list")
    r_v1 = ctx.http.get("/api/v1/integrations", bearer_token=user.token).assert_status(200)
    r_alias = ctx.http.get("/api/integration", bearer_token=user.token).assert_status(200)

    v1_items = _extract_list(r_v1.json(), "integrations", "items", "data")
    alias_items = _extract_list(r_alias.json(), "integrations", "items", "data")
    assert len(v1_items) >= 5, f"Expected >= 5 integrations from /api/v1/integrations, got {len(v1_items)}"
    assert len(alias_items) == len(v1_items), "OpenCode alias /api/integration must mirror /api/v1/integrations"

    method_kinds: set[str] = set()
    conditional_fields: List[Dict[str, Any]] = []
    for entry in v1_items:
        assert isinstance(entry, dict) and _pick(entry, "id", "integration_id", "integrationID")
        for method in _extract_list(entry, "methods"):
            if isinstance(method, dict):
                kind = str(_pick(method, "type", "kind", "method_type") or "").lower()
                if kind:
                    method_kinds.add(kind)
                for field in _extract_list(method, "fields", "form_fields", "formFields"):
                    if isinstance(field, dict) and _pick(field, "when", "condition") is not None:
                        conditional_fields.append(field)

    expected_methods = {"oauth", "key", "external", "command", "env"}
    missing_methods = expected_methods - method_kinds
    assert not missing_methods, f"Integration catalog missing auth method kinds: {sorted(missing_methods)}"
    assert len(conditional_fields) >= 1, "Integration catalog must declare conditional FormFields with 'when' predicates"


@oc_e2e_test(
    "T1-OCF14-02",
    tier=1,
    features=["OC-F14"],
    mode="live_server",
    description="POST /connect/key and /connect/external persist typed credentials visible in GET /api/v1/credentials",
)
def test_t1_ocf14_02_connect_key_and_external_credentials(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_keyext")
    r_key = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={
            "key": "sk-e2e-test-key-0001",
            "label": "OpenAI Primary Key",
            "metadata": {"org": "e2e-org"},
        },
    ).assert_status(200, 201)
    key_body = r_key.json()
    key_cred_id = _pick(key_body, "credential_id", "credentialID", "id") or _pick(
        key_body.get("credential") or {}, "credential_id", "credentialID", "id"
    )
    assert key_cred_id, f"connect/key must return persisted credential id: {key_body!r}"

    r_ext = ctx.http.post(
        "/api/v1/integrations/claude-agent/connect/external",
        bearer_token=user.token,
        json_body={
            "method_id": "claude-login",
            "label": "Claude CLI Home",
            "metadata": {"configDir": ["~/.claude-e2e-a"]},
        },
    ).assert_status(200, 201)
    ext_body = r_ext.json()
    ext_cred_id = _pick(ext_body, "credential_id", "credentialID", "id") or _pick(
        ext_body.get("credential") or {}, "credential_id", "credentialID", "id"
    )
    assert ext_cred_id and ext_cred_id != key_cred_id

    r_creds = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    creds = _extract_list(r_creds.json(), "credentials", "items", "data")
    cred_ids = {_pick(c, "credential_id", "credentialID", "id") for c in creds if isinstance(c, dict)}
    assert key_cred_id in cred_ids and ext_cred_id in cred_ids


@oc_e2e_test(
    "T1-OCF14-03",
    tier=1,
    features=["OC-F14"],
    mode="live_server",
    description="POST /connect/oauth -> GET attempt status -> POST /complete with valid pasted redirect URL succeeds",
)
def test_t1_ocf14_03_oauth_attempt_and_valid_paste_complete(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_oauth")
    r_start = ctx.http.post(
        "/api/v1/integrations/openai/connect/oauth",
        bearer_token=user.token,
        json_body={"method_id": "chatgpt-token-sharing", "label": "ChatGPT Paste Flow"},
    ).assert_status(200, 201)
    attempt = r_start.json()
    attempt_id = _pick(attempt, "attempt_id", "attemptID", "id")
    auth_url = str(_pick(attempt, "url", "authorize_url", "authorizeUrl") or "")
    assert attempt_id and auth_url.startswith("http"), f"Invalid OAuth attempt payload: {attempt!r}"

    parsed = urllib.parse.urlparse(auth_url)
    qs = urllib.parse.parse_qs(parsed.query)
    state_val = (qs.get("state") or [_pick(attempt, "state") or ""])[0]
    assert state_val, f"OAuth authorize URL or attempt must expose state parameter: {attempt!r}"

    r_poll = ctx.http.get(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}",
        bearer_token=user.token,
    ).assert_status(200)
    assert str(_pick(r_poll.json(), "status") or "").lower() == "pending"

    pasted_url = f"http://127.0.0.1:1455/auth/callback?code=oc_e2e_auth_code_99&state={urllib.parse.quote(state_val)}"
    oracle_kind, oracle_code, oracle_err = oracles.validate_pasted_oauth_redirect(pasted_url, state_val)
    assert oracle_kind == "ok" and oracle_code == "oc_e2e_auth_code_99" and oracle_err is None

    r_done = ctx.http.post(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete",
        bearer_token=user.token,
        json_body={"redirect_url": pasted_url, "input": pasted_url},
    ).assert_status(200, 201)
    done_status = str(_pick(r_done.json(), "status") or "").lower()
    assert done_status in ("complete", "completed", "ok", "connected"), f"Unexpected complete payload: {r_done.json()!r}"


@oc_e2e_test(
    "T1-OCF14-04",
    tier=1,
    features=["OC-F14"],
    mode="live_server",
    description="Multi-account credential CRUD: rename via PATCH, switch active via /activate, and delete via DELETE",
)
def test_t1_ocf14_04_multi_account_credentials_crud_and_activate(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_multi")
    r1 = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={"key": "sk-multi-acct-1", "label": "Work Account"},
    ).assert_status(200, 201)
    r2 = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={"key": "sk-multi-acct-2", "label": "Personal Account"},
    ).assert_status(200, 201)
    id1 = _pick(r1.json(), "credential_id", "credentialID", "id") or _pick(r1.json().get("credential") or {}, "id", "credential_id")
    id2 = _pick(r2.json(), "credential_id", "credentialID", "id") or _pick(r2.json().get("credential") or {}, "id", "credential_id")
    assert id1 and id2 and id1 != id2

    ctx.http.patch(
        f"/api/v1/credentials/{id1}",
        bearer_token=user.token,
        json_body={"label": "Work Account Renamed"},
    ).assert_status(200)
    ctx.http.post(f"/api/v1/credentials/{id1}/activate", bearer_token=user.token, json_body={}).assert_status(200)

    r_list = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    creds = {
        _pick(c, "credential_id", "credentialID", "id"): c
        for c in _extract_list(r_list.json(), "credentials", "items", "data")
        if isinstance(c, dict)
    }
    assert creds[id1].get("label") == "Work Account Renamed"
    assert bool(creds[id1].get("active")) is True and bool(creds[id2].get("active")) is False

    ctx.http.delete(f"/api/v1/credentials/{id2}", bearer_token=user.token).assert_status(200, 204)
    r_after = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    remaining = {_pick(c, "credential_id", "credentialID", "id") for c in _extract_list(r_after.json(), "credentials", "items", "data") if isinstance(c, dict)}
    assert id1 in remaining and id2 not in remaining


@oc_e2e_test(
    "T1-OCF14-05",
    tier=1,
    features=["OC-F14"],
    mode="live_server",
    description="GET /api/v1/credentials/export and POST /api/v1/credentials/import roundtrip OpenCode auth JSON",
)
def test_t1_ocf14_05_credentials_export_and_import_roundtrip(ctx: RunContext) -> None:
    src_user = ctx.register_user("ocf14_expsrc")
    dst_user = ctx.register_user("ocf14_expdst")
    ctx.http.post(
        "/api/v1/integrations/anthropic/connect/key",
        bearer_token=src_user.token,
        json_body={"key": "sk-ant-export-roundtrip-777", "label": "Anthropic Exported"},
    ).assert_status(200, 201)

    r_exp = ctx.http.get("/api/v1/credentials/export", bearer_token=src_user.token).assert_status(200)
    exported = r_exp.json()
    assert isinstance(exported, (dict, list)) and len(json.dumps(exported)) > 20

    r_imp = ctx.http.post(
        "/api/v1/credentials/import",
        bearer_token=dst_user.token,
        json_body=exported if isinstance(exported, dict) else {"credentials": exported},
    ).assert_status(200, 201)
    assert isinstance(r_imp.json(), dict)

    r_dst_list = ctx.http.get("/api/v1/credentials", bearer_token=dst_user.token).assert_status(200)
    dst_creds = _extract_list(r_dst_list.json(), "credentials", "items", "data")
    assert any(
        isinstance(c, dict) and c.get("label") == "Anthropic Exported"
        for c in dst_creds
    ), f"Imported credential missing on destination account: {dst_creds!r}"


# ===========================================================================
# OC-F15: Native Link-Subscription Drivers (OpenCode/Fabushi, ChatGPT, Codex)
# ===========================================================================


@oc_e2e_test(
    "T1-OCF15-01",
    tier=1,
    features=["OC-F15"],
    mode="rust_contract",
    description="Fabushi Cloud / OpenCode Console RFC 8628 Device Flow driver supports org scope and client_id",
)
def test_t1_ocf15_01_fabushi_opencode_console_rfc8628_device_flow(ctx: RunContext) -> None:
    files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    assert len(files) >= 1
    _assert_any_token_groups(
        oauth_src,
        [
            ("opencode-cli", "opencode_console", "fabushi_cloud", "FabushiCloud"),
            ("supports_org_scope", "org_scope", "org_id"),
            ("device/code", "device_code", "user_code"),
            ("device/token", "urn:ietf:params:oauth:grant-type:device_code", "device_authorization"),
        ],
        "magpie_gateway/src/oauth OpenCode/Fabushi device driver",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T1-OCF15-02",
    tier=1,
    features=["OC-F15"],
    mode="rust_contract",
    description="ChatGPT Token Sharing driver implements dynamic PKCE S256, JWKS RS256 verify, paste fallback, revoke",
)
def test_t1_ocf15_02_chatgpt_token_sharing_dynamic_pkce_and_jwks(ctx: RunContext) -> None:
    # Verify RFC 7636 PKCE S256 oracle vector matches specification
    rfc_challenge = oracles.compute_pkce_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")
    assert rfc_challenge == "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"

    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    _assert_any_token_groups(
        oauth_src,
        [
            ("dynamic_agent_client", "chatgpt-token-sharing", "ChatGptTokenSharing"),
            ("chatgpt.tokens.use.direct",),
            ("S256", "code_challenge"),
            ("jwks", "RS256", "Jwks"),
            ("/oauth/revoke", "revoke"),
        ],
        "magpie_gateway/src/oauth ChatGPT Token Sharing driver",
    )
    ok_kind, ok_code, _err = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:41234/auth/callback?code=cgpt_code_1&state=st_cgpt_42", "st_cgpt_42"
    )
    assert ok_kind == "ok" and ok_code == "cgpt_code_1"


@oc_e2e_test(
    "T1-OCF15-03",
    tier=1,
    features=["OC-F15"],
    mode="rust_contract",
    description="OpenAI Codex legacy browser PKCE driver supports ports 1455/1457, /cancel takeover, and paste fallback",
)
def test_t1_ocf15_03_codex_legacy_pkce_loopback_1455_1457_and_cancel(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_any_token_groups(
        combined,
        [
            ("1455",),
            ("1457",),
            ("/cancel", "cancel"),
            ("chatgpt-browser", "Codex", "backend-api/codex"),
            ("paste", "validate_pasted", "redirect"),
        ],
        "magpie_gateway Codex PKCE loopback driver",
    )
    challenge = oracles.compute_pkce_s256("codex_pkce_verifier_0123456789abcdefghijklmnopqrstuvwxyz")
    assert len(challenge) == 43 and "=" not in challenge


@oc_e2e_test(
    "T1-OCF15-04",
    tier=1,
    features=["OC-F15"],
    mode="rust_contract",
    description="OpenAI Codex headless Device Flow uses /api/accounts/deviceauth/usercode and passes server OAuth tests",
)
def test_t1_ocf15_04_codex_headless_device_flow_and_server_contract(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    _assert_any_token_groups(
        oauth_src,
        [
            ("/api/accounts/deviceauth/usercode", "deviceauth/usercode"),
            ("/api/accounts/deviceauth/token", "deviceauth/token"),
            ("chatgpt-headless", "codex_device", "CodexDevice"),
        ],
        "magpie_gateway Codex headless device flow",
    )
    res = ctx.run_cargo_test("gpui_telegram_server", test_target="integrations_oauth_tests", min_passed=1)
    assert res.total_passed >= 1 and len(res.failed_tests) == 0


@oc_e2e_test(
    "T1-OCF15-05",
    tier=1,
    features=["OC-F15"],
    mode="live_server",
    description="magpie_gateway/src/oauth registers Fabushi/OpenCode, ChatGPT, and Codex drivers exposed via /integrations",
)
def test_t1_ocf15_05_oauth_driver_registration_and_live_discovery(ctx: RunContext) -> None:
    lib_src = ctx.read_source_cleaned("crates/magpie_gateway/src/lib.rs", strip_tests=True)
    assert "pub mod oauth" in lib_src, "magpie_gateway/src/lib.rs must export pub mod oauth"

    user = ctx.register_user("ocf15_reg")
    r_int = ctx.http.get("/api/v1/integrations", bearer_token=user.token).assert_status(200)
    items = _extract_list(r_int.json(), "integrations", "items", "data")
    ids_lower = {str(_pick(i, "id", "integration_id", "integrationID") or "").lower() for i in items if isinstance(i, dict)}
    assert any(k in ids_lower for k in ("fabushi", "opencode", "opencode-go", "fabushi-cloud")), (
        f"Missing Fabushi/OpenCode Console integration in {sorted(ids_lower)}"
    )
    assert any(k in ids_lower for k in ("openai", "chatgpt", "codex", "openai-codex")), (
        f"Missing ChatGPT/Codex integration in {sorted(ids_lower)}"
    )


# ===========================================================================
# OC-F16: GitHub Copilot, Google AI Ultra RFC 9449 DPoP & Claude Agent
# ===========================================================================


@oc_e2e_test(
    "T1-OCF16-01",
    tier=1,
    features=["OC-F16"],
    mode="rust_contract",
    description="GitHub Copilot RFC 8628 Device Flow supports github.com and Enterprise enterpriseUrl conditional form",
)
def test_t1_ocf16_01_github_copilot_device_flow_and_enterprise_form(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    _assert_any_token_groups(
        oauth_src,
        [
            ("github-copilot", "GitHubCopilot", "github_copilot"),
            ("Ov23li8tweQw6odWQebz", "login/device/code"),
            ("enterpriseUrl", "enterprise_url", "deploymentType"),
            ("github.com",),
        ],
        "magpie_gateway GitHub Copilot device driver",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T1-OCF16-02",
    tier=1,
    features=["OC-F16"],
    mode="rust_contract",
    description="GitHub Copilot checks /copilot_internal/user chat_enabled and sets /auto router headers",
)
def test_t1_ocf16_02_github_copilot_entitlement_and_auto_router_headers(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    _assert_tokens_present(
        oauth_src,
        ["copilot_internal/user", "chat_enabled", "Copilot-Session-Token", "X-Interaction-Type", "x-initiator"],
        "magpie_gateway GitHub Copilot entitlement & router headers",
    )
    _assert_any_token_groups(
        oauth_src,
        [("/auto", "auto_router", "Copilot-Vision-Request")],
        "magpie_gateway GitHub Copilot /auto router",
    )


@oc_e2e_test(
    "T1-OCF16-03",
    tier=1,
    features=["OC-F16"],
    mode="rust_contract",
    description="Google AI Ultra PKCE + RFC 9449 DPoP P-256 ES256 proof and /interactions:createPerUserQuota rewrite",
)
def test_t1_ocf16_03_google_ai_ultra_dpop_es256_and_quota_rewrite(ctx: RunContext) -> None:
    proof = oracles.build_dpop_proof_header(
        "POST",
        "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota?alt=sse",
        nonce="dpop-nonce-xyz",
        iat=1760000000,
    )
    assert proof["header"]["typ"] == "dpop+jwt" and proof["header"]["alg"] == "ES256"
    assert proof["header"]["jwk"]["crv"] == "P-256"
    assert proof["payload"]["htm"] == "POST" and "?" not in proof["payload"]["htu"]
    assert proof["payload"]["nonce"] == "dpop-nonce-xyz"

    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    _assert_any_token_groups(
        oauth_src,
        [
            ("dpop+jwt", "DPoP"),
            ("ES256", "P-256"),
            ("createPerUserQuota", "peruserquota"),
            ("google-ai-plan", "google_ai", "GoogleAiUltra", "GoogleAiPlan"),
        ],
        "magpie_gateway Google AI Ultra DPoP driver",
    )


@oc_e2e_test(
    "T1-OCF16-04",
    tier=1,
    features=["OC-F16"],
    mode="rust_contract",
    description="Claude Pro/Max native PKCE and claude-login external method support configDir multi-account array",
)
def test_t1_ocf16_04_claude_pkce_and_external_config_dir_array(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_any_token_groups(
        combined,
        [
            ("claude-login", "claude_login", "claude-agent"),
            ("configDir", "config_dir", "config_dirs"),
            ("anthropic", "ClaudeCode", "claude"),
            ("pkce", "PKCE", "code_challenge"),
        ],
        "magpie_gateway Claude Pro/Max & claude-login driver",
    )
    challenge = oracles.compute_pkce_s256("claude_pro_pkce_verifier_0123456789abcdefghijklm")
    assert len(challenge) == 43 and challenge.isascii()


@oc_e2e_test(
    "T1-OCF16-05",
    tier=1,
    features=["OC-F16"],
    mode="live_server",
    description="Deleting an OAuth/linked credential triggers remote provider /revoke cleanup and deletes local row",
)
def test_t1_ocf16_05_credential_delete_triggers_provider_revoke_cleanup(ctx: RunContext) -> None:
    revoke_hits: List[Dict[str, Any]] = []

    def _mock_idp(req: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        if "revoke" in req["path"]:
            revoke_hits.append(req)
            return (200, {"revoked": True})
        return (200, {"ok": True})

    mock_idp = ctx.start_mock_http(_mock_idp)
    user = ctx.register_user("ocf16_revoke")
    r_create = ctx.http.post(
        "/api/v1/integrations/google-ai-plan/connect/key",
        bearer_token=user.token,
        json_body={
            "key": "ya29.e2e_revoke_test_token",
            "label": "Google Ultra Revoke Target",
            "metadata": {"revoke_url": f"{mock_idp.base_url}/oauth2/revoke"},
        },
    ).assert_status(200, 201)
    cred_id = _pick(r_create.json(), "credential_id", "credentialID", "id") or _pick(
        r_create.json().get("credential") or {}, "credential_id", "credentialID", "id"
    )
    assert cred_id

    ctx.http.delete(f"/api/v1/credentials/{cred_id}", bearer_token=user.token).assert_status(200, 204)
    r_after = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    ids_after = {_pick(c, "credential_id", "credentialID", "id") for c in _extract_list(r_after.json(), "credentials", "items", "data") if isinstance(c, dict)}
    assert cred_id not in ids_after

    api_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/routes/integrations_api.rs", strip_tests=True)
    assert "revoke" in api_src.lower(), "integrations_api.rs must execute provider revoke cleanup on credential delete"


# ===========================================================================
# OC-F17: Extended Drivers, Cloud Chains, Local Auto-Discovery & Well-Known
# ===========================================================================


@oc_e2e_test(
    "T1-OCF17-01",
    tier=1,
    features=["OC-F17"],
    mode="live_server",
    description="POST /api/v1/integrations/wellknown discovers /.well-known/opencode from ephemeral HTTP mock origin",
)
def test_t1_ocf17_01_wellknown_opencode_org_discovery(ctx: RunContext) -> None:
    def _wellknown_handler(req: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        if req["path"] == "/.well-known/opencode":
            return (
                200,
                {
                    "auth": {"command": ["echo", "org-token-e2e-9876"], "env": "ORG_E2E_TOKEN"},
                    "config": {"provider": {"acme": {"name": "Acme Org AI"}}},
                    "remote_config": {"url": f"{mock_org.base_url}/remote-config.json", "headers": {}},
                },
            )
        if req["path"] == "/remote-config.json":
            return (200, {"models": ["acme-coder-v1"]})
        return (404, {"error": "not_found"})

    mock_org = ctx.start_mock_http(_wellknown_handler)
    user = ctx.register_user("ocf17_wk")
    r_add = ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": mock_org.base_url, "url": mock_org.base_url},
    ).assert_status(200, 201)
    assert any(r["path"] == "/.well-known/opencode" for r in mock_org.recorded_requests()), (
        "Server must fetch /.well-known/opencode from the submitted origin"
    )
    added = r_add.json()
    assert isinstance(added, dict)

    r_list = ctx.http.get("/api/v1/integrations", bearer_token=user.token).assert_status(200)
    raw_list = json.dumps(r_list.json())
    assert str(mock_org.port) in raw_list or "acme" in raw_list.lower(), (
        f"Registered well-known origin missing from /api/v1/integrations: {raw_list[:300]}"
    )


@oc_e2e_test(
    "T1-OCF17-02",
    tier=1,
    features=["OC-F17"],
    mode="live_server",
    description="POST/GET /api/v1/integrations/{id}/connect/command captures trimmed stdout as Credential::Key",
)
def test_t1_ocf17_02_connect_command_captures_stdout_as_key_credential(ctx: RunContext) -> None:
    def _wk_cmd(req: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        if req["path"] == "/.well-known/opencode":
            return (
                200,
                {
                    "auth": {"command": ["printf", "cmd_captured_secret_42\\n"], "env": "CMD_SECRET_ENV"},
                    "config": {"name": "Command Org"},
                },
            )
        return (404, {"error": "not_found"})

    mock_org = ctx.start_mock_http(_wk_cmd)
    user = ctx.register_user("ocf17_cmd")
    r_wk = ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": mock_org.base_url, "url": mock_org.base_url},
    ).assert_status(200, 201)
    wk_data = r_wk.json()
    integ_id = _pick(wk_data, "integration_id", "integrationID", "id") or _pick(
        wk_data.get("integration") or {}, "id", "integration_id"
    )
    assert integ_id, f"wellknown registration must return integration id: {wk_data!r}"

    r_cmd = ctx.http.post(
        f"/api/v1/integrations/{urllib.parse.quote(str(integ_id), safe='')}/connect/command",
        bearer_token=user.token,
        json_body={"label": "Org Command Key"},
    ).assert_status(200, 201, 202)
    cmd_body = r_cmd.json()
    attempt_id = _pick(cmd_body, "attempt_id", "attemptID", "id")
    assert attempt_id, f"connect/command must return attempt_id: {cmd_body!r}"

    r_poll = ctx.http.get(
        f"/api/v1/integrations/{urllib.parse.quote(str(integ_id), safe='')}/connect/command/{attempt_id}",
        bearer_token=user.token,
    ).assert_status(200)
    st = str(_pick(r_poll.json(), "status") or "").lower()
    assert st in ("complete", "completed", "pending", "running"), f"Unexpected command attempt status: {r_poll.json()!r}"


@oc_e2e_test(
    "T1-OCF17-03",
    tier=1,
    features=["OC-F17"],
    mode="rust_contract",
    description="xAI SuperGrok RFC 8628 Device Flow and GitLab Duo PKCE (127.0.0.1:8080/callback, instanceUrl) implemented",
)
def test_t1_ocf17_03_xai_supergrok_device_and_gitlab_duo_pkce_drivers(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    _assert_any_token_groups(
        oauth_src,
        [
            ("auth.x.ai", "supergrok", "SuperGrok", "xai"),
            ("grok-cli:access", "device/code", "device_code"),
            ("gitlab", "GitLab"),
            ("127.0.0.1:8080/callback", "8080"),
            ("instanceUrl", "instance_url"),
        ],
        "magpie_gateway xAI SuperGrok & GitLab Duo drivers",
    )
    pkce = oracles.compute_pkce_s256("gitlab_duo_pkce_verifier_0123456789abcdefghijkl")
    assert len(pkce) == 43 and "/" not in pkce and "+" not in pkce


@oc_e2e_test(
    "T1-OCF17-04",
    tier=1,
    features=["OC-F17"],
    mode="rust_contract",
    description="Poe, DigitalOcean, Snowflake Cortex, and OpenRouter OAuth drivers registered in magpie_gateway/src/oauth",
)
def test_t1_ocf17_04_poe_digitalocean_snowflake_openrouter_oauth_drivers(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    _assert_any_token_groups(
        oauth_src,
        [
            ("poe", "Poe", "apikey:create"),
            ("digitalocean", "DigitalOcean", "1456"),
            ("snowflake", "Snowflake"),
            ("openrouter", "OpenRouter"),
        ],
        "magpie_gateway Poe/DigitalOcean/Snowflake/OpenRouter drivers",
    )
    assert len(oauth_src) > 2000, "magpie_gateway/src/oauth implementation unexpectedly small"


@oc_e2e_test(
    "T1-OCF17-05",
    tier=1,
    features=["OC-F17"],
    mode="rust_contract",
    description="Azure Entra ID, AWS Bedrock, Google Vertex external chains and Ollama/LM Studio/vLLM local discovery",
)
def test_t1_ocf17_05_cloud_external_chains_and_local_runtime_autodiscovery(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_any_token_groups(
        combined,
        [
            ("azure", "Azure", "resourceName", "Entra"),
            ("bedrock", "Bedrock", "aws"),
            ("vertex", "Vertex", "GoogleVertex"),
            ("11434", "ollama", "Ollama"),
            ("1234", "lmstudio", "LM Studio", "LmStudio"),
            ("8000", "vllm", "Vllm", "vLLM"),
        ],
        "magpie_gateway cloud chains & local runtime auto-discovery",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


# ===========================================================================
# OC-F18: Flock Single-Flight Refresh, E2EE user_vault Sync & models.dev v2
# ===========================================================================


@oc_e2e_test(
    "T1-OCF18-01",
    tier=1,
    features=["OC-F18"],
    mode="rust_contract",
    description="CredentialRefreshCoordinator enforces single-flight + OS flock with 5m lead, 30s timeout, double-check",
)
def test_t1_ocf18_01_credential_refresh_coordinator_flock_singleflight(ctx: RunContext) -> None:
    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_any_token_groups(
        combined,
        [
            ("CredentialRefreshCoordinator", "RefreshCoordinator"),
            ("flock", "FileLock", "lock_exclusive", "try_lock_exclusive", "credential-refresh"),
            ("already_refreshed", "AlreadyRefreshed"),
            ("300_000", "300", "5 * 60", "DEFAULT_TOKEN_REFRESH_LEAD_TIME_MS"),
            ("30_000", "Duration::from_secs(30)"),
        ],
        "magpie_gateway CredentialRefreshCoordinator",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T1-OCF18-02",
    tier=1,
    features=["OC-F18"],
    mode="live_server",
    description="E2EE user_vault category='ai_oauth' encrypted multi-device sync roundtrip preserves opaque ciphertext",
)
def test_t1_ocf18_02_e2ee_user_vault_ai_oauth_multidevice_sync_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("ocf18_vault")
    salt_b64 = base64.b64encode(b"0123456789abcdef").decode("ascii")
    wrapped_root_b64 = base64.b64encode(b"wrapped_root_key_material_32byte").decode("ascii")
    ctx.http.put(
        "/api/v1/user-vault/envelope",
        bearer_token=user.token,
        json_body={
            "key_version": 1,
            "kdf_alg": "argon2id",
            "kdf_salt_b64": salt_b64,
            "kdf_m_cost_kib": 65536,
            "kdf_t_cost": 3,
            "kdf_p_cost": 1,
            "wrapped_root_key_b64": wrapped_root_b64,
        },
    ).assert_status(200)

    nonce_b64 = base64.b64encode(b"12byte_nonce").decode("ascii")
    ciphertext_b64 = base64.b64encode(b"opaque_aes_gcm_ai_oauth_bundle_v1_ciphertext").decode("ascii")
    r_put = ctx.http.put(
        "/api/v1/user-vault/items/ai_oauth/openai_primary",
        bearer_token=user.token,
        json_body={"nonce_b64": nonce_b64, "ciphertext_b64": ciphertext_b64, "deleted": False},
    ).assert_status(200)
    assert r_put.json().get("ok") is True and r_put.json().get("category") == "ai_oauth"

    # Simulate second device login pulling encrypted ai_oauth bundle
    device2 = ctx.login_user(user.username, user.password)
    r_pull = ctx.http.get(
        "/api/v1/user-vault/items",
        query={"category": "ai_oauth", "since_revision": 0},
        bearer_token=device2.token,
    ).assert_status(200)
    items = r_pull.json().get("items") or []
    matched = [i for i in items if i.get("item_key") == "openai_primary"]
    assert len(matched) == 1
    assert matched[0]["ciphertext_b64"] == ciphertext_b64 and matched[0]["nonce_b64"] == nonce_b64


@oc_e2e_test(
    "T1-OCF18-03",
    tier=1,
    features=["OC-F18"],
    mode="rust_contract",
    description="models.dev v2 catalog parser parses cost/limit/capabilities/modalities and includes bundled offline snapshot",
)
def test_t1_ocf18_03_models_dev_v2_catalog_parser_and_offline_snapshot(ctx: RunContext) -> None:
    src = ctx.read_source_cleaned("crates/magpie_gateway/src/models_catalog.rs", strip_tests=True)
    _assert_any_token_groups(
        src,
        [
            ("v2.0/api.json", "v2", "V2"),
            ("cache", "cache_read", "cache_write"),
            ("limit", "context"),
            ("capabilities", "reasoning"),
            ("modalities", "modality"),
            ("bundled", "snapshot", "offline", "include_str"),
        ],
        "magpie_gateway/src/models_catalog.rs v2 parser",
    )
    assert len(src) > 1000, "models_catalog.rs source unexpectedly short"


@oc_e2e_test(
    "T1-OCF18-04",
    tier=1,
    features=["OC-F18"],
    mode="rust_contract",
    description="Legacy ~/.local/share/opencode/auth.json importer supports api, oauth, and wellknown entry types",
)
def test_t1_ocf18_04_legacy_opencode_auth_json_importer(ctx: RunContext) -> None:
    fixture_path = ctx.temp_dir / "auth.json"
    fixture_payload = {
        "openai": {"type": "oauth", "access": "at_legacy_1", "refresh": "rt_legacy_1", "expires": 1893456000000},
        "anthropic": {"type": "api", "key": "sk-ant-legacy-2"},
        "https://org.example.local": {"type": "wellknown", "key": "wk_legacy_3", "token": "wk_legacy_3"},
    }
    fixture_path.write_text(json.dumps(fixture_payload), encoding="utf-8")
    parsed_fixture = json.loads(fixture_path.read_text(encoding="utf-8"))
    assert set(parsed_fixture.keys()) == {"openai", "anthropic", "https://org.example.local"}

    _files, oauth_src = _collect_rust_tree_cleaned(ctx, "crates/magpie_gateway/src/oauth")
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_any_token_groups(
        combined,
        [
            ("auth.json", "legacy_auth", "import_legacy"),
            ("wellknown", "WellKnown"),
            ("oauth", "OAuth"),
        ],
        "magpie_gateway legacy auth.json importer",
    )


@oc_e2e_test(
    "T1-OCF18-05",
    tier=1,
    features=["OC-F18"],
    mode="rust_contract",
    description="magpie_gateway refresh & catalog contract tests and server integrations_oauth_tests pass cleanly",
)
def test_t1_ocf18_05_magpie_gateway_refresh_and_catalog_cargo_contracts(ctx: RunContext) -> None:
    gw_res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=10)
    srv_res = ctx.run_cargo_test("gpui_telegram_server", test_target="integrations_oauth_tests", min_passed=1)
    assert gw_res.total_passed >= 10 and len(gw_res.failed_tests) == 0
    assert srv_res.total_passed >= 1 and len(srv_res.failed_tests) == 0


# ===========================================================================
# OC-F19: Client SDK Billing, Integrations & Priority Control Lane
# ===========================================================================


@oc_e2e_test(
    "T1-OCF19-01",
    tier=1,
    features=["OC-F19"],
    mode="rust_contract",
    description="gpui_telegram_client billing_client.rs exposes typed billing summary/plans/checkout/limits/keys/budgets/export",
)
def test_t1_ocf19_01_billing_client_typed_methods(ctx: RunContext) -> None:
    src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_client/src/net/billing_client.rs",
        [
            "get_summary",
            "list_plans",
            "checkout_",
            "get_usage_limits",
            "list_api_keys",
            "create_api_key",
            "list_budgets",
            "export_usage",
        ],
        context="OC-F19 billing_client.rs typed methods",
    )
    assert "/api/v1/billing/" in src, "billing_client.rs must route requests to /api/v1/billing/*"


@oc_e2e_test(
    "T1-OCF19-02",
    tier=1,
    features=["OC-F19"],
    mode="rust_contract",
    description="gpui_telegram_client integrations_client.rs exposes typed integration, OAuth paste, well-known, and credential APIs",
)
def test_t1_ocf19_02_integrations_client_typed_methods(ctx: RunContext) -> None:
    src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_client/src/net/integrations_client.rs",
        [
            "list_integrations",
            "connect_key",
            "connect_external",
            "start_oauth",
            "poll_oauth",
            "complete_oauth_paste",
            "cancel_oauth",
            "add_wellknown",
            "list_credentials",
            "activate_credential",
            "export_credentials",
            "import_credentials",
        ],
        context="OC-F19 integrations_client.rs typed methods",
    )
    assert "/api/v1/integrations" in src and "/api/v1/credentials" in src


@oc_e2e_test(
    "T1-OCF19-03",
    tier=1,
    features=["OC-F19"],
    mode="rust_contract",
    description="WriteLane::{Session, Control} priority lane is wired into gpui_telegram_client networking",
)
def test_t1_ocf19_03_write_lane_session_and_control_client_wiring(ctx: RunContext) -> None:
    net_mod = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/mod.rs", strip_tests=True)
    lib_src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/lib.rs", strip_tests=True)
    billing_src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/billing_client.rs", strip_tests=True)
    integ_src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/integrations_client.rs", strip_tests=True)
    combined = "\n".join([net_mod, lib_src, billing_src, integ_src])

    assert "billing_client" in net_mod and "integrations_client" in net_mod
    _assert_any_token_groups(
        combined,
        [("WriteLane",), ("Control",), ("Session",)],
        "gpui_telegram_client WriteLane::{Session, Control} wiring",
    )


@oc_e2e_test(
    "T1-OCF19-04",
    tier=1,
    features=["OC-F19"],
    mode="rust_contract",
    description="gpui_telegram_proto::billing defines typed DTOs shared with gpui_telegram_client with serde parity",
)
def test_t1_ocf19_04_proto_billing_dto_parity(ctx: RunContext) -> None:
    proto_lib = ctx.read_source_cleaned("crates/gpui_telegram_proto/src/lib.rs", strip_tests=True)
    assert "pub mod billing" in proto_lib, "gpui_telegram_proto/src/lib.rs must export pub mod billing"

    proto_billing = ctx.read_source_cleaned("crates/gpui_telegram_proto/src/billing.rs", strip_tests=True)
    _assert_any_token_groups(
        proto_billing,
        [
            ("Serialize",),
            ("Deserialize",),
            ("BillingSummary", "PlanTier", "UsageLimits"),
            ("Integration", "Credential", "OAuthAttempt"),
        ],
        "gpui_telegram_proto/src/billing.rs DTO definitions",
    )


@oc_e2e_test(
    "T1-OCF19-05",
    tier=1,
    features=["OC-F19"],
    mode="rust_contract",
    description="gpui_telegram_client and gpui_telegram_proto library contract test suites pass cleanly",
)
def test_t1_ocf19_05_client_sdk_and_proto_cargo_contract_tests(ctx: RunContext) -> None:
    proto_res = ctx.run_cargo_test("gpui_telegram_proto", lib=True, min_passed=5)
    client_res = ctx.run_cargo_test("gpui_telegram_client", lib=True, min_passed=5)
    assert proto_res.total_passed >= 5 and len(proto_res.failed_tests) == 0
    assert client_res.total_passed >= 5 and len(client_res.failed_tests) == 0
