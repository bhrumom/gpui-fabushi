"""Tier 1 Cluster 08 — E2EE Secret Chats (X3DH / Double Ratchet) & 14-Category Server Privacy (`TD-F55`, `TD-F56`, 6 tests)."""

from __future__ import annotations

import base64
import os
import time

from ..harness import RunContext, extract_ws_event, td_e2e_test
from ..harness.oracles import compute_safety_number_emojis, ed25519_keypair_from_seed, sign_e2ee_signed_prekey

CLUSTER = "C08_e2ee_privacy"


def _publish_device_prekeys(ctx: RunContext, user, device_id: str, seed_tag: bytes) -> dict:
    sig_seed, sig_pub = ed25519_keypair_from_seed(seed_tag)
    id_x25519 = os.urandom(32)
    spk_pub = os.urandom(32)
    spk_sig = sign_e2ee_signed_prekey(sig_seed, spk_pub)
    otpks = [{"key_id": 100 + i, "public_key": base64.b64encode(os.urandom(32)).decode("ascii")} for i in range(3)]
    res = ctx.http.post(
        "/api/v1/e2ee/prekeys",
        bearer_token=user.token,
        json_body={
            "device_id": device_id,
            "device_name": f"Device-{device_id}",
            "identity_key": base64.b64encode(id_x25519).decode("ascii"),
            "identity_signing_key": base64.b64encode(sig_pub).decode("ascii"),
            "signed_prekey": {
                "key_id": 1,
                "public_key": base64.b64encode(spk_pub).decode("ascii"),
                "signature": base64.b64encode(spk_sig).decode("ascii"),
                "created_at_ms": int(time.time() * 1000),
            },
            "one_time_prekeys": otpks,
        },
    ).assert_status(200, 201).json()
    return {"resp": res, "identity_key": id_x25519, "sig_pub": sig_pub}


@td_e2e_test(
    "TEST-TD-T1-E2EE-001", 1, ["TD-F55"], "live",
    "Publishing Ed25519-signed X3DH prekeys increments OTPK count and peer fetch consumes one OTPK atomically.",
    cluster=CLUSTER,
)
def test_t1_e2ee_001_prekeys_publish_count_and_consume(ctx: RunContext) -> None:
    alice = ctx.register_user("e2e01a")
    bob = ctx.register_user("e2e01b")
    _publish_device_prekeys(ctx, alice, "dev_a1", b"alice-spk-seed-01")
    cnt0 = ctx.http.get("/api/v1/e2ee/prekeys/count", bearer_token=alice.token, query={"device_id": "dev_a1"}).assert_status(200).json()
    assert int(cnt0.get("remaining_one_time_prekeys", 0)) == 3 and cnt0.get("has_signed_prekey") is True
    bundle = ctx.http.get(f"/api/v1/e2ee/devices/{alice.user_id}/prekeys", bearer_token=bob.token).assert_status(200).json()
    devs = bundle.get("devices") or []
    assert len(devs) == 1 and devs[0].get("one_time_prekey") is not None
    cnt1 = ctx.http.get("/api/v1/e2ee/prekeys/count", bearer_token=alice.token, query={"device_id": "dev_a1"}).assert_status(200).json()
    assert int(cnt1.get("remaining_one_time_prekeys", 0)) == 2


@td_e2e_test(
    "TEST-TD-T1-E2EE-002", 1, ["TD-F55"], "live",
    "Secret chat lifecycle (init -> accept -> opaque Encrypted relay -> rekey -> destroy) emits SecretChatUpdated.",
    cluster=CLUSTER,
)
def test_t1_e2ee_002_secret_chat_full_lifecycle(ctx: RunContext) -> None:
    alice = ctx.register_user("e2e02a")
    bob = ctx.register_user("e2e02b")
    ka = _publish_device_prekeys(ctx, alice, "dev_sc_a", b"sc-alice-02")
    kb = _publish_device_prekeys(ctx, bob, "dev_sc_b", b"sc-bob-02")
    assert compute_safety_number_emojis(ka["identity_key"], kb["identity_key"]) == compute_safety_number_emojis(kb["identity_key"], ka["identity_key"])
    with ctx.ws_connect("/api/v1/ws", token=bob.token) as ws_b:
        init = ctx.http.post(
            "/api/v1/secret-chats/init",
            bearer_token=alice.token,
            json_body={"peer_user_id": bob.user_id, "public_key_b64": base64.b64encode(ka["identity_key"]).decode("ascii")},
        ).assert_status(200, 201).json()
        sc_id = int(init.get("chat_id") or init.get("secret_chat_id"))
        hit, _ = ws_b.recv_json_until(lambda f: extract_ws_event(f)[0] == "SecretChatUpdated" or str(sc_id) in str(f), timeout=5.0)
        assert hit is not None
    ctx.http.post(
        "/api/v1/secret-chats/accept",
        bearer_token=bob.token,
        json_body={"chat_id": sc_id, "public_key_b64": base64.b64encode(kb["identity_key"]).decode("ascii")},
    ).assert_status(200)
    enc = {
        "type": "Encrypted",
        "data": {
            "version": 1,
            "sender_user_id": alice.user_id,
            "sender_device_id": "dev_sc_a",
            "sender_identity_key": base64.b64encode(ka["identity_key"]).decode("ascii"),
            "sender_signing_key": base64.b64encode(ka["sig_pub"]).decode("ascii"),
            "kind": {
                "kind": "PairwiseFanout",
                "payload": {
                    "recipients": [{
                        "recipient_user_id": bob.user_id,
                        "recipient_device_id": "dev_sc_b",
                        "ephemeral_key": base64.b64encode(os.urandom(32)).decode("ascii"),
                        "used_signed_prekey_id": 1,
                        "used_one_time_prekey_id": 100,
                        "header": {"dh_pub": base64.b64encode(os.urandom(32)).decode("ascii"), "prev_chain_len": 0, "msg_num": 0},
                        "ciphertext": base64.b64encode(os.urandom(48)).decode("ascii"),
                    }]
                },
            },
        },
    }
    sent = ctx.send_message(alice, sc_id, content=enc)
    assert sent["message_id"] > 0
    ctx.http.post("/api/v1/secret-chats/rekey", bearer_token=alice.token, json_body={"chat_id": sc_id, "public_key_b64": base64.b64encode(os.urandom(32)).decode("ascii")}).assert_status(200)
    ctx.http.post("/api/v1/secret-chats/destroy", bearer_token=alice.token, json_body={"chat_id": sc_id}).assert_status(200)


