"""Tier 1 Cluster 01 — Auth, Sessions, Passkeys, QR Pairing & Discovery (`TD-F01`..`TD-F08`, 24 tests)."""

from __future__ import annotations

import base64
import hashlib
import re
import time
import urllib.parse

from ..harness import RunContext, td_e2e_test
from ..harness.oracles import (
    b64url_encode,
    build_webauthn_assertion,
    derive_passcode_hash,
    encode_cose_p256_key,
    p256_keypair_from_seed,
    passcode_backoff_seconds,
)
from ..harness.preserved_checks import read_source_cleaned

CLUSTER = "C01_auth_sessions"


@td_e2e_test(
    "TEST-TD-T1-AUTH-001", 1, ["TD-F01"], "live",
    "Register, login, and fetch Split-Key V2 KDF params verifying user_id, token, and /auth/me parity.",
    cluster=CLUSTER,
)
def test_t1_auth_001_register_login_kdf(ctx: RunContext) -> None:
    user = ctx.register_user("auth001")
    assert user.user_id >= 1 and len(user.token) >= 16
    kdf = ctx.http.get("/api/v1/auth/kdf-params", query={"username": user.username}).assert_status(200).json()
    assert kdf.get("auth_version") in (1, 2) and isinstance(kdf.get("auth_salt_b64"), str)
    login = ctx.login_user(user.username, user.password, device_name="Auth001-Dev2").assert_status(200).json()
    assert int(login["user_id"]) == user.user_id and isinstance(login.get("token"), str)
    me = ctx.http.get("/api/v1/auth/me", bearer_token=login["token"]).assert_status(200).json()
    assert int(me["user_id"]) == user.user_id and me.get("username") == user.username
    assert int(me.get("account_generation", 0)) >= 1


@td_e2e_test(
    "TEST-TD-T1-AUTH-002", 1, ["TD-F01"], "live",
    "Phone OTP send-code issues phone_code_hash and valid expiry/resend timestamps (and verifies when debug_code enabled).",
    cluster=CLUSTER,
)
def test_t1_auth_002_phone_otp_flow(ctx: RunContext) -> None:
    now_ms = int(time.time() * 1000)
    phone = f"+1555{int(time.time() * 1000) % 10_000_000:07d}"
    resp = ctx.http.post("/api/v1/auth/phone/send-code", json_body={"phone": phone}).assert_status(200).json()
    assert resp.get("ok") is True and bool(resp.get("phone_code_hash"))
    assert int(resp.get("expires_at_ms", 0)) > now_ms
    assert int(resp.get("resend_after_ms", 0)) >= now_ms
    if resp.get("debug_code"):
        ver = ctx.http.post(
            "/api/v1/auth/phone/verify",
            json_body={
                "phone": phone,
                "code": str(resp["debug_code"]),
                "phone_code_hash": resp["phone_code_hash"],
                "username": ctx.unique_tag("ph"),
                "first_name": "PhoneUser",
            },
        ).assert_status(200, 201).json()
        assert int(ver.get("user_id", 0)) > 0 and isinstance(ver.get("token"), str)


@td_e2e_test(
    "TEST-TD-T1-AUTH-003", 1, ["TD-F01"], "live",
    "Email OTP send-code returns valid cooldown and expiry timestamps for self-hosted email registration.",
    cluster=CLUSTER,
)
def test_t1_auth_003_email_otp_flow(ctx: RunContext) -> None:
    now_ms = int(time.time() * 1000)
    email = f"{ctx.unique_tag('em')}@selfhosted.invalid"
    resp = ctx.http.post("/api/v1/auth/email/send-code", json_body={"email": email}).assert_status(200).json()
    assert resp.get("ok") is True
    assert int(resp.get("expires_at_ms", 0)) > now_ms
    assert int(resp.get("cooldown_seconds", 0)) > 0
    if resp.get("debug_code"):
        reg = ctx.http.post(
            "/api/v1/auth/email/register",
            json_body={
                "email": email,
                "code": str(resp["debug_code"]),
                "username": ctx.unique_tag("emu"),
                "password": "StrongPassword!123",
                "first_name": "EmailUser",
            },
        ).assert_status(200, 201).json()
        assert int(reg.get("user_id", 0)) > 0 and isinstance(reg.get("token"), str)


