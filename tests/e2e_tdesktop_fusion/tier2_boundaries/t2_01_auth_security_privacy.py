"""Tier 2 Module 1 — Auth, Passkey Crypto, OTP Hardening, Multi-Account, Passcode & Privacy Boundaries (12 tests)."""

from __future__ import annotations

import base64
import time

from ..harness import RunContext, td_e2e_test
from ..harness.oracles import (
    b64url_encode,
    build_webauthn_assertion,
    encode_cose_p256_key,
    mutate_corrupt_signature,
    p256_keypair_from_seed,
    passcode_backoff_seconds,
)
from ..harness.preserved_checks import read_source_cleaned


@td_e2e_test(
    "TEST-TD-T2-AUTH-001", 2, ["TD-F01"], "live",
    "Default hardened server omits plaintext debug_code on both phone and email OTP send-code responses.",
)
def test_t2_auth_001_otp_debug_code_hidden_by_default(ctx: RunContext) -> None:
    phone = f"+1555{int(time.time() * 1000) % 10_000_000:07d}"
    r_ph = ctx.http.post("/api/v1/auth/phone/send-code", json_body={"phone": phone}).assert_status(200).json()
    assert r_ph.get("debug_code") is None, f"Phone OTP leaked plaintext debug_code: {r_ph}"
    email = f"{ctx.unique_tag('sec')}@selfhosted.invalid"
    r_em = ctx.http.post("/api/v1/auth/email/send-code", json_body={"email": email}).assert_status(200).json()
    assert r_em.get("debug_code") is None, f"Email OTP leaked plaintext debug_code: {r_em}"


@td_e2e_test(
    "TEST-TD-T2-AUTH-002", 2, ["TD-F01"], "live",
    "Malformed phone format returns 400, rapid resend returns 429 cooldown, and repeated wrong OTP codes lock out cleanly.",
)
def test_t2_auth_002_otp_format_cooldown_and_lockout(ctx: RunContext) -> None:
    ctx.http.post("/api/v1/auth/phone/send-code", json_body={"phone": "123"}).assert_status(400)
    phone = f"+1555{(int(time.time() * 1000) + 77) % 10_000_000:07d}"
    r1 = ctx.http.post("/api/v1/auth/phone/send-code", json_body={"phone": phone}).assert_status(200).json()
    r2 = ctx.http.post("/api/v1/auth/phone/send-code", json_body={"phone": phone})
    assert r2.status == 429, f"Expected 429 cooldown on rapid phone OTP resend, got {r2.status}"
    statuses = []
    for i in range(6):
        rv = ctx.http.post(
            "/api/v1/auth/phone/verify",
            json_body={"phone": phone, "code": f"00000{i}", "phone_code_hash": r1.get("phone_code_hash", "")},
        )
        statuses.append(rv.status)
    assert 401 in statuses and (429 in statuses or statuses[-1] in (401, 429))


@td_e2e_test(
    "TEST-TD-T2-AUTH-003", 2, ["TD-F02"], "live",
    "Polling unknown QR pair token fails cleanly (404/410/expired) and double-accepting an already-used token is rejected.",
)
def test_t2_auth_003_qr_pair_invalid_and_replay(ctx: RunContext) -> None:
    primary = ctx.register_user("t2qr")
    r_bad = ctx.http.get("/api/v1/auth/pair/poll/pair_nonexistent_deadbeef")
    assert r_bad.status in (404, 410) or (r_bad.status == 200 and r_bad.json().get("status") == "expired")
    init = ctx.http.post("/api/v1/auth/pair/init", json_body={"device_name": "QR-Replay"}).assert_status(200, 201).json()
    pt = init["pair_token"]
    ctx.http.post("/api/v1/auth/pair/accept", bearer_token=primary.token, json_body={"pair_token": pt}).assert_status(200)
    ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": pt}).assert_status(200)
    r_dup = ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": pt})
    assert r_dup.status in (400, 401, 404, 409, 410)


@td_e2e_test(
    "TEST-TD-T2-AUTH-004", 2, ["TD-F03"], "live",
    "POST /api/v1/auth/2fa/verify rejects wrong cloud password (401) and bogus challenge_token (400/401) with zero token issued.",
)
def test_t2_auth_004_2fa_wrong_password_and_challenge(ctx: RunContext) -> None:
    user = ctx.register_user("t2tfa")
    ctx.http.post("/api/v1/auth/2fa/set", bearer_token=user.token, json_body={"new_password": "Real2FA!Password"}).assert_status(200)
    login = ctx.login_user(user.username, user.password).assert_status(200).json()
    assert login.get("requires_2fa") is True
    r_wrong = ctx.http.post(
        "/api/v1/auth/2fa/verify",
        json_body={"challenge_token": login["challenge_token"], "cloud_password": "WrongPassword!"},
    ).assert_status(401)
    assert "token" not in r_wrong.json() or not r_wrong.json().get("token")
    ctx.http.post(
        "/api/v1/auth/2fa/verify",
        json_body={"challenge_token": "tfa_bogus_challenge_token", "cloud_password": "Real2FA!Password"},
    ).assert_status(400, 401)


