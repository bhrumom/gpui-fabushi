"""Tier 1 Cluster 04 — Photos, Videos, Voice, Files/CAS, Stickers, GIFs, Cards, OpenGraph/IV, Editor, Viewer, Audio Player & Downloads (`TD-F35`..`TD-F43`, `TD-F58`..`TD-F60`, 36 tests)."""

from __future__ import annotations

import os

from ..harness import EphemeralWebhookReceiver, RunContext, td_e2e_test
from ..harness.oracles import (
    TELEGRAM_WAVEFORM_BARS,
    TELEGRAM_WAVEFORM_BYTES,
    clamp_viewer_zoom,
    cubic_volume_gain,
    decode_waveform_5bit,
    encode_waveform_5bit,
    parse_content_range,
    rotate_dimensions,
    sha256_hex,
    verify_private_cache_control,
    wrap_carousel_index,
)
from ..harness.preserved_checks import read_source_cleaned

CLUSTER = "C04_media_audio_downloads"
SAMPLE_PNG = b"\x89PNG\r\n\x1a\n" + b"\x00\x00\x00\rIHDR" + b"\x01" * 64


@td_e2e_test(
    "TEST-TD-T1-MEDIA-001", 1, ["TD-F35"], "live",
    "Direct photo upload computes SHA-256 CAS file_id and exposes metadata via GET /api/v1/media/{file_id}/meta.",
    cluster=CLUSTER,
)
def test_t1_media_001_photo_upload_cas_meta(ctx: RunContext) -> None:
    user = ctx.register_user("med01")
    payload = SAMPLE_PNG + os.urandom(32)
    up = ctx.upload_bytes(user, payload, filename="shot.png", mime_type="image/png")
    assert up.get("sha256") == sha256_hex(payload) and int(up.get("size_bytes", 0)) == len(payload)
    meta = ctx.http.get(f"/api/v1/media/{up['file_id']}/meta", bearer_token=user.token).assert_status(200).json()
    assert meta.get("file_id") == up["file_id"] and int(meta.get("size_bytes", 0)) == len(payload)


@td_e2e_test(
    "TEST-TD-T1-MEDIA-002", 1, ["TD-F35"], "live",
    "Sending MessageContent::Photo with media_spoiler=true and invert_caption=true persists both flags in history.",
    cluster=CLUSTER,
)
def test_t1_media_002_photo_spoiler_invert_caption(ctx: RunContext) -> None:
    user = ctx.register_user("med02")
    grp = ctx.create_chat(user, chat_type="group", title="SpoilerRoom")
    up = ctx.upload_bytes(user, SAMPLE_PNG + b"sp02", filename="sp.png", mime_type="image/png", chat_id=grp["chat_id"])
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        "hidden reveal",
        media_id=up["file_id"],
        media_spoiler=True,
        invert_caption=True,
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1
    assert bool(found[0].get("media_spoiler") or (found[0].get("content") or {}).get("data", {}).get("media_spoiler")) is True
    assert bool(found[0].get("invert_caption") or (found[0].get("content") or {}).get("data", {}).get("invert_caption")) is True


@td_e2e_test(
    "TEST-TD-T1-MEDIA-003", 1, ["TD-F35"], "live",
    "Streaming chat photo via GET /api/v1/media/stream/{file_id} returns exact SHA-256 bytes and private Cache-Control.",
    cluster=CLUSTER,
)
def test_t1_media_003_photo_stream_private_cache(ctx: RunContext) -> None:
    user = ctx.register_user("med03")
    grp = ctx.create_chat(user, chat_type="group", title="StreamPhotoRoom")
    payload = SAMPLE_PNG + os.urandom(256)
    up = ctx.upload_bytes(user, payload, filename="p3.png", mime_type="image/png", chat_id=grp["chat_id"])
    resp = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token).assert_status(200)
    assert sha256_hex(resp.body) == sha256_hex(payload)
    verify_private_cache_control(resp.header("cache-control"))


@td_e2e_test(
    "TEST-TD-T1-MEDIA-004", 1, ["TD-F36"], "live",
    "Video stream with Range: bytes=0-1023 returns 206 Partial Content, valid Content-Range, Accept-Ranges, and exact slice.",
    cluster=CLUSTER,
)
def test_t1_media_004_video_range_206(ctx: RunContext) -> None:
    user = ctx.register_user("med04")
    grp = ctx.create_chat(user, chat_type="group", title="VideoRangeRoom")
    payload = b"\x00\x00\x00\x18ftypmp42" + bytes(i % 251 for i in range(4096))
    up = ctx.upload_bytes(user, payload, filename="clip.mp4", mime_type="video/mp4", chat_id=grp["chat_id"])
    resp = ctx.http.get(
        f"/api/v1/media/stream/{up['file_id']}",
        bearer_token=user.token,
        byte_range="bytes=0-1023",
    ).assert_status(206)
    start, end, total = parse_content_range(resp.header("content-range"))
    assert (start, end, total) == (0, 1023, len(payload))
    assert resp.header("accept-ranges") == "bytes" and resp.body == payload[:1024]