@td_e2e_test(
    "TEST-TD-T1-AUTH-004", 1, ["TD-F02"], "live",
    "QR pairing init issues pair_token, qr_url, future expiry, and poll reports pending status.",
    cluster=CLUSTER,
)
def test_t1_auth_004_qr_pair_init_poll(ctx: RunContext) -> None:
    now_ms = int(time.time() * 1000)
    init = ctx.http.post("/api/v1/auth/pair/init", json_body={"device_name": "QR-Linux"}).assert_status(200, 201).json()
    pair_token = str(init.get("pair_token", ""))
    assert pair_token.startswith("pair_") and int(init.get("expires_at_ms", 0)) > now_ms
    assert "token=" in str(init.get("qr_url", ""))
    poll = ctx.http.get(f"/api/v1/auth/pair/poll/{pair_token}").assert_status(200).json()
    assert poll.get("status") == "pending"


@td_e2e_test(
    "TEST-TD-T1-AUTH-005", 1, ["TD-F02"], "live",
    "Authenticated primary device accepts QR pair_token and poll transitions to confirmed with valid token.",
    cluster=CLUSTER,
)
def test_t1_auth_005_qr_pair_accept(ctx: RunContext) -> None:
    primary = ctx.register_user("qrprim")
    init = ctx.http.post("/api/v1/auth/pair/init", json_body={"device_name": "QR-Secondary"}).assert_status(200, 201).json()
    pair_token = init["pair_token"]
    acc = ctx.http.post(
        "/api/v1/auth/pair/accept",
        bearer_token=primary.token,
        json_body={"pair_token": pair_token},
    ).assert_status(200).json()
    assert acc.get("ok") is True and acc.get("status") in ("confirmed", "approved")
    poll = ctx.http.get(f"/api/v1/auth/pair/poll/{pair_token}").assert_status(200).json()
    assert poll.get("status") in ("confirmed", "approved")
    tok = poll.get("token") or (poll.get("session") or {}).get("token")
    assert isinstance(tok, str) and len(tok) >= 16


@td_e2e_test(
    "TEST-TD-T1-AUTH-006", 1, ["TD-F02"], "live",
    "QR-paired secondary session authenticates /auth/me & /api/v1/ws with distinct session_id in /auth/sessions.",
    cluster=CLUSTER,
)
def test_t1_auth_006_qr_paired_session_ws(ctx: RunContext) -> None:
    primary = ctx.register_user("qrws")
    init = ctx.http.post("/api/v1/auth/pair/init", json_body={"device_name": "QR-WS-Dev"}).assert_status(200, 201).json()
    pair_token = init["pair_token"]
    ctx.http.post("/api/v1/auth/pair/accept", bearer_token=primary.token, json_body={"pair_token": pair_token}).assert_status(200)
    ver = ctx.http.post("/api/v1/auth/pair/verify", json_body={"pair_token": pair_token}).assert_status(200).json()
    sec_token = ver.get("token") or (ver.get("session") or {}).get("token")
    assert isinstance(sec_token, str) and len(sec_token) >= 16
    me = ctx.http.get("/api/v1/auth/me", bearer_token=sec_token).assert_status(200).json()
    assert int(me["user_id"]) == primary.user_id and me.get("session_id") != primary.session_id
    with ctx.ws_connect("/api/v1/ws", token=sec_token) as ws:
        ws.send_json({"type": "Ping", "payload": {"nonce": 77}})
        pong = ws.recv_json(timeout=4.0)
        assert pong.get("type") == "Pong" and (pong.get("payload") or {}).get("nonce") == 77
    sessions = ctx.http.get("/api/v1/auth/sessions", bearer_token=primary.token).assert_status(200).json()
    sids = {s["session_id"] for s in sessions.get("sessions", [])}
    assert primary.session_id in sids and me["session_id"] in sids