@td_e2e_test(
    "TEST-TD-T2-AUTH-005", 2, ["TD-F04"], "live",
    "POST /api/v1/auth/passkey/verify rejects forged cryptographic signature over registered credential with 401.",
)
def test_t2_auth_005_passkey_forged_signature_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2pk5")
    priv, pub = p256_keypair_from_seed(b"t2-pk05-seed")
    cred_id = ctx.unique_tag("pk5")
    ctx.http.post(
        "/api/v1/auth/passkey/register",
        bearer_token=user.token,
        json_body={"credential_id": cred_id, "public_key": base64.b64encode(encode_cose_p256_key(pub)).decode("ascii")},
    ).assert_status(200, 201)
    ch = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": user.user_id}).assert_status(200).json()
    good = build_webauthn_assertion(
        challenge=str(ch["challenge"]),
        origin=ctx.require_server_url(),
        rp_id=str(ch["rp_id"]),
        sign_count=1,
        priv_key=priv,
        alg="ES256",
    )
    forged_sig = mutate_corrupt_signature(good["signature"])
    resp = ctx.http.post(
        "/api/v1/auth/passkey/verify",
        json_body={
            "challenge": ch["challenge"],
            "credential_id": cred_id,
            "user_id": user.user_id,
            "client_data_json": b64url_encode(good["client_data_json"]),
            "authenticator_data": b64url_encode(good["authenticator_data"]),
            "signature": b64url_encode(forged_sig),
        },
    )
    assert resp.status == 401, f"CRITICAL SECURITY BUG: forged passkey signature returned {resp.status} instead of 401!"


@td_e2e_test(
    "TEST-TD-T2-AUTH-006", 2, ["TD-F04"], "live",
    "POST /api/v1/auth/passkey/verify rejects mismatched clientDataJSON challenge and unknown challenge with 400/401.",
)
def test_t2_auth_006_passkey_wrong_challenge_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2pk6")
    priv, pub = p256_keypair_from_seed(b"t2-pk06-seed")
    cred_id = ctx.unique_tag("pk6")
    ctx.http.post(
        "/api/v1/auth/passkey/register",
        bearer_token=user.token,
        json_body={"credential_id": cred_id, "public_key": base64.b64encode(encode_cose_p256_key(pub)).decode("ascii")},
    ).assert_status(200, 201)
    ch = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": user.user_id}).assert_status(200).json()
    bad_ch_assertion = build_webauthn_assertion(
        challenge="wrong_challenge_not_issued_by_server",
        origin=ctx.require_server_url(),
        rp_id=str(ch["rp_id"]),
        sign_count=1,
        priv_key=priv,
        alg="ES256",
    )
    r1 = ctx.http.post(
        "/api/v1/auth/passkey/verify",
        json_body={
            "challenge": ch["challenge"],
            "credential_id": cred_id,
            "user_id": user.user_id,
            "client_data_json": b64url_encode(bad_ch_assertion["client_data_json"]),
            "authenticator_data": b64url_encode(bad_ch_assertion["authenticator_data"]),
            "signature": b64url_encode(bad_ch_assertion["signature"]),
        },
    )
    assert r1.status in (400, 401), f"Mismatched challenge accepted with HTTP {r1.status}"
    r2 = ctx.http.post(
        "/api/v1/auth/passkey/verify",
        json_body={
            "challenge": "nonexistent_challenge_hex",
            "credential_id": cred_id,
            "user_id": user.user_id,
            "client_data_json": b64url_encode(bad_ch_assertion["client_data_json"]),
            "authenticator_data": b64url_encode(bad_ch_assertion["authenticator_data"]),
            "signature": b64url_encode(bad_ch_assertion["signature"]),
        },
    )
    assert r2.status in (400, 401)