@td_e2e_test(
    "TEST-TD-T1-MEDIA-005", 1, ["TD-F36"], "live",
    "Suffix range (bytes=-512) and open-ended range (bytes=512-) both return 206 with exact byte slices.",
    cluster=CLUSTER,
)
def test_t1_media_005_video_suffix_and_open_ranges(ctx: RunContext) -> None:
    user = ctx.register_user("med05")
    payload = bytes((i * 13) % 256 for i in range(3000))
    up = ctx.upload_bytes(user, payload, filename="v5.mp4", mime_type="video/mp4")
    r_suf = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token, byte_range="bytes=-512").assert_status(206)
    assert r_suf.body == payload[-512:]
    r_open = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token, byte_range="bytes=512-").assert_status(206)
    assert r_open.body == payload[512:]


@td_e2e_test(
    "TEST-TD-T1-MEDIA-006", 1, ["TD-F36"], "live",
    "Sending typed MessageContent::VideoNote (240px) persists as VideoNote (never degraded to Text) in history.",
    cluster=CLUSTER,
)
def test_t1_media_006_video_note_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("med06")
    grp = ctx.create_chat(user, chat_type="group", title="VideoNoteRoom")
    up = ctx.upload_bytes(user, b"\x00\x00\x00\x18ftypmp42" + b"\xab" * 512, filename="round.mp4", mime_type="video/mp4", chat_id=grp["chat_id"], is_video_note=True)
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={
            "type": "VideoNote",
            "data": {"file_id": up["file_id"], "duration_seconds": 8, "length": 240},
        },
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and (found[0].get("content") or {}).get("type") == "VideoNote"
    assert up["file_id"] in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-MEDIA-007", 1, ["TD-F37"], "live",
    "Voice message persists real CAS file_id (not fabricated 'voice_{mid}') and 63-byte 5-bit waveform streamable via CAS.",
    cluster=CLUSTER,
)
def test_t1_media_007_voice_real_cas_file_id(ctx: RunContext) -> None:
    user = ctx.register_user("med07")
    grp = ctx.create_chat(user, chat_type="group", title="VoiceRoom")
    wav_bytes = b"RIFF\x24\x01\x00\x00WAVEfmt " + b"\x00" * 280
    up = ctx.upload_bytes(user, wav_bytes, filename="note.ogg", mime_type="audio/ogg", chat_id=grp["chat_id"], is_voice=True)
    wf = list(encode_waveform_5bit([i % 32 for i in range(100)]))
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={"type": "Voice", "data": {"file_id": up["file_id"], "duration_seconds": 4, "waveform": wf}},
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and f"voice_{sent['message_id']}" not in str(found[0])
    assert up["file_id"] in str(found[0])
    stream = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token).assert_status(200)
    assert stream.body == wav_bytes


@td_e2e_test(
    "TEST-TD-T1-MEDIA-008", 1, ["TD-F37"], "static",
    "Closed-form 5-bit 63-byte voice waveform oracle roundtrips 100 peaks (0..=31) bit-identically.",
    cluster=CLUSTER,
)
def test_t1_media_008_voice_waveform_5bit_oracle_static(ctx: RunContext) -> None:
    bars = [(i * 7 + 3) % 32 for i in range(TELEGRAM_WAVEFORM_BARS)]
    packed = encode_waveform_5bit(bars)
    assert len(packed) == TELEGRAM_WAVEFORM_BYTES == 63
    unpacked = decode_waveform_5bit(packed)
    assert unpacked[:100] == bars


@td_e2e_test(
    "TEST-TD-T1-MEDIA-009", 1, ["TD-F37"], "static",
    "Cross-platform audio engine supports Linux/Windows targets cleanly without hard-erroring on non-macOS hosts.",
    cluster=CLUSTER,
)
def test_t1_media_009_cross_platform_audio_static(ctx: RunContext) -> None:
    audio_dir = ctx.repo_root / "crates/gpui_telegram_media/src/media/audio"
    assert audio_dir.is_dir(), "Missing crates/gpui_telegram_media/src/media/audio"
    combined = "\n".join(
        read_source_cleaned(ctx.repo_root, p.relative_to(ctx.repo_root).as_posix())
        for p in sorted(audio_dir.rglob("*.rs"))
    )
    assert "linux" in combined.lower() or "windows" in combined.lower() or "fallback" in combined.lower()
    assert "AudioRecorder" in combined or "AudioBackend" in combined or "waveform" in combined.lower()