@td_e2e_test(
    "TEST-TD-T1-AUTH-007", 1, ["TD-F03"], "live",
    "Cloud 2FA set persists Argon2id password, hint, and recovery email visible via /auth/2fa/status.",
    cluster=CLUSTER,
)
def test_t1_auth_007_2fa_set_status(ctx: RunContext) -> None:
    user = ctx.register_user("tfa007")
    st0 = ctx.http.get("/api/v1/auth/2fa/status", bearer_token=user.token).assert_status(200).json()
    assert st0.get("has_password") is False
    set_res = ctx.http.post(
        "/api/v1/auth/2fa/set",
        bearer_token=user.token,
        json_body={"new_password": "Cloud2FA!Secret9", "hint": "favorite pet", "recovery_email": "rec@selfhosted.invalid"},
    ).assert_status(200).json()
    assert set_res.get("has_password") is True and set_res.get("hint") == "favorite pet"
    st1 = ctx.http.get("/api/v1/auth/2fa/status", bearer_token=user.token).assert_status(200).json()
    assert st1.get("has_password") is True and st1.get("hint") == "favorite pet"


@td_e2e_test(
    "TEST-TD-T1-AUTH-008", 1, ["TD-F03"], "live",
    "Login on 2FA-protected account returns requires_2fa + challenge_token exchangeable via /auth/2fa/verify.",
    cluster=CLUSTER,
)
def test_t1_auth_008_2fa_login_verify(ctx: RunContext) -> None:
    user = ctx.register_user("tfa008")
    ctx.http.post(
        "/api/v1/auth/2fa/set",
        bearer_token=user.token,
        json_body={"new_password": "Cloud2FA!Verify8", "hint": "hint8"},
    ).assert_status(200)
    login = ctx.login_user(user.username, user.password).assert_status(200).json()
    assert login.get("requires_2fa") is True and bool(login.get("challenge_token"))
    assert not login.get("token")
    ver = ctx.http.post(
        "/api/v1/auth/2fa/verify",
        json_body={"challenge_token": login["challenge_token"], "cloud_password": "Cloud2FA!Verify8"},
    ).assert_status(200).json()
    assert int(ver.get("user_id", 0)) == user.user_id and isinstance(ver.get("token"), str)
    me = ctx.http.get("/api/v1/auth/me", bearer_token=ver["token"]).assert_status(200).json()
    assert int(me["user_id"]) == user.user_id


@td_e2e_test(
    "TEST-TD-T1-AUTH-009", 1, ["TD-F03"], "live",
    "Disabling Cloud 2FA with current password clears has_password and restores direct login without challenge.",
    cluster=CLUSTER,
)
def test_t1_auth_009_2fa_disable(ctx: RunContext) -> None:
    user = ctx.register_user("tfa009")
    ctx.http.post(
        "/api/v1/auth/2fa/set",
        bearer_token=user.token,
        json_body={"new_password": "Cloud2FA!Disable9"},
    ).assert_status(200)
    dis = ctx.http.post(
        "/api/v1/auth/2fa/disable",
        bearer_token=user.token,
        json_body={"current_password": "Cloud2FA!Disable9"},
    ).assert_status(200).json()
    assert dis.get("has_password") is False
    login = ctx.login_user(user.username, user.password).assert_status(200).json()
    assert not login.get("requires_2fa") and isinstance(login.get("token"), str)


@td_e2e_test(
    "TEST-TD-T1-AUTH-010", 1, ["TD-F04"], "live",
    "Passkey challenge issues fresh cryptographic nonce + self-hosted rp_id and register stores COSE P-256 credential.",
    cluster=CLUSTER,
)
def test_t1_auth_010_passkey_challenge_register(ctx: RunContext) -> None:
    user = ctx.register_user("pk010")
    ch = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"username": user.username}).assert_status(200).json()
    assert isinstance(ch.get("challenge"), str) and len(ch["challenge"]) >= 16
    rp_id = str(ch.get("rp_id", "")).lower()
    assert rp_id and "telegram.org" not in rp_id
    _, pub = p256_keypair_from_seed(b"pk010-seed")
    cose_b64 = base64.b64encode(encode_cose_p256_key(pub)).decode("ascii")
    cred_id = ctx.unique_tag("cred")
    reg = ctx.http.post(
        "/api/v1/auth/passkey/register",
        bearer_token=user.token,
        json_body={"credential_id": cred_id, "public_key": cose_b64, "device_name": "YubiKey-E2E"},
    ).assert_status(200, 201).json()
    assert reg.get("credential_id") == cred_id


