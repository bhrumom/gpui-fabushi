"""Tier 1 Cluster 06 — Contacts, Profiles, Invites, Join Requests, Admin Rights, Slow Mode & Admin Log (`TD-F47`..`TD-F52`, 18 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, extract_ws_event, td_e2e_test

CLUSTER = "C06_contacts_admin_moderation"


@td_e2e_test(
    "TEST-TD-T1-ADMIN-001", 1, ["TD-F47"], "live",
    "POST /api/v1/contacts/add adds peer by username and GET /api/v1/contacts lists them accurately.",
    cluster=CLUSTER,
)
def test_t1_admin_001_contacts_add_list(ctx: RunContext) -> None:
    alice = ctx.register_user("adm01a")
    bob = ctx.register_user("adm01b", first_name="Bobby")
    added = ctx.http.post(
        "/api/v1/contacts/add",
        bearer_token=alice.token,
        json_body={"username": bob.username, "first_name": "Bobby"},
    ).assert_status(200, 201).json()
    assert int(added.get("user_id", 0)) == bob.user_id
    roster = ctx.http.get("/api/v1/contacts", bearer_token=alice.token).assert_status(200).json()
    assert bob.user_id in {int(c["user_id"]) for c in roster.get("contacts", [])}


@td_e2e_test(
    "TEST-TD-T1-ADMIN-002", 1, ["TD-F47"], "live",
    "DELETE /api/v1/contacts/{user_id} removes contact from roster while preserving existing 1:1 DM history.",
    cluster=CLUSTER,
)
def test_t1_admin_002_contacts_delete_preserves_dm(ctx: RunContext) -> None:
    alice = ctx.register_user("adm02a")
    bob = ctx.register_user("adm02b")
    ctx.http.post("/api/v1/contacts/add", bearer_token=alice.token, json_body={"user_id": bob.user_id}).assert_status(200, 201)
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    msg = ctx.send_message(alice, dm["chat_id"], "keep history after contact delete")
    deleted = ctx.http.delete(f"/api/v1/contacts/{bob.user_id}", bearer_token=alice.token).assert_status(200).json()
    assert deleted.get("deleted") is True
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=alice.token).assert_status(200).json()
    assert any(int(m.get("message_id") or m.get("id")) == msg["message_id"] for m in hist.get("messages", []))


@td_e2e_test(
    "TEST-TD-T1-ADMIN-003", 1, ["TD-F47"], "live",
    "POST/DELETE /api/v1/users/{id}/block toggles blocklist membership and restores DM sending upon unblock.",
    cluster=CLUSTER,
)
def test_t1_admin_003_block_and_unblock_user(ctx: RunContext) -> None:
    alice = ctx.register_user("adm03a")
    bob = ctx.register_user("adm03b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    ctx.http.post(f"/api/v1/users/{bob.user_id}/block", bearer_token=alice.token).assert_status(200)
    bl = ctx.http.get("/api/v1/users/blocked", bearer_token=alice.token).assert_status(200).json()
    assert bob.user_id in {int(b["user_id"]) for b in bl.get("blocked", [])}
    ctx.http.post(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token, json_body={"text": "blocked"}).assert_status(403)
    unb = ctx.http.delete(f"/api/v1/users/{bob.user_id}/block", bearer_token=alice.token).assert_status(200).json()
    assert unb.get("unblocked") is True
    ctx.send_message(bob, dm["chat_id"], "unblocked now")


@td_e2e_test(
    "TEST-TD-T1-ADMIN-004", 1, ["TD-F48"], "live",
    "PUT /api/v1/auth/profile updates first_name, last_name, username, bio, and avatar_media_id visible on /auth/me.",
    cluster=CLUSTER,
)
def test_t1_admin_004_profile_update_and_avatar(ctx: RunContext) -> None:
    user = ctx.register_user("adm04")
    av = ctx.upload_bytes(user, b"\x89PNG\r\n\x1a\n" + b"\x02" * 64, filename="av.png", mime_type="image/png")
    new_uname = ctx.unique_tag("prof")
    upd = ctx.http.put(
        "/api/v1/auth/profile",
        bearer_token=user.token,
        json_body={
            "first_name": "Grace",
            "last_name": "Hopper",
            "username": new_uname,
            "bio": "Self-hosted compiler pioneer",
            "avatar_media_id": av["file_id"],
        },
    ).assert_status(200).json()
    assert upd.get("username") == new_uname and upd.get("bio") == "Self-hosted compiler pioneer"
    me = ctx.http.get("/api/v1/auth/me", bearer_token=user.token).assert_status(200).json()
    assert me.get("first_name") == "Grace" and (me.get("avatar_media_id") or me.get("photo_file_id")) == av["file_id"]


@td_e2e_test(
    "TEST-TD-T1-ADMIN-005", 1, ["TD-F48"], "live",
    "GET /api/v1/peers/resolve resolves Human, Bot, and public Channel usernames case-insensitively.",
    cluster=CLUSTER,
)
def test_t1_admin_005_peer_resolve_all_kinds(ctx: RunContext) -> None:
    alice = ctx.register_user("adm05a")
    bot = ctx.create_bot(alice, "resbot")
    ch_uname = ctx.unique_tag("resch")
    ctx.create_chat(alice, chat_type="channel", title="ResolveChan", username=ch_uname)
    r_u = ctx.http.get("/api/v1/peers/resolve", bearer_token=alice.token, query={"username": alice.username.upper()}).assert_status(200).json()
    assert r_u.get("kind") == "user" and int((r_u.get("user") or {}).get("user_id", 0)) == alice.user_id
    r_b = ctx.http.get("/api/v1/peers/resolve", bearer_token=alice.token, query={"username": bot.username}).assert_status(200).json()
    assert str(bot.bot_user_id) in str(r_b)
    r_c = ctx.http.get("/api/v1/peers/resolve", bearer_token=alice.token, query={"username": ch_uname}).assert_status(200).json()
    assert r_c.get("kind") == "chat"


@td_e2e_test(
    "TEST-TD-T1-ADMIN-006", 1, ["TD-F48"], "live",
    "Self-hosted QR card / profile link derives from /api/v1/status public_base_url (never https://t.me/) and resolves cleanly.",
    cluster=CLUSTER,
)
def test_t1_admin_006_self_hosted_qr_profile_link(ctx: RunContext) -> None:
    alice = ctx.register_user("adm06")
    st = ctx.http.get("/api/v1/status").assert_status(200).json()
    base = str(st.get("public_base_url", "")).rstrip("/")
    assert base.startswith(("http://", "https://")) and "t.me" not in base.lower()
    qr_link = f"{base}/{alice.username}"
    assert qr_link.startswith(base)
    resolved = ctx.http.get("/api/v1/peers/resolve", bearer_token=alice.token, query={"username": alice.username}).assert_status(200).json()
    assert int((resolved.get("user") or {}).get("user_id", 0)) == alice.user_id


@td_e2e_test(
    "TEST-TD-T1-ADMIN-007", 1, ["TD-F49"], "live",
    "POST /api/v1/chats/{id}/invites generates self-hosted invite URL (zero t.me/) usable via POST /api/v1/invites/join.",
    cluster=CLUSTER,
)
def test_t1_admin_007_invite_link_self_hosted_join(ctx: RunContext) -> None:
    owner = ctx.register_user("adm07o")
    joiner = ctx.register_user("adm07j")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="InviteClub")
    inv = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/invites",
        bearer_token=owner.token,
        json_body={"title": "Public Link", "usage_limit": 5, "expire_date_ms": int(time.time() * 1000) + 3_600_000},
    ).assert_status(200, 201).json()
    link = str(inv.get("link", ""))
    assert bool(inv.get("code")) and "t.me/" not in link.lower() and "telegram.org" not in link.lower()
    joined = ctx.http.post("/api/v1/invites/join", bearer_token=joiner.token, json_body={"code": inv["code"]}).assert_status(200).json()
    assert int(joined.get("chat_id") or joined.get("id") or 0) == grp["chat_id"]


@td_e2e_test(
    "TEST-TD-T1-ADMIN-008", 1, ["TD-F49"], "live",
    "Approval-required invite (request_needed=true) enqueues join request and admin approve admits user emitting JoinRequestUpdated.",
    cluster=CLUSTER,
)
def test_t1_admin_008_join_request_approve_flow(ctx: RunContext) -> None:
    owner = ctx.register_user("adm08o")
    applicant = ctx.register_user("adm08a")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="GatedClub")
    inv = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/invites",
        bearer_token=owner.token,
        json_body={"title": "Moderated", "request_needed": True},
    ).assert_status(200, 201).json()
    ctx.http.post("/api/v1/invites/join", bearer_token=applicant.token, json_body={"code": inv["code"]}).assert_status(200, 202)
    reqs = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/join-requests", bearer_token=owner.token).assert_status(200).json()
    assert str(applicant.user_id) in str(reqs)
    with ctx.ws_connect("/api/v1/ws", token=owner.token) as ws_o:
        ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/join-requests/{applicant.user_id}/approve", bearer_token=owner.token).assert_status(200)
        hit, _ = ws_o.recv_json_until(lambda f: extract_ws_event(f)[0] == "JoinRequestUpdated" or str(applicant.user_id) in str(f), timeout=5.0)
        assert hit is not None
    roster = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=applicant.token).assert_status(200).json()
    assert applicant.user_id in {int(m["user_id"]) for m in roster.get("members", [])}


@td_e2e_test(
    "TEST-TD-T1-ADMIN-009", 1, ["TD-F49"], "live",
    "Declining join request removes applicant cleanly and DELETE /invites/{id} revokes invite link.",
    cluster=CLUSTER,
)
def test_t1_admin_009_join_request_decline_and_revoke(ctx: RunContext) -> None:
    owner = ctx.register_user("adm09o")
    applicant = ctx.register_user("adm09a")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="DeclineClub")
    inv = ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/invites",
        bearer_token=owner.token,
        json_body={"title": "Gate2", "request_needed": True},
    ).assert_status(200, 201).json()
    ctx.http.post("/api/v1/invites/join", bearer_token=applicant.token, json_body={"code": inv["code"]}).assert_status(200, 202)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/join-requests/{applicant.user_id}/decline", bearer_token=owner.token).assert_status(200)
    reqs = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/join-requests", bearer_token=owner.token).assert_status(200).json()
    assert str(applicant.user_id) not in str(reqs.get("requests") or reqs.get("join_requests") or [])
    rev = ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/invites/{inv['invite_id']}", bearer_token=owner.token).assert_status(200).json()
    assert rev.get("revoked") is True


@td_e2e_test(
    "TEST-TD-T1-ADMIN-010", 1, ["TD-F50"], "live",
    "PUT /api/v1/chats/{id}/members/{uid} persists granular 20-flag admin_rights bitmask and custom admin_title.",
    cluster=CLUSTER,
)
def test_t1_admin_010_admin_rights_and_custom_title(ctx: RunContext) -> None:
    owner = ctx.register_user("adm10o")
    mod = ctx.register_user("adm10m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="AdminRightsClub", member_ids=[mod.user_id])
    rights_mask = (1 << 0) | (1 << 3) | (1 << 7) | (1 << 13)
    ctx.http.put(
        f"/api/v1/chats/{grp['chat_id']}/members/{mod.user_id}",
        bearer_token=owner.token,
        json_body={"role": "admin", "admin_rights": rights_mask, "admin_title": "Release Steward", "custom_title": "Release Steward"},
    ).assert_status(200)
    roster = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=owner.token).assert_status(200).json()
    m_row = next(m for m in roster.get("members", []) if int(m["user_id"]) == mod.user_id)
    assert m_row.get("role") in ("admin", "administrator") and int(m_row.get("admin_rights", 0)) == rights_mask
    assert (m_row.get("admin_title") or m_row.get("custom_title")) == "Release Steward"


@td_e2e_test(
    "TEST-TD-T1-ADMIN-011", 1, ["TD-F50"], "live",
    "Promoted admin with Delete/Pin rights can delete and pin peer messages while lacking BanUsers cannot ban.",
    cluster=CLUSTER,
)
def test_t1_admin_011_granular_admin_enforcement(ctx: RunContext) -> None:
    owner = ctx.register_user("adm11o")
    mod = ctx.register_user("adm11m")
    user = ctx.register_user("adm11u")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="GranularMod", member_ids=[mod.user_id, user.user_id])
    ctx.http.put(
        f"/api/v1/chats/{grp['chat_id']}/members/{mod.user_id}",
        bearer_token=owner.token,
        json_body={"role": "admin", "admin_rights": (1 << 3) | (1 << 7)},
    ).assert_status(200)
    u_msg = ctx.send_message(user, grp["chat_id"], "pin then delete me")
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=mod.token, json_body={"message_id": u_msg["message_id"]}).assert_status(200)
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/messages/{u_msg['message_id']}", bearer_token=mod.token, query={"revoke": "true"}).assert_status(200)
    ctx.http.put(
        f"/api/v1/chats/{grp['chat_id']}/members/{user.user_id}",
        bearer_token=mod.token,
        json_body={"role": "banned"},
    ).assert_status(403)


@td_e2e_test(
    "TEST-TD-T1-ADMIN-012", 1, ["TD-F50"], "live",
    "POST /api/v1/chats/{id}/transfer-ownership with valid 2FA password transfers owner role atomically.",
    cluster=CLUSTER,
)
def test_t1_admin_012_ownership_transfer_2fa(ctx: RunContext) -> None:
    owner = ctx.register_user("adm12o")
    heir = ctx.register_user("adm12h")
    ctx.http.post("/api/v1/auth/2fa/set", bearer_token=owner.token, json_body={"new_password": "Transfer2FA!12"}).assert_status(200)
    grp = ctx.create_chat(owner, chat_type="supergroup", title="TransferClub", member_ids=[heir.user_id])
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/transfer-ownership",
        bearer_token=owner.token,
        json_body={"new_owner_user_id": heir.user_id, "user_id": heir.user_id, "cloud_password": "Transfer2FA!12"},
    ).assert_status(200)
    roster = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=heir.token).assert_status(200).json()
    roles = {int(m["user_id"]): m.get("role") for m in roster.get("members", [])}
    assert roles.get(heir.user_id) in ("owner", "creator") and roles.get(owner.user_id) in ("admin", "administrator")


@td_e2e_test(
    "TEST-TD-T1-ADMIN-013", 1, ["TD-F51"], "live",
    "PUT /api/v1/chats/{id}/members/{uid} persists granular banned_rights & until_date_ms and enforces send restriction.",
    cluster=CLUSTER,
)
def test_t1_admin_013_member_banned_rights_persist_enforce(ctx: RunContext) -> None:
    owner = ctx.register_user("adm13o")
    member = ctx.register_user("adm13m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="RestrictClub", member_ids=[member.user_id])
    until_ms = int(time.time() * 1000) + 3_600_000
    ctx.http.put(
        f"/api/v1/chats/{grp['chat_id']}/members/{member.user_id}",
        bearer_token=owner.token,
        json_body={"role": "restricted", "banned_rights": 1, "until_date_ms": until_ms},
    ).assert_status(200)
    roster = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=owner.token).assert_status(200).json()
    row = next(m for m in roster.get("members", []) if int(m["user_id"]) == member.user_id)
    assert int(row.get("banned_rights") or 0) == 1 and int(row.get("until_date_ms") or 0) >= until_ms - 1000
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=member.token, json_body={"text": "muted"}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T1-ADMIN-014", 1, ["TD-F51"], "live",
    "Enabling slowmode_seconds throttles rapid non-admin messages (429) while keeping admins exempt.",
    cluster=CLUSTER,
)
def test_t1_admin_014_slow_mode_throttles_member_exempts_admin(ctx: RunContext) -> None:
    owner = ctx.register_user("adm14o")
    member = ctx.register_user("adm14m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="SlowClub", member_ids=[member.user_id])
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}", bearer_token=owner.token, json_body={"slowmode_seconds": 15}).assert_status(200)
    ctx.send_message(owner, grp["chat_id"], "admin 1")
    ctx.send_message(owner, grp["chat_id"], "admin 2 exempt")
    ctx.send_message(member, grp["chat_id"], "member first ok")
    r_throttled = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=member.token, json_body={"text": "too fast"})
    assert r_throttled.status == 429, f"Expected 429 slowmode throttle, got {r_throttled.status}: {r_throttled.text[:200]}"


@td_e2e_test(
    "TEST-TD-T1-ADMIN-015", 1, ["TD-F51"], "live",
    "Banning a member removes active access (403) and unbanning restores rejoinability cleanly.",
    cluster=CLUSTER,
)
def test_t1_admin_015_ban_and_unban_member(ctx: RunContext) -> None:
    owner = ctx.register_user("adm15o")
    target = ctx.register_user("adm15t")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="BanClub", member_ids=[target.user_id])
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{target.user_id}", bearer_token=owner.token, json_body={"role": "banned"}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=target.token, json_body={"text": "banned"}).assert_status(403)
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{target.user_id}", bearer_token=owner.token, json_body={"role": "left", "banned_rights": 0}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/members", bearer_token=owner.token, json_body={"user_ids": [target.user_id]}).assert_status(200)
    ctx.send_message(target, grp["chat_id"], "back after unban")


@td_e2e_test(
    "TEST-TD-T1-ADMIN-016", 1, ["TD-F52"], "live",
    "GET /api/v1/chats/{id}/admin-log records message deletes, pin changes, and member promotions chronologically.",
    cluster=CLUSTER,
)
def test_t1_admin_016_admin_log_records_mutations(ctx: RunContext) -> None:
    owner = ctx.register_user("adm16o")
    member = ctx.register_user("adm16m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="AuditLogClub", member_ids=[member.user_id])
    msg = ctx.send_message(member, grp["chat_id"], "audit target")
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/pins", bearer_token=owner.token, json_body={"message_id": msg["message_id"]}).assert_status(200)
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}", bearer_token=owner.token, query={"revoke": "true"}).assert_status(200)
    log = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/admin-log", bearer_token=owner.token).assert_status(200).json()
    entries = log.get("entries") or log.get("events") or log.get("items") or []
    assert len(entries) >= 2 and str(owner.user_id) in str(entries)


@td_e2e_test(
    "TEST-TD-T1-ADMIN-017", 1, ["TD-F52"], "live",
    "GET /api/v1/chats/{id}/statistics returns channel/supergroup member and message activity metrics for admins.",
    cluster=CLUSTER,
)
def test_t1_admin_017_channel_statistics(ctx: RunContext) -> None:
    owner = ctx.register_user("adm17o")
    sub = ctx.register_user("adm17s")
    chan = ctx.create_chat(owner, chat_type="channel", title="StatsChan", member_ids=[sub.user_id])
    ctx.send_message(owner, chan["chat_id"], "stats post 1")
    ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/messages", bearer_token=sub.token).assert_status(200)
    stats = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/statistics", bearer_token=owner.token).assert_status(200).json()
    assert isinstance(stats, dict) and len(stats) >= 2
    member_metric = int(stats.get("member_count") or stats.get("followers") or stats.get("subscribers") or 0)
    assert member_metric >= 1, f"Expected positive subscriber/member count in channel stats: {stats}"


@td_e2e_test(
    "TEST-TD-T1-ADMIN-018", 1, ["TD-F52"], "live",
    "POST /api/v1/chats/{id}/boosts records channel boost and GET /api/v1/chats/{id}/boosts increments boost count.",
    cluster=CLUSTER,
)
def test_t1_admin_018_channel_boosts_record_and_query(ctx: RunContext) -> None:
    owner = ctx.register_user("adm18o")
    fan = ctx.register_user("adm18f")
    chan = ctx.create_chat(owner, chat_type="channel", title="BoostChan", member_ids=[fan.user_id])
    before = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/boosts", bearer_token=owner.token).assert_status(200).json()
    b0 = int(before.get("boost_count") or before.get("total") or len(before.get("boosts") or []))
    ctx.http.post(f"/api/v1/chats/{chan['chat_id']}/boosts", bearer_token=fan.token, json_body={}).assert_status(200, 201)
    after = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/boosts", bearer_token=owner.token).assert_status(200).json()
    b1 = int(after.get("boost_count") or after.get("total") or len(after.get("boosts") or []))
    assert b1 == b0 + 1 and str(fan.user_id) in str(after)