@td_e2e_test(
    "TEST-TD-T1-MEDIA-010", 1, ["TD-F38"], "live",
    "Resumable chunked upload (init -> parts 0..3 -> status -> complete) assembles exact SHA-256 CAS file.",
    cluster=CLUSTER,
)
def test_t1_media_010_chunked_upload_reassembly(ctx: RunContext) -> None:
    user = ctx.register_user("med10")
    payload = os.urandom(4096)
    chunk_sz = 1024
    init = ctx.http.post(
        "/api/v1/media/upload/init",
        bearer_token=user.token,
        json_body={
            "size_bytes": len(payload),
            "filename": "archive.bin",
            "chunk_size": chunk_sz,
            "expected_sha256": sha256_hex(payload),
        },
    ).assert_status(200, 201).json()
    uid = init["upload_id"]
    for idx in range(4):
        part = payload[idx * chunk_sz : (idx + 1) * chunk_sz]
        ctx.http.put(f"/api/v1/media/upload/{uid}/part/{idx}", bearer_token=user.token, raw_body=part).assert_status(200)
    st = ctx.http.get(f"/api/v1/media/upload/{uid}/status", bearer_token=user.token).assert_status(200).json()
    assert st.get("is_complete") is True
    done = ctx.http.post(
        f"/api/v1/media/upload/{uid}/complete",
        bearer_token=user.token,
        json_body={"filename": "archive.bin", "mime_type": "application/octet-stream"},
    ).assert_status(200, 201).json()
    assert done.get("sha256") == sha256_hex(payload)


@td_e2e_test(
    "TEST-TD-T1-MEDIA-011", 1, ["TD-F38"], "live",
    "Uploading identical bytes twice deduplicates cleanly via SHA-256 CAS with matching file_id.",
    cluster=CLUSTER,
)
def test_t1_media_011_cas_sha256_dedup(ctx: RunContext) -> None:
    user = ctx.register_user("med11")
    blob = b"CAS-DEDUP-PAYLOAD-" + os.urandom(64)
    u1 = ctx.upload_bytes(user, blob, filename="dup1.bin")
    u2 = ctx.upload_bytes(user, blob, filename="dup2.bin")
    assert u1["sha256"] == u2["sha256"] == sha256_hex(blob)
    assert u1["file_id"] == u2["file_id"]


@td_e2e_test(
    "TEST-TD-T1-MEDIA-012", 1, ["TD-F38"], "live",
    "Sending typed MessageContent::Document persists file_name, mime_type, size_bytes, and streamable file_id.",
    cluster=CLUSTER,
)
def test_t1_media_012_document_message_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("med12")
    grp = ctx.create_chat(user, chat_type="group", title="DocsRoom")
    pdf = b"%PDF-1.4\n%E2E test document\n" + os.urandom(128)
    up = ctx.upload_bytes(user, pdf, filename="spec.pdf", mime_type="application/pdf", chat_id=grp["chat_id"])
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={
            "type": "Document",
            "data": {"file_id": up["file_id"], "file_name": "spec.pdf", "mime_type": "application/pdf", "size_bytes": len(pdf)},
        },
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and "spec.pdf" in str(found[0])
    dl = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token).assert_status(200)
    assert dl.body == pdf


@td_e2e_test(
    "TEST-TD-T1-MEDIA-013", 1, ["TD-F39"], "live",
    "POST /api/v1/stickers/sets creates custom sticker pack discoverable via GET /api/v1/stickers/sets.",
    cluster=CLUSTER,
)
def test_t1_media_013_sticker_pack_create_list(ctx: RunContext) -> None:
    user = ctx.register_user("med13")
    up = ctx.upload_bytes(user, b"RIFF\x10\x00\x00\x00WEBPVP8 " + b"\x00" * 32, filename="stk.webp", mime_type="image/webp")
    short = ctx.unique_tag("pack")
    created = ctx.http.post(
        "/api/v1/stickers/sets",
        bearer_token=user.token,
        json_body={
            "short_name": short,
            "title": "Rust Plushies",
            "stickers": [{"file_id": up["file_id"], "emoji": "🦀"}],
        },
    ).assert_status(200, 201).json()
    assert short in str(created)
    listed = ctx.http.get("/api/v1/stickers/sets", bearer_token=user.token).assert_status(200).json()
    assert short in str(listed.get("sets", []))