@td_e2e_test(
    "TEST-TD-T1-AUTH-011", 1, ["TD-F04"], "live",
    "GET /api/v1/auth/passkey/list returns registered passkey metadata with credential_id and total >= 1.",
    cluster=CLUSTER,
)
def test_t1_auth_011_passkey_list(ctx: RunContext) -> None:
    user = ctx.register_user("pk011")
    _, pub = p256_keypair_from_seed(b"pk011-seed")
    cred_id = ctx.unique_tag("cred11")
    ctx.http.post(
        "/api/v1/auth/passkey/register",
        bearer_token=user.token,
        json_body={
            "credential_id": cred_id,
            "public_key": base64.b64encode(encode_cose_p256_key(pub)).decode("ascii"),
            "device_name": "TouchID-E2E",
        },
    ).assert_status(200, 201)
    listed = ctx.http.get("/api/v1/auth/passkey/list", bearer_token=user.token).assert_status(200).json()
    pks = listed.get("passkeys", [])
    assert int(listed.get("total", len(pks))) >= 1
    found = [p for p in pks if p.get("credential_id") == cred_id]
    assert len(found) == 1 and int(found[0].get("sign_count", 0)) == 0


@td_e2e_test(
    "TEST-TD-T1-AUTH-012", 1, ["TD-F04"], "live",
    "POST /api/v1/auth/passkey/verify authenticates genuine ECDSA P-256 signed WebAuthn assertion and increments sign_count.",
    cluster=CLUSTER,
)
def test_t1_auth_012_passkey_verify_real_sig(ctx: RunContext) -> None:
    user = ctx.register_user("pk012")
    priv, pub = p256_keypair_from_seed(b"pk012-real-sig")
    cred_id = ctx.unique_tag("cred12")
    ctx.http.post(
        "/api/v1/auth/passkey/register",
        bearer_token=user.token,
        json_body={
            "credential_id": cred_id,
            "public_key": base64.b64encode(encode_cose_p256_key(pub)).decode("ascii"),
            "device_name": "P256-Key",
        },
    ).assert_status(200, 201)
    ch = ctx.http.post("/api/v1/auth/passkey/challenge", json_body={"user_id": user.user_id}).assert_status(200).json()
    rp_id = str(ch["rp_id"])
    origin = ctx.require_server_url()
    assertion = build_webauthn_assertion(
        challenge=str(ch["challenge"]),
        origin=origin,
        rp_id=rp_id,
        sign_count=1,
        priv_key=priv,
        alg="ES256",
    )
    ver = ctx.http.post(
        "/api/v1/auth/passkey/verify",
        json_body={
            "challenge": ch["challenge"],
            "credential_id": cred_id,
            "user_id": user.user_id,
            "client_data_json": b64url_encode(assertion["client_data_json"]),
            "authenticator_data": b64url_encode(assertion["authenticator_data"]),
            "signature": b64url_encode(assertion["signature"]),
        },
    ).assert_status(200).json()
    assert int(ver.get("user_id", 0)) == user.user_id and isinstance(ver.get("token"), str)
    listed = ctx.http.get("/api/v1/auth/passkey/list", bearer_token=user.token).assert_status(200).json()
    match = [p for p in listed.get("passkeys", []) if p.get("credential_id") == cred_id]
    assert len(match) == 1 and int(match[0].get("sign_count", 0)) >= 1


