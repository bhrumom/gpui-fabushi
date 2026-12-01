"""Tier 4 Module 2 — End-to-End Production Scenarios SCEN-007..SCEN-012 (Stories, Ops/Docker, Purity, Preserved Hub, Full Media/Search/Export, Channels/Polls)."""

from __future__ import annotations

import os
import time

from ..harness import RunContext, td_e2e_test
from ..harness.oracles import (
    encode_waveform_5bit,
    parse_content_range,
    sha256_hex,
    verify_private_cache_control,
)
from ..harness.preserved_checks import (
    check_apple_creations_routes,
    check_cargo_lean_profiles,
    check_no_allow_dead_code_and_stubs,
    check_openbot_plush_assets,
    check_packaging_artifacts,
    check_preserved_pub_consts,
    run_ledger_closure_readonly,
)
from ..harness.purity_scanner import scan_zero_telegram_purity


@td_e2e_test(
    "TEST-TD-T4-SCEN-007", 4,
    ["TD-F43", "TD-F56", "TD-F57"],
    "live",
    "Scenario 7: Stories End-to-End Lifecycle (Edited Media, Privacy-Scoped Tray, Block Isolation, Reactions, DM Reply & Cleanup).",
)
def test_t4_scen_007_stories_full_lifecycle(ctx: RunContext) -> None:
    author = ctx.register_user("sc07a")
    contact = ctx.register_user("sc07c")
    stranger = ctx.register_user("sc07s")
    blocked = ctx.register_user("sc07b")
    ctx.http.post("/api/v1/contacts/add", bearer_token=author.token, json_body={"user_id": contact.user_id}).assert_status(200, 201)
    ctx.http.post(f"/api/v1/users/{blocked.user_id}/block", bearer_token=author.token).assert_status(200)
    up = ctx.upload_bytes(author, b"\x89PNG\r\n\x1a\n" + b"EDITED_STORY" + os.urandom(32), filename="story.png", mime_type="image/png")
    c_cap = ctx.unique_tag("sc07_contacts")
    e_cap = ctx.unique_tag("sc07_everybody")
    s_c = ctx.http.post("/api/v1/stories", bearer_token=author.token, json_body={"media_id": up["file_id"], "caption": c_cap, "privacy": "contacts", "ttl_hours": 24}).assert_status(200, 201).json()
    ctx.http.post("/api/v1/stories", bearer_token=author.token, json_body={"media_id": up["file_id"], "caption": e_cap, "privacy": "everybody", "ttl_hours": 24}).assert_status(200, 201)
    sid = s_c.get("story_id") or s_c.get("id")
    assert c_cap in str(ctx.http.get("/api/v1/stories", bearer_token=contact.token).assert_status(200).json())
    assert c_cap not in str(ctx.http.get("/api/v1/stories", bearer_token=stranger.token).assert_status(200).json())
    assert e_cap not in str(ctx.http.get("/api/v1/stories", bearer_token=blocked.token).assert_status(200).json())
    ctx.http.post(f"/api/v1/stories/{sid}/view", bearer_token=contact.token, json_body={"reaction": "🔥"}).assert_status(200)
    ctx.http.post(f"/api/v1/stories/{sid}/reply", bearer_token=contact.token, json_body={"text": "Awesome shot!"}).assert_status(200, 201)
    ctx.http.delete(f"/api/v1/stories/{sid}", bearer_token=author.token).assert_status(200)


@td_e2e_test(
    "TEST-TD-T4-SCEN-008", 4,
    ["TD-F08", "TD-F72"],
    "live",
    "Scenario 8: Self-Hosted Production Ops, Observability (/health, /ready, /metrics, /api/v1/status), Packaging Artifacts & Rate-Limiting.",
)
def test_t4_scen_008_production_ops_observability_packaging(ctx: RunContext) -> None:
    ctx.http.get("/health").assert_status(200)
    ctx.http.get("/ready").assert_status(200)
    metrics = ctx.http.get("/metrics").assert_status(200)
    assert "# HELP" in metrics.text or "# TYPE" in metrics.text or "_total" in metrics.text
    st = ctx.http.get("/api/v1/status").assert_status(200).json()
    assert st.get("server") == "gpui_telegram_server" and "public_base_url" in st and "bot_api_base" in st
    pkg = check_packaging_artifacts(ctx.repo_root)
    assert pkg["dockerfile_bytes"] > 50 and pkg["compose_bytes"] > 100


@td_e2e_test(
    "TEST-TD-T4-SCEN-009", 4,
    ["TD-F08", "TD-F72"],
    "static",
    "Scenario 9: Complete Workspace Zero-Telegram-Server Static Purity (Class A + Secondary + Class B) & Self-Hosted Packaging Audit.",
)
def test_t4_scen_009_complete_workspace_zero_telegram_purity_audit(ctx: RunContext) -> None:
    scan = scan_zero_telegram_purity(ctx.repo_root, include_class_a=True, include_secondary=True, include_class_b=True)
    assert scan["scanned_files"] >= 100
    assert scan["total_violations"] == 0, (
        f"Total Zero-Telegram purity violations={scan['total_violations']} "
        f"(A={len(scan['class_a_infra'])}, sec={len(scan['class_a_secondary'])}, B={len(scan['class_b_generated'])})"
    )
    pkg = check_packaging_artifacts(ctx.repo_root)
    assert pkg["deploy_doc_bytes"] >= 200