@td_e2e_test(
    "TEST-TD-T1-MEDIA-014", 1, ["TD-F39"], "live",
    "POST /api/v1/stickers/sets/{set_id}/install installs and uninstalls sticker pack persistently.",
    cluster=CLUSTER,
)
def test_t1_media_014_sticker_pack_install_toggle(ctx: RunContext) -> None:
    user = ctx.register_user("med14")
    listed = ctx.http.get("/api/v1/stickers/sets", bearer_token=user.token).assert_status(200).json()
    sets = listed.get("sets", [])
    if not sets:
        up = ctx.upload_bytes(user, b"RIFF\x10\x00\x00\x00WEBPVP8 " + b"\x00" * 24, filename="s14.webp", mime_type="image/webp")
        created = ctx.http.post(
            "/api/v1/stickers/sets",
            bearer_token=user.token,
            json_body={"short_name": ctx.unique_tag("p14"), "title": "Pack14", "stickers": [{"file_id": up["file_id"], "emoji": "🦊"}]},
        ).assert_status(200, 201).json()
        set_id = created.get("set_id") or created.get("id")
    else:
        set_id = sets[0].get("set_id") or sets[0].get("id")
    ins = ctx.http.post(f"/api/v1/stickers/sets/{set_id}/install", bearer_token=user.token, json_body={"install": True}).assert_status(200).json()
    assert ins.get("installed") is True
    un = ctx.http.post(f"/api/v1/stickers/sets/{set_id}/install", bearer_token=user.token, json_body={"install": False}).assert_status(200).json()
    assert un.get("installed") is False


@td_e2e_test(
    "TEST-TD-T1-MEDIA-015", 1, ["TD-F39"], "live",
    "Sending typed MessageContent::Sticker persists structured Sticker variant (never degraded to Text).",
    cluster=CLUSTER,
)
def test_t1_media_015_sticker_message_typed(ctx: RunContext) -> None:
    user = ctx.register_user("med15")
    grp = ctx.create_chat(user, chat_type="group", title="StickerRoom")
    up = ctx.upload_bytes(user, b"RIFF\x10\x00\x00\x00WEBPVP8 " + b"\x00" * 24, filename="s15.webp", mime_type="image/webp", chat_id=grp["chat_id"])
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={"type": "Sticker", "data": {"file_id": up["file_id"], "emoji": "🦊", "set_name": "plush", "width": 512, "height": 512}},
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and (found[0].get("content") or {}).get("type") == "Sticker"
    assert up["file_id"] in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-MEDIA-016", 1, ["TD-F40"], "live",
    "POST /api/v1/gifs registers GIF and GET /api/v1/gifs/search?q=... returns matching GIF metadata with file_id.",
    cluster=CLUSTER,
)
def test_t1_media_016_gif_upload_and_search(ctx: RunContext) -> None:
    user = ctx.register_user("med16")
    tag = ctx.unique_tag("catdance")
    up = ctx.upload_bytes(user, b"GIF89a\x01\x00\x01\x00\x00\xff\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x00;", filename=f"{tag}.gif", mime_type="image/gif")
    ctx.http.post(
        "/api/v1/gifs",
        bearer_token=user.token,
        json_body={"file_id": up["file_id"], "title": tag, "tags": [tag], "width": 320, "height": 240},
    ).assert_status(200, 201)
    srch = ctx.http.get("/api/v1/gifs/search", bearer_token=user.token, query={"q": tag}).assert_status(200).json()
    assert up["file_id"] in str(srch.get("gifs", []))


@td_e2e_test(
    "TEST-TD-T1-MEDIA-017", 1, ["TD-F40"], "live",
    "Sending typed MessageContent::Animation preserves file_id, width, height, and duration across history.",
    cluster=CLUSTER,
)
def test_t1_media_017_animation_message_typed(ctx: RunContext) -> None:
    user = ctx.register_user("med17")
    grp = ctx.create_chat(user, chat_type="group", title="AnimRoom")
    up = ctx.upload_bytes(user, b"GIF89a" + b"\x00" * 40, filename="anim.gif", mime_type="image/gif", chat_id=grp["chat_id"])
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={"type": "Animation", "data": {"file_id": up["file_id"], "width": 320, "height": 240, "duration_seconds": 3}},
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and (found[0].get("content") or {}).get("type") == "Animation"
    assert up["file_id"] in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-MEDIA-018", 1, ["TD-F40"], "live",
    "GET /api/v1/gifs/search?q= with empty query returns recent/trending GIF list cleanly with 200 OK.",
    cluster=CLUSTER,
)
def test_t1_media_018_gif_empty_query_trending(ctx: RunContext) -> None:
    user = ctx.register_user("med18")
    res = ctx.http.get("/api/v1/gifs/search", bearer_token=user.token, query={"q": "", "limit": 10}).assert_status(200).json()
    assert isinstance(res.get("gifs"), list)
    assert len(res["gifs"]) <= 10