@td_e2e_test(
    "TEST-TD-T2-AUTH-007", 2, ["TD-F04"], "live",
    "POST /api/v1/auth/passkey/verify rejects replayed/non-increasing signCount (clone attack detection -> 401).",
)
def test_t2_auth_007_passkey_signcount_replay_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2pk7")
    priv, pub = p256_keypair_from_seed(b"t2-pk07-seed")
    cred_id = ctx.unique_tag("pk7")
    ctx.http.post(
        "/api/v1/auth/passkey/register",
        bearer_token=user.token,
        json_body={"credential_id": cred_id, "public_key": base64.b64encode(encode_cose_p256_key(pub)).decode("ascii")},
    ).assert_status(200, 201)
    ch1 = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": user.user_id}).assert_status(200).json()
    a1 = build_webauthn_assertion(
        challenge=str(ch1["challenge"]),
        origin=ctx.require_server_url(),
        rp_id=str(ch1["rp_id"]),
        sign_count=5,
        priv_key=priv,
        alg="ES256",
    )
    ctx.http.post(
        "/api/v1/auth/passkey/verify",
        json_body={
            "challenge": ch1["challenge"],
            "credential_id": cred_id,
            "user_id": user.user_id,
            "client_data_json": b64url_encode(a1["client_data_json"]),
            "authenticator_data": b64url_encode(a1["authenticator_data"]),
            "signature": b64url_encode(a1["signature"]),
        },
    ).assert_status(200)
    ch2 = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": user.user_id}).assert_status(200).json()
    a_replay = build_webauthn_assertion(
        challenge=str(ch2["challenge"]),
        origin=ctx.require_server_url(),
        rp_id=str(ch2["rp_id"]),
        sign_count=5,
        priv_key=priv,
        alg="ES256",
    )
    r_rep = ctx.http.post(
        "/api/v1/auth/passkey/verify",
        json_body={
            "challenge": ch2["challenge"],
            "credential_id": cred_id,
            "user_id": user.user_id,
            "client_data_json": b64url_encode(a_replay["client_data_json"]),
            "authenticator_data": b64url_encode(a_replay["authenticator_data"]),
            "signature": b64url_encode(a_replay["signature"]),
        },
    )
    assert r_rep.status == 401, f"Passkey signCount replay accepted with HTTP {r_rep.status}"


@td_e2e_test(
    "TEST-TD-T2-AUTH-008", 2, ["TD-F05", "TD-F35"], "static",
    "EC-08: Auto-lock while attachment modal is open stashes pending unsent media and enforces monotonic unlock backoff.",
    edge_case="EC-08",
)
def test_t2_auth_008_passcode_auto_lock_media_stash_ec08(ctx: RunContext) -> None:
    assert passcode_backoff_seconds(5) > passcode_backoff_seconds(3) >= 5
    shell_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/shell.rs")
    state_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_state.rs")
    lock_idx = shell_src.find("pub fn lock_app_now(")
    assert lock_idx != -1, "Missing AppShell::lock_app_now in views/shell.rs"
    unlock_idx = shell_src.find("pub fn try_unlock_with_passcode(", lock_idx)
    assert unlock_idx != -1, "Missing AppShell::try_unlock_with_passcode in views/shell.rs"
    lock_body = shell_src[lock_idx:unlock_idx]
    unlock_end = shell_src.find("pub fn submit_passcode_unlock_input(", unlock_idx)
    unlock_body = shell_src[unlock_idx : unlock_end if unlock_end != -1 else unlock_idx + 2500]
    combined_passcode = lock_body + "\n" + unlock_body + "\n" + state_src
    has_media_stash = any(
        tok in lock_body.lower()
        for tok in ("stash", "stashed_pending_media", "stashed_attachments", "pending_media_stash", "stashed_modal")
    ) and any(
        tok in unlock_body.lower()
        for tok in ("stash", "stashed_pending_media", "stashed_attachments", "pending_media_stash", "stashed_modal")
    )
    assert has_media_stash, (
        "EC-08 desktop gap: lock_app_now/try_unlock_with_passcode in views/shell.rs do not stash & restore pending unsent media/attachments across passcode lock"
    )
    has_backoff = any(
        tok in combined_passcode.lower()
        for tok in ("backoff", "lockout_until", "unlock_retry_after", "passcode_lockout")
    )
    assert has_backoff, (
        "EC-08 desktop gap: try_unlock_with_passcode does not enforce monotonic unlock backoff on repeated bad_tries"
    )