@td_e2e_test(
    "TEST-TD-T1-E2EE-003", 1, ["TD-F55"], "live",
    "DELETE /api/v1/e2ee/devices/{device_id} revokes device prekeys so peer bundle fetch no longer returns it.",
    cluster=CLUSTER,
)
def test_t1_e2ee_003_revoke_e2ee_device(ctx: RunContext) -> None:
    alice = ctx.register_user("e2e03a")
    bob = ctx.register_user("e2e03b")
    _publish_device_prekeys(ctx, alice, "dev_rev_1", b"rev-seed-03")
    rev = ctx.http.delete("/api/v1/e2ee/devices/dev_rev_1", bearer_token=alice.token).assert_status(200).json()
    assert rev.get("revoked") is True
    r = ctx.http.get(f"/api/v1/e2ee/devices/{alice.user_id}/prekeys", bearer_token=bob.token)
    assert r.status == 404 or "dev_rev_1" not in str(r.json().get("devices", []))


@td_e2e_test(
    "TEST-TD-T1-E2EE-004", 1, ["TD-F56"], "live",
    "PUT /api/v1/users/me/settings persists granular privacy controls and roundtrips verbatim on GET.",
    cluster=CLUSTER,
)
def test_t1_e2ee_004_privacy_settings_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("e2e04")
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    cur.update({
        "phone_privacy": "Nobody",
        "last_seen_privacy": "Contacts",
        "photo_privacy": "Contacts",
        "calls_privacy": "Contacts",
        "forwards_privacy": "Nobody",
        "groups_privacy": "Contacts",
    })
    upd = ctx.http.put("/api/v1/users/me/settings", bearer_token=user.token, json_body=cur).assert_status(200).json()
    assert upd.get("phone_privacy") == "Nobody" and upd.get("last_seen_privacy") == "Contacts"
    again = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert again.get("calls_privacy") == "Contacts" and again.get("forwards_privacy") == "Nobody"


@td_e2e_test(
    "TEST-TD-T1-E2EE-005", 1, ["TD-F56"], "live",
    "Server enforces Contacts privacy on GET /api/v1/users/{id}: contact sees phone while non-contact gets redacted view.",
    cluster=CLUSTER,
)
def test_t1_e2ee_005_privacy_contacts_vs_stranger_enforcement(ctx: RunContext) -> None:
    alice = ctx.register_user("e2e05a")
    friend = ctx.register_user("e2e05f")
    stranger = ctx.register_user("e2e05s")
    phone = f"+1555{int.from_bytes(os.urandom(4), 'big') % 10_000_000:07d}"
    ctx.http.put("/api/v1/auth/profile", bearer_token=alice.token, json_body={"phone": phone}).assert_status(200)
    ctx.http.post("/api/v1/contacts/add", bearer_token=alice.token, json_body={"user_id": friend.user_id}).assert_status(200, 201)
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=alice.token).assert_status(200).json()
    cur["phone_privacy"] = "Contacts"
    ctx.http.put("/api/v1/users/me/settings", bearer_token=alice.token, json_body=cur).assert_status(200)
    v_friend = ctx.http.get(f"/api/v1/users/{alice.user_id}", bearer_token=friend.token).assert_status(200).json()
    v_stranger = ctx.http.get(f"/api/v1/users/{alice.user_id}", bearer_token=stranger.token).assert_status(200).json()
    assert v_friend.get("phone") == phone
    assert not v_stranger.get("phone")


@td_e2e_test(
    "TEST-TD-T1-E2EE-006", 1, ["TD-F56"], "live",
    "Disconnecting WebSocket updates true last_seen_ms accurately for authorized peers.",
    cluster=CLUSTER,
)
def test_t1_e2ee_006_ws_disconnect_updates_last_seen(ctx: RunContext) -> None:
    alice = ctx.register_user("e2e06a")
    bob = ctx.register_user("e2e06b")
    with ctx.ws_connect("/api/v1/ws", token=alice.token) as ws_a:
        ws_a.send_json({"type": "Ping", "payload": {"nonce": 6}})
        ws_a.recv_json(timeout=4.0)
        t_before = int(time.time() * 1000) - 500
    time.sleep(0.35)
    prof = ctx.http.get(f"/api/v1/users/{alice.user_id}", bearer_token=bob.token).assert_status(200).json()
    assert isinstance(prof.get("last_seen_ms"), int) and prof["last_seen_ms"] >= t_before, (
        f"Expected last_seen_ms >= {t_before} after WS disconnect, got {prof}"
    )
    assert prof.get("status") != "online", f"Expected non-online status after WS disconnect, got {prof}"