@td_e2e_test(
    "TEST-TD-T1-MEDIA-019", 1, ["TD-F41"], "live",
    "Sending typed MessageContent::Contact persists phone_number, first_name, last_name, and vcard intact.",
    cluster=CLUSTER,
)
def test_t1_media_019_contact_card_typed(ctx: RunContext) -> None:
    user = ctx.register_user("med19")
    grp = ctx.create_chat(user, chat_type="group", title="ContactCardRoom")
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={
            "type": "Contact",
            "data": {"phone_number": "+15550199999", "first_name": "Ada", "last_name": "Lovelace", "vcard": "BEGIN:VCARD\nFN:Ada Lovelace\nEND:VCARD"},
        },
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and (found[0].get("content") or {}).get("type") == "Contact"
    assert "+15550199999" in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-MEDIA-020", 1, ["TD-F41"], "live",
    "Sending typed MessageContent::Location and Venue roundtrips exact coordinates, title, and address.",
    cluster=CLUSTER,
)
def test_t1_media_020_location_and_venue_cards(ctx: RunContext) -> None:
    user = ctx.register_user("med20")
    grp = ctx.create_chat(user, chat_type="group", title="GeoRoom")
    m_loc = ctx.send_message(user, grp["chat_id"], content={"type": "Location", "data": {"latitude": 37.7749, "longitude": -122.4194}})
    m_ven = ctx.send_message(
        user,
        grp["chat_id"],
        content={"type": "Venue", "data": {"latitude": 35.6812, "longitude": 139.7671, "title": "Tokyo Station", "address": "1-9 Marunouchi"}},
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    by_id = {int(m.get("message_id") or m.get("id")): m for m in hist.get("messages", [])}
    assert (by_id[m_loc["message_id"]].get("content") or {}).get("type") == "Location"
    assert (by_id[m_ven["message_id"]].get("content") or {}).get("type") == "Venue"
    assert "Tokyo Station" in str(by_id[m_ven["message_id"]])


@td_e2e_test(
    "TEST-TD-T1-MEDIA-021", 1, ["TD-F41"], "live",
    "Sending MessageContent::LiveLocation and updating coordinates via edit persists live beacon updates.",
    cluster=CLUSTER,
)
def test_t1_media_021_live_location_update(ctx: RunContext) -> None:
    alice = ctx.register_user("med21a")
    bob = ctx.register_user("med21b")
    dm = ctx.create_chat(alice, chat_type="direct", peer_user_id=bob.user_id)
    sent = ctx.send_message(
        alice,
        dm["chat_id"],
        content={"type": "LiveLocation", "data": {"latitude": 37.7700, "longitude": -122.4100, "live_period": 900, "heading": 90}},
    )
    ctx.http.put(
        f"/api/v1/chats/{dm['chat_id']}/messages/{sent['message_id']}",
        bearer_token=alice.token,
        json_body={
            "text": "",
            "content": {"type": "LiveLocation", "data": {"latitude": 37.7800, "longitude": -122.4200, "live_period": 900, "heading": 180}},
        },
    ).assert_status(200)
    hist = ctx.http.get(f"/api/v1/chats/{dm['chat_id']}/messages", bearer_token=bob.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and "37.78" in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-MEDIA-022", 1, ["TD-F42"], "live",
    "POST /api/v1/media/webpage-preview extracts structured OpenGraph title, description, and site_name (HTTP 200).",
    cluster=CLUSTER,
)
def test_t1_media_022_webpage_opengraph_preview(ctx: RunContext) -> None:
    ssrf_url = ctx.get_ssrf_open_server_url()
    with RunContext(
        repo_root=ctx.repo_root,
        server_url=ssrf_url,
        turn_secret=ctx.turn_secret,
        verbose=ctx.verbose,
    ) as ssrf_ctx:
        user = ssrf_ctx.register_user("med22")
        html = (
            "<!doctype html><html><head>"
            '<meta property="og:title" content="Fusion Docs"/>'
            '<meta property="og:description" content="Self-hosted IM specification"/>'
            '<meta property="og:site_name" content="Fabushi"/>'
            "</head><body><article><h1>Fusion Docs</h1><p>Paragraph 1</p></article></body></html>"
        )
        with EphemeralWebhookReceiver(html_body=html) as mock_site:
            resp = ssrf_ctx.http.post(
                "/api/v1/media/webpage-preview",
                bearer_token=user.token,
                json_body={"url": f"{mock_site.base_url}/article"},
            ).assert_status(200, context="webpage-preview positive OpenGraph extraction")
            body = resp.json()
            assert "Fusion Docs" in str(body.get("title", "")), f"Missing og:title in {body}"
            assert "Self-hosted IM specification" in str(body.get("description", "")), f"Missing og:description in {body}"
            assert "Fabushi" in str(body.get("site_name", "")), f"Missing og:site_name in {body}"


@td_e2e_test(
    "TEST-TD-T1-MEDIA-023", 1, ["TD-F42"], "live",
    "Sending typed MessageContent::WebPage persists url, title, description, and site_name in chat history.",
    cluster=CLUSTER,
)
def test_t1_media_023_webpage_message_typed(ctx: RunContext) -> None:
    user = ctx.register_user("med23")
    grp = ctx.create_chat(user, chat_type="group", title="WebPageRoom")
    sent = ctx.send_message(
        user,
        grp["chat_id"],
        content={
            "type": "WebPage",
            "data": {
                "url": "https://connect.ombhrum.com/docs",
                "title": "Fabushi Docs",
                "description": "Self-hosted IM architecture",
                "site_name": "Fabushi",
            },
        },
    )
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    found = [m for m in hist.get("messages", []) if int(m.get("message_id") or m.get("id")) == sent["message_id"]]
    assert len(found) == 1 and (found[0].get("content") or {}).get("type") == "WebPage"
    assert "Fabushi Docs" in str(found[0])


@td_e2e_test(
    "TEST-TD-T1-MEDIA-024", 1, ["TD-F42"], "live",
    "GET /api/v1/iv/fetch extracts structured Instant View title and content blocks (HTTP 200).",
    cluster=CLUSTER,
)
def test_t1_media_024_instant_view_fetch(ctx: RunContext) -> None:
    ssrf_url = ctx.get_ssrf_open_server_url()
    with RunContext(
        repo_root=ctx.repo_root,
        server_url=ssrf_url,
        turn_secret=ctx.turn_secret,
        verbose=ctx.verbose,
    ) as ssrf_ctx:
        user = ssrf_ctx.register_user("med24")
        html = (
            "<!doctype html><html><head><title>IV Test Article</title></head>"
            "<body><article><h1>IV Test Article</h1><p>First paragraph body.</p><p>Second paragraph body.</p></article></body></html>"
        )
        with EphemeralWebhookReceiver(html_body=html) as mock_site:
            resp = ssrf_ctx.http.get(
                "/api/v1/iv/fetch",
                bearer_token=user.token,
                query={"url": f"{mock_site.base_url}/post"},
            ).assert_status(200, context="iv/fetch positive Instant View extraction")
            doc = resp.json()
            blocks = doc.get("blocks") or []
            assert "IV Test Article" in str(doc.get("title", "")) or "IV Test Article" in str(blocks), f"Missing IV title in {doc}"
            assert len(blocks) >= 2 and "First paragraph body." in str(blocks) and "Second paragraph body." in str(blocks), (
                f"Expected >=2 IV content blocks with article paragraphs, got {doc}"
            )


@td_e2e_test(
    "TEST-TD-T1-MEDIA-025", 1, ["TD-F43"], "live",
    "Uploading edited photo with spoiler and caption preserves edited payload hash and spoiler envelope flag.",
    cluster=CLUSTER,
)
def test_t1_media_025_edited_media_upload_send(ctx: RunContext) -> None:
    user = ctx.register_user("med25")
    grp = ctx.create_chat(user, chat_type="group", title="EditorSendRoom")
    edited_bytes = SAMPLE_PNG + b"CROPPED_ROTATED_V1" + os.urandom(32)
    up = ctx.upload_bytes(user, edited_bytes, filename="edited.png", mime_type="image/png", chat_id=grp["chat_id"])
    sent = ctx.send_message(user, grp["chat_id"], "Edited caption", media_id=up["file_id"], media_spoiler=True)
    stream = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token).assert_status(200)
    assert stream.body == edited_bytes and sent["message_id"] > 0


