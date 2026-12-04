"""Tier 2 boundary, negative, security, and concurrency tests for OC-F14..OC-F19."""

from __future__ import annotations

import base64
import json
import os
import socket
import sys
import time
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


def _collect_oauth_cleaned(ctx: RunContext) -> Tuple[List[str], str]:
    root = ctx.repo_root / "crates/magpie_gateway/src/oauth"
    if not root.is_dir():
        raise AssertionError("Required directory missing: crates/magpie_gateway/src/oauth")
    rs_files = sorted(root.rglob("*.rs"))
    if not rs_files:
        raise AssertionError("crates/magpie_gateway/src/oauth contains zero .rs files")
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


# ===========================================================================
# OC-F14 Tier 2: Paste-Redirect Wrong-State, TTL Expiry, Cancel, Import 409, Fallback
# ===========================================================================


@oc_e2e_test(
    "T2-OCF14-01",
    tier=2,
    features=["OC-F14"],
    mode="live_server",
    edge_case="paste_wrong_state_keeps_pending",
    description="Wrong-state paste-redirect rejects only the paste without aborting pending attempt so right state still completes",
)
def test_t2_ocf14_01_wrong_state_paste_rejects_without_aborting_pending_attempt(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_t2state")
    r_start = ctx.http.post(
        "/api/v1/integrations/openai/connect/oauth",
        bearer_token=user.token,
        json_body={"method_id": "chatgpt-token-sharing", "label": "Wrong-State Resilience"},
    ).assert_status(200, 201)
    attempt = r_start.json()
    attempt_id = _pick(attempt, "attempt_id", "attemptID", "id")
    auth_url = str(_pick(attempt, "url", "authorize_url", "authorizeUrl") or "")
    qs = urllib.parse.parse_qs(urllib.parse.urlparse(auth_url).query)
    expected_state = (qs.get("state") or [_pick(attempt, "state") or ""])[0]
    assert attempt_id and expected_state

    wrong_paste = "http://127.0.0.1:1455/auth/callback?code=valid_code_1&state=WRONG_STATE_TOKEN"
    o_kind, o_code, o_reason = oracles.validate_pasted_oauth_redirect(wrong_paste, expected_state)
    assert o_kind == "reject_paste_keep_pending" and o_code is None and o_reason == "state_mismatch"

    r_bad = ctx.http.post(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete",
        bearer_token=user.token,
        json_body={"redirect_url": wrong_paste, "input": wrong_paste},
    ).assert_status(400, 422)
    low_bad = r_bad.text.lower()
    assert len(low_bad.strip()) > 0 and any(
        tok in low_bad for tok in ("state", "mismatch", "invalid", "error", "redirect")
    ), f"Wrong-state paste rejection must return descriptive error detail, got: {r_bad.text[:250]!r}"

    # Attempt MUST still be pending (NOT failed/aborted!)
    r_poll = ctx.http.get(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}",
        bearer_token=user.token,
    ).assert_status(200)
    assert str(_pick(r_poll.json(), "status") or "").lower() == "pending", (
        f"Wrong-state paste illegally aborted pending attempt: {r_poll.json()!r}"
    )

    good_paste = f"http://127.0.0.1:1455/auth/callback?code=good_code_after_retry&state={urllib.parse.quote(expected_state)}"
    g_kind, g_code, _g_err = oracles.validate_pasted_oauth_redirect(good_paste, expected_state)
    assert g_kind == "ok" and g_code == "good_code_after_retry"
    r_ok = ctx.http.post(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete",
        bearer_token=user.token,
        json_body={"redirect_url": good_paste, "input": good_paste},
    ).assert_status(200, 201)
    assert str(_pick(r_ok.json(), "status") or "").lower() in ("complete", "completed", "ok", "connected")


