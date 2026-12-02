"""Tier 2 Module 6 — Calls, TURN HMAC-SHA1, Group SFU ACL, E2EE Tamper/Zero-Index, Story Privacy+Block Isolation, Export & Settings (11 tests)."""

from __future__ import annotations

import base64
import hashlib
import hmac
import os
import time

from ..harness import RunContext, td_e2e_test
from ..harness.oracles import (
    compute_coturn_hmac_sha1,
    ed25519_keypair_from_seed,
    verify_turn_credentials_payload,
)
from ..harness.preserved_checks import read_source_cleaned


@td_e2e_test(
    "TEST-TD-T2-CALL-001", 2, ["TD-F53"], "live",
    "Blocked peer call invite returns 403 and non-participant sending /calls/signal for an active call returns 403.",
)
def test_t2_call_001_blocked_invite_and_forged_signal_403(ctx: RunContext) -> None:
    alice = ctx.register_user("t2c01a")
    bob = ctx.register_user("t2c01b")
    intruder = ctx.register_user("t2c01i")
    ctx.http.post(f"/api/v1/users/{intruder.user_id}/block", bearer_token=alice.token).assert_status(200)
    ctx.http.post("/api/v1/calls/invite", bearer_token=intruder.token, json_body={"callee_id": alice.user_id}).assert_status(403)
    inv = ctx.http.post("/api/v1/calls/invite", bearer_token=alice.token, json_body={"callee_id": bob.user_id}).assert_status(200, 201).json()
    ctx.http.post(
        "/api/v1/calls/signal",
        bearer_token=intruder.token,
        json_body={"call_id": inv["call_id"], "signal_type": "hangup"},
    ).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-CALL-002", 2, ["TD-F53"], "static",
    "TURN HMAC-SHA1 oracle rejects 32-byte HMAC-SHA256 credentials and verifies webrtc engine has zero 127.0.0.1 SDP fallback.",
)
def test_t2_call_002_turn_hmac_sha1_oracle_and_no_127_sdp_static(ctx: RunContext) -> None:
    secret = "test_secret_key"
    uname = f"{int(time.time()) + 3600}:100001"
    good_cred = compute_coturn_hmac_sha1(secret, uname)
    verify_turn_credentials_payload(
        {"username": uname, "credential": good_cred, "urls": ["turn:connect.ombhrum.com:3478?transport=udp"]},
        user_id=100001,
        turn_secret=secret,
    )
    bad_sha256 = base64.b64encode(hmac.new(secret.encode(), uname.encode(), hashlib.sha256).digest()).decode("ascii")
    rejected = False
    try:
        verify_turn_credentials_payload(
            {"username": uname, "credential": bad_sha256, "urls": ["turn:connect.ombhrum.com:3478"]},
            user_id=100001,
            turn_secret=secret,
        )
    except AssertionError:
        rejected = True
    assert rejected is True, "TURN oracle MUST reject 32-byte HMAC-SHA256 credential!"
    eng = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_webrtc/src/calls/engine.rs")
    assert "127.0.0.1" not in eng


@td_e2e_test(
    "TEST-TD-T2-CALL-003", 2, ["TD-F54"], "live",
    "Non-member joining group SFU call returns 403/404 and non-admin muting another participant returns 403.",
)
def test_t2_call_003_group_sfu_acl_enforced(ctx: RunContext) -> None:
    owner = ctx.register_user("t2c03o")
    member = ctx.register_user("t2c03m")
    outsider = ctx.register_user("t2c03x")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="SfuAcl", member_ids=[member.user_id])
    ctx.http.post("/api/v1/calls/group/create", bearer_token=owner.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200, 201)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=outsider.token, json_body={"chat_id": grp["chat_id"]}).assert_status(403, 404)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=member.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    ctx.http.post(
        "/api/v1/calls/group/mute",
        bearer_token=member.token,
        json_body={"chat_id": grp["chat_id"], "target_user_id": owner.user_id, "muted": True},
    ).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-CALL-004", 2, ["TD-F55"], "live",
    "Publishing E2EE prekeys with invalid Ed25519 SPK signature returns 400 and non-member secret chat access returns 403/404.",
)
def test_t2_call_004_e2ee_bad_spk_signature_and_acl(ctx: RunContext) -> None:
    alice = ctx.register_user("t2c04a")
    bob = ctx.register_user("t2c04b")
    outsider = ctx.register_user("t2c04x")
    _, sig_pub = ed25519_keypair_from_seed(b"bad-spk-04")
    ctx.http.post(
        "/api/v1/e2ee/prekeys",
        bearer_token=alice.token,
        json_body={
            "device_id": "bad_dev",
            "identity_key": base64.b64encode(os.urandom(32)).decode("ascii"),
            "identity_signing_key": base64.b64encode(sig_pub).decode("ascii"),
            "signed_prekey": {
                "key_id": 1,
                "public_key": base64.b64encode(os.urandom(32)).decode("ascii"),
                "signature": base64.b64encode(b"\x00" * 64).decode("ascii"),
                "created_at_ms": int(time.time() * 1000),
            },
            "one_time_prekeys": [],
        },
    ).assert_status(400)
    sc = ctx.http.post("/api/v1/secret-chats/init", bearer_token=alice.token, json_body={"peer_user_id": bob.user_id, "public_key_b64": base64.b64encode(os.urandom(32)).decode("ascii")}).assert_status(200, 201).json()
    sc_id = int(sc.get("chat_id") or sc.get("secret_chat_id"))
    ctx.http.get(f"/api/v1/chats/{sc_id}/messages", bearer_token=outsider.token).assert_status(403, 404)