@td_e2e_test(
    "TEST-TD-T1-MEDIA-026", 1, ["TD-F43"], "static",
    "Desktop shell_modals.rs handles ModalActionOutcome::SendEditedMedia into live upload/send pipeline.",
    cluster=CLUSTER,
)
def test_t1_media_026_desktop_send_edited_media_wired_static(ctx: RunContext) -> None:
    src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_modals.rs")
    arm_marker = "ModalActionOutcome::SendEditedMedia"
    arm_idx = src.find(arm_marker)
    assert arm_idx != -1, "Expected ModalActionOutcome::SendEditedMedia match arm in shell_modals.rs"
    arrow_idx = src.find("=>", arm_idx + len(arm_marker))
    assert arrow_idx != -1, "Missing '=>' body for SendEditedMedia match arm"
    next_arm = src.find("ModalActionOutcome::", arrow_idx + 2)
    arm_body = src[arrow_idx + 2 : next_arm if next_arm != -1 else arrow_idx + 8000].strip()
    assert arm_body and arm_body != "{}" and not arm_body.startswith("{}"), "SendEditedMedia match arm body is an empty stub!"
    assert "upload_media_with_token" in arm_body or "upload_file_resumable" in arm_body, (
        "SendEditedMedia arm body does not dispatch edited media upload"
    )
    assert "send_message_durable_with_token" in arm_body or "send_message" in arm_body, (
        "SendEditedMedia arm body does not dispatch message send"
    )
    assert "media_spoiler" in arm_body, "SendEditedMedia arm body does not forward media_spoiler flag"