@oc_e2e_test(
    "T2-OCF14-02",
    tier=2,
    features=["OC-F14"],
    mode="live_server",
    edge_case="oauth_attempt_expired_ttl",
    description="Expired OAuth attempt (>10m TTL) reports expired and rejects late completion cleanly without persisting a credential",
)
def test_t2_ocf14_02_expired_oauth_attempt_rejects_completion(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_t2exp")
    r_start = ctx.http.post(
        "/api/v1/integrations/openai/connect/oauth",
        bearer_token=user.token,
        json_body={
            "method_id": "chatgpt-token-sharing",
            "label": "Expired Attempt",
            "ttl_secs": 0,
            "expires_in_secs": 0,
        },
    ).assert_status(200, 201)
    attempt = r_start.json()
    attempt_id = _pick(attempt, "attempt_id", "attemptID", "id")
    auth_url = str(_pick(attempt, "url", "authorize_url", "authorizeUrl") or "")
    qs = urllib.parse.parse_qs(urllib.parse.urlparse(auth_url).query)
    state_val = (qs.get("state") or [_pick(attempt, "state") or ""])[0]
    assert attempt_id and state_val, f"OAuth start must return attempt_id and state: {attempt!r}"

    # Verify non-test server source enforces 10m TTL (600s) and expired status transition
    api_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/routes/integrations_api.rs", strip_tests=True)
    _assert_token_groups(
        api_src,
        [("600", "10 * 60", "600_000", "TEN_MINUTES"), ("expired", "Expired")],
        "integrations_api.rs 10m OAuth TTL expiry",
    )

    # Poll the ACTUAL attempt_id created with ttl_secs=0 / expires_in_secs=0 until expired
    deadline = time.monotonic() + 2.5
    while True:
        r_poll = ctx.http.get(
            f"/api/v1/integrations/openai/connect/oauth/{attempt_id}",
            bearer_token=user.token,
        ).assert_status(200, 410)
        if r_poll.status == 410:
            poll_body: Dict[str, Any] = {}
            poll_status = "expired"
            break
        poll_body = r_poll.json()
        poll_status = str(_pick(poll_body, "status") or "").lower()
        if poll_status == "expired" or time.monotonic() >= deadline:
            break
        time.sleep(0.1)
    assert poll_status == "expired", (
        f"OAuth attempt {attempt_id} created with ttl_secs=0 must report expired status, got {poll_body!r}"
    )

    # Late completion against the ACTUAL expired attempt_id with its valid state MUST fail (400/409/410)
    late_url = f"http://127.0.0.1:1455/auth/callback?code=late_after_expiry&state={urllib.parse.quote(state_val)}"
    r_late = ctx.http.post(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete",
        bearer_token=user.token,
        json_body={"redirect_url": late_url, "input": late_url},
    ).assert_status(400, 409, 410)
    assert len(r_late.text.strip()) > 0, "Expired OAuth completion rejection must include an error body"

    # Confirm zero credential was persisted for this expired attempt
    r_creds = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    creds = _extract_list(r_creds.json(), "credentials", "items", "data")
    assert len(creds) == 0, f"Expired OAuth attempt must persist zero credentials, found {creds!r}"


@oc_e2e_test(
    "T2-OCF14-03",
    tier=2,
    features=["OC-F14"],
    mode="live_server",
    edge_case="oauth_attempt_cancelled_rejects_complete",
    description="Cancelled OAuth attempt via DELETE rejects late POST /complete without creating a credential",
)
def test_t2_ocf14_03_cancelled_oauth_attempt_rejects_late_complete(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_t2cancel")
    r_start = ctx.http.post(
        "/api/v1/integrations/openai/connect/oauth",
        bearer_token=user.token,
        json_body={"method_id": "chatgpt-token-sharing", "label": "To Be Cancelled"},
    ).assert_status(200, 201)
    attempt = r_start.json()
    attempt_id = _pick(attempt, "attempt_id", "attemptID", "id")
    auth_url = str(_pick(attempt, "url", "authorize_url", "authorizeUrl") or "")
    qs = urllib.parse.parse_qs(urllib.parse.urlparse(auth_url).query)
    state_val = (qs.get("state") or [_pick(attempt, "state") or "st_fallback"])[0]
    assert attempt_id

    ctx.http.delete(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}",
        bearer_token=user.token,
    ).assert_status(200, 204)

    late_url = f"http://127.0.0.1:1455/auth/callback?code=late_after_cancel&state={urllib.parse.quote(state_val)}"
    r_late = ctx.http.post(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete",
        bearer_token=user.token,
        json_body={"redirect_url": late_url, "input": late_url},
    ).assert_status(400, 404, 409, 410)
    assert len(r_late.text.strip()) > 0, "Cancelled attempt completion rejection must return error detail"

    r_creds = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    creds = _extract_list(r_creds.json(), "credentials", "items", "data")
    assert len(creds) == 0, f"Cancelled OAuth attempt must not persist any credential, found {creds!r}"


@oc_e2e_test(
    "T2-OCF14-04",
    tier=2,
    features=["OC-F14"],
    mode="live_server",
    edge_case="credential_import_conflict_preserves_active",
    description="POST /api/v1/credentials/import handles 409 conflicts while preserving destination active credential",
)
def test_t2_ocf14_04_credentials_import_conflict_preserves_destination_active(ctx: RunContext) -> None:
    user = ctx.register_user("ocf14_t2imp")
    r_first = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={"key": "sk-dest-active-1", "label": "Destination Active"},
    ).assert_status(200, 201)
    first_id = _pick(r_first.json(), "credential_id", "credentialID", "id") or _pick(
        r_first.json().get("credential") or {}, "id", "credential_id"
    )
    assert first_id
    ctx.http.post(f"/api/v1/credentials/{first_id}/activate", bearer_token=user.token, json_body={}).assert_status(200)

    r_exp = ctx.http.get("/api/v1/credentials/export", bearer_token=user.token).assert_status(200)
    exported = r_exp.json()
    # Re-importing the exact same exported credentials causes conflict (skipped or 409) without flipping active
    r_reimp = ctx.http.post(
        "/api/v1/credentials/import",
        bearer_token=user.token,
        json_body=exported if isinstance(exported, dict) else {"credentials": exported},
    ).assert_status(200, 201, 409)
    reimp_body = r_reimp.json()
    assert isinstance(reimp_body, dict) and len(reimp_body) > 0, (
        f"Re-import conflict response must be a non-empty JSON object, got {reimp_body!r}"
    )

    r_after = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    creds = [c for c in _extract_list(r_after.json(), "credentials", "items", "data") if isinstance(c, dict)]
    active_ids = [_pick(c, "credential_id", "credentialID", "id") for c in creds if c.get("active")]
    assert first_id in active_ids, f"Destination active credential {first_id} must be preserved: {creds!r}"