@td_e2e_test(
    "TEST-TD-T1-AUTH-013", 1, ["TD-F05"], "static",
    "Desktop passcode modules expose lock/unlock, auto-lock timeout, and pending-media stash contract (EC-08).",
    cluster=CLUSTER,
)
def test_t1_auth_013_passcode_desktop_contract(ctx: RunContext) -> None:
    shell_rs = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/shell.rs")
    passcode_settings_rs = read_source_cleaned(
        ctx.repo_root,
        "crates/gpui_telegram_desktop/src/views/settings/sections/settings_local_passcode.rs",
    )
    auto_lock_box_rs = read_source_cleaned(
        ctx.repo_root,
        "crates/gpui_telegram_desktop/src/views/boxes/auto_lock_box.rs",
    )
    lock_idx = shell_rs.find("pub fn lock_app_now(")
    assert lock_idx != -1, "Missing pub fn lock_app_now( in views/shell.rs"
    unlock_idx = shell_rs.find("pub fn try_unlock_with_passcode(", lock_idx)
    assert unlock_idx != -1, "Missing pub fn try_unlock_with_passcode( in views/shell.rs"
    assert "pub fn check_idle_auto_lock(" in shell_rs and "auto_lock_seconds" in shell_rs, (
        "Missing explicit idle auto_lock timeout wiring in views/shell.rs"
    )
    assert "auto_lock" in passcode_settings_rs and "AutoLockBox" in auto_lock_box_rs, (
        "Missing explicit desktop passcode auto_lock settings/dialog wiring"
    )
    lock_body = shell_rs[lock_idx:unlock_idx].lower()
    unlock_end = shell_rs.find("pub fn submit_passcode_unlock_input(", unlock_idx)
    unlock_body = shell_rs[unlock_idx : unlock_end if unlock_end != -1 else unlock_idx + 2500].lower()
    stash_tokens = ("stash", "stashed_pending_media", "stashed_attachments", "pending_media_stash", "stashed_modal")
    assert any(tok in lock_body for tok in stash_tokens) and any(tok in unlock_body for tok in stash_tokens), (
        "TD-F05/EC-08 desktop gap: lock_app_now and try_unlock_with_passcode in views/shell.rs must stash & restore pending unsent media across lock/unlock"
    )


@td_e2e_test(
    "TEST-TD-T1-AUTH-014", 1, ["TD-F05"], "live",
    "PUT /api/v1/users/me/settings persists passcode_enabled & security preferences without clobbering sibling fields.",
    cluster=CLUSTER,
)
def test_t1_auth_014_passcode_settings_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("pc014")
    before = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    updated = dict(before)
    updated["passcode_enabled"] = True
    updated["global_ttl_seconds"] = 3600
    put = ctx.http.put("/api/v1/users/me/settings", bearer_token=user.token, json_body=updated).assert_status(200).json()
    assert put.get("passcode_enabled") is True and int(put.get("global_ttl_seconds", 0)) == 3600
    after = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert after.get("passcode_enabled") is True and after.get("phone_privacy") == before.get("phone_privacy")


@td_e2e_test(
    "TEST-TD-T1-AUTH-015", 1, ["TD-F05"], "static",
    "Passcode PBKDF2 derivation oracle produces salted 32-byte non-plaintext digests and monotonic lockout backoff.",
    cluster=CLUSTER,
)
def test_t1_auth_015_passcode_crypto_backoff_oracle(ctx: RunContext) -> None:
    salt_a = hashlib.sha256(b"salt-a").digest()[:16]
    salt_b = hashlib.sha256(b"salt-b").digest()[:16]
    h1 = derive_passcode_hash("246810", salt_a, iterations=10_000)
    h2 = derive_passcode_hash("246810", salt_b, iterations=10_000)
    h3 = derive_passcode_hash("999999", salt_a, iterations=10_000)
    assert len(h1) == 32 and h1 != h2 and h1 != h3 and b"246810" not in h1
    delays = [passcode_backoff_seconds(n) for n in range(1, 9)]
    assert delays[0] == 0 and delays[2] == 5 and delays[3] == 10 and delays[-1] == 160
    assert all(delays[i] <= delays[i + 1] for i in range(len(delays) - 1))


@td_e2e_test(
    "TEST-TD-T1-AUTH-016", 1, ["TD-F06"], "live",
    "Six independent accounts on one self-hosted server hold distinct user_ids and isolated private dialog lists.",
    cluster=CLUSTER,
)
def test_t1_auth_016_multi_account_six_isolated(ctx: RunContext) -> None:
    accounts = [ctx.register_user(f"ma{i}") for i in range(6)]
    uids = {a.user_id for a in accounts}
    assert len(uids) == 6
    priv_chat = ctx.create_chat(accounts[0], chat_type="group", title=f"OnlyAcc0-{ctx.unique_tag('g')}")
    c0 = ctx.http.get("/api/v1/chats", bearer_token=accounts[0].token).assert_status(200).json()
    c5 = ctx.http.get("/api/v1/chats", bearer_token=accounts[5].token).assert_status(200).json()
    ids0 = {c.get("chat_id") or c.get("id") for c in c0.get("chats", [])}
    ids5 = {c.get("chat_id") or c.get("id") for c in c5.get("chats", [])}
    assert priv_chat["chat_id"] in ids0 and priv_chat["chat_id"] not in ids5