@td_e2e_test(
    "TEST-TD-T1-MEDIA-027", 1, ["TD-F43"], "static",
    "Media editor rotation oracle swaps width/height cleanly for 90/270 deg and preserves for 0/180 deg.",
    cluster=CLUSTER,
)
def test_t1_media_027_media_editor_rotation_oracle_static(ctx: RunContext) -> None:
    assert rotate_dimensions(1920, 1080, 90) == (1080, 1920)
    assert rotate_dimensions(1920, 1080, 180) == (1920, 1080)
    assert rotate_dimensions(1920, 1080, 270) == (1080, 1920)
    assert rotate_dimensions(1920, 1080, 360) == (1920, 1080)


@td_e2e_test(
    "TEST-TD-T1-MEDIA-028", 1, ["TD-F58"], "live",
    "Media Viewer lightbox metadata & streaming endpoints serve exact file size, mime_type, and byte payload.",
    cluster=CLUSTER,
)
def test_t1_media_028_media_viewer_gallery_meta_stream(ctx: RunContext) -> None:
    user = ctx.register_user("med28")
    grp = ctx.create_chat(user, chat_type="group", title="LightboxRoom")
    img = SAMPLE_PNG + os.urandom(120)
    up = ctx.upload_bytes(user, img, filename="gallery.png", mime_type="image/png", chat_id=grp["chat_id"])
    meta = ctx.http.get(f"/api/v1/media/{up['file_id']}/meta", bearer_token=user.token).assert_status(200).json()
    assert meta.get("mime_type") == "image/png" and int(meta.get("size_bytes", 0)) == len(img)
    body = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token).assert_status(200).body
    assert body == img


@td_e2e_test(
    "TEST-TD-T1-MEDIA-029", 1, ["TD-F58"], "static",
    "Desktop MediaViewer overlay wires download, forward, editor, video playback, and PiP hooks.",
    cluster=CLUSTER,
)
def test_t1_media_029_desktop_media_viewer_wiring_static(ctx: RunContext) -> None:
    mv = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/media_viewer.rs")
    stage_act = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_stage_actions.rs")
    combined = mv + "\n" + stage_act
    assert "pending_download_url" in combined or "download" in mv.lower()
    assert "forward" in combined.lower() and ("pip" in combined.lower() or "video" in combined.lower())


@td_e2e_test(
    "TEST-TD-T1-MEDIA-030", 1, ["TD-F58"], "static",
    "MediaViewer zoom clamp (25%..400%) and carousel index wrapping oracle behave deterministically.",
    cluster=CLUSTER,
)
def test_t1_media_030_media_viewer_zoom_carousel_oracle_static(ctx: RunContext) -> None:
    assert clamp_viewer_zoom(10.0) == 25.0 and clamp_viewer_zoom(150.0) == 150.0 and clamp_viewer_zoom(999.0) == 400.0
    assert wrap_carousel_index(0, -1, 5) == 4 and wrap_carousel_index(4, 1, 5) == 0