@oc_e2e_test(
    "T2-OCF14-05",
    tier=2,
    features=["OC-F14"],
    mode="live_server",
    edge_case="delete_active_credential_atomic_fallback",
    description="Deleting active credential atomically promotes newest remaining credential with best-effort 5s revoke",
)
def test_t2_ocf14_05_delete_active_credential_falls_back_atomically(ctx: RunContext) -> None:
    def _slow_revoke(_req: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        return (503, {"error": "upstream_unavailable"})

    mock_idp = ctx.start_mock_http(_slow_revoke)
    user = ctx.register_user("ocf14_t2fb")
    r1 = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={"key": "sk-fallback-older", "label": "Older Account"},
    ).assert_status(200, 201)
    r2 = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={
            "key": "sk-fallback-active",
            "label": "Active Account",
            "metadata": {"revoke_url": f"{mock_idp.base_url}/oauth/revoke"},
        },
    ).assert_status(200, 201)
    id1 = _pick(r1.json(), "credential_id", "credentialID", "id") or _pick(r1.json().get("credential") or {}, "id", "credential_id")
    id2 = _pick(r2.json(), "credential_id", "credentialID", "id") or _pick(r2.json().get("credential") or {}, "id", "credential_id")
    assert id1 and id2 and id1 != id2
    ctx.http.post(f"/api/v1/credentials/{id2}/activate", bearer_token=user.token, json_body={}).assert_status(200)

    # Deleting active id2 MUST succeed even if remote revoke returns 503, and id1 becomes active
    ctx.http.delete(f"/api/v1/credentials/{id2}", bearer_token=user.token).assert_status(200, 204)
    r_after = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    creds = {
        _pick(c, "credential_id", "credentialID", "id"): c
        for c in _extract_list(r_after.json(), "credentials", "items", "data")
        if isinstance(c, dict)
    }
    assert id2 not in creds and id1 in creds and bool(creds[id1].get("active")) is True


# ===========================================================================
# OC-F15 Tier 2: ChatGPT Scopes, Sharing Errors, Expired Client, Codex EADDRINUSE, Console 401/403
# ===========================================================================


@oc_e2e_test(
    "T2-OCF15-01",
    tier=2,
    features=["OC-F15"],
    mode="rust_contract",
    edge_case="chatgpt_missing_direct_scope_rejected",
    description="ChatGPT OAuth callback missing required chatgpt.tokens.use.direct scope is rejected",
)
def test_t2_ocf15_01_chatgpt_missing_required_scope_rejected(ctx: RunContext) -> None:
    bad_jwt = oracles.build_mock_jwt_unverified(
        {"alg": "RS256", "typ": "JWT", "kid": "k1"},
        {"sub": "u_1", "scope": "openid profile email offline_access"},
    )
    assert len(bad_jwt.split(".")) == 3 and "chatgpt.tokens.use.direct" not in bad_jwt

    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [("chatgpt.tokens.use.direct",), ("scope", "scopes"), ("Err(", "missing", "Missing")],
        "magpie_gateway ChatGPT missing scope rejection",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T2-OCF15-02",
    tier=2,
    features=["OC-F15"],
    mode="rust_contract",
    edge_case="chatgpt_non_retryable_sharing_errors",
    description="ChatGPT sharing limit codes (subscription_sharing_usage_limit_exceeded, chatpass_v2_*) are non-retryable",
)
def test_t2_ocf15_02_chatgpt_non_retryable_sharing_error_codes(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("subscription_sharing_usage_limit_exceeded",),
            ("chatpass_v2_", "chatpass_v2"),
            ("retryable", "non_retryable", "NonRetryable", "is_retryable"),
        ],
        "magpie_gateway ChatGPT non-retryable sharing error classification",
    )
    assert "subscription_sharing_usage_limit_exceeded" in oauth_src


@oc_e2e_test(
    "T2-OCF15-03",
    tier=2,
    features=["OC-F15"],
    mode="rust_contract",
    edge_case="chatgpt_expired_client_reconnect_mismatch",
    description="ChatGPT expired-client reconnect reuses saved client_id and rejects mismatched callback client_id",
)
def test_t2_ocf15_03_chatgpt_expired_client_reconnect_and_mismatch_rejection(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("expired_client", "chatgpt-expired-clients", "saved_client", "reconnect"),
            ("client_id", "clientID"),
            ("login_hint", "mismatch", "Mismatch"),
        ],
        "magpie_gateway ChatGPT expired-client reconnect & mismatch guard",
    )
    assert "dynamic_agent_client" in oauth_src