@td_e2e_test(
    "TEST-TD-T2-CALL-005", 2, ["TD-F55"], "live",
    "E2EE MessageContent::Encrypted relay is NEVER indexed by Tantivy search and rejects spoofed sender_user_id (403).",
)
def test_t2_call_005_e2ee_zero_tantivy_index_and_sender_mismatch(ctx: RunContext) -> None:
    alice = ctx.register_user("t2c05a")
    bob = ctx.register_user("t2c05b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    canary = ctx.unique_tag("e2ee_never_indexed")
    cipher_b64 = base64.b64encode(canary.encode("utf-8")).decode("ascii")
    payload = {
        "type": "Encrypted",
        "data": {
            "version": 1,
            "sender_user_id": alice.user_id,
            "sender_device_id": "d1",
            "sender_identity_key": base64.b64encode(os.urandom(32)).decode("ascii"),
            "sender_signing_key": base64.b64encode(os.urandom(32)).decode("ascii"),
            "kind": {
                "kind": "PairwiseFanout",
                "payload": {
                    "recipients": [{
                        "recipient_user_id": bob.user_id,
                        "recipient_device_id": "d2",
                        "ephemeral_key": base64.b64encode(os.urandom(32)).decode("ascii"),
                        "used_signed_prekey_id": 1,
                        "used_one_time_prekey_id": None,
                        "header": {"dh_pub": base64.b64encode(os.urandom(32)).decode("ascii"), "prev_chain_len": 0, "msg_num": 0},
                        "ciphertext": cipher_b64,
                    }]
                },
            },
        },
    }
    ctx.send_message(alice, dm["chat_id"], content=payload)
    srch = ctx.http.get("/api/v1/search", bearer_token=alice.token, query={"q": canary}).assert_status(200).json()
    assert int(srch.get("total", len(srch.get("hits", [])))) == 0
    spoof = dict(payload)
    spoof["data"] = dict(payload["data"], sender_user_id=bob.user_id)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=alice.token, json_body={"content": spoof}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-CALL-006", 2, ["TD-F56"], "live",
    "Privacy rules phone=Nobody and calls=Contacts redact phone and reject non-contact call invites with 403.",
)
def test_t2_call_006_privacy_phone_and_calls_enforcement(ctx: RunContext) -> None:
    alice = ctx.register_user("t2c06a")
    stranger = ctx.register_user("t2c06s")
    phone = f"+1555{int.from_bytes(os.urandom(4), 'big') % 10_000_000:07d}"
    ctx.http.put("/api/v1/auth/profile", bearer_token=alice.token, json_body={"phone": phone}).assert_status(200)
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=alice.token).assert_status(200).json()
    cur["phone_privacy"] = "Nobody"
    cur["calls_privacy"] = "Contacts"
    ctx.http.put("/api/v1/users/me/settings", bearer_token=alice.token, json_body=cur).assert_status(200)
    prof = ctx.http.get(f"/api/v1/users/{alice.user_id}", bearer_token=stranger.token).assert_status(200).json()
    assert not prof.get("phone")
    ctx.http.post("/api/v1/calls/invite", bearer_token=stranger.token, json_body={"callee_id": alice.user_id}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-CALL-007", 2, ["TD-F57", "TD-F56"], "live",
    "Story privacy ACL isolates contacts-only stories from strangers and hides nobody-scoped stories from all peers.",
)
def test_t2_call_007_story_privacy_contacts_and_nobody_isolation(ctx: RunContext) -> None:
    author = ctx.register_user("t2c07a")
    contact = ctx.register_user("t2c07c")
    stranger = ctx.register_user("t2c07s")
    ctx.http.post("/api/v1/contacts/add", bearer_token=author.token, json_body={"user_id": contact.user_id}).assert_status(200, 201)
    up = ctx.upload_bytes(author, b"\x89PNG\r\n\x1a\n" + b"\x44" * 48, filename="privst.png", mime_type="image/png")
    c_cap = ctx.unique_tag("contacts_only_st")
    n_cap = ctx.unique_tag("nobody_only_st")
    ctx.http.post("/api/v1/stories", bearer_token=author.token, json_body={"media_id": up["file_id"], "caption": c_cap, "privacy": "contacts", "ttl_hours": 24}).assert_status(200, 201)
    ctx.http.post("/api/v1/stories", bearer_token=author.token, json_body={"media_id": up["file_id"], "caption": n_cap, "privacy": "nobody", "ttl_hours": 24}).assert_status(200, 201)
    f_contact = str(ctx.http.get("/api/v1/stories", bearer_token=contact.token).assert_status(200).json().get("stories", []))
    f_stranger = str(ctx.http.get("/api/v1/stories", bearer_token=stranger.token).assert_status(200).json().get("stories", []))
    assert c_cap in f_contact and c_cap not in f_stranger, "Story privacy leak: stranger saw contacts-only story!"
    assert n_cap not in f_contact and n_cap not in f_stranger, "Story privacy leak: peer saw nobody-only story!"


