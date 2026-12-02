"""Tier 1 Cluster 05 — Universal Search, In-Chat Filtered Search & Shared Media Tabs (`TD-F44`..`TD-F46`, 9 tests)."""

from __future__ import annotations

import time

from ..harness import RunContext, td_e2e_test

CLUSTER = "C05_search_shared_media"


@td_e2e_test(
    "TEST-TD-T1-SRCH-001", 1, ["TD-F44"], "live",
    "Global Tantivy search GET /api/v1/search?q=<token>&category=all locates newly sent message with chat_id & message_id.",
    cluster=CLUSTER,
)
def test_t1_srch_001_global_tantivy_message_hit(ctx: RunContext) -> None:
    user = ctx.register_user("srch01")
    grp = ctx.create_chat(user, chat_type="group", title="SearchHub")
    tok = ctx.unique_tag("tantivytok")
    sent = ctx.send_message(user, grp["chat_id"], f"Indexed keyword {tok} inside group")
    res = ctx.http.get("/api/v1/search", bearer_token=user.token, query={"q": tok, "category": "all"}).assert_status(200).json()
    hits = res.get("hits") or res.get("results") or []
    assert len(hits) >= 1 and str(sent["message_id"]) in str(hits) and str(grp["chat_id"]) in str(hits)


@td_e2e_test(
    "TEST-TD-T1-SRCH-002", 1, ["TD-F44"], "live",
    "Global search discovers unjoined public channels, bots, and human peers by username/title.",
    cluster=CLUSTER,
)
def test_t1_srch_002_global_discover_public_channels_bots(ctx: RunContext) -> None:
    owner = ctx.register_user("srch02o")
    seeker = ctx.register_user("srch02s")
    ch_uname = ctx.unique_tag("pubch")
    ctx.create_chat(owner, chat_type="channel", title=f"Public {ch_uname}", username=ch_uname)
    bot = ctx.create_bot(owner, "discbot")
    r_ch = ctx.http.get("/api/v1/search", bearer_token=seeker.token, query={"q": ch_uname, "category": "channels"}).assert_status(200).json()
    assert ch_uname in str(r_ch)
    r_bot = ctx.http.get("/api/v1/search", bearer_token=seeker.token, query={"q": bot.username, "category": "bots"}).assert_status(200).json()
    assert bot.username in str(r_bot)


@td_e2e_test(
    "TEST-TD-T1-SRCH-003", 1, ["TD-F44"], "live",
    "Global #hashtag search finds matching messages across multiple joined conversations.",
    cluster=CLUSTER,
)
def test_t1_srch_003_global_hashtag_cross_chat(ctx: RunContext) -> None:
    user = ctx.register_user("srch03")
    g1 = ctx.create_chat(user, chat_type="group", title="TagRoom1")
    g2 = ctx.create_chat(user, chat_type="group", title="TagRoom2")
    tag = f"#{ctx.unique_tag('rustfusion')}"
    ctx.send_message(user, g1["chat_id"], f"Post one {tag}")
    ctx.send_message(user, g2["chat_id"], f"Post two {tag}")
    res = ctx.http.get("/api/v1/search", bearer_token=user.token, query={"q": tag}).assert_status(200).json()
    raw = str(res)
    assert str(g1["chat_id"]) in raw and str(g2["chat_id"]) in raw


@td_e2e_test(
    "TEST-TD-T1-SRCH-004", 1, ["TD-F45"], "live",
    "In-chat search GET /api/v1/search/messages?chat_id=... strictly scopes matches to target chat_id.",
    cluster=CLUSTER,
)
def test_t1_srch_004_in_chat_scope_isolation(ctx: RunContext) -> None:
    user = ctx.register_user("srch04")
    g1 = ctx.create_chat(user, chat_type="group", title="Scope1")
    g2 = ctx.create_chat(user, chat_type="group", title="Scope2")
    tok = ctx.unique_tag("sharedkw")
    m1 = ctx.send_message(user, g1["chat_id"], f"alpha {tok}")
    m2 = ctx.send_message(user, g2["chat_id"], f"beta {tok}")
    res = ctx.http.get(
        "/api/v1/search/messages",
        bearer_token=user.token,
        query={"chat_id": g1["chat_id"], "q": tok},
    ).assert_status(200).json()
    hits = res.get("hits") or res.get("results") or []
    pairs = {
        (int(h.get("chat_id") or 0), int(h.get("message_id") or h.get("id") or 0))
        for h in hits
        if isinstance(h, dict)
    }
    assert (g1["chat_id"], m1["message_id"]) in pairs and (g2["chat_id"], m2["message_id"]) not in pairs
    assert all(int(h.get("chat_id") or 0) == g1["chat_id"] for h in hits if isinstance(h, dict))