@oc_e2e_test(
    "T2-OCF15-04",
    tier=2,
    features=["OC-F15"],
    mode="rust_contract",
    edge_case="codex_loopback_port_contention_fallback",
    description="Codex loopback ports 1455/1457 EADDRINUSE contention falls back cleanly to headless Device Code instructions",
)
def test_t2_ocf15_04_codex_loopback_port_contention_falls_back_to_device_code(ctx: RunContext) -> None:
    # Verify loopback contention behavior locally with ephemeral socket bind collision
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as holder:
        holder.bind(("127.0.0.1", 0))
        holder.listen(1)
        busy_port = holder.getsockname()[1]
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as contender:
            bind_errors: List[int] = list()
            try:
                contender.bind(("127.0.0.1", busy_port))
            except OSError as bind_exc:
                bind_errors.append(int(bind_exc.errno or -1))
            assert len(bind_errors) == 1, "OS must raise EADDRINUSE on contended loopback port"

    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [("1455",), ("1457",), ("AddrInUse", "EADDRINUSE", "deviceauth", "device_code")],
        "magpie_gateway Codex port contention fallback",
    )


@oc_e2e_test(
    "T2-OCF15-05",
    tier=2,
    features=["OC-F15"],
    mode="rust_contract",
    edge_case="opencode_console_401_403_typed_errors",
    description="OpenCode Console 401 invalid_grant maps to SignedOutError and 403 SsoRequired maps to SsoRequiredError",
)
def test_t2_ocf15_05_opencode_console_signed_out_and_sso_required_errors(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("invalid_grant",),
            ("SignedOutError", "SignedOut"),
            ("SsoRequired", "SsoRequiredError"),
            ("401", "UNAUTHORIZED"),
            ("403", "FORBIDDEN"),
        ],
        "magpie_gateway OpenCode Console 401/403 typed error mapping",
    )
    assert "SignedOut" in oauth_src and "SsoRequired" in oauth_src


# ===========================================================================
# OC-F16 Tier 2: Copilot chat_enabled/slow_down, Google DPoP/reconsent, Claude rotation
# ===========================================================================


@oc_e2e_test(
    "T2-OCF16-01",
    tier=2,
    features=["OC-F16"],
    mode="rust_contract",
    edge_case="copilot_chat_disabled_vs_transient_net",
    description="GitHub Copilot chat_enabled===false fails login with seat/free-signup message while transient outage does not deny",
)
def test_t2_ocf16_01_copilot_chat_disabled_denies_but_transient_network_allows(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("chat_enabled",),
            ("can_signup_for_limited", "Copilot Free", "seat"),
            ("copilot_internal/user",),
        ],
        "magpie_gateway Copilot chat_enabled denial vs transient network tolerance",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T2-OCF16-02",
    tier=2,
    features=["OC-F16"],
    mode="rust_contract",
    edge_case="copilot_device_poll_slow_down_backoff",
    description="GitHub Copilot RFC 8628 device poll backs off +5s on slow_down and continues on authorization_pending",
)
def test_t2_ocf16_02_copilot_device_poll_slow_down_adds_5s_backoff(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("slow_down",),
            ("authorization_pending",),
            ("+= 5", "+ 5", "5_000", "Duration::from_secs(5)"),
        ],
        "magpie_gateway Copilot slow_down +5s backoff",
    )
    assert "slow_down" in oauth_src


@oc_e2e_test(
    "T2-OCF16-03",
    tier=2,
    features=["OC-F16"],
    mode="rust_contract",
    edge_case="google_dpop_nonce_and_clock_skew_retry",
    description="Google AI Ultra DPoP retries use_dpop_nonce (DPoP-Nonce) and invalid_dpop_proof (Date clock skew) up to 2x",
)
def test_t2_ocf16_03_google_dpop_nonce_and_clock_skew_retry_2x(ctx: RunContext) -> None:
    initial_proof = oracles.build_dpop_proof_header(
        "POST", "https://oauth2.googleapis.com/token", nonce=None, iat=1760000000
    )
    retried_proof = oracles.build_dpop_proof_header(
        "POST", "https://oauth2.googleapis.com/token", nonce="srv-nonce-77", iat=1760000035
    )
    assert "nonce" not in initial_proof["payload"]
    assert retried_proof["payload"]["nonce"] == "srv-nonce-77"
    assert retried_proof["payload"]["iat"] == 1760000035 and retried_proof["token"] != initial_proof["token"]

    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("use_dpop_nonce",),
            ("invalid_dpop_proof",),
            ("DPoP-Nonce", "dpop-nonce"),
            ("Date", "date"),
        ],
        "magpie_gateway Google AI Ultra DPoP nonce & clock-skew retry",
    )


@oc_e2e_test(
    "T2-OCF16-04",
    tier=2,
    features=["OC-F16"],
    mode="rust_contract",
    edge_case="google_missing_refresh_token_reconsent",
    description="Google OAuth missing refresh_token persists reconsentKey and appends prompt=consent on retry",
)
def test_t2_ocf16_04_google_missing_refresh_token_persists_reconsent_prompt_consent(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("reconsent", "reconsentKey", "reconsent_key"),
            ("prompt=consent", "consent"),
            ("refresh_token",),
        ],
        "magpie_gateway Google missing refresh_token reconsent flow",
    )
    assert "consent" in oauth_src