@td_e2e_test(
    "TEST-TD-T1-AUTH-017", 1, ["TD-F06"], "static",
    "Desktop multi-account isolation maintains per-account session storage and account_generation fencing (EC-06).",
    cluster=CLUSTER,
)
def test_t1_auth_017_multi_account_fencing_static(ctx: RunContext) -> None:
    desk_src = ctx.repo_root / "crates/gpui_telegram_desktop/src"
    needles = ("account_generation", "accountScopeGeneration", "account_scope_generation")
    gen_files = []
    for p in sorted(desk_src.rglob("*.rs")):
        cleaned = read_source_cleaned(
            ctx.repo_root,
            p.relative_to(ctx.repo_root).as_posix(),
            prefilter_substrings=needles,
        )
        if any(tok in cleaned for tok in needles):
            gen_files.append(p)
    assert len(gen_files) >= 1, "Expected account generation fencing in desktop crate"
    sess_cleaned = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_client/src/session_persistence.rs")
    assert "account" in sess_cleaned.lower()


@td_e2e_test(
    "TEST-TD-T1-AUTH-018", 1, ["TD-F06"], "live",
    "Concurrent WebSocket sessions for Account A and Account B receive strictly scoped events with zero cross-account bleed.",
    cluster=CLUSTER,
)
def test_t1_auth_018_multi_account_ws_isolation(ctx: RunContext) -> None:
    acc_a = ctx.register_user("wsa")
    acc_b = ctx.register_user("wsb")
    acc_c = ctx.register_user("wsc")
    dm_ac = ctx.create_chat(acc_a, chat_type="direct", peer_user_id=acc_c.user_id)
    marker = ctx.unique_tag("secret_ac")
    with ctx.ws_connect("/api/v1/ws", token=acc_a.token) as ws_a, ctx.ws_connect("/api/v1/ws", token=acc_b.token) as ws_b:
        ctx.send_message(acc_c, dm_ac["chat_id"], marker)
        hit, _ = ws_a.recv_json_until(lambda f: marker in str(f), timeout=5.0)
        assert marker in str(hit)
        ws_b.send_json({"type": "Ping", "payload": {"nonce": 1818}})
        pong_b, seen_b = ws_b.recv_json_until(lambda f: isinstance(f, dict) and f.get("type") == "Pong", timeout=4.0)
        assert (pong_b.get("payload") or {}).get("nonce") == 1818
        assert all(marker not in str(fr) for fr in seen_b)


@td_e2e_test(
    "TEST-TD-T1-AUTH-019", 1, ["TD-F07"], "live",
    "Multiple logins populate GET /api/v1/auth/sessions with distinct session_ids, device names, and is_current flag.",
    cluster=CLUSTER,
)
def test_t1_auth_019_active_sessions_list(ctx: RunContext) -> None:
    user = ctx.register_user("sess19", device_name="Dev-Alpha")
    dev2 = ctx.login_user(user.username, user.password, device_name="Dev-Beta").assert_status(200).json()
    res = ctx.http.get("/api/v1/auth/sessions", bearer_token=user.token).assert_status(200).json()
    sessions = res.get("sessions", [])
    assert len(sessions) >= 2
    by_id = {s["session_id"]: s for s in sessions}
    assert user.session_id in by_id and dev2["session_id"] in by_id
    assert by_id[user.session_id].get("is_current") is True
    assert by_id[dev2["session_id"]].get("is_current") is False


@td_e2e_test(
    "TEST-TD-T1-AUTH-020", 1, ["TD-F07"], "live",
    "DELETE /api/v1/auth/sessions/{session_id} revokes target session token (401) and closes its active WebSocket.",
    cluster=CLUSTER,
)
def test_t1_auth_020_revoke_single_session_drops_ws(ctx: RunContext) -> None:
    user = ctx.register_user("sess20", device_name="Primary")
    dev2 = ctx.login_user(user.username, user.password, device_name="RemoteTarget").assert_status(200).json()
    with ctx.ws_connect("/api/v1/ws", token=dev2["token"]) as ws2:
        rev = ctx.http.delete(
            f"/api/v1/auth/sessions/{dev2['session_id']}",
            bearer_token=user.token,
        ).assert_status(200).json()
        assert rev.get("revoked") is True and rev.get("session_id") == dev2["session_id"]
        assert ws2.expect_closed(timeout=4.0), "Expected revoked device WS to close immediately"
    ctx.http.get("/api/v1/auth/me", bearer_token=dev2["token"]).assert_status(401)
    ctx.http.get("/api/v1/auth/me", bearer_token=user.token).assert_status(200)


