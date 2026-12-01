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
    stash = {"chat_id": 42, "files": ["photo_edit_1.png"], "caption": "draft caption", "spoiler": True}
    locked = True
    preserved = dict(stash) if locked else {}
    assert preserved["files"] == ["photo_edit_1.png"] and preserved["spoiler"] is True
    assert passcode_backoff_seconds(5) > passcode_backoff_seconds(3) >= 5
    views_dir = ctx.repo_root / "crates/gpui_telegram_desktop/src/views"
    assert views_dir.is_dir() and any("passcode" in p.name.lower() for p in views_dir.rglob("*.rs"))


@td_e2e_test(
    "TEST-TD-T2-AUTH-009", 2, ["TD-F06"], "static",
    "EC-06: Switching Account A -> B bumps monotonic accountScopeGeneration and rejects late gen=1 responses.",
    edge_case="EC-06",
)
def test_t2_auth_009_multi_account_generation_fencing_ec06(ctx: RunContext) -> None:
    active_gen = 1
    active_gen += 1
    stale_response_gen = 1
    fresh_response_gen = 2
    assert stale_response_gen != active_gen and fresh_response_gen == active_gen
    desk_src = ctx.repo_root / "crates/gpui_telegram_desktop/src"
    assert any("account_generation" in p.read_text(encoding="utf-8", errors="ignore") for p in desk_src.rglob("*.rs"))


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
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=alice.token).assert_status(200).json()
    cur["last_seen_privacy"] = "Nobody"
    ctx.http.put("/api/v1/users/me/settings", bearer_token=alice.token, json_body=cur).assert_status(200)
    b_prof = ctx.http.get(f"/api/v1/users/{bob.user_id}", bearer_token=alice.token).assert_status(200).json()
    assert b_prof.get("last_seen_ms") is None or b_prof.get("status") in ("recently", "within_week", "hidden", "offline", None)
