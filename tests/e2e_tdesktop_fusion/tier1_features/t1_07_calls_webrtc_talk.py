"""Tier 1 Cluster 07 — 1:1 WebRTC Calls, RFC 5389 TURN, Group SFU Calls & AI Talk Mode (`TD-F53`, `TD-F54`, `TD-F71`, 8 tests)."""

from __future__ import annotations

import base64

from ..harness import RunContext, extract_ws_event, td_e2e_test
from ..harness.oracles import verify_turn_credentials_payload
from ..harness.preserved_checks import read_source_cleaned

CLUSTER = "C07_calls_webrtc_talk"


@td_e2e_test(
    "TEST-TD-T1-CALL-001", 1, ["TD-F53"], "live",
    "1:1 WebRTC call invite delivers WS CallUpdated to callee and relays accept, SDP offer/answer, and ICE via /api/v1/calls/signal.",
    cluster=CLUSTER,
)
def test_t1_call_001_webrtc_1to1_signaling_lifecycle(ctx: RunContext) -> None:
    alice = ctx.register_user("call01a")
    bob = ctx.register_user("call01b")
    with ctx.ws_connect("/api/v1/ws", token=bob.token) as ws_b:
        inv = ctx.http.post(
            "/api/v1/calls/invite",
            bearer_token=alice.token,
            json_body={"callee_id": bob.user_id, "is_video": True},
        ).assert_status(200, 201).json()
        call_id = str(inv.get("call_id", ""))
        assert call_id.startswith("call_") and inv.get("state") == "ringing"
        hit, _ = ws_b.recv_json_until(lambda f: extract_ws_event(f)[0] == "CallUpdated", timeout=5.0)
        assert call_id in str(hit)
        ctx.http.post("/api/v1/calls/signal", bearer_token=bob.token, json_body={"call_id": call_id, "signal_type": "accept"}).assert_status(200)
        ctx.http.post("/api/v1/calls/signal", bearer_token=alice.token, json_body={"call_id": call_id, "signal_type": "offer", "sdp": "v=0\r\no=- 1 2 IN IP4 10.0.0.2\r\ns=-\r\nt=0 0\r\n"}).assert_status(200)
        ctx.http.post("/api/v1/calls/signal", bearer_token=bob.token, json_body={"call_id": call_id, "signal_type": "answer", "sdp": "v=0\r\no=- 2 2 IN IP4 10.0.0.3\r\ns=-\r\nt=0 0\r\n"}).assert_status(200)
        ctx.http.post("/api/v1/calls/signal", bearer_token=alice.token, json_body={"call_id": call_id, "signal_type": "ice_candidate", "candidate": "candidate:1 1 udp 2122260223 10.0.0.2 54321 typ host", "sdp_mid": "0", "sdp_mline_index": 0}).assert_status(200)
        end = ctx.http.post("/api/v1/calls/signal", bearer_token=alice.token, json_body={"call_id": call_id, "signal_type": "hangup"}).assert_status(200).json()
        assert end.get("status") == "relayed"


@td_e2e_test(
    "TEST-TD-T1-CALL-002", 1, ["TD-F53"], "live",
    "Completed 1:1 call appears in GET /api/v1/calls history and POST /api/v1/calls/{id}/rate saves 1..5 quality rating.",
    cluster=CLUSTER,
)
def test_t1_call_002_call_history_and_rating(ctx: RunContext) -> None:
    alice = ctx.register_user("call02a")
    bob = ctx.register_user("call02b")
    inv = ctx.http.post("/api/v1/calls/invite", bearer_token=alice.token, json_body={"callee_id": bob.user_id, "is_video": False}).assert_status(200, 201).json()
    call_id = inv["call_id"]
    ctx.http.post("/api/v1/calls/signal", bearer_token=bob.token, json_body={"call_id": call_id, "signal_type": "accept"}).assert_status(200)
    ctx.http.post("/api/v1/calls/signal", bearer_token=alice.token, json_body={"call_id": call_id, "signal_type": "hangup"}).assert_status(200)
    rated = ctx.http.post(
        f"/api/v1/calls/{call_id}/rate",
        bearer_token=alice.token,
        json_body={"rating": 5, "feedback": "Crystal clear audio"},
    ).assert_status(200).json()
    assert int(rated.get("rating", 0)) == 5
    hist = ctx.http.get("/api/v1/calls", bearer_token=alice.token).assert_status(200).json()
    assert call_id in str(hist.get("calls", []))