@td_e2e_test(
    "TEST-TD-T2-CALL-008", 2, ["TD-F57", "TD-F56"], "live",
    "Blocking a user immediately excludes author's everybody stories from blocked user's feed and empty story media returns 400.",
)
def test_t2_call_008_story_block_isolation_and_empty_media_400(ctx: RunContext) -> None:
    author = ctx.register_user("t2c08a")
    blocked = ctx.register_user("t2c08b")
    ctx.http.post("/api/v1/stories", bearer_token=author.token, json_body={"caption": "no media"}).assert_status(400)
    up = ctx.upload_bytes(author, b"\x89PNG\r\n\x1a\n" + b"\x55" * 48, filename="blkst.png", mime_type="image/png")
    cap = ctx.unique_tag("blk_story")
    ctx.http.post("/api/v1/stories", bearer_token=author.token, json_body={"media_id": up["file_id"], "caption": cap, "privacy": "everybody", "ttl_hours": 24}).assert_status(200, 201)
    ctx.http.post(f"/api/v1/users/{blocked.user_id}/block", bearer_token=author.token).assert_status(200)
    feed = str(ctx.http.get("/api/v1/stories", bearer_token=blocked.token).assert_status(200).json().get("stories", []))
    assert cap not in feed, "Story blocklist leak: blocked user still saw author's story!"


@td_e2e_test(
    "TEST-TD-T2-CALL-009", 2, ["TD-F61"], "live",
    "Non-member chat export returns 403/404 and unsupported export format (format=exe) returns 400.",
)
def test_t2_call_009_export_non_member_and_invalid_format(ctx: RunContext) -> None:
    owner = ctx.register_user("t2c09o")
    outsider = ctx.register_user("t2c09x")
    grp = ctx.create_chat(owner, chat_type="group", title="ExpAcl")
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=outsider.token, query={"format": "json"}).assert_status(403, 404)
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=owner.token, query={"format": "exe"}).assert_status(400)


@td_e2e_test(
    "TEST-TD-T2-CALL-010", 2, ["TD-F62"], "live",
    "Empty translation returns 400, missing report reason returns 400, and overspending wallet stars returns 400/402.",
)
def test_t2_call_010_translate_report_and_wallet_negative_bounds(ctx: RunContext) -> None:
    alice = ctx.register_user("t2c10a")
    bob = ctx.register_user("t2c10b")
    ctx.http.post("/api/v1/messages/translate", bearer_token=alice.token, json_body={"text": "", "target_lang": "zh"}).assert_status(400)
    ctx.http.post("/api/v1/reports", bearer_token=alice.token, json_body={}).assert_status(400)
    ctx.http.post("/api/v1/wallet/send_stars", bearer_token=alice.token, json_body={"to_user_id": bob.user_id, "amount_stars": 999999}).assert_status(400, 402)


@td_e2e_test(
    "TEST-TD-T2-CALL-011", 2, ["TD-F62"], "static",
    "macOS CI IME panic regression check verifies desktop_text_input_ime_tests.rs guards null-window IME bounds test.",
)
def test_t2_call_011_macos_ime_ci_panic_guard_static(ctx: RunContext) -> None:
    code = read_source_cleaned(
        ctx.repo_root,
        "crates/gpui_telegram_desktop/tests/desktop_text_input_ime_tests.rs",
        strip_tests=False,
    )
    assert 'run_in_headless_subprocess("test_macos_window_ime_bounds_never_float_to_top")' in code, (
        "Missing headless subprocess isolation for test_macos_window_ime_bounds_never_float_to_top"
    )
    assert "atexit(" in code and "fn _exit(" in code, (
        "Missing macOS Mach-O constructor atexit/_exit deferral guard preventing CI panic"
    )
    assert 'cfg!(target_os = "macos")' in code and "catch_unwind" in code and "HEADLESS_SUCCESS" in code, (
        "Missing macOS target guard / catch_unwind / HEADLESS_SUCCESS marker in desktop_text_input_ime_tests.rs"
    )