@td_e2e_test(
    "TEST-TD-T1-AUTH-021", 1, ["TD-F07"], "live",
    "DELETE /api/v1/auth/sessions/others revokes all peer sessions while keeping caller session active.",
    cluster=CLUSTER,
)
def test_t1_auth_021_revoke_other_sessions(ctx: RunContext) -> None:
    user = ctx.register_user("sess21")
    d2 = ctx.login_user(user.username, user.password, device_name="Other-1").assert_status(200).json()
    d3 = ctx.login_user(user.username, user.password, device_name="Other-2").assert_status(200).json()
    rev = ctx.http.delete("/api/v1/auth/sessions/others", bearer_token=user.token).assert_status(200).json()
    assert int(rev.get("revoked_count", 0)) >= 2
    ctx.http.get("/api/v1/auth/me", bearer_token=d2["token"]).assert_status(401)
    ctx.http.get("/api/v1/auth/me", bearer_token=d3["token"]).assert_status(401)
    ctx.http.get("/api/v1/auth/me", bearer_token=user.token).assert_status(200)


@td_e2e_test(
    "TEST-TD-T1-AUTH-022", 1, ["TD-F08"], "live",
    "GET /api/v1/status advertises self-hosted discovery metadata (public_base_url, bot_api_base, turn_enabled, auth_methods, max_upload_bytes).",
    cluster=CLUSTER,
)
def test_t1_auth_022_server_discovery_status(ctx: RunContext) -> None:
    st = ctx.http.get("/api/v1/status").assert_status(200).json()
    assert st.get("server") == "gpui_telegram_server" and st.get("status") == "healthy"
    assert isinstance(st.get("version"), str) and bool(st["version"])
    for key in ("public_base_url", "bot_api_base", "turn_enabled", "auth_methods", "max_upload_bytes", "capabilities"):
        assert key in st, f"Missing discovery key {key!r} in /api/v1/status: {st}"
    assert isinstance(st["capabilities"], list) and len(st["capabilities"]) >= 1


@td_e2e_test(
    "TEST-TD-T1-AUTH-023", 1, ["TD-F08"], "static",
    "ClientConfig sets HTTPS DEFAULT_SERVER_URL = 'https://connect.ombhrum.com' with zero raw HTTP IP or Telegram DC fallback.",
    cluster=CLUSTER,
)
def test_t1_auth_023_client_https_default_static(ctx: RunContext) -> None:
    cfg = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_client/src/config.rs")
    assert re.search(r'DEFAULT_SERVER_URL\s*(?::\s*&str\s*)?=\s*"https://connect\.ombhrum\.com"', cfg), (
        "ClientConfig DEFAULT_SERVER_URL must be 'https://connect.ombhrum.com'"
    )
    assert "http://34.46.77.133" not in cfg and "149.154." not in cfg and "api.telegram.org" not in cfg


@td_e2e_test(
    "TEST-TD-T1-AUTH-024", 1, ["TD-F08"], "live",
    "GET /health returns 200 and /api/v1/status public_base_url never references official Telegram hosts.",
    cluster=CLUSTER,
)
def test_t1_auth_024_health_and_self_hosted_origin(ctx: RunContext) -> None:
    health = ctx.http.get("/health").assert_status(200)
    assert len(health.body) > 0
    st = ctx.http.get("/api/v1/status").assert_status(200).json()
    pub_url = str(st.get("public_base_url", ""))
    parsed = urllib.parse.urlparse(pub_url)
    assert parsed.scheme in ("http", "https") and bool(parsed.hostname)
    lower_all = f"{pub_url} {st.get('bot_api_base', '')}".lower()
    assert "telegram.org" not in lower_all and "t.me" not in lower_all and "149.154." not in lower_all