@td_e2e_test(
    "TEST-TD-T1-CALL-003", 1, ["TD-F53"], "live",
    "GET /api/v1/webrtc/turn_credentials returns self-hosted URIs (no Google STUN) and 20-byte RFC 5389 HMAC-SHA1 credential.",
    cluster=CLUSTER,
)
def test_t1_call_003_turn_hmac_sha1_credentials(ctx: RunContext) -> None:
    user = ctx.register_user("call03")
    creds = ctx.http.get("/api/v1/webrtc/turn_credentials", bearer_token=user.token).assert_status(200).json()
    info = verify_turn_credentials_payload(creds, user_id=user.user_id, turn_secret=ctx.turn_secret)
    assert info["mac_bytes"] == 20 and len(info["urls"]) >= 1


@td_e2e_test(
    "TEST-TD-T1-CALL-004", 1, ["TD-F54"], "live",
    "POST /api/v1/calls/group/create opens SFU room queryable via GET /api/v1/calls/group/{chat_id} and pushes GroupCallUpdated.",
    cluster=CLUSTER,
)
def test_t1_call_004_group_sfu_create(ctx: RunContext) -> None:
    owner = ctx.register_user("call04o")
    member = ctx.register_user("call04m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="SfuVoiceRoom", member_ids=[member.user_id])
    with ctx.ws_connect("/api/v1/ws", token=member.token) as ws_m:
        created = ctx.http.post(
            "/api/v1/calls/group/create",
            bearer_token=owner.token,
            json_body={"chat_id": grp["chat_id"], "title": "Weekly Standup"},
        ).assert_status(200, 201).json()
        assert str(grp["chat_id"]) in str(created)
        hit, _ = ws_m.recv_json_until(lambda f: extract_ws_event(f)[0] == "GroupCallUpdated", timeout=5.0)
        assert str(grp["chat_id"]) in str(hit)
    state = ctx.http.get(f"/api/v1/calls/group/{grp['chat_id']}", bearer_token=member.token).assert_status(200).json()
    assert str(owner.user_id) in str(state)


@td_e2e_test(
    "TEST-TD-T1-CALL-005", 1, ["TD-F54"], "live",
    "Group SFU join, mute, and raise-hand update active participants list reflected in GET /api/v1/calls/group/{chat_id}.",
    cluster=CLUSTER,
)
def test_t1_call_005_group_sfu_join_mute_raise_hand(ctx: RunContext) -> None:
    owner = ctx.register_user("call05o")
    m1 = ctx.register_user("call05a")
    m2 = ctx.register_user("call05b")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="SfuStage", member_ids=[m1.user_id, m2.user_id])
    ctx.http.post("/api/v1/calls/group/create", bearer_token=owner.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200, 201)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=m1.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=m2.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/mute", bearer_token=m1.token, json_body={"chat_id": grp["chat_id"], "muted": True}).assert_status(200)
    ctx.http.post("/api/v1/calls/group/raise-hand", bearer_token=m2.token, json_body={"chat_id": grp["chat_id"], "raised": True}).assert_status(200)
    st = ctx.http.get(f"/api/v1/calls/group/{grp['chat_id']}", bearer_token=owner.token).assert_status(200).json()
    parts = st.get("participants") or []
    assert len(parts) >= 3 and str(m1.user_id) in str(parts) and str(m2.user_id) in str(parts)


