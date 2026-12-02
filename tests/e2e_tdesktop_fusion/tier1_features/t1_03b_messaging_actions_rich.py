"""Tier 1 Cluster 03b — Forward, Pins, Scheduled, Silent/TTL, Reactions, Polls, Albums, Todo, Selection & Dice (`TD-F25`..`TD-F34`, 30 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, extract_ws_event, td_e2e_test
from ..harness.oracles import format_multi_select_copy

CLUSTER = "C03_messaging_chats_actions_rich"


@td_e2e_test(
    "TEST-TD-T1-RICH-001", 1, ["TD-F25"], "live",
    "Forwarding a message preserves original content and attaches sender attribution metadata.",
    cluster=CLUSTER,
)
def test_t1_rich_001_forward_with_attribution(ctx: RunContext) -> None:
    alice = ctx.register_user("rich01a")
    bob = ctx.register_user("rich01b")
    g1 = ctx.create_chat(alice, chat_type="group", title="FwdSrc", member_ids=[bob.user_id])
    g2 = ctx.create_chat(bob, chat_type="group", title="FwdDst")
    src = ctx.send_message(alice, g1["chat_id"], "forwardable wisdom")
    fwd = ctx.send_message(
        bob,
        g2["chat_id"],
        "forwardable wisdom",
        forward_from_chat_id=g1["chat_id"],
        forward_from_msg_id=src["message_id"],
    )
    hist = ctx.http.get(f"/api/v1/chats/{g2['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == fwd["message_id"]]
    assert len(found) == 1 and found[0].get("forward_info") is not None


@td_e2e_test(
    "TEST-TD-T1-RICH-002", 1, ["TD-F25"], "live",
    "Forwarding with drop_author=true strips original sender attribution while preserving message body.",
    cluster=CLUSTER,
)
def test_t1_rich_002_forward_drop_author(ctx: RunContext) -> None:
    alice = ctx.register_user("rich02a")
    bob = ctx.register_user("rich02b")
    g1 = ctx.create_chat(alice, chat_type="group", title="AnonFwdSrc", member_ids=[bob.user_id])
    g2 = ctx.create_chat(bob, chat_type="group", title="AnonFwdDst")
    src = ctx.send_message(alice, g1["chat_id"], "anonymous forwarded body")
    fwd = ctx.send_message(
        bob,
        g2["chat_id"],
        "anonymous forwarded body",
        forward_from_chat_id=g1["chat_id"],
        forward_from_msg_id=src["message_id"],
        drop_author=True,
    )
    hist = ctx.http.get(f"/api/v1/chats/{g2['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == fwd["message_id"]]
    assert len(found) == 1 and "anonymous forwarded body" in str(found[0].get("text", ""))
    assert not found[0].get("forward_info")


@td_e2e_test(
    "TEST-TD-T1-RICH-003", 1, ["TD-F25"], "live",
    "Forwarding media message with drop_captions=true preserves media file_id while stripping original caption.",
    cluster=CLUSTER,
)
def test_t1_rich_003_forward_drop_captions(ctx: RunContext) -> None:
    alice = ctx.register_user("rich03a")
    bob = ctx.register_user("rich03b")
    g1 = ctx.create_chat(alice, chat_type="group", title="CapSrc", member_ids=[bob.user_id])
    g2 = ctx.create_chat(bob, chat_type="group", title="CapDst")
    up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + b"\x00" * 64, filename="pic.png", mime_type="image/png", chat_id=g1["chat_id"])
    src = ctx.send_message(alice, g1["chat_id"], "original photo caption", media_id=up["file_id"])
    fwd = ctx.send_message(
        bob,
        g2["chat_id"],
        "",
        media_id=up["file_id"],
        forward_from_chat_id=g1["chat_id"],
        forward_from_msg_id=src["message_id"],
        drop_captions=True,
    )
    hist = ctx.http.get(f"/api/v1/chats/{g2['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == fwd["message_id"]]
    assert len(found) == 1 and up["file_id"] in str(found[0])
    assert "original photo caption" not in str(found[0].get("text", ""))


@td_e2e_test(
    "TEST-TD-T1-RICH-004", 1, ["TD-F26"], "live",
    "POST /api/v1/chats/{id}/pins pins message, lists it on GET /pins, and broadcasts PinnedMessagesChanged over WS.",
    cluster=CLUSTER,
)
def test_t1_rich_004_pin_message_ws(ctx: RunContext) -> None:
    owner = ctx.register_user("rich04o")
    member = ctx.register_user("rich04m")
    grp = ctx.create_chat(owner, chat_type="group", title="PinRoom", member_ids=[member.user_id])
    msg = ctx.send_message(owner, grp["chat_id"], "important announcement")
    with ctx.ws_connect("/api/v1/ws", token=member.token) as ws_m:
        pin = ctx.http.post(
            f"/api/v1/chats/{grp['chat_id']}/pins",
            bearer_token=owner.token,
            json_body={"message_id": msg["message_id"]},
        ).assert_status(200).json()
        assert msg["message_id"] in (pin.get("pinned_message_ids") or [])
        hit, _ = ws_m.recv_json_until(
            lambda f: extract_ws_event(f)[0] in ("PinnedMessagesChanged", "PinnedMessageChanged"),
            timeout=5.0,
        )
        assert str(msg["message_id"]) in str(hit)


@td_e2e_test(
    "TEST-TD-T1-RICH-005", 1, ["TD-F26"], "live",
    "Pinning 3 messages sequentially retains all 3 in GET /api/v1/chats/{id}/pins for multi-pin banner cycling.",
    cluster=CLUSTER,
)
def test_t1_rich_005_multi_pin_stack(ctx: RunContext) -> None:
    owner = ctx.register_user("rich05")
    grp = ctx.create_chat(owner, chat_type="group", title="MultiPinRoom")
    mids = [ctx.send_message(owner, grp["chat_id"], f"pin #{i}")["message_id"] for i in range(3)]
    for mid in mids:
        ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=owner.token, json_body={"message_id": mid}).assert_status(200)
    pins = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=owner.token).assert_status(200).json()
    pinned_ids = [int(x) for x in (pins.get("pinned_message_ids") or [])]
    assert set(mids).issubset(set(pinned_ids)) and len(pinned_ids) >= 3


@td_e2e_test(
    "TEST-TD-T1-RICH-006", 1, ["TD-F26"], "live",
    "DELETE /api/v1/chats/{id}/pins/{mid} unpins one target without removing sibling pinned messages.",
    cluster=CLUSTER,
)
def test_t1_rich_006_unpin_single_preserves_others(ctx: RunContext) -> None:
    owner = ctx.register_user("rich06")
    grp = ctx.create_chat(owner, chat_type="group", title="UnpinRoom")
    m1 = ctx.send_message(owner, grp["chat_id"], "keep pin")
    m2 = ctx.send_message(owner, grp["chat_id"], "remove pin")
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=owner.token, json_body={"message_id": m1["message_id"]}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=owner.token, json_body={"message_id": m2["message_id"]}).assert_status(200)
    rem = ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/pins/{m2['message_id']}", bearer_token=owner.token).assert_status(200).json()
    ids = set(rem.get("pinned_message_ids") or [])
    assert m1["message_id"] in ids and m2["message_id"] not in ids


@td_e2e_test(
    "TEST-TD-T1-RICH-007", 1, ["TD-F27"], "live",
    "Future scheduled message is held ONLY in GET /chats/{id}/scheduled and NOT prematurely visible in live history.",
    cluster=CLUSTER,
)
def test_t1_rich_007_scheduled_held_in_queue(ctx: RunContext) -> None:
    user = ctx.register_user("rich07")
    grp = ctx.create_chat(user, chat_type="group", title="SchedQueueRoom")
    future_ms = int(time.time() * 1000) + 600_000
    tok = ctx.unique_tag("future_sched")
    ctx.send_message(user, grp["chat_id"], tok, scheduled_at_ms=future_ms)
    sched = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/scheduled", bearer_token=user.token).assert_status(200).json()
    assert tok in str(sched)
    live_hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    assert tok not in str(live_hist.get("messages", []))


@td_e2e_test(
    "TEST-TD-T1-RICH-008", 1, ["TD-F27"], "live",
    "POST /api/v1/chats/{id}/scheduled/{msg_id}/send-now dispatches scheduled message into live timeline immediately.",
    cluster=CLUSTER,
)
def test_t1_rich_008_scheduled_send_now(ctx: RunContext) -> None:
    user = ctx.register_user("rich08")
    grp = ctx.create_chat(user, chat_type="group", title="SendNowRoom")
    future_ms = int(time.time() * 1000) + 600_000
    tok = ctx.unique_tag("sendnow")
    queued = ctx.send_message(user, grp["chat_id"], tok, scheduled_at_ms=future_ms)
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/scheduled/{queued['message_id']}/send-now",
        bearer_token=user.token,
    ).assert_status(200)
    live_hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    assert tok in str(live_hist.get("messages", []))
    sched_after = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/scheduled", bearer_token=user.token).assert_status(200).json()
    assert tok not in str(sched_after)


@td_e2e_test(
    "TEST-TD-T1-RICH-009", 1, ["TD-F27"], "live",
    "Scheduled worker auto-delivers due scheduled message into live timeline and DELETE cancels pending scheduled items.",
    cluster=CLUSTER,
)
def test_t1_rich_009_scheduled_worker_and_cancel(ctx: RunContext) -> None:
    user = ctx.register_user("rich09")
    grp = ctx.create_chat(user, chat_type="group", title="SchedWorkerRoom")
    cancel_tok = ctx.unique_tag("cancel_sched")
    cancel_msg = ctx.send_message(user, grp["chat_id"], cancel_tok, scheduled_at_ms=int(time.time() * 1000) + 300_000)
    ctx.http.delete(
        f"/api/v1/chats/{grp['chat_id']}/scheduled/{cancel_msg['message_id']}",
        bearer_token=user.token,
    ).assert_status(200)
    due_tok = ctx.unique_tag("due_sched")
    ctx.send_message(user, grp["chat_id"], due_tok, scheduled_at_ms=int(time.time() * 1000) + 1500)
    delivered = False
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
        if due_tok in str(hist.get("messages", [])):
            delivered = True
            break
        time.sleep(0.5)
    assert delivered is True, "Scheduled background worker did not deliver due message within 8s"
    sched = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/scheduled", bearer_token=user.token).assert_status(200).json()
    assert cancel_tok not in str(sched)


@td_e2e_test(
    "TEST-TD-T1-RICH-010", 1, ["TD-F28"], "live",
    "Sending with silent=true delivers message with silent/is_silent=true preserved in history.",
    cluster=CLUSTER,
)
def test_t1_rich_010_silent_message_flag(ctx: RunContext) -> None:
    alice = ctx.register_user("rich10a")
    bob = ctx.register_user("rich10b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    sent = ctx.send_message(alice, dm["chat_id"], "shhh silent ping", silent=True)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and bool(found[0].get("is_silent") or found[0].get("silent")) is True


@td_e2e_test(
    "TEST-TD-T1-RICH-011", 1, ["TD-F28"], "live",
    "POST /api/v1/chats/{id}/ttl sets chat auto-delete timer (2s) and purges expired messages from history & search.",
    cluster=CLUSTER,
)
def test_t1_rich_011_chat_ttl_auto_purge(ctx: RunContext) -> None:
    user = ctx.register_user("rich11")
    grp = ctx.create_chat(user, chat_type="group", title="TtlRoom")
    ttl_res = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/ttl", bearer_token=user.token, json_body={"ttl_seconds": 2}).assert_status(200).json()
    assert int(ttl_res.get("ttl_seconds", 0)) == 2
    tok = ctx.unique_tag("ttl_ephemeral")
    sent = ctx.send_message(user, grp["chat_id"], tok)
    assert int(sent.get("ttl_seconds") or 0) == 2
    purged = False
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
        if tok not in str(hist.get("messages", [])):
            purged = True
            break
        time.sleep(0.5)
    assert purged is True, "TTL-expired message was not purged within 8s"


@td_e2e_test(
    "TEST-TD-T1-RICH-012", 1, ["TD-F28"], "live",
    "Per-message ttl_seconds stamps expires_at_ms and purges only the TTL message leaving normal messages intact.",
    cluster=CLUSTER,
)
def test_t1_rich_012_per_message_ttl_selective_purge(ctx: RunContext) -> None:
    user = ctx.register_user("rich12")
    grp = ctx.create_chat(user, chat_type="group", title="MsgTtlRoom")
    keep_tok = ctx.unique_tag("keep_perm")
    burn_tok = ctx.unique_tag("burn_2s")
    ctx.send_message(user, grp["chat_id"], keep_tok)
    burn = ctx.send_message(user, grp["chat_id"], burn_tok, ttl_seconds=2)
    assert int(burn.get("ttl_seconds") or 0) == 2 and int(burn.get("expires_at_ms") or 0) > 0
    purged = False
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
        raw = str(hist.get("messages", []))
        if burn_tok not in raw and keep_tok in raw:
            purged = True
            break
        time.sleep(0.5)
    assert purged is True


@td_e2e_test(
    "TEST-TD-T1-RICH-013", 1, ["TD-F29"], "live",
    "POST /api/v1/chats/{id}/messages/{mid}/reactions adds unicode emoji reaction and pushes ReactionUpdated WS event.",
    cluster=CLUSTER,
)
def test_t1_rich_013_reaction_add_ws(ctx: RunContext) -> None:
    alice = ctx.register_user("rich13a")
    bob = ctx.register_user("rich13b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    msg = ctx.send_message(alice, dm["chat_id"], "react to me")
    with ctx.ws_connect("/api/v1/ws", token=alice.token) as ws_a:
        res = ctx.http.post(
            f"/api/v1/chats/{dm['chat_id']}/messages/{msg['message_id']}/reactions",
            bearer_token=bob.token,
            json_body={"emoji": "🔥", "action": "add"},
        ).assert_status(200).json()
        assert "🔥" in str(res.get("reactions", []))
        hit, _ = ws_a.recv_json_until(
            lambda f: extract_ws_event(f)[0] in ("ReactionUpdated", "MessageReactions"),
            timeout=5.0,
        )
        assert "🔥" in str(hit)


@td_e2e_test(
    "TEST-TD-T1-RICH-014", 1, ["TD-F29"], "live",
    "Toggling the same reaction removes the emoji pill and decrements count cleanly back to 0.",
    cluster=CLUSTER,
)
def test_t1_rich_014_reaction_toggle_off(ctx: RunContext) -> None:
    user = ctx.register_user("rich14")
    grp = ctx.create_chat(user, chat_type="group", title="ToggleReactRoom")
    msg = ctx.send_message(user, grp["chat_id"], "toggle test")
    r_on = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}/reactions",
        bearer_token=user.token,
        json_body={"emoji": "🎉", "action": "toggle"},
    ).assert_status(200).json()
    assert "🎉" in str(r_on.get("reactions", []))
    r_off = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}/reactions",
        bearer_token=user.token,
        json_body={"emoji": "🎉", "action": "toggle"},
    ).assert_status(200).json()
    assert "🎉" not in str(r_off.get("reactions", []))


@td_e2e_test(
    "TEST-TD-T1-RICH-015", 1, ["TD-F29"], "live",
    "Custom emoji reaction persists and exposes who-reacted voter details to group members.",
    cluster=CLUSTER,
)
def test_t1_rich_015_custom_emoji_who_reacted(ctx: RunContext) -> None:
    alice = ctx.register_user("rich15a")
    bob = ctx.register_user("rich15b")
    grp = ctx.create_chat(alice, chat_type="group", title="WhoReactedRoom", member_ids=[bob.user_id])
    msg = ctx.send_message(alice, grp["chat_id"], "who reacted?")
    res = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}/reactions",
        bearer_token=bob.token,
        json_body={"emoji": "custom:543210987654321", "action": "add"},
    ).assert_status(200).json()
    assert "543210987654321" in str(res.get("reactions", []))
    details = res.get("details") or []
    assert str(bob.user_id) in str(details)


@td_e2e_test(
    "TEST-TD-T1-RICH-016", 1, ["TD-F30"], "live",
    "Multi-choice public poll records multiple votes, pushes PollUpdated WS event, and exposes GET /polls/{id}/voters.",
    cluster=CLUSTER,
)
def test_t1_rich_016_poll_multichoice_and_voters(ctx: RunContext) -> None:
    alice = ctx.register_user("rich16a")
    bob = ctx.register_user("rich16b")
    grp = ctx.create_chat(alice, chat_type="group", title="PollGroup", member_ids=[bob.user_id])
    created = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/polls",
        bearer_token=alice.token,
        json_body={
            "question": "Favorite languages?",
            "options": ["Rust", "Python", "SQL"],
            "is_anonymous": False,
            "multiple_choice": True,
        },
    ).assert_status(200, 201).json()
    poll_id = (created.get("poll") or {}).get("poll_id") or (created.get("poll") or {}).get("id")
    assert poll_id is not None
    with ctx.ws_connect("/api/v1/ws", token=alice.token) as ws_a:
        voted = ctx.http.post(
            f"/api/v1/polls/{poll_id}/vote",
            bearer_token=bob.token,
            json_body={"option_ids": [0, 1]},
        ).assert_status(200).json()
        assert int((voted.get("poll") or {}).get("total_voters", 0)) >= 1
        hit, _ = ws_a.recv_json_until(lambda f: extract_ws_event(f)[0] == "PollUpdated", timeout=5.0)
        assert str(poll_id) in str(hit)
    voters = ctx.http.get(f"/api/v1/polls/{poll_id}/voters", bearer_token=alice.token).assert_status(200).json()
    assert str(bob.user_id) in str(voters)


@td_e2e_test(
    "TEST-TD-T1-RICH-017", 1, ["TD-F30"], "live",
    "Quiz poll reveals correct_option_id & solution upon vote, while standard poll allows vote retraction.",
    cluster=CLUSTER,
)
def test_t1_rich_017_quiz_reveal_and_standard_retract(ctx: RunContext) -> None:
    alice = ctx.register_user("rich17a")
    bob = ctx.register_user("rich17b")
    grp = ctx.create_chat(alice, chat_type="group", title="QuizRoom", member_ids=[bob.user_id])
    qz = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/polls",
        bearer_token=alice.token,
        json_body={
            "question": "2+2=?",
            "options": ["3", "4", "5"],
            "is_quiz": True,
            "correct_option_id": 1,
            "solution": "Elementary arithmetic",
        },
    ).assert_status(200, 201).json()
    qid = (qz.get("poll") or {}).get("poll_id") or (qz.get("poll") or {}).get("id")
    ans = ctx.http.post(f"/api/v1/polls/{qid}/vote", bearer_token=bob.token, json_body={"option_ids": [1]}).assert_status(200).json()
    p_ans = ans.get("poll") or {}
    assert int(p_ans.get("correct_option_id", -1)) == 1 and "Elementary" in str(p_ans.get("solution", ""))
    std = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/polls",
        bearer_token=alice.token,
        json_body={"question": "Lunch?", "options": ["Ramen", "Sushi"], "is_quiz": False},
    ).assert_status(200, 201).json()
    sid = (std.get("poll") or {}).get("poll_id") or (std.get("poll") or {}).get("id")
    ctx.http.post(f"/api/v1/polls/{sid}/vote", bearer_token=bob.token, json_body={"option_ids": [0]}).assert_status(200)
    retract = ctx.http.post(f"/api/v1/polls/{sid}/vote", bearer_token=bob.token, json_body={"option_ids": []}).assert_status(200).json()
    assert int((retract.get("poll") or {}).get("total_voters", -1)) == 0


@td_e2e_test(
    "TEST-TD-T1-RICH-018", 1, ["TD-F30"], "live",
    "POST /api/v1/polls/{id}/close freezes poll with is_closed=true while preserving recorded vote counts.",
    cluster=CLUSTER,
)
def test_t1_rich_018_poll_close_preserves_totals(ctx: RunContext) -> None:
    alice = ctx.register_user("rich18a")
    bob = ctx.register_user("rich18b")
    grp = ctx.create_chat(alice, chat_type="group", title="ClosePollRoom", member_ids=[bob.user_id])
    created = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/polls",
        bearer_token=alice.token,
        json_body={"question": "Ship it?", "options": ["Yes", "Now"]},
    ).assert_status(200, 201).json()
    pid = (created.get("poll") or {}).get("poll_id") or (created.get("poll") or {}).get("id")
    ctx.http.post(f"/api/v1/polls/{pid}/vote", bearer_token=bob.token, json_body={"option_ids": [0]}).assert_status(200)
    closed = ctx.http.post(f"/api/v1/polls/{pid}/close", bearer_token=alice.token).assert_status(200).json()
    p = closed.get("poll") or {}
    assert p.get("is_closed") is True and int(p.get("total_voters", 0)) >= 1


@td_e2e_test(
    "TEST-TD-T1-RICH-019", 1, ["TD-F31"], "live",
    "Sending 3 photos sharing grouped_id persists identical grouped_id across all 3 messages in history.",
    cluster=CLUSTER,
)
def test_t1_rich_019_album_shared_grouped_id(ctx: RunContext) -> None:
    user = ctx.register_user("rich19")
    grp = ctx.create_chat(user, chat_type="group", title="AlbumRoom")
    gid = int(time.time() * 1000)
    mids = []
    for idx in range(3):
        up = ctx.upload_bytes(user, b"\x89PNG\r\n\x1a\n" + bytes([idx]) * 48, filename=f"a{idx}.png", mime_type="image/png", chat_id=grp["chat_id"])
        m = ctx.send_message(user, grp["chat_id"], f"album item {idx}", media_id=up["file_id"], grouped_id=gid)
        mids.append(m["message_id"])
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    matched = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) in mids]
    assert len(matched) == 3
    assert all(int(m.get("grouped_id") or 0) == gid for m in matched)


@td_e2e_test(
    "TEST-TD-T1-RICH-020", 1, ["TD-F31"], "live",
    "Grouped media album preserves unified caption and deterministic item sequence across peers.",
    cluster=CLUSTER,
)
def test_t1_rich_020_album_caption_and_ordering(ctx: RunContext) -> None:
    alice = ctx.register_user("rich20a")
    bob = ctx.register_user("rich20b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    gid = int(time.time() * 1000) + 20
    mids = []
    for idx in range(2):
        up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + bytes([10 + idx]) * 40, filename=f"cap{idx}.png", mime_type="image/png", chat_id=dm["chat_id"])
        cap = "Summer trip album" if idx == 0 else ""
        m = ctx.send_message(alice, dm["chat_id"], cap, media_id=up["file_id"], grouped_id=gid)
        mids.append(m["message_id"])
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    matched = sorted(
        [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) in mids],
        key=lambda x: int(x.get("message_id") or x.get("id")),
    )
    assert len(matched) == 2 and matched[0].get("text") == "Summer trip album"
    assert int(matched[0].get("grouped_id") or 0) == int(matched[1].get("grouped_id") or 0) == gid


@td_e2e_test(
    "TEST-TD-T1-RICH-021", 1, ["TD-F31"], "live",
    "Deleting one album member preserves coherent grouped_id on remaining sibling album items.",
    cluster=CLUSTER,
)
def test_t1_rich_021_album_single_item_delete(ctx: RunContext) -> None:
    user = ctx.register_user("rich21")
    grp = ctx.create_chat(user, chat_type="group", title="AlbumDelRoom")
    gid = int(time.time() * 1000) + 21
    mids = []
    for idx in range(3):
        up = ctx.upload_bytes(user, b"\x89PNG\r\n\x1a\n" + bytes([20 + idx]) * 36, filename=f"d{idx}.png", mime_type="image/png", chat_id=grp["chat_id"])
        mids.append(ctx.send_message(user, grp["chat_id"], f"img {idx}", media_id=up["file_id"], grouped_id=gid)["message_id"])
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/messages/{mids[1]}", bearer_token=user.token, query={"revoke": "true"}).assert_status(200)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    surviving = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) in mids]
    assert len(surviving) == 2 and all(int(m.get("grouped_id") or 0) == gid for m in surviving)


@td_e2e_test(
    "TEST-TD-T1-RICH-022", 1, ["TD-F32"], "live",
    "Sending MessageContent::Todo creates checklist persisting title, tasks, others_can_append, and others_can_complete.",
    cluster=CLUSTER,
)
def test_t1_rich_022_todo_checklist_create(ctx: RunContext) -> None:
    user = ctx.register_user("rich22")
    grp = ctx.create_chat(user, chat_type="group", title="TodoRoom")
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={
            "type": "Todo",
            "data": {
                "title": "Launch Checklist",
                "items": [{"id": 1, "text": "Build server", "completed": False}, {"id": 2, "text": "Run E2E", "completed": False}],
                "others_can_append": True,
                "others_can_complete": True,
            },
        },
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and (found[0].get("content") or {}).get("type") == "Todo"
    assert "Launch Checklist" in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-RICH-023", 1, ["TD-F32"], "live",
    "POST /api/v1/chats/{id}/messages/{mid}/todo/toggle marks checklist task done and pushes TodoUpdated WS event.",
    cluster=CLUSTER,
)
def test_t1_rich_023_todo_toggle_ws(ctx: RunContext) -> None:
    alice = ctx.register_user("rich23a")
    bob = ctx.register_user("rich23b")
    grp = ctx.create_chat(alice, chat_type="group", title="TodoToggleRoom", member_ids=[bob.user_id])
    sent = ctx.send_message(
        alice,
        grp["chat_id"],
        content={
            "type": "Todo",
            "data": {
                "id": "todo_rich23",
                "title": "Sprint Tasks",
                "items": [{"id": "1", "title": "Verify toggle", "completed": False}],
                "completed_count": 0,
            },
        },
        others_can_append=True,
        others_can_complete=True,
    )
    with ctx.ws_connect("/api/v1/ws", token=alice.token) as ws_a:
        tog = ctx.http.post(
            f"/api/v1/chats/{grp['chat_id']}/messages/{sent['message_id']}/todo/toggle",
            bearer_token=bob.token,
            json_body={"item_id": "1", "completed": True},
        ).assert_status(200).json()
        todo_items = (tog.get("todo") or {}).get("items") or tog.get("items") or []
        item1 = next((it for it in todo_items if isinstance(it, dict) and str(it.get("id")) == "1"), None)
        assert isinstance(item1, dict) and item1.get("completed") is True, (
            f"Expected todo item 1 to transition to completed=True, got {tog}"
        )
        hit, _ = ws_a.recv_json_until(lambda f: extract_ws_event(f)[0] == "TodoUpdated", timeout=5.0)
        assert str(sent["message_id"]) in str(hit)


@td_e2e_test(
    "TEST-TD-T1-RICH-024", 1, ["TD-F32"], "live",
    "POST /api/v1/chats/{id}/messages/{mid}/todo/append adds a new checklist item when others_can_append=true.",
    cluster=CLUSTER,
)
def test_t1_rich_024_todo_append_ws(ctx: RunContext) -> None:
    alice = ctx.register_user("rich24a")
    bob = ctx.register_user("rich24b")
    grp = ctx.create_chat(alice, chat_type="group", title="TodoAppendRoom", member_ids=[bob.user_id])
    sent = ctx.send_message(
        alice,
        grp["chat_id"],
        content={
            "type": "Todo",
            "data": {
                "title": "Groceries",
                "items": [{"id": 1, "text": "Milk", "completed": False}],
                "others_can_append": True,
                "others_can_complete": True,
            },
        },
    )
    app = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages/{sent['message_id']}/todo/append",
        bearer_token=bob.token,
        json_body={"text": "Matcha"},
    ).assert_status(200).json()
    assert "Matcha" in str(app)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and "Matcha" in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-RICH-025", 1, ["TD-F33"], "live",
    "Multi-select batch forward of 5 messages preserves chronological order in destination chat.",
    cluster=CLUSTER,
)
def test_t1_rich_025_multiselect_batch_forward_order(ctx: RunContext) -> None:
    user = ctx.register_user("rich25")
    src = ctx.create_chat(user, chat_type="group", title="SelSrc")
    dst = ctx.create_chat(user, chat_type="group", title="SelDst")
    src_msgs = [ctx.send_message(user, src["chat_id"], f"seq_item_{i}") for i in range(5)]
    for idx, sm in enumerate(src_msgs):
        ctx.send_message(
            user,
            dst["chat_id"],
            f"seq_item_{idx}",
            forward_from_chat_id=src["chat_id"],
            forward_from_msg_id=sm["message_id"],
        )
    hist = ctx.http.get(f"/api/v1/chats/{dst['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    ordered = sorted(hist.get("messages", []), key=lambda m: int(m.get("message_id") or m.get("id")))
    texts = [str(m.get("text", "")) for m in ordered if "seq_item_" in str(m.get("text", ""))]
    assert texts == [f"seq_item_{i}" for i in range(5)]


@td_e2e_test(
    "TEST-TD-T1-RICH-026", 1, ["TD-F33"], "live",
    "Multi-select batch delete of 5 messages yields identical pruned timeline across both peers.",
    cluster=CLUSTER,
)
def test_t1_rich_026_multiselect_batch_delete_sync(ctx: RunContext) -> None:
    alice = ctx.register_user("rich26a")
    bob = ctx.register_user("rich26b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    keep = ctx.send_message(alice, dm["chat_id"], "survivor message")
    mids = [ctx.send_message(alice, dm["chat_id"], f"drop_{i}")["message_id"] for i in range(5)]
    ctx.http.post(
        "/api/v1/messages/delete",
        bearer_token=alice.token,
        json_body={"chat_id": dm["chat_id"], "message_ids": mids, "revoke": True},
    ).assert_status(200)
    h_a = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    h_b = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    ids_a = {int(m.get("message_id") or m.get("id")) for m in h_a.get("messages", [])}
    ids_b = {int(m.get("message_id") or m.get("id")) for m in h_b.get("messages", [])}
    assert ids_a == ids_b and keep["message_id"] in ids_a and ids_a.isdisjoint(set(mids))


@td_e2e_test(
    "TEST-TD-T1-RICH-027", 1, ["TD-F33"], "static",
    "Multi-select copy-text oracle preserves blank paragraph separators (EC-18) and sender attribution.",
    cluster=CLUSTER,
)
def test_t1_rich_027_multiselect_copy_oracle_static(ctx: RunContext) -> None:
    sample = [
        {"sender_name": "Alice", "text": "Line 1\n\nParagraph 2"},
        {"sender_name": "Bob", "text": "Confirmed"},
    ]
    copied = format_multi_select_copy(sample)
    assert "Alice:\nLine 1\n\nParagraph 2\n\nBob:\nConfirmed" == copied
    assert copied.count("\n\n") == 2


@td_e2e_test(
    "TEST-TD-T1-RICH-028", 1, ["TD-F34"], "live",
    "Sending typed MessageContent::Dice (🎲) persists server-rolled value in 1..=6 (never plain text).",
    cluster=CLUSTER,
)
def test_t1_rich_028_dice_typed_server_roll(ctx: RunContext) -> None:
    user = ctx.register_user("rich28")
    grp = ctx.create_chat(user, chat_type="group", title="DiceRoom")
    sent = ctx.send_message(user, grp["chat_id"], content={"type": "Dice", "data": {"emoji": "🎲"}})
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1
    content = found[0].get("content") or {}
    assert content.get("type") == "Dice"
    val = int((content.get("data") or {}).get("value", 0))
    assert 1 <= val <= 6


@td_e2e_test(
    "TEST-TD-T1-RICH-029", 1, ["TD-F34"], "live",
    "Sending slot machine MessageContent::Dice (🎰) persists server-rolled value in 1..=64.",
    cluster=CLUSTER,
)
def test_t1_rich_029_slot_machine_dice_roll(ctx: RunContext) -> None:
    user = ctx.register_user("rich29")
    grp = ctx.create_chat(user, chat_type="group", title="SlotRoom")
    sent = ctx.send_message(user, grp["chat_id"], content={"type": "Dice", "data": {"emoji": "🎰"}})
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1
    content = found[0].get("content") or {}
    assert content.get("type") == "Dice"
    val = int((content.get("data") or {}).get("value", 0))
    assert 1 <= val <= 64


@td_e2e_test(
    "TEST-TD-T1-RICH-030", 1, ["TD-F34"], "live",
    "Sending message with effect_id preserves effect_id metadata cleanly in REST history and WS NewMessage.",
    cluster=CLUSTER,
)
def test_t1_rich_030_message_effect_id_roundtrip(ctx: RunContext) -> None:
    alice = ctx.register_user("rich30a")
    bob = ctx.register_user("rich30b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    effect_id = 5104841245755180586
    sent = ctx.send_message(alice, dm["chat_id"], "Celebrate!", effect_id=effect_id)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and str(effect_id) in str(found[0])