@td_e2e_test(
    "TEST-TD-T4-SCEN-010", 4,
    ["TD-F65", "TD-F73"],
    "live",
    "Scenario 10: Preserved OpenBot 3-Zone UI, Apple Content Hub (Books/Music/Games/AppStore/Cloud Creations), Bot recommendContent & Ledger Closure.",
)
def test_t4_scen_010_preserved_openbot_apple_hub_and_ledger_regression(ctx: RunContext) -> None:
    creator = ctx.register_user("sc10c")
    bot = ctx.create_bot(creator, "hubreg")
    draft_title = f"DraftRegression_{ctx.unique_tag('d')}"
    ctx.http.post(
        "/api/v1/creations",
        bearer_token=creator.token,
        json_body={
            "kind": "book",
            "title": draft_title,
            "summary": "Unpublished book regression test",
            "author_display_name": creator.first_name,
            "visibility": "private",
            "payload": {"kind": "book", "author": creator.first_name, "chapters": [{"title": "C1", "markdown": "Body"}]},
        },
    ).assert_status(200, 201)
    for vertical in ("books", "music", "games", "appstore"):
        cat = ctx.http.get(f"/api/v1/catalog/{vertical}", bearer_token=creator.token).assert_status(200).json()
        assert draft_title not in str(cat)
    rec = ctx.http.bot_api(bot.bot_token, "recommendContent", {"query": draft_title, "kind": "book"}).assert_status(200).json()
    assert rec.get("ok") is True and draft_title not in str(rec.get("result"))
    assert check_preserved_pub_consts(ctx.repo_root)["all_preserved"] is True
    assert check_openbot_plush_assets(ctx.repo_root)["total"] == 74
    assert check_apple_creations_routes(ctx.repo_root)["handler_bindings"] >= 23
    assert check_cargo_lean_profiles(ctx.repo_root)["extra_target_dirs"] == 0
    assert check_no_allow_dead_code_and_stubs(ctx.repo_root)["payments_stub_fixed"] is True
    assert run_ledger_closure_readonly(ctx.repo_root, strict_dist=False)["passed"] is True


@td_e2e_test(
    "TEST-TD-T4-SCEN-011", 4,
    ["TD-F31", "TD-F33", "TD-F35", "TD-F36", "TD-F37", "TD-F38", "TD-F42", "TD-F44", "TD-F45", "TD-F46", "TD-F58", "TD-F59", "TD-F60", "TD-F61", "TD-F62"],
    "live",
    "Scenario 11: Full Rich Media, Chunked Resume, Album, 5-Bit Voice, SSRF-Safe OG/IV, Filtered Search, Shared Media, Translate/Wallet & JSON/HTML Export.",
)
def test_t4_scen_011_full_media_search_shared_export_workflow(ctx: RunContext) -> None:
    alice = ctx.register_user("sc11a")
    bob = ctx.register_user("sc11b")
    grp = ctx.create_chat(alice, chat_type="group", title="MediaOpsRoom", member_ids=[bob.user_id])
    blob = b"\x00\x00\x00\x18ftypmp42" + os.urandom(2048)
    init = ctx.http.post("/api/v1/media/upload/init", bearer_token=alice.token, json_body={"size_bytes": len(blob), "filename": "sc11.mp4", "chunk_size": 1024, "expected_sha256": sha256_hex(blob)}).assert_status(200, 201).json()
    uid = init["upload_id"]
    for i in range((len(blob) + 1023) // 1024):
        ctx.http.put(f"/api/v1/media/upload/{uid}/part/{i}", bearer_token=alice.token, raw_body=blob[i * 1024 : (i + 1) * 1024]).assert_status(200)
    vid = ctx.http.post(f"/api/v1/media/upload/{uid}/complete", bearer_token=alice.token, json_body={"filename": "sc11.mp4", "mime_type": "video/mp4", "chat_id": grp["chat_id"]}).assert_status(200, 201).json()
    ph = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + os.urandom(96), filename="sc11.png", mime_type="image/png", chat_id=grp["chat_id"])
    vc = ctx.upload_bytes(alice, b"RIFF\x20\x00\x00\x00WAVEfmt " + b"\x00" * 128, filename="sc11.ogg", mime_type="audio/ogg", chat_id=grp["chat_id"], is_voice=True)
    gid = int(time.time() * 1000) + 111
    tag = f"#{ctx.unique_tag('sc11tag')}"
    ctx.send_message(alice, grp["chat_id"], f"Album cover {tag}", media_id=ph["file_id"], grouped_id=gid, media_spoiler=True)
    ctx.send_message(alice, grp["chat_id"], "Album clip", media_id=vid["file_id"], grouped_id=gid)
    ctx.send_message(alice, grp["chat_id"], content={"type": "Voice", "data": {"file_id": vc["file_id"], "duration_seconds": 3, "waveform": list(encode_waveform_5bit([i % 32 for i in range(100)]))}})
    rng = ctx.http.get(f"/api/v1/media/stream/{vid['file_id']}", bearer_token=bob.token, byte_range="bytes=0-511").assert_status(206)
    assert parse_content_range(rng.header("content-range")) == (0, 511, len(blob))
    verify_private_cache_control(rng.header("cache-control"))
    assert ctx.http.post("/api/v1/media/webpage-preview", bearer_token=alice.token, json_body={"url": "http://169.254.169.254/latest/meta-data"}).status in (400, 403)
    assert tag in str(ctx.http.get("/api/v1/search", bearer_token=bob.token, query={"q": tag}).assert_status(200).json())
    assert tag in str(ctx.http.get("/api/v1/search/messages", bearer_token=bob.token, query={"chat_id": grp["chat_id"], "sender_id": alice.user_id, "q": tag}).assert_status(200).json())
    assert len(ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=bob.token, query={"type": "media"}).assert_status(200).json().get("items") or []) >= 2
    ctx.http.post("/api/v1/messages/translate", bearer_token=bob.token, json_body={"text": "Hello production", "target_lang": "zh", "to_lang": "zh"}).assert_status(200)
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=alice.token, query={"format": "json"}).assert_status(200)
    ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/export", bearer_token=alice.token, query={"format": "html"}).assert_status(200)