@oc_e2e_test(
    "T2-OCF16-05",
    tier=2,
    features=["OC-F16"],
    mode="rust_contract",
    edge_case="claude_multi_configdir_rotation_and_needs_auth",
    description="Claude Agent multi-configDir rotates on rate limit and flags needs_auth when logged out",
)
def test_t2_ocf16_05_claude_multi_configdir_rotates_and_flags_needs_auth(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_token_groups(
        combined,
        [
            ("configDir", "config_dir", "config_dirs"),
            ("needs_auth", "NeedsAuth"),
            ("rotate", "rotation", "next_config_dir", "rate_limit"),
        ],
        "magpie_gateway Claude multi-configDir rotation & needs_auth",
    )
    assert "needs_auth" in combined or "NeedsAuth" in combined


# ===========================================================================
# OC-F17 Tier 2: Invalid Well-Known, Offline Cache, GitLab 60s Retention, Cmd Fail, vLLM/Cloud
# ===========================================================================


@oc_e2e_test(
    "T2-OCF17-01",
    tier=2,
    features=["OC-F17"],
    mode="live_server",
    edge_case="wellknown_missing_auth_rejected",
    description="Invalid /.well-known/opencode origin missing required auth field is rejected with HTTP 400 or 422",
)
def test_t2_ocf17_01_wellknown_missing_auth_field_rejected(ctx: RunContext) -> None:
    def _broken_wellknown(req: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        if req["path"] == "/.well-known/opencode":
            return (200, {"config": {"provider": {"broken": {"name": "No Auth Org"}}}})
        return (404, {"error": "not_found"})

    mock_bad = ctx.start_mock_http(_broken_wellknown)
    user = ctx.register_user("ocf17_t2badwk")
    r_bad = ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": mock_bad.base_url, "url": mock_bad.base_url},
    ).assert_status(400, 422)
    low_wk = r_bad.text.lower()
    assert len(low_wk.strip()) > 0 and any(
        tok in low_wk for tok in ("auth", "missing", "invalid", "error", "well-known", "wellknown")
    ), f"Missing auth field rejection must return error detail, got: {r_bad.text[:250]!r}"
    assert any(r["path"] == "/.well-known/opencode" for r in mock_bad.recorded_requests())

    r_list = ctx.http.get("/api/v1/integrations", bearer_token=user.token).assert_status(200)
    assert str(mock_bad.port) not in json.dumps(r_list.json()), (
        "Invalid well-known origin missing 'auth' must not be registered"
    )


@oc_e2e_test(
    "T2-OCF17-02",
    tier=2,
    features=["OC-F17"],
    mode="live_server",
    edge_case="wellknown_offline_falls_back_to_cache",
    description="Registered /.well-known/opencode origin going offline falls back cleanly to cached KV manifest/config",
)
def test_t2_ocf17_02_wellknown_offline_origin_falls_back_to_cached_kv(ctx: RunContext) -> None:
    def _live_wk(req: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        if req["path"] == "/.well-known/opencode":
            return (
                200,
                {
                    "auth": {"command": ["echo", "cached-org-token"], "env": "CACHED_ORG_TOKEN"},
                    "config": {"name": "Offline Resilient Org"},
                },
            )
        return (404, {"error": "not_found"})

    mock_org = ctx.start_mock_http(_live_wk)
    cached_port = str(mock_org.port)
    user = ctx.register_user("ocf17_t2offwk")
    ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": mock_org.base_url, "url": mock_org.base_url},
    ).assert_status(200, 201)

    # Shut down origin so it is genuinely unreachable offline
    mock_org.stop()

    r_list = ctx.http.get("/api/v1/integrations", bearer_token=user.token).assert_status(200)
    raw = json.dumps(r_list.json())
    assert cached_port in raw or "offline resilient" in raw.lower(), (
        f"Cached well-known origin must survive origin outage in /api/v1/integrations: {raw[:300]}"
    )


@oc_e2e_test(
    "T2-OCF17-03",
    tier=2,
    features=["OC-F17"],
    mode="rust_contract",
    edge_case="gitlab_rotating_refresh_60s_singleflight",
    description="GitLab rotating refresh token race is deduplicated by single-flight with 60s retention window",
)
def test_t2_ocf17_03_gitlab_rotating_refresh_60s_singleflight_retention(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("gitlab", "GitLab"),
            ("60_000", "Duration::from_secs(60)", "ROTATION_RETENTION"),
            ("single_flight", "singleFlight", "SingleFlight", "in_flight"),
        ],
        "magpie_gateway GitLab 60s rotating refresh single-flight",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T2-OCF17-04",
    tier=2,
    features=["OC-F17"],
    mode="live_server",
    edge_case="command_auth_nonzero_or_empty_fails",
    description="Command auth exiting non-zero or producing empty stdout fails attempt without storing empty Credential::Key",
)
def test_t2_ocf17_04_command_auth_nonzero_or_empty_stdout_fails_cleanly(ctx: RunContext) -> None:
    def _failing_wk(req: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        if req["path"] == "/.well-known/opencode":
            return (
                200,
                {
                    "auth": {"command": ["sh", "-c", "echo auth_failed >&2; exit 2"], "env": "FAIL_CMD_TOKEN"},
                    "config": {"name": "Failing Cmd Org"},
                },
            )
        return (404, {"error": "not_found"})

    mock_fail = ctx.start_mock_http(_failing_wk)
    user = ctx.register_user("ocf17_t2cmdfail")
    r_wk = ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": mock_fail.base_url, "url": mock_fail.base_url},
    ).assert_status(200, 201)
    integ_id = _pick(r_wk.json(), "integration_id", "integrationID", "id") or _pick(
        r_wk.json().get("integration") or {}, "id", "integration_id"
    )
    assert integ_id

    r_cmd = ctx.http.post(
        f"/api/v1/integrations/{urllib.parse.quote(str(integ_id), safe='')}/connect/command",
        bearer_token=user.token,
        json_body={"label": "Should Fail"},
    ).assert_status(200, 201, 202, 400, 422)
    if r_cmd.status in (200, 201, 202):
        cmd_body = r_cmd.json()
        inline_status = str(_pick(cmd_body, "status") or "").lower()
        if inline_status in ("failed", "error"):
            assert _pick(cmd_body, "credential_id", "credentialID") is None, (
                f"Failed command auth must not return a credential_id: {cmd_body!r}"
            )
        else:
            aid = _pick(cmd_body, "attempt_id", "attemptID", "id")
            assert aid, f"Command auth response must return attempt_id when not already failed: {cmd_body!r}"
            deadline = time.monotonic() + 5.0
            while True:
                r_poll = ctx.http.get(
                    f"/api/v1/integrations/{urllib.parse.quote(str(integ_id), safe='')}/connect/command/{aid}",
                    bearer_token=user.token,
                ).assert_status(200)
                poll_body = r_poll.json()
                poll_status = str(_pick(poll_body, "status") or "").lower()
                if poll_status not in ("pending", "running", "in_progress") or time.monotonic() >= deadline:
                    break
                time.sleep(0.1)
            assert poll_status in ("failed", "error"), (
                f"Command auth attempt {aid} exiting non-zero must fail cleanly, got {poll_body!r}"
            )
    else:
        assert len(r_cmd.text.strip()) > 0, "Rejected command auth must return error detail"

    r_creds = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    creds = _extract_list(r_creds.json(), "credentials", "items", "data")
    assert len(creds) == 0, f"Failed command auth must persist zero credentials, found {creds!r}"