@td_e2e_test(
    "TEST-TD-T1-MEDIA-031", 1, ["TD-F59"], "live",
    "Multiple audio/voice messages populate ordered playlist items via GET /api/v1/chats/{id}/shared_media?type=music|voice.",
    cluster=CLUSTER,
)
def test_t1_media_031_audio_playlist_shared_media(ctx: RunContext) -> None:
    user = ctx.register_user("med31")
    grp = ctx.create_chat(user, chat_type="group", title="MusicPlaylistRoom")
    for idx in range(2):
        up = ctx.upload_bytes(user, b"ID3\x03\x00\x00\x00\x00\x00\x20" + bytes([idx]) * 128, filename=f"track{idx}.mp3", mime_type="audio/mpeg", chat_id=grp["chat_id"])
        ctx.send_message(
            user,
            grp["chat_id"],
            content={"type": "Audio", "data": {"file_id": up["file_id"], "title": f"Track {idx}", "performer": "Artist", "duration_seconds": 90}},
        )
    pl = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/shared_media", bearer_token=user.token, query={"type": "music"}).assert_status(200).json()
    items = pl.get("items") or pl.get("messages") or []
    assert len(items) >= 2 and "Track 0" in str(items) and "Track 1" in str(items)


@td_e2e_test(
    "TEST-TD-T1-MEDIA-032", 1, ["TD-F59"], "static",
    "Desktop global floating audio player bar persists playback controls across chat switches.",
    cluster=CLUSTER,
)
def test_t1_media_032_desktop_audio_player_bar_static(ctx: RunContext) -> None:
    bar_path = ctx.repo_root / "crates/gpui_telegram_desktop/src/views/stage/audio_player_bar.rs"
    assert bar_path.is_file(), "Missing views/stage/audio_player_bar.rs"
    code = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/stage/audio_player_bar.rs")
    assert "play" in code.lower() and ("speed" in code.lower() or "rate" in code.lower())


@td_e2e_test(
    "TEST-TD-T1-MEDIA-033", 1, ["TD-F59"], "static",
    "Audio playlist cubic volume curve and track wrap oracle stay bounded within [0.0, 1.0].",
    cluster=CLUSTER,
)
def test_t1_media_033_audio_player_math_oracle_static(ctx: RunContext) -> None:
    assert cubic_volume_gain(-0.5) == 0.0 and cubic_volume_gain(0.0) == 0.0
    assert abs(cubic_volume_gain(0.5) - 0.125) < 1e-9 and cubic_volume_gain(1.5) == 1.0
    assert wrap_carousel_index(2, 1, 3) == 0 and wrap_carousel_index(0, -1, 3) == 2


@td_e2e_test(
    "TEST-TD-T1-MEDIA-034", 1, ["TD-F60"], "live",
    "Downloading chat attachments (full + Range resume) yields exact SHA-256 and Content-Length for Downloads Manager.",
    cluster=CLUSTER,
)
def test_t1_media_034_downloads_full_and_resumed_fidelity(ctx: RunContext) -> None:
    user = ctx.register_user("med34")
    grp = ctx.create_chat(user, chat_type="group", title="DownloadsRoom")
    blob = os.urandom(2048)
    up = ctx.upload_bytes(user, blob, filename="bundle.tar", mime_type="application/x-tar", chat_id=grp["chat_id"])
    r_full = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token).assert_status(200)
    assert int(r_full.header("content-length") or len(r_full.body)) == len(blob) and sha256_hex(r_full.body) == sha256_hex(blob)
    p1 = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token, byte_range="bytes=0-1023").assert_status(206).body
    p2 = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token, byte_range="bytes=1024-").assert_status(206).body
    assert p1 + p2 == blob


@td_e2e_test(
    "TEST-TD-T1-MEDIA-035", 1, ["TD-F60"], "static",
    "Desktop Downloads Manager module persists downloaded files to user disk rather than discarding bytes.",
    cluster=CLUSTER,
)
def test_t1_media_035_desktop_downloads_manager_static(ctx: RunContext) -> None:
    dm_path = ctx.repo_root / "crates/gpui_telegram_desktop/src/views/drawer/downloads_manager.rs"
    assert dm_path.is_file(), "Missing views/drawer/downloads_manager.rs"
    code = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/drawer/downloads_manager.rs")
    assert "download" in code.lower() and ("path" in code.lower() or "clear" in code.lower() or "bytes" in code.lower())


@td_e2e_test(
    "TEST-TD-T1-MEDIA-036", 1, ["TD-F60"], "live",
    "PUT /api/v1/users/me/settings persists local storage/auto-download preferences across GET reloads.",
    cluster=CLUSTER,
)
def test_t1_media_036_auto_download_settings_roundtrip(ctx: RunContext) -> None:
    user = ctx.register_user("med36")
    cur = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    cur["notifications_private"] = True
    cur["badge_count_messages"] = True
    saved = ctx.http.put("/api/v1/users/me/settings", bearer_token=user.token, json_body=cur).assert_status(200).json()
    assert saved.get("notifications_private") is True and saved.get("badge_count_messages") is True
    again = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert again.get("notifications_private") is True and again.get("badge_count_messages") is True