@td_e2e_test(
    "TEST-TD-T1-CALL-006", 1, ["TD-F54"], "live",
    "Group SFU screen-share toggles screen_sharer and leave removes departing participant cleanly.",
    cluster=CLUSTER,
)
def test_t1_call_006_group_sfu_screen_share_leave(ctx: RunContext) -> None:
    owner = ctx.register_user("call06o")
    guest = ctx.register_user("call06g")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="SfuShare", member_ids=[guest.user_id])
    ctx.http.post("/api/v1/calls/group/create", bearer_token=owner.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200, 201)
    ctx.http.post("/api/v1/calls/group/join", bearer_token=guest.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    sh = ctx.http.post("/api/v1/calls/group/screen-share", bearer_token=guest.token, json_body={"chat_id": grp["chat_id"], "active": True}).assert_status(200).json()
    assert str(guest.user_id) in str(sh)
    ctx.http.post("/api/v1/calls/group/leave", bearer_token=guest.token, json_body={"chat_id": grp["chat_id"]}).assert_status(200)
    after = ctx.http.get(f"/api/v1/calls/group/{grp['chat_id']}", bearer_token=owner.token).assert_status(200).json()
    assert str(guest.user_id) not in str(after.get("participants") or [])


@td_e2e_test(
    "TEST-TD-T1-CALL-007", 1, ["TD-F71"], "live",
    "AI Talk Mode initializes full-duplex bot call session, accepts PCM audio frames, and handles barge-in cleanly.",
    cluster=CLUSTER,
)
def test_t1_call_007_ai_talk_mode_session_and_barge_in(ctx: RunContext) -> None:
    owner = ctx.register_user("call07o")
    bot = ctx.create_bot(owner, "talkbot")
    inv = ctx.http.post(
        "/api/v1/calls/invite",
        bearer_token=owner.token,
        json_body={"callee_id": bot.bot_user_id, "is_video": False},
    ).assert_status(200, 201).json()
    assert inv.get("mode") == "ai_talk" or bool(inv.get("talk_session_id"))
    sid = inv.get("talk_session_id") or inv.get("call_id")
    pcm_b64 = base64.b64encode(b"\x00\x01" * 320).decode("ascii")
    r_aud = ctx.http.post(
        "/api/v1/talk/audio",
        bearer_token=owner.token,
        json_body={"session_id": sid, "call_id": inv.get("call_id"), "audio_pcm_b64": pcm_b64, "sample_rate": 16000},
    )
    assert r_aud.status in (200, 202), f"Unexpected /api/v1/talk/audio status {r_aud.status}: {r_aud.text[:200]}"
    r_barge = ctx.http.post(
        "/api/v1/talk/barge_in",
        bearer_token=owner.token,
        json_body={"session_id": sid, "call_id": inv.get("call_id")},
    )
    assert r_barge.status in (200, 202)


@td_e2e_test(
    "TEST-TD-T1-CALL-008", 1, ["TD-F71"], "static",
    "WebRTC engine and desktop shell_calls_rtc wire live WebRtcPeerTransport without hardcoded 127.0.0.1 SDP or MockLoopback.",
    cluster=CLUSTER,
)
def test_t1_call_008_webrtc_and_talk_mode_no_stub_static(ctx: RunContext) -> None:
    rtc_path = ctx.repo_root / "crates/gpui_telegram_desktop/src/views/app_shell/shell_calls_rtc.rs"
    engine_path = ctx.repo_root / "crates/gpui_telegram_webrtc/src/calls/engine.rs"
    assert rtc_path.is_file() and engine_path.is_file()
    rtc_code = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_calls_rtc.rs")
    eng_code = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_webrtc/src/calls/engine.rs")
    assert "MockLoopback" not in rtc_code and "[Voice " not in rtc_code
    assert "127.0.0.1" not in eng_code