@td_e2e_test(
    "TEST-TD-T1-SRCH-005", 1, ["TD-F45"], "live",
    "In-chat search filtered by sender_id returns only messages authored by that sender in the chat.",
    cluster=CLUSTER,
)
def test_t1_srch_005_in_chat_sender_filter(ctx: RunContext) -> None:
    alice = ctx.register_user("srch05a")
    bob = ctx.register_user("srch05b")
    grp = ctx.create_chat(alice, chat_type="group", title="SenderFilterRoom", member_ids=[bob.user_id])
    tok = ctx.unique_tag("senderkw")
    m_a = ctx.send_message(alice, grp["chat_id"], f"from alice {tok}")
    m_b = ctx.send_message(bob, grp["chat_id"], f"from bob {tok}")
    res = ctx.http.get(
        "/api/v1/search/messages",
        bearer_token=alice.token,
        query={"chat_id": grp["chat_id"], "q": tok, "sender_id": bob.user_id},
    ).assert_status(200).json()
    hits = res.get("hits") or res.get("results") or []
    hit_ids = {int(h.get("message_id") or h.get("id") or 0) for h in hits if isinstance(h, dict)}
    assert m_b["message_id"] in hit_ids and m_a["message_id"] not in hit_ids
    assert all(int(h.get("sender_id") or 0) == bob.user_id for h in hits if isinstance(h, dict))


@td_e2e_test(
    "TEST-TD-T1-SRCH-006", 1, ["TD-F45"], "live",
    "In-chat search supports from_date, to_date, and media_type filters cleanly.",
    cluster=CLUSTER,
)
def test_t1_srch_006_in_chat_date_and_media_type_filter(ctx: RunContext) -> None:
    user = ctx.register_user("srch06")
    grp = ctx.create_chat(user, chat_type="group", title="DateMediaFilter")
    t_start = int(time.time() * 1000) - 5000
    up = ctx.upload_bytes(user, b"RIFF\x20\x00\x00\x00WAVEfmt " + b"\x00" * 64, filename="v6.ogg", mime_type="audio/ogg", chat_id=grp["chat_id"], is_voice=True)
    m_voice = ctx.send_message(user, grp["chat_id"], content={"type": "Voice", "data": {"file_id": up["file_id"], "duration_seconds": 2, "waveform": [0] * 63}})
    m_txt = ctx.send_message(user, grp["chat_id"], "plain text noise")
    t_end = int(time.time() * 1000) + 5000
    res = ctx.http.get(
        "/api/v1/search/messages",
        bearer_token=user.token,
        query={"chat_id": grp["chat_id"], "from_date": t_start, "to_date": t_end, "media_type": "voice"},
    ).assert_status(200).json()
    hits = res.get("hits") or res.get("results") or []
    hit_ids = {int(h.get("message_id") or h.get("id") or 0) for h in hits if isinstance(h, dict)}
    assert m_voice["message_id"] in hit_ids and m_txt["message_id"] not in hit_ids


@td_e2e_test(
    "TEST-TD-T1-SRCH-007", 1, ["TD-F46"], "live",
    "GET /api/v1/chats/{id}/shared_media?type=media returns uploaded photos in reverse chronological order.",
    cluster=CLUSTER,
)
def test_t1_srch_007_shared_media_photos_order(ctx: RunContext) -> None:
    user = ctx.register_user("srch07")
    grp = ctx.create_chat(user, chat_type="group", title="SharedMediaRoom")
    mids = []
    for i in range(3):
        up = ctx.upload_bytes(user, b"\x89PNG\r\n\x1a\n" + bytes([i]) * 48, filename=f"sm{i}.png", mime_type="image/png", chat_id=grp["chat_id"])
        mids.append(ctx.send_message(user, grp["chat_id"], f"photo {i}", media_id=up["file_id"])["message_id"])
    res = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query={"type": "media", "limit": 10}).assert_status(200).json()
    items = res.get("items") or res.get("messages") or []
    got_ids = [int(it.get("message_id") or it.get("id")) for it in items]
    assert len(got_ids) >= 3 and got_ids[0] >= got_ids[-1] and set(mids).issubset(set(got_ids))