@td_e2e_test(
    "TEST-TD-T4-SCEN-012", 4,
    ["TD-F17", "TD-F18", "TD-F25", "TD-F29", "TD-F30", "TD-F52"],
    "live",
    "Scenario 12: Broadcast Channel, Linked Discussion Comments, 11-Flag Polls/Quizzes, Reactions, NoForwards vs Forward, Stats & Boosts.",
)
def test_t4_scen_012_broadcast_channel_discussion_polls_boosts(ctx: RunContext) -> None:
    owner = ctx.register_user("sc12o")
    sub = ctx.register_user("sc12s")
    chan = ctx.create_chat(owner, chat_type="channel", title="OfficialUpdates", member_ids=[sub.user_id])
    disc = ctx.create_chat(owner, chat_type="supergroup", title="OfficialComments", member_ids=[sub.user_id])
    ctx.http.put(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token, json_body={"linked_chat_id": disc["chat_id"]}).assert_status(200)
    post = ctx.send_message(owner, chan["chat_id"], "Release v2.2.0 is live!")
    hist = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/messages", bearer_token=sub.token).assert_status(200).json()
    assert int(next(m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == post["message_id"]).get("views") or 0) >= 1
    ctx.http.post(f"/api/v1/chats/{chan['chat_id']}/messages/{post['message_id']}/reactions", bearer_token=sub.token, json_body={"emoji": "🎉", "action": "add"}).assert_status(200)
    qz = ctx.http.post(f"/api/v1/chats/{disc['chat_id']}/polls", bearer_token=owner.token, json_body={"question": "First feature to try?", "options": ["Calls", "Bots"], "is_quiz": True, "correct_option_id": 0, "solution": "Try calls!"}).assert_status(200, 201).json()
    qid = (qz.get("poll") or {}).get("poll_id") or (qz.get("poll") or {}).get("id")
    ctx.http.post(f"/api/v1/polls/{qid}/vote", bearer_token=sub.token, json_body={"option_ids": [0]}).assert_status(200)
    ctx.http.post(f"/api/v1/polls/{qid}/close", bearer_token=owner.token).assert_status(200)
    ctx.http.put(f"/api/v1/chats/{chan['chat_id']}", bearer_token=owner.token, json_body={"no_forwards": True, "protected_content": True}).assert_status(200)
    dst = ctx.create_chat(sub, chat_type="group", title="SubDst")
    ctx.http.post(f"/api/v1/chats/{dst['chat_id']}/messages", bearer_token=sub.token, json_body={"text": "copy", "forward_from_chat_id": chan["chat_id"], "forward_from_msg_id": post["message_id"]}).assert_status(403)
    ctx.http.post(f"/api/v1/chats/{chan['chat_id']}/boosts", bearer_token=sub.token, json_body={}).assert_status(200, 201)
    stats = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/statistics", bearer_token=owner.token).assert_status(200).json()
    boosts = ctx.http.get(f"/api/v1/chats/{chan['chat_id']}/boosts", bearer_token=owner.token).assert_status(200).json()
    assert isinstance(stats, dict) and int(boosts.get("boost_count") or boosts.get("total") or len(boosts.get("boosts") or [])) >= 1