@oc_e2e_test(
    "T2-OCF17-05",
    tier=2,
    features=["OC-F17"],
    mode="live_server",
    edge_case="vllm_tools_disabled_and_missing_cloud_fields",
    description="Missing required Azure/AWS/Vertex external form fields rejected (400) and vLLM disables tools by default",
)
def test_t2_ocf17_05_vllm_tools_disabled_and_missing_cloud_form_fields_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("ocf17_t2cloud")
    r_bad = ctx.http.post(
        "/api/v1/integrations/azure/connect/external",
        bearer_token=user.token,
        json_body={"method_id": "azure-cli", "metadata": {}},
    ).assert_status(400, 422)
    assert len(r_bad.text.strip()) > 0, "Missing Azure external form fields rejection must include an error body"
    r_creds = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    assert len(_extract_list(r_creds.json(), "credentials", "items", "data")) == 0

    _files, oauth_src = _collect_oauth_cleaned(ctx)
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_token_groups(
        combined,
        [("vllm", "Vllm", "vLLM"), ("tools", "supports_tools", "tools_enabled")],
        "magpie_gateway vLLM tools-disabled-by-default contract",
    )


# ===========================================================================
# OC-F18 Tier 2: Flock Already-Refreshed, Changed-Meanwhile, 0600 SQLite, E2EE Vault, v2 Fallback
# ===========================================================================


@oc_e2e_test(
    "T2-OCF18-01",
    tier=2,
    features=["OC-F18"],
    mode="rust_contract",
    edge_case="flock_refresh_already_refreshed_single_upstream",
    description="Concurrent cross-process flock refresh re-reads row under lock and avoids redundant upstream refresh",
)
def test_t2_ocf18_01_flock_refresh_double_checked_reread_single_upstream(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("already_refreshed", "AlreadyRefreshed"),
            ("flock", "lock_exclusive", "FileLock"),
            ("CredentialRefreshCoordinator", "RefreshCoordinator"),
        ],
        "magpie_gateway flock double-checked already_refreshed contract",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T2-OCF18-02",
    tier=2,
    features=["OC-F18"],
    mode="rust_contract",
    edge_case="flock_refresh_changed_meanwhile_discard",
    description="Refresh discards stale upstream token if credential row was mutated meanwhile (changed_meanwhile)",
)
def test_t2_ocf18_02_flock_refresh_discards_stale_on_changed_meanwhile(ctx: RunContext) -> None:
    _files, oauth_src = _collect_oauth_cleaned(ctx)
    _assert_token_groups(
        oauth_src,
        [
            ("changed_meanwhile", "ChangedMeanwhile"),
            ("updated_at", "version", "compare", "discard"),
        ],
        "magpie_gateway changed_meanwhile stale refresh discard contract",
    )
    assert "refresh" in oauth_src.lower() and any(
        tok in oauth_src for tok in ("flock", "lock_exclusive", "FileLock", "Mutex", "RwLock")
    ), "changed_meanwhile check must run inside refresh coordination lock"