@td_e2e_test(
    "TEST-TD-T1-SRCH-008", 1, ["TD-F46"], "live",
    "Shared media tabs segregate files, links, voice, and polls with zero cross-category bleed.",
    cluster=CLUSTER,
)
def test_t1_srch_008_shared_media_category_segregation(ctx: RunContext) -> None:
    user = ctx.register_user("srch08")
    grp = ctx.create_chat(user, chat_type="group", title="SegSharedRoom")
    doc_up = ctx.upload_bytes(user, b"%PDF-1.4\nbody", filename="doc.pdf", mime_type="application/pdf", chat_id=grp["chat_id"])
    m_doc = ctx.send_message(user, grp["chat_id"], content={"type": "Document", "data": {"file_id": doc_up["file_id"], "file_name": "doc.pdf", "mime_type": "application/pdf", "size_bytes": 13}})
    m_lnk = ctx.send_message(user, grp["chat_id"], "Read https://connect.ombhrum.com/guide now")
    p_res = ctx.http.post(f"/api/v1/chats/{grp['chat_id']}/polls", bearer_token=user.token, json_body={"question": "Tab?", "options": ["A", "B"]}).assert_status(200, 201).json()
    m_poll = int(p_res["message_id"])
    r_files = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query={"type": "files"}).assert_status(200).json()
    r_links = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query={"type": "links"}).assert_status(200).json()
    r_polls = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query={"type": "polls"}).assert_status(200).json()
    file_ids = {int(it.get("message_id") or it.get("id") or 0) for it in (r_files.get("items") or r_files.get("messages") or []) if isinstance(it, dict)}
    link_ids = {int(it.get("message_id") or it.get("id") or 0) for it in (r_links.get("items") or r_links.get("messages") or []) if isinstance(it, dict)}
    poll_ids = {int(it.get("message_id") or it.get("id") or 0) for it in (r_polls.get("items") or r_polls.get("messages") or []) if isinstance(it, dict)}
    assert m_doc["message_id"] in file_ids and m_poll not in file_ids and m_lnk["message_id"] not in file_ids
    assert m_lnk["message_id"] in link_ids and m_doc["message_id"] not in link_ids and m_poll not in link_ids
    assert m_poll in poll_ids and m_lnk["message_id"] not in poll_ids and m_doc["message_id"] not in poll_ids


@td_e2e_test(
    "TEST-TD-T1-SRCH-009", 1, ["TD-F46"], "live",
    "Paginating shared_media with limit=2 and before_id traverses all items without duplicates or gaps.",
    cluster=CLUSTER,
)
def test_t1_srch_009_shared_media_cursor_pagination(ctx: RunContext) -> None:
    user = ctx.register_user("srch09")
    grp = ctx.create_chat(user, chat_type="group", title="PageSharedRoom")
    created_ids = []
    for i in range(5):
        up = ctx.upload_bytes(user, b"\x89PNG\r\n\x1a\n" + bytes([30 + i]) * 40, filename=f"pg{i}.png", mime_type="image/png", chat_id=grp["chat_id"])
        created_ids.append(ctx.send_message(user, grp["chat_id"], f"pg {i}", media_id=up["file_id"])["message_id"])
    seen = []
    before_id = None
    for _ in range(5):
        q = {"type": "media", "limit": 2}
        if before_id is not None:
            q["before_id"] = before_id
        page = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query=q).assert_status(200).json()
        items = page.get("items") or page.get("messages") or []
        if not items:
            break
        ids = [int(it.get("message_id") or it.get("id")) for it in items]
        seen.extend(ids)
        before_id = min(ids)
    assert len(seen) == len(set(seen)) and set(created_ids).issubset(set(seen))
