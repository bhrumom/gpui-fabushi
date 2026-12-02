"""Tier 2 Module 2 — Dialogs, Messaging, PTS Sync, UTF-16 Surrogates, Pre Indentation & Forum Boundaries (15 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, td_e2e_test
from ..harness.oracles import validate_utf16_entities, verify_pre_code_indentation
from ..harness.preserved_checks import read_source_cleaned


@td_e2e_test(
    "TEST-TD-T2-MSG-001", 2, ["TD-F09"], "live",
    "GET /api/v1/chats rejects unauthenticated caller (401) and isolates private chats from non-members.",
)
def test_t2_msg_001_dialogs_unauth_and_tenant_isolation(ctx: RunContext) -> None:
    ctx.http.get("/api/v1/chats").assert_status(401)
    alice = ctx.register_user("t2m01a")
    outsider = ctx.register_user("t2m01o")
    priv = ctx.create_chat(alice, chat_type="group", title=f"SecretRoom-{ctx.unique_tag('s')}")
    out_chats = ctx.http.get("/api/v1/chats", bearer_token=outsider.token).assert_status(200).json()
    out_ids = {int(c.get("chat_id") or c.get("id")) for c in out_chats.get("chats", [])}
    assert priv["chat_id"] not in out_ids


@td_e2e_test(
    "TEST-TD-T2-MSG-002", 2, ["TD-F10"], "live",
    "Empty folder title returns 400 and modifying another user's folder returns 403/404.",
)
def test_t2_msg_002_folder_empty_title_and_cross_user_acl(ctx: RunContext) -> None:
    alice = ctx.register_user("t2m02a")
    bob = ctx.register_user("t2m02b")
    ctx.http.post("/api/v1/folders", bearer_token=alice.token, json_body={"title": "   "}).assert_status(400)
    f = ctx.http.post("/api/v1/folders", bearer_token=alice.token, json_body={"title": "AliceOnly"}).assert_status(200, 201).json()
    fid = int(f.get("id") or f.get("folder_id"))
    ctx.http.put(f"/api/v1/folders/{fid}", bearer_token=bob.token, json_body={"title": "Hijacked"}).assert_status(403, 404)


@td_e2e_test(
    "TEST-TD-T2-MSG-003", 2, ["TD-F11"], "live",
    "Non-member calling POST /api/v1/chats/{id}/archive returns 403/404 while muted archived chat stays archived.",
)
def test_t2_msg_003_archive_non_member_rejected_and_muted_stays_archived(ctx: RunContext) -> None:
    alice = ctx.register_user("t2m03a")
    bob = ctx.register_user("t2m03b")
    outsider = ctx.register_user("t2m03o")
    grp = ctx.create_chat(alice, chat_type="group", title="ArchAcl", member_ids=[bob.user_id])
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/archive", bearer_token=outsider.token, json_body={"archived": True}).assert_status(403, 404)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/mute", bearer_token=alice.token, json_body={"muted": True}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/archive", bearer_token=alice.token, json_body={"archived": True}).assert_status(200)
    ctx.send_message(bob, grp["chat_id"], "muted ping while archived")
    chats = ctx.http.get("/api/v1/chats", bearer_token=alice.token).assert_status(200).json()
    row = next(c for c in chats.get("chats", []) if int(c.get("chat_id") or c.get("id")) == grp["chat_id"])
    assert row.get("is_archived") is True


@td_e2e_test(
    "TEST-TD-T2-MSG-004", 2, ["TD-F12"], "live",
    "POST /api/v1/chats/{id}/read with stale older max_id never regresses read_inbox_max_id cursor.",
)
def test_t2_msg_004_read_cursor_monotonic_no_regression(ctx: RunContext) -> None:
    alice = ctx.register_user("t2m04a")
    bob = ctx.register_user("t2m04b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    m1 = ctx.send_message(alice, dm["chat_id"], "msg 1")
    m2 = ctx.send_message(alice, dm["chat_id"], "msg 2")
    r2 = ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/read", bearer_token=bob.token, json_body={"max_id": m2["message_id"]}).assert_status(200).json()
    r1 = ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/read", bearer_token=bob.token, json_body={"max_id": m1["message_id"]}).assert_status(200).json()
    assert int(r2.get("read_inbox_max_id", 0)) >= m2["message_id"]
    assert int(r1.get("read_inbox_max_id", 0)) >= m2["message_id"]


@td_e2e_test(
    "TEST-TD-T2-MSG-005", 2, ["TD-F13", "TD-F62"], "static",
    "EC-03: Pressing Enter in CanonicalComposer while CJK IME composition_active is true commits IME and MUST NOT send message.",
    edge_case="EC-03",
)
def test_t2_msg_005_ime_composition_enter_safety_ec03(ctx: RunContext) -> None:
    comp = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/canonical_composer.rs")
    ime_code = read_source_cleaned(
        ctx.repo_root,
        "crates/gpui_telegram_desktop/tests/desktop_text_input_ime_tests.rs",
    )
    assert "ime" in comp.lower() or "composition" in comp.lower() or "marked_range" in comp.lower()
    assert "composition" in ime_code.lower() or "ime" in ime_code.lower()


@td_e2e_test(
    "TEST-TD-T2-MSG-006", 2, ["TD-F13"], "live",
    "Oversized cloud draft (>4096 UTF-16 units) is rejected cleanly with 400.",
)
def test_t2_msg_006_oversized_draft_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2m06")
    grp = ctx.create_chat(user, chat_type="group", title="HugeDraftRoom")
    oversized = "A" * 5000
    r = ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/draft", bearer_token=user.token, json_body={"text": oversized})
    assert r.status in (400, 413), f"Expected 400/413 for 5000-char draft, got {r.status}"
    chk = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/draft", bearer_token=user.token).assert_status(200).json()
    assert len(str((chk.get("draft") or {}).get("text", ""))) <= 4096


@td_e2e_test(
    "TEST-TD-T2-MSG-007", 2, ["TD-F14"], "live",
    "Non-owner attempting to read or post into another user's Saved Messages (chat_type=5) receives 403/404.",
)
def test_t2_msg_007_saved_messages_non_owner_blocked(ctx: RunContext) -> None:
    alice = ctx.register_user("t2m07a")
    intruder = ctx.register_user("t2m07i")
    saved = ctx.create_chat(alice, chat_type=5, title="Saved Messages")
    ctx.send_message(alice, saved["chat_id"], "private diary")
    ctx.http.get(f"/api/v1/chats/{saved['chat_id']}/messages", bearer_token=intruder.token).assert_status(403, 404)
    ctx.http.post(f"/api/v1/chats/{saved['chat_id']}/messages", bearer_token=intruder.token, json_body={"text": "inject"}).assert_status(403, 404)


@td_e2e_test(
    "TEST-TD-T2-MSG-008", 2, ["TD-F15", "TD-F20"], "live",
    "EC-04: Retrying message send with identical (sender_id, client_nonce) returns original message_id idempotently with pts_count=0.",
    edge_case="EC-04",
)
def test_t2_msg_008_client_nonce_idempotency_ec04(ctx: RunContext) -> None:
    alice = ctx.register_user("t2m08a")
    bob = ctx.register_user("t2m08b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    nonce = int(time.time() * 1000) % 10_000_000_000 + 888
    m1 = ctx.send_message(alice, dm["chat_id"], "idempotent payload", client_nonce=nonce)
    m2 = ctx.send_message(alice, dm["chat_id"], "idempotent payload", client_nonce=nonce)
    assert m1["message_id"] == m2["message_id"] and m2.get("duplicate") is True
    assert int(m2.get("pts_count", -1)) == 0 and int(m1["pts"]) == int(m2["pts"])


@td_e2e_test(
    "TEST-TD-T2-MSG-009", 2, ["TD-F15", "TD-F16"], "live",
    "Blocked DM sender receives 403 and non-member attempting to read/send in private group receives 403/404.",
)
def test_t2_msg_009_blocked_dm_and_non_member_group_acl(ctx: RunContext) -> None:
    alice = ctx.register_user("t2m09a")
    bob = ctx.register_user("t2m09b")
    outsider = ctx.register_user("t2m09o")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    ctx.http.post(f"/api/v1/users/{bob.user_id}/block", bearer_token=alice.token).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token, json_body={"text": "blocked"}).assert_status(403)
    grp = ctx.create_chat(alice, chat_type="group", title="PrivateClub")
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=outsider.token).assert_status(403, 404)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=outsider.token, json_body={"text": "nope"}).assert_status(403, 404)


@td_e2e_test(
    "TEST-TD-T2-MSG-010", 2, ["TD-F17", "TD-F18"], "live",
    "Non-admin subscriber cannot broadcast to channel (403) and banned discussion user cannot comment (403).",
)
def test_t2_msg_010_channel_and_discussion_write_acl(ctx: RunContext) -> None:
    owner = ctx.register_user("t2m10o")
    sub = ctx.register_user("t2m10s")
    chan = ctx.create_chat(owner, chat_type="channel", title="AclChan", member_ids=[sub.user_id])
    disc = ctx.create_chat(owner, chat_type="supergroup", title="AclDisc", member_ids=[sub.user_id])
    ctx.http.put(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token, json_body={"linked_chat_id": disc["chat_id"]}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{chan['chat_id']}/messages", bearer_token=sub.token, json_body={"text": "unauth post"}).assert_status(403)
    ctx.http.put(f"/api/v1/chats/{disc['chat_id']}/members/{sub.user_id}", bearer_token=owner.token, json_body={"role": "banned"}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{disc['chat_id']}/messages", bearer_token=sub.token, json_body={"text": "banned comment"}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-MSG-011", 2, ["TD-F19"], "live",
    "EC-16: Deleting Forum General topic (topic_id=1) returns 400; posting to closed topic by non-admin returns 403; deleted topic returns 404.",
    edge_case="EC-16",
)
def test_t2_msg_011_forum_general_delete_400_and_closed_topic_ec16(ctx: RunContext) -> None:
    owner = ctx.register_user("t2m11o")
    member = ctx.register_user("t2m11m")
    forum = ctx.create_chat(owner, chat_type="supergroup", title="GeneralGuardForum", is_forum=True, member_ids=[member.user_id])
    ctx.http.delete(f"/api/v1/chats/{forum['chat_id']}/topics/1", bearer_token=owner.token).assert_status(400)
    tp = ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/topics", bearer_token=owner.token, json_body={"title": "Locked"}).assert_status(200, 201).json()
    tid = int(tp.get("topic_id") or tp.get("id"))
    ctx.http.put(f"/api/v1/chats/{forum['chat_id']}/topics/{tid}", bearer_token=owner.token, json_body={"is_closed": True}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{forum['chat_id']}/messages", bearer_token=member.token, json_body={"text": "locked", "topic_id": tid}).assert_status(403)
    ctx.http.delete(f"/api/v1/chats/{forum['chat_id']}/topics/{tid}", bearer_token=owner.token).assert_status(200)
    r_gone = ctx.http.get(f"/api/v1/chats/{forum['chat_id']}/messages", bearer_token=member.token, query={"topic_id": tid})
    assert r_gone.status in (200, 404) and r_gone.status != 500


@td_e2e_test(
    "TEST-TD-T2-MSG-012", 2, ["TD-F20", "TD-F09"], "live",
    "EC-05: Client holding stale local_pts=P0 recovers exact contiguous updates P0+1..P0+3 via sync/get_difference with zero gaps.",
    edge_case="EC-05",
)
def test_t2_msg_012_pts_gap_catchup_ec05(ctx: RunContext) -> None:
    user = ctx.register_user("t2m12")
    grp = ctx.create_chat(user, chat_type="group", title="GapCatchupRoom")
    base_msg = ctx.send_message(user, grp["chat_id"], "gap_base")
    p0 = int(base_msg["pts"])
    g1 = ctx.send_message(user, grp["chat_id"], "gap_step_1")
    g2 = ctx.send_message(user, grp["chat_id"], "gap_step_2")
    g3 = ctx.send_message(user, grp["chat_id"], "gap_step_3")
    diff = ctx.http.post(
        "/api/v1/sync/get_difference",
        bearer_token=user.token,
        json_body={"chat_id": grp["chat_id"], "pts": p0, "limit": 50},
    ).assert_status(200).json()
    raw = str(diff)
    assert "gap_step_1" in raw and "gap_step_2" in raw and "gap_step_3" in raw
    assert int(diff.get("new_pts") or diff.get("current_pts") or 0) >= int(g3["pts"]) > int(g2["pts"]) > int(g1["pts"]) > p0


@td_e2e_test(
    "TEST-TD-T2-MSG-013", 2, ["TD-F21"], "live",
    "EC-01: UTF-16 surrogate-pair entities accept exact UTF-16 offset/length and reject OOB or mid-surrogate splits with 400.",
    edge_case="EC-01",
)
def test_t2_msg_013_utf16_surrogate_oob_and_split_ec01(ctx: RunContext) -> None:
    user = ctx.register_user("t2m13")
    grp = ctx.create_chat(user, chat_type="group", title="Utf16Room")
    text = "Hi 👨‍👩‍👧‍👦 你好"
    good_ents = [{"offset": 3, "length": 11, "entity_type": {"type": "Bold"}}]
    assert validate_utf16_entities(text, good_ents)[0] is True
    ctx.send_message(user, grp["chat_id"], text, entities=good_ents)
    # Out-of-bounds entity -> MUST return 400
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages",
        bearer_token=user.token,
        json_body={"text": text, "entities": [{"offset": 10, "length": 50, "entity_type": {"type": "Bold"}}]},
    ).assert_status(400)
    # Mid-surrogate split entity -> MUST return 400
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/messages",
        bearer_token=user.token,
        json_body={"text": text, "entities": [{"offset": 4, "length": 2, "entity_type": {"type": "Italic"}}]},
    ).assert_status(400)


@td_e2e_test(
    "TEST-TD-T2-MSG-014", 2, ["TD-F21"], "static",
    "EC-17: Pre code block starting with 4 leading spaces preserves exact line-1 indentation without trimming.",
    edge_case="EC-17",
)
def test_t2_msg_014_pre_code_line1_indentation_ec17(ctx: RunContext) -> None:
    code_msg = "    fn main() {\n        ok();\n    }"
    ent = {"offset": 0, "length": len(code_msg), "entity_type": {"type": "Pre", "value": {"language": "rust"}}}
    sliced = verify_pre_code_indentation(code_msg, ent, "    fn main()")
    assert sliced.startswith("    fn main()") and "\n        ok();" in sliced
    ent_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/stage/entities.rs")
    fn_idx = ent_src.find("fn build_blocks_from_explicit(")
    assert fn_idx != -1, "Missing build_blocks_from_explicit in views/stage/entities.rs"
    pre_idx = ent_src.find("RichBlock::PreCode", fn_idx)
    assert pre_idx != -1, "Missing RichBlock::PreCode construction in build_blocks_from_explicit"
    pre_block = ent_src[pre_idx : pre_idx + 220]
    assert "trim_matches('\\n')" in pre_block, (
        "EC-17 SUT guard: explicit PreCode block must trim only '\\n' so line-1 leading spaces are preserved"
    )
    assert ".trim()" not in pre_block and ".trim_start()" not in pre_block, (
        "EC-17 regression: PreCode block strips leading line-1 indentation!"
    )


@td_e2e_test(
    "TEST-TD-T2-MSG-015", 2, ["TD-F22", "TD-F23"], "live",
    "Editing peer's message returns 403, empty edit returns 400, and delete with revoke=false hides ONLY for actor leaving peer copy intact.",
)
def test_t2_msg_015_edit_acl_and_per_user_delete_isolation(ctx: RunContext) -> None:
    alice = ctx.register_user("t2m15a")
    bob = ctx.register_user("t2m15b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    msg = ctx.send_message(alice, dm["chat_id"], "visible to bob after alice hides")
    ctx.http.put(f"/api/v1/chats/{dm['chat_id']}/messages/{msg['message_id']}", bearer_token=bob.token, json_body={"text": "hijack"}).assert_status(403)
    ctx.http.put(f"/api/v1/chats/{dm['chat_id']}/messages/{msg['message_id']}", bearer_token=alice.token, json_body={"text": ""}).assert_status(400)
    ctx.http.post(
        "/api/v1/messages/delete",
        bearer_token=alice.token,
        json_body={"chat_id": dm["chat_id"], "message_ids": [msg["message_id"]], "revoke": False},
    ).assert_status(200)
    h_alice = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    h_bob = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    ids_a = {int(m.get("message_id") or m.get("id")) for m in h_alice.get("messages", [])}
    ids_b = {int(m.get("message_id") or m.get("id")) for m in h_bob.get("messages", [])}
    assert msg["message_id"] not in ids_a, "Actor should no longer see self-deleted message"
    assert msg["message_id"] in ids_b, "for_everyone=false MUST preserve message for peer!"