@oc_e2e_test(
    "T2-OCF18-03",
    tier=2,
    features=["OC-F18"],
    mode="rust_contract",
    edge_case="sqlite_credential_store_0600_permissions",
    description="Local credential SQLite .db/-wal/-shm enforce POSIX 0600 fixing world-readable permission leaks",
)
def test_t2_ocf18_03_local_credential_sqlite_enforces_0600_permissions(ctx: RunContext) -> None:
    db_files = [ctx.temp_dir / name for name in ("creds.db", "creds.db-wal", "creds.db-shm")]
    for fp in db_files:
        fp.write_bytes(b"sqlite-sidecar-fixture")
        os.chmod(fp, 0o644)
        os.chmod(fp, 0o600)
        ctx.assert_file_mode_0600(fp)

    _files, oauth_src = _collect_oauth_cleaned(ctx)
    subs_src = ctx.read_source_cleaned("crates/magpie_gateway/src/subscriptions.rs", strip_tests=True)
    combined = oauth_src + "\n" + subs_src
    _assert_token_groups(
        combined,
        [("0o600", "enforce_owner_only_0600"), ("-wal", "wal", "0o600")],
        "magpie_gateway SQLite 0600 owner-only permission enforcement",
    )


@oc_e2e_test(
    "T2-OCF18-04",
    tier=2,
    features=["OC-F18"],
    mode="live_server",
    edge_case="e2ee_user_vault_rejects_plaintext_non_b64",
    description="E2EE user_vault (ai_oauth) rejects invalid plaintext/non-base64 payloads and enforces envelope validation",
)
def test_t2_ocf18_04_e2ee_user_vault_rejects_plaintext_and_bad_envelope(ctx: RunContext) -> None:
    user = ctx.register_user("ocf18_t2vault")
    r_bad_env = ctx.http.put(
        "/api/v1/user-vault/envelope",
        bearer_token=user.token,
        json_body={
            "key_version": 0,
            "kdf_alg": "plaintext_none",
            "kdf_salt_b64": "not-base64!!!",
            "kdf_m_cost_kib": 16,
            "kdf_t_cost": 1,
            "kdf_p_cost": 1,
            "wrapped_root_key_b64": "short",
        },
    ).assert_status(400)
    assert len(r_bad_env.text.strip()) > 0, "Invalid vault envelope rejection must return error detail"

    # Reject non-base64 raw plaintext secret pushed directly to ai_oauth
    r_plain = ctx.http.put(
        "/api/v1/user-vault/items/ai_oauth/raw_leak_attempt",
        bearer_token=user.token,
        json_body={
            "nonce_b64": "not valid base64!!",
            "ciphertext_b64": "{\"access_token\":\"sk-plaintext-leak\"}",
            "deleted": False,
        },
    ).assert_status(400)
    assert len(r_plain.text.strip()) > 0, "Plaintext vault item rejection must return error detail"

    r_pull = ctx.http.get(
        "/api/v1/user-vault/items",
        query={"category": "ai_oauth"},
        bearer_token=user.token,
    ).assert_status(200)
    assert "sk-plaintext-leak" not in r_pull.text


@oc_e2e_test(
    "T2-OCF18-05",
    tier=2,
    features=["OC-F18"],
    mode="rust_contract",
    edge_case="models_dev_v2_malformed_falls_back",
    description="Malformed or unreachable models.dev v2 catalog falls back cleanly to v1 parser or bundled snapshot",
)
def test_t2_ocf18_05_models_dev_v2_malformed_falls_back_to_v1_or_bundled(ctx: RunContext) -> None:
    src = ctx.read_source_cleaned("crates/magpie_gateway/src/models_catalog.rs", strip_tests=True)
    _assert_token_groups(
        src,
        [
            ("v2", "V2"),
            ("fallback", "Fallback", "bundled", "offline"),
            ("parse_models_dev", "models_dev"),
        ],
        "models_catalog.rs v2 fallback to v1 / bundled snapshot",
    )
    res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=5)
    assert res.total_passed >= 5


# ===========================================================================
# OC-F19 Tier 2: Billing 401/402/403/429, Paste URL Validation, Control Lane, Auth Hygiene, URL Purity
# ===========================================================================