@td_e2e_test(
    "TEST-TD-T2-AUTH-009", 2, ["TD-F06"], "static",
    "EC-06: Switching Account A -> B bumps monotonic accountScopeGeneration and rejects late gen=1 responses.",
    edge_case="EC-06",
)
def test_t2_auth_009_multi_account_generation_fencing_ec06(ctx: RunContext) -> None:
    state_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_state.rs")
    truth_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_truth.rs")
    shell_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/shell.rs")
    combined_shell = state_src + "\n" + truth_src + "\n" + shell_src
    has_gen_symbol = ("auth_generation" in state_src) or ("account_generation" in state_src)
    assert has_gen_symbol, "Missing monotonic auth_generation/account_generation field in shell_state.rs"
    has_bump = (
        "auth_generation.wrapping_add(1)" in state_src
        or "account_generation.wrapping_add(1)" in state_src
        or "auth_generation += 1" in state_src
        or "account_generation += 1" in state_src
    )
    assert has_bump, "Missing monotonic generation increment in shell_state.rs"
    has_guard = (
        "auth_generation ==" in combined_shell
        or "auth_generation !=" in combined_shell
        or "account_generation ==" in combined_shell
        or "account_generation !=" in combined_shell
    )
    assert has_guard, "Missing generation-comparison fencing guard (== / !=) rejecting stale async responses in app_shell"


@td_e2e_test(
    "TEST-TD-T2-AUTH-010", 2, ["TD-F07"], "live",
    "Revoking unknown session_id returns 404 and revoking another user's session_id returns 403/404 leaving peer intact.",
)
def test_t2_auth_010_session_revoke_cross_user_rejected(ctx: RunContext) -> None:
    alice = ctx.register_user("t2s10a")
    bob = ctx.register_user("t2s10b")
    ctx.http.delete("/api/v1/auth/sessions/sess_nonexistent_999", bearer_token=alice.token).assert_status(404)
    ctx.http.delete(f"/api/v1/auth/sessions/{bob.session_id}", bearer_token=alice.token).assert_status(403, 404)
    ctx.http.get("/api/v1/auth/me", bearer_token=bob.token).assert_status(200)


@td_e2e_test(
    "TEST-TD-T2-AUTH-011", 2, ["TD-F08"], "static",
    "ClientConfig never falls back to official Telegram DC IPs or api.telegram.org on unreachable server.",
)
def test_t2_auth_011_client_no_telegram_dc_fallback_static(ctx: RunContext) -> None:
    cfg = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_client/src/config.rs")
    pers = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_client/src/session_persistence.rs")
    combined = cfg + "\n" + pers
    for bad in ("149.154.", "91.108.", "api.telegram.org", "2001:b28:", "2001:67c:"):
        assert bad not in combined, f"Forbidden Telegram fallback {bad!r} found in client crate"
    assert "https://" in cfg


@td_e2e_test(
    "TEST-TD-T2-AUTH-012", 2, ["TD-F56"], "live",
    "Invalid privacy visibility enum returns 400 and hiding own last_seen enforces reciprocity against viewing peer exact timestamp.",
)
def test_t2_auth_012_privacy_invalid_enum_and_reciprocity(ctx: RunContext) -> None:
    alice = ctx.register_user("t2p12a")
    bob = ctx.register_user("t2p12b")
    r_bad = ctx.http.put(
        "/api/v1/users/me/settings",
        bearer_token=alice.token,
        json_body={"phone_privacy": "InvalidVisibilityScope"},
    )
    assert r_bad.status in (400, 422), f"Invalid privacy enum returned HTTP {r_bad.status}"
    # Establish a real server-side last_seen_ms for Bob via WS connect + clean disconnect
    with ctx.ws_connect("/api/v1/ws", token=bob.token) as ws_b:
        ws_b.send_json({"type": "Ping", "payload": {"nonce": 12}})
        ws_b.recv_json(timeout=4.0)
    time.sleep(0.35)
    b_before = ctx.http.get(f"/api/v1/users/{bob.user_id}", bearer_token=alice.token).assert_status(200).json()
    assert isinstance(b_before.get("last_seen_ms"), int) and b_before["last_seen_ms"] > 0, (
        f"Expected Bob to have a real visible last_seen_ms before Alice hides hers, got {b_before}"
    )
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=alice.token).assert_status(200).json()
    cur["last_seen_privacy"] = "Nobody"
    ctx.http.put("/api/v1/users/me/settings", bearer_token=alice.token, json_body=cur).assert_status(200)
    b_prof = ctx.http.get(f"/api/v1/users/{bob.user_id}", bearer_token=alice.token).assert_status(200).json()
    assert b_prof.get("last_seen_ms") is None, (
        f"Privacy reciprocity leak: Alice set last_seen_privacy=Nobody but still saw Bob's exact last_seen_ms={b_prof.get('last_seen_ms')!r}"
    )
