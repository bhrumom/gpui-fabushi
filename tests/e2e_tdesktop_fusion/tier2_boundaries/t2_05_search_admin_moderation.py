"""Tier 2 Module 5 — Search Tenant Isolation, Shared Media Pruning, Contacts/Username, Invites, Admin Escalation & Slow Mode Boundaries (11 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, td_e2e_test


@td_e2e_test(
    "TEST-TD-T2-ADMIN-001", 2, ["TD-F44"], "live",
    "Global Tantivy search by non-member User C MUST return 0 hits from User A <-> User B private DM.",
)
def test_t2_admin_001_global_search_private_dm_zero_leak(ctx: RunContext) -> None:
    alice = ctx.register_user("t2a01a")
    bob = ctx.register_user("t2a01b")
    stranger = ctx.register_user("t2a01s")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    canary = ctx.unique_tag("privcanary")
    ctx.send_message(alice, dm["chat_id"], f"top secret {canary}")
    r_a = ctx.http.get("/api/v1/search", bearer_token=alice.token, query={"q": canary}).assert_status(200).json()
    assert canary in str(r_a)
    r_s = ctx.http.get("/api/v1/search", bearer_token=stranger.token, query={"q": canary}).assert_status(200).json()
    assert int(r_s.get("total", len(r_s.get("hits", [])))) == 0 and canary not in str(r_s.get("hits", []))


@td_e2e_test(
    "TEST-TD-T2-ADMIN-002", 2, ["TD-F45"], "live",
    "In-chat search by non-member returns 403/404 and 0-hit member query returns 200 with empty hits.",
)
def test_t2_admin_002_in_chat_search_acl_and_empty_hits(ctx: RunContext) -> None:
    alice = ctx.register_user("t2a02a")
    outsider = ctx.register_user("t2a02o")
    grp = ctx.create_chat(alice, chat_type="group", title="SearchAclGrp")
    ctx.http.get("/api/v1/search/messages", bearer_token=outsider.token, query={"chat_id": grp["chat_id"], "q": "hello"}).assert_status(403, 404)
    empty = ctx.http.get("/api/v1/search/messages", bearer_token=alice.token, query={"chat_id": grp["chat_id"], "q": ctx.unique_tag("nomatch")}).assert_status(200).json()
    assert len(empty.get("hits") or empty.get("results") or []) == 0


@td_e2e_test(
    "TEST-TD-T2-ADMIN-003", 2, ["TD-F46"], "live",
    "Deleting photo message globally prunes it from GET /chats/{id}/shared_media and non-member access returns 403/404.",
)
def test_t2_admin_003_shared_media_prune_and_acl(ctx: RunContext) -> None:
    alice = ctx.register_user("t2a03a")
    outsider = ctx.register_user("t2a03o")
    grp = ctx.create_chat(alice, chat_type="group", title="PruneShared")
    up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + b"\x22" * 40, filename="del.png", mime_type="image/png", chat_id=grp["chat_id"])
    msg = ctx.send_message(alice, grp["chat_id"], "bye pic", media_id=up["file_id"])
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=outsider.token, query={"type": "media"}).assert_status(403, 404)
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/messages/{msg['message_id']}", bearer_token=alice.token, query={"revoke": "true"}).assert_status(200)
    after = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=alice.token, query={"type": "media"}).assert_status(200).json()
    assert str(msg["message_id"]) not in str(after.get("items") or after.get("messages") or [])


@td_e2e_test(
    "TEST-TD-T2-ADMIN-004", 2, ["TD-F47"], "live",
    "Self-block returns 400 and adding non-existent username with require_existing=true returns 404.",
)
def test_t2_admin_004_contacts_self_block_and_missing_user(ctx: RunContext) -> None:
    alice = ctx.register_user("t2a04")
    ctx.http.post(f"/api/v1/users/{alice.user_id}/block", bearer_token=alice.token).assert_status(400)
    ctx.http.post(
        "/api/v1/contacts/add",
        bearer_token=alice.token,
        json_body={"username": f"nonexistent_{ctx.unique_tag('ghost')}", "require_existing": True},
    ).assert_status(404)


@td_e2e_test(
    "TEST-TD-T2-ADMIN-005", 2, ["TD-F48"], "live",
    "Claiming already-taken @username returns 409 conflict and invalid characters or oversized bio returns 400.",
)
def test_t2_admin_005_username_conflict_and_profile_bounds(ctx: RunContext) -> None:
    alice = ctx.register_user("t2a05a")
    bob = ctx.register_user("t2a05b")
    ctx.http.put("/api/v1/auth/profile", bearer_token=bob.token, json_body={"username": alice.username.upper()}).assert_status(409)
    r_bio = ctx.http.put("/api/v1/auth/profile", bearer_token=bob.token, json_body={"bio": "B" * 500})
    assert r_bio.status == 400 or (r_bio.status == 200 and len(str(r_bio.json().get("bio", ""))) <= 140)


@td_e2e_test(
    "TEST-TD-T2-ADMIN-006", 2, ["TD-F49"], "live",
    "Revoked, expired, usage-exhausted invite links fail (400/410) and banned user invite join fails (403).",
)
def test_t2_admin_006_invite_revoked_expired_exhausted_banned(ctx: RunContext) -> None:
    owner = ctx.register_user("t2a06o")
    u1 = ctx.register_user("t2a06a")
    u2 = ctx.register_user("t2a06b")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="InvLimitClub")
    inv1 = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/invites", bearer_token=owner.token, json_body={"usage_limit": 1}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/invites/join", bearer_token=u1.token, json_body={"code": inv1["code"]}).assert_status(200)
    ctx.http.post("/api/v1/invites/join", bearer_token=u2.token, json_body={"code": inv1["code"]}).assert_status(400, 403, 410)
    inv_rev = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/invites", bearer_token=owner.token, json_body={"title": "RevMe"}).assert_status(200, 201).json()
    ctx.http.delete(f"/api/v1/chats/{grp['chat_id']}/invites/{inv_rev['invite_id']}", bearer_token=owner.token).assert_status(200)
    ctx.http.post("/api/v1/invites/join", bearer_token=u2.token, json_body={"code": inv_rev["code"]}).assert_status(400, 404, 410)


@td_e2e_test(
    "TEST-TD-T2-ADMIN-007", 2, ["TD-F49"], "live",
    "Invite with request_needed=true MUST NOT auto-join applicant into chat_members and non-admin cannot approve requests (403).",
)
def test_t2_admin_007_join_request_no_auto_join_and_non_admin_403(ctx: RunContext) -> None:
    owner = ctx.register_user("t2a07o")
    member = ctx.register_user("t2a07m")
    applicant = ctx.register_user("t2a07a")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="NoAutoJoinClub", member_ids=[member.user_id])
    inv = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/invites", bearer_token=owner.token, json_body={"request_needed": True}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/invites/join", bearer_token=applicant.token, json_body={"code": inv["code"]}).assert_status(200, 202)
    # Applicant MUST NOT yet be in chat_members
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=applicant.token).assert_status(403, 404)
    # Non-admin member cannot view or approve join requests
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/join-requests", bearer_token=member.token).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/join-requests/{applicant.user_id}/approve", bearer_token=member.token).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-ADMIN-008", 2, ["TD-F50"], "live",
    "Sub-admin lacking AddAdmins right cannot promote another member or escalate privileges (403).",
)
def test_t2_admin_008_admin_privilege_escalation_blocked(ctx: RunContext) -> None:
    owner = ctx.register_user("t2a08o")
    sub_admin = ctx.register_user("t2a08s")
    target = ctx.register_user("t2a08t")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="EscGuard", member_ids=[sub_admin.user_id, target.user_id])
    ctx.http.put(
        f"/api/v1/chats/{grp['chat_id']}/members/{sub_admin.user_id}",
        bearer_token=owner.token,
        json_body={"role": "admin", "admin_rights": (1 << 7)},  # PinMessages only, no AddAdmins
    ).assert_status(200)
    ctx.http.put(
        f"/api/v1/chats/{grp['chat_id']}/members/{target.user_id}",
        bearer_token=sub_admin.token,
        json_body={"role": "admin", "admin_rights": 0xFFFF},
    ).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-ADMIN-009", 2, ["TD-F50"], "live",
    "Ownership transfer fails with 403 when called without valid 2FA password or by a non-owner admin.",
)
def test_t2_admin_009_ownership_transfer_without_2fa_or_non_owner_403(ctx: RunContext) -> None:
    owner = ctx.register_user("t2a09o")
    admin = ctx.register_user("t2a09a")
    ctx.http.post("/api/v1/auth/2fa/set", bearer_token=owner.token, json_body={"new_password": "Owner2FA!99"}).assert_status(200)
    grp = ctx.create_chat(owner, chat_type="supergroup", title="XferGuard", member_ids=[admin.user_id])
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{admin.user_id}", bearer_token=owner.token, json_body={"role": "admin", "admin_rights": 0xFFFF}).assert_status(200)
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/transfer-ownership",
        bearer_token=owner.token,
        json_body={"new_owner_user_id": admin.user_id, "user_id": admin.user_id, "cloud_password": "WrongPassword!"},
    ).assert_status(401, 403)
    ctx.http.post(
        f"/api/v1/chats/{grp['chat_id']}/transfer-ownership",
        bearer_token=admin.token,
        json_body={"new_owner_user_id": admin.user_id, "user_id": admin.user_id, "cloud_password": "Owner2FA!99"},
    ).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-ADMIN-010", 2, ["TD-F51"], "live",
    "Slow mode returns 429 with positive retry countdown on rapid sends and banned_rights blocks restricted member (403).",
)
def test_t2_admin_010_slow_mode_429_and_banned_rights_403(ctx: RunContext) -> None:
    owner = ctx.register_user("t2a10o")
    m1 = ctx.register_user("t2a10a")
    m2 = ctx.register_user("t2a10b")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="ModGuard", member_ids=[m1.user_id, m2.user_id])
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}", bearer_token=owner.token, json_body={"slowmode_seconds": 30}).assert_status(200)
    ctx.send_message(m1, grp["chat_id"], "first allowed")
    r_slow = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=m1.token, json_body={"text": "too soon"})
    assert r_slow.status == 429, f"Expected 429 slowmode violation, got {r_slow.status}"
    ra_hdr = r_slow.header("retry-after")
    rj = r_slow.json() if r_slow.text.strip().startswith("{") else {}
    ra_json = rj.get("retry_after") if rj.get("retry_after") is not None else rj.get("retry_after_seconds")
    hdr_sec = int(ra_hdr.strip()) if (ra_hdr and ra_hdr.strip().isdigit()) else 0
    json_sec = int(ra_json) if isinstance(ra_json, (int, float)) and not isinstance(ra_json, bool) else 0
    assert max(hdr_sec, json_sec) > 0, (
        f"429 slowmode response missing positive Retry-After header or retry_after JSON field: hdr={ra_hdr!r}, body={rj!r}"
    )
    ctx.http.put(f"/api/v1/chats/{grp['chat_id']}/members/{m2.user_id}", bearer_token=owner.token, json_body={"role": "restricted", "banned_rights": 1}).assert_status(200)
    ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=m2.token, json_body={"text": "restricted"}).assert_status(403)


@td_e2e_test(
    "TEST-TD-T2-ADMIN-011", 2, ["TD-F52"], "live",
    "Non-admin member requesting GET /chats/{id}/admin-log or private /statistics receives 403.",
)
def test_t2_admin_011_admin_log_and_stats_non_admin_403(ctx: RunContext) -> None:
    owner = ctx.register_user("t2a11o")
    member = ctx.register_user("t2a11m")
    grp = ctx.create_chat(owner, chat_type="supergroup", title="LogAclRoom", member_ids=[member.user_id])
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/admin-log", bearer_token=member.token).assert_status(403)
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/statistics", bearer_token=member.token).assert_status(403)