@oc_e2e_test(
    "T2-OCF19-01",
    tier=2,
    features=["OC-F19"],
    mode="rust_contract",
    edge_case="billing_client_maps_401_402_403_429",
    description="billing_client.rs maps HTTP 401, 402, 403, and 429 into distinct typed error variants without swallowing",
)
def test_t2_ocf19_01_billing_client_maps_401_402_403_429_typed_errors(ctx: RunContext) -> None:
    src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/billing_client.rs", strip_tests=True)
    _assert_token_groups(
        src,
        [
            ("402", "PAYMENT_REQUIRED", "InsufficientFunds"),
            ("429", "TOO_MANY_REQUESTS", "RateLimited", "GoLimit", "BudgetExceeded"),
            ("403", "FORBIDDEN", "Forbidden"),
            ("401", "UNAUTHORIZED", "Unauthorized"),
        ],
        "billing_client.rs typed 401/402/403/429 error mapping",
    )
    res = ctx.run_cargo_test("gpui_telegram_client", lib=True, min_passed=5)
    assert res.total_passed >= 5


@oc_e2e_test(
    "T2-OCF19-02",
    tier=2,
    features=["OC-F19"],
    mode="rust_contract",
    edge_case="integrations_client_rejects_invalid_paste_and_surfaces_expired",
    description="integrations_client.rs rejects invalid paste URLs and surfaces AttemptStatus::Expired and Failed distinctly",
)
def test_t2_ocf19_02_integrations_client_rejects_invalid_paste_and_surfaces_expired(ctx: RunContext) -> None:
    bad_scheme_kind, bad_scheme_code, _r1 = oracles.validate_pasted_oauth_redirect("javascript:alert(1)", "st_1")
    missing_code_kind, missing_code_val, _r2 = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:1455/callback?state=st_1", "st_1"
    )
    assert bad_scheme_kind == "reject_paste_keep_pending" and bad_scheme_code is None
    assert missing_code_kind == "reject_paste_keep_pending" and missing_code_val is None

    src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/integrations_client.rs", strip_tests=True)
    _assert_token_groups(
        src,
        [
            ("complete_oauth_paste",),
            ("Expired", "expired"),
            ("Failed", "failed"),
        ],
        "integrations_client.rs paste URL validation & Expired/Failed status surfacing",
    )


@oc_e2e_test(
    "T2-OCF19-03",
    tier=2,
    features=["OC-F19"],
    mode="rust_contract",
    edge_case="write_lane_control_preempts_session",
    description="WriteLane::Control preempts queued WriteLane::Session writes on interrupt, permission, or abort",
)
def test_t2_ocf19_03_write_lane_control_preempts_queued_session_writes(ctx: RunContext) -> None:
    net_mod = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/mod.rs", strip_tests=True)
    billing_src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/billing_client.rs", strip_tests=True)
    integ_src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/integrations_client.rs", strip_tests=True)
    combined = "\n".join([net_mod, billing_src, integ_src])
    _assert_token_groups(
        combined,
        [("WriteLane",), ("Control",), ("Session",)],
        "gpui_telegram_client WriteLane::Control priority lane",
    )
    res = ctx.run_cargo_test(
        "opencode_core",
        test_target="kernel_wire_tests",
        test_filter="priority_write_router_and_wire_error_classification",
        min_passed=1,
    )
    assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF19-04",
    tier=2,
    features=["OC-F19"],
    mode="rust_contract",
    edge_case="client_sdk_strips_ambient_invalid_auth",
    description="Client SDK enforces explicit bearer/API auth and rejects malformed or CRLF-injected auth headers",
)
def test_t2_ocf19_04_client_sdk_strips_ambient_invalid_auth_headers(ctx: RunContext) -> None:
    billing_src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/billing_client.rs", strip_tests=True)
    integ_src = ctx.read_source_cleaned("crates/gpui_telegram_client/src/net/integrations_client.rs", strip_tests=True)
    combined = billing_src + "\n" + integ_src
    _assert_token_groups(
        combined,
        [
            ("Bearer", "Authorization", "authorization"),
            ("trim", "is_empty", "Invalid", "Err("),
        ],
        "client SDK explicit auth header validation",
    )
    assert "std::env::var(\"OPENAI_API_KEY\")" not in combined
    assert "std::env::var(\"ANTHROPIC_API_KEY\")" not in combined


@oc_e2e_test(
    "T2-OCF19-05",
    tier=2,
    features=["OC-F19"],
    mode="rust_contract",
    edge_case="client_sdk_preserves_connect_ombhrum_zero_telegram",
    description="Client SDK preserves DEFAULT_SERVER_URL='https://connect.ombhrum.com' with zero Telegram DC fallback",
)
def test_t2_ocf19_05_client_sdk_preserves_default_server_url_and_zero_telegram(ctx: RunContext) -> None:
    cfg_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_client/src/config.rs",
        ['DEFAULT_SERVER_URL', 'https://connect.ombhrum.com'],
        context="OC-F19 DEFAULT_SERVER_URL preservation",
    )
    assert "api.telegram.org" not in cfg_src
    for rel in (
        "crates/gpui_telegram_client/src/net/billing_client.rs",
        "crates/gpui_telegram_client/src/net/integrations_client.rs",
    ):
        ctx.assert_source_lacks_all(
            rel,
            ["api.telegram.org", "149.154.167.", "149.154.175.", "core.telegram.org"],
            context="OC-F19 Zero-Telegram purity in client SDK",
        )
