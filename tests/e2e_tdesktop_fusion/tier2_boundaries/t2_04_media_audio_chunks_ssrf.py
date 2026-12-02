"""Tier 2 Module 4 — Media ACL, HTTP 416, 5-Bit Waveform, Chunk Resume/Tamper, OpenGraph SSRF, IV Blank Lines & Viewer Guards (13 tests)."""

from __future__ import annotations

import os

from ..harness import RunContext, td_e2e_test
from ..harness.oracles import (
    TELEGRAM_WAVEFORM_BYTES,
    decode_waveform_5bit,
    encode_waveform_5bit,
    format_multi_select_copy,
    is_ssrf_blocked_url,
    parse_content_range,
    render_iv_blocks_to_text,
    sha256_hex,
    verify_private_cache_control,
)
from ..harness.preserved_checks import read_source_cleaned


@td_e2e_test(
    "TEST-TD-T2-MEDIA-001", 2, ["TD-F35"], "live",
    "Unauthenticated media upload returns 401, empty upload returns 400, and non-member streaming private chat media returns 403.",
)
def test_t2_media_001_upload_auth_empty_and_acl(ctx: RunContext) -> None:
    ctx.http.post("/api/v1/media/upload", raw_body=b"unauth").assert_status(401)
    alice = ctx.register_user("t2md01a")
    outsider = ctx.register_user("t2md01o")
    ctx.http.post("/api/v1/media/upload", bearer_token=alice.token, raw_body=b"").assert_status(400)
    priv = ctx.create_chat(alice, chat_type="group", title="PrivPhotoRoom")
    up = ctx.upload_bytes(alice, b"\x89PNG\r\n\x1a\n" + b"\x11" * 48, filename="priv.png", mime_type="image/png", chat_id=priv["chat_id"])
    ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=outsider.token).assert_status(403, 404)


@td_e2e_test(
    "TEST-TD-T2-MEDIA-002", 2, ["TD-F36"], "live",
    "Out-of-bounds Range: bytes=99999999- on media stream returns 416 Range Not Satisfiable with Content-Range: bytes */<size>.",
)
def test_t2_media_002_range_416_unsatisfiable(ctx: RunContext) -> None:
    user = ctx.register_user("t2md02")
    blob = os.urandom(512)
    up = ctx.upload_bytes(user, blob, filename="tiny.mp4", mime_type="video/mp4")
    r = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=user.token, byte_range="bytes=99999999-").assert_status(416)
    start, end, total = parse_content_range(r.header("content-range"))
    assert start is None and end is None and total == len(blob)


@td_e2e_test(
    "TEST-TD-T2-MEDIA-003", 2, ["TD-F37"], "static",
    "EC-02: 5-bit 63-byte voice waveform clamps values >31 to 31 and resamples lengths != 100 into exact 63 bytes.",
    edge_case="EC-02",
)
def test_t2_media_003_waveform_clamp_and_resample_ec02(ctx: RunContext) -> None:
    over = [42, 255, -5, 31, 0, 100, 15]
    enc_over = encode_waveform_5bit(over, enforce_100=True)
    assert len(enc_over) == TELEGRAM_WAVEFORM_BYTES == 63
    dec = decode_waveform_5bit(enc_over)
    assert len(dec) == 100 and max(dec) <= 31 and min(dec) >= 0 and dec[0] == 31
    for n in (0, 3, 17, 250):
        enc_n = encode_waveform_5bit([i % 40 for i in range(n)], enforce_100=True)
        assert len(enc_n) == 63
    enc_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_media/src/waveform/encoder.rs")
    assert "TELEGRAM_WAVEFORM_BARS: usize = 100" in enc_src and "TELEGRAM_WAVEFORM_BYTES: usize = 63" in enc_src
    assert "WAVEFORM_MAX_VALUE: u8 = 31" in enc_src
    fn_idx = enc_src.find("pub fn encode_waveform_5bit(")
    assert fn_idx != -1, "Missing encode_waveform_5bit in gpui_telegram_media/src/waveform/encoder.rs"
    fn_end = enc_src.find("pub fn ", fn_idx + 20)
    enc_body = enc_src[fn_idx : fn_end if fn_end != -1 else len(enc_src)]
    assert ".min(WAVEFORM_MAX_VALUE)" in enc_body or ".min(31)" in enc_body or ".clamp(" in enc_body, (
        "EC-02 SUT bug: encode_waveform_5bit must clamp bar > 31 to 31 (not bitwise-wrap bar & 31)"
    )
    cards_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/stage/cards_media.rs")
    assert "pub fn resample_waveform_100(" in cards_src and ".clamp(0.0, 31.0)" in cards_src


@td_e2e_test(
    "TEST-TD-T2-MEDIA-004", 2, ["TD-F38"], "live",
    "EC-14: Interrupted chunked upload resumes cleanly from status bitmap and rejects tampered expected_sha256 with 400.",
    edge_case="EC-14",
)
def test_t2_media_004_chunked_resume_and_sha256_tamper_ec14(ctx: RunContext) -> None:
    user = ctx.register_user("t2md04")
    blob = os.urandom(4096)
    init = ctx.http.post(
        "/api/v1/media/upload/init",
        bearer_token=user.token,
        json_body={"size_bytes": len(blob), "filename": "res.bin", "chunk_size": 512, "expected_sha256": sha256_hex(blob)},
    ).assert_status(200, 201).json()
    uid = init["upload_id"]
    for i in range(4):
        ctx.http.put(f"/api/v1/media/upload/{uid}/part/{i}", bearer_token=user.token, raw_body=blob[i * 512 : (i + 1) * 512]).assert_status(200)
    st = ctx.http.get(f"/api/v1/media/upload/{uid}/status", bearer_token=user.token).assert_status(200).json()
    assert st.get("is_complete") is False and set(st.get("missing_parts") or []) == {4, 5, 6, 7}
    for i in range(4, 8):
        ctx.http.put(f"/api/v1/media/upload/{uid}/part/{i}", bearer_token=user.token, raw_body=blob[i * 512 : (i + 1) * 512]).assert_status(200)
    done = ctx.http.post(f"/api/v1/media/upload/{uid}/complete", bearer_token=user.token, json_body={"filename": "res.bin"}).assert_status(200, 201).json()
    assert done.get("sha256") == sha256_hex(blob)

    bad_init = ctx.http.post(
        "/api/v1/media/upload/init",
        bearer_token=user.token,
        json_body={"size_bytes": 512, "filename": "bad.bin", "chunk_size": 512, "expected_sha256": "0" * 64},
    ).assert_status(200, 201).json()
    ctx.http.put(f"/api/v1/media/upload/{bad_init['upload_id']}/part/0", bearer_token=user.token, raw_body=b"X" * 512).assert_status(200)
    ctx.http.post(f"/api/v1/media/upload/{bad_init['upload_id']}/complete", bearer_token=user.token, json_body={"filename": "bad.bin"}).assert_status(400)


@td_e2e_test(
    "TEST-TD-T2-MEDIA-005", 2, ["TD-F38"], "live",
    "Private chat media streaming strictly emits 'private' Cache-Control (never 'public') and blocks non-members (403).",
)
def test_t2_media_005_private_cache_control_enforced(ctx: RunContext) -> None:
    alice = ctx.register_user("t2md05a")
    outsider = ctx.register_user("t2md05o")
    grp = ctx.create_chat(alice, chat_type="group", title="CacheCtlRoom")
    up = ctx.upload_bytes(alice, b"confidential-doc-bytes", filename="conf.txt", mime_type="text/plain", chat_id=grp["chat_id"])
    r_ok = ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=alice.token).assert_status(200)
    verify_private_cache_control(r_ok.header("cache-control"))
    ctx.http.get(f"/api/v1/media/stream/{up['file_id']}", bearer_token=outsider.token).assert_status(403, 404)


@td_e2e_test(
    "TEST-TD-T2-MEDIA-006", 2, ["TD-F39"], "live",
    "Installing unknown sticker set returns 404 and creating empty/malformed sticker pack returns 400.",
)
def test_t2_media_006_sticker_pack_negative_bounds(ctx: RunContext) -> None:
    user = ctx.register_user("t2md06")
    ctx.http.post("/api/v1/stickers/sets/nonexistent_pack_9999/install", bearer_token=user.token, json_body={"install": True}).assert_status(404)
    ctx.http.post("/api/v1/stickers/sets", bearer_token=user.token, json_body={"short_name": "", "title": "", "stickers": []}).assert_status(400)


@td_e2e_test(
    "TEST-TD-T2-MEDIA-007", 2, ["TD-F40"], "live",
    "Invalid GIF upload metadata returns 400 and GET /api/v1/gifs/search?limit=500 clamps result count safely (<= 50).",
)
def test_t2_media_007_gif_negative_and_limit_clamp(ctx: RunContext) -> None:
    user = ctx.register_user("t2md07")
    ctx.http.post("/api/v1/gifs", bearer_token=user.token, json_body={"file_id": "", "title": ""}).assert_status(400)
    res = ctx.http.get("/api/v1/gifs/search", bearer_token=user.token, query={"q": "", "limit": 500}).assert_status(200).json()
    assert isinstance(res.get("gifs"), list) and len(res["gifs"]) <= 50


@td_e2e_test(
    "TEST-TD-T2-MEDIA-008", 2, ["TD-F41"], "live",
    "Sending MessageContent::Location with out-of-range latitude/longitude (91.0, -95.0, 181.0) returns 400.",
)
def test_t2_media_008_location_oob_coordinates_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2md08")
    grp = ctx.create_chat(user, chat_type="group", title="BadGeoRoom")
    for lat, lon in ((91.0, 0.0), (-95.0, 10.0), (10.0, 181.0)):
        ctx.http.post(
            f"/api/v1/chats/{grp['chat_id']}/messages",
            bearer_token=user.token,
            json_body={"content": {"type": "Location", "data": {"latitude": lat, "longitude": lon}}},
        ).assert_status(400)
    hist = ctx.http.get(f"/api/v1/chats/{grp['chat_id']}/messages", bearer_token=user.token).assert_status(200).json()
    assert len(hist.get("messages", [])) == 0


@td_e2e_test(
    "TEST-TD-T2-MEDIA-009", 2, ["TD-F42"], "live",
    "EC-15: OpenGraph preview and Instant View fetch strictly reject SSRF private/loopback/metadata URLs (400/403).",
    edge_case="EC-15",
)
def test_t2_media_009_opengraph_iv_ssrf_blocked_ec15(ctx: RunContext) -> None:
    user = ctx.register_user("t2md09")
    ssrf_urls = (
        "http://127.0.0.1:8080/health",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/admin",
        "http://[::1]:8080/",
        "http://0.0.0.0/",
        "http://0177.0.0.1/",
        "http://127.1/",
    )
    for bad_url in ssrf_urls:
        assert is_ssrf_blocked_url(bad_url)[0] is True
        r_og = ctx.http.post("/api/v1/media/webpage-preview", bearer_token=user.token, json_body={"url": bad_url})
        assert r_og.status in (400, 403), f"SSRF OpenGraph bypass for {bad_url}: HTTP {r_og.status}"
        r_iv = ctx.http.get("/api/v1/iv/fetch", bearer_token=user.token, query={"url": bad_url})
        assert r_iv.status in (400, 403), f"SSRF IV bypass for {bad_url}: HTTP {r_iv.status}"


@td_e2e_test(
    "TEST-TD-T2-MEDIA-010", 2, ["TD-F42", "TD-F33"], "static",
    "EC-18: Instant View rich block-to-text conversion preserves blank paragraph separator lines (\\n\\n) verbatim.",
    edge_case="EC-18",
)
def test_t2_media_010_iv_blank_paragraph_lines_ec18(ctx: RunContext) -> None:
    blocks = [
        {"type": "heading", "text": "Title"},
        {"type": "paragraph", "text": "First paragraph."},
        {"type": "paragraph", "text": "Second paragraph."},
    ]
    plain = render_iv_blocks_to_text(blocks)
    assert plain == "Title\n\nFirst paragraph.\n\nSecond paragraph." and plain.count("\n\n") == 2
    copied = format_multi_select_copy([{"sender_name": "Alice", "text": "Line A"}, {"sender_name": "Bob", "text": "Line B"}])
    assert "\n\n" in copied
    lp_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_server/src/routes/link_preview.rs")
    assert 'md_parts.join("\\n\\n")' in lp_src, (
        "EC-18 SUT check: link_preview.rs extract_instant_view_blocks must join blocks with '\\n\\n' blank paragraph separators"
    )
    ent_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/stage/entities.rs")
    assert "RichBlock::Paragraph(Vec::new())" in ent_src, (
        "EC-18 SUT check: desktop entities.rs must preserve blank separator paragraphs"
    )


@td_e2e_test(
    "TEST-TD-T2-MEDIA-011", 2, ["TD-F43"], "static",
    "Desktop media editor handles missing source file safely without unwrap panic and tracks dirty-state discard.",
)
def test_t2_media_011_media_editor_missing_file_safety_static(ctx: RunContext) -> None:
    ed_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/boxes/modal_render_media_bg.rs")
    ed_idx = ed_src.find("pub fn render_media_editor")
    assert ed_idx != -1, "Missing render_media_editor in modal_render_media_bg.rs"
    ed_end = ed_src.find("pub fn render_background_picker", ed_idx)
    ed_body = ed_src[ed_idx : ed_end if ed_end != -1 else len(ed_src)]
    modals_src = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/app_shell/shell_modals.rs")
    arm_marker = "ModalActionOutcome::SendEditedMedia"
    arm_idx = modals_src.find(arm_marker)
    assert arm_idx != -1, "Missing SendEditedMedia arm in shell_modals.rs"
    arrow_idx = modals_src.find("=>", arm_idx + len(arm_marker))
    next_arm = modals_src.find("ModalActionOutcome::", arrow_idx + 2)
    arm_body = modals_src[arrow_idx + 2 : next_arm if next_arm != -1 else arrow_idx + 8000]
    assert ".unwrap()" not in arm_body and ".expect(" not in arm_body, (
        "Media editor SendEditedMedia handler contains unchecked .unwrap()/.expect() on file/image decode path!"
    )
    assert "No source media" in arm_body or "show_non_chat_toast" in arm_body, (
        "SendEditedMedia arm missing safe fallback error feedback for missing source media"
    )
    has_dirty_discard = any(
        tok in ed_body.lower()
        for tok in ("is_dirty", "has_unsaved", "confirm_discard", "discard_changes", "editor_dirty")
    )
    assert has_dirty_discard, (
        "TD-F43 desktop gap: render_media_editor lacks dirty-state / unsaved-edit discard guard on cancel/close"
    )


@td_e2e_test(
    "TEST-TD-T2-MEDIA-012", 2, ["TD-F58"], "static",
    "EC-09: MediaViewer enforces NoForwards copy/save/forward restrictions on protected chat media.",
    edge_case="EC-09",
)
def test_t2_media_012_media_viewer_no_forwards_guard_ec09(ctx: RunContext) -> None:
    mv = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/media_viewer.rs")
    mv_ui = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/stage/media_viewer_ui.rs")
    assert "pub struct MediaViewer" in mv
    mv_low = mv.lower()
    ui_low = mv_ui.lower()
    has_mv_guard = any(tok in mv_low for tok in ("no_forwards", "protected_content", "is_protected", "can_save"))
    has_ui_guard = any(tok in ui_low for tok in ("no_forwards", "protected_content", "is_protected", "can_save"))
    assert has_mv_guard and has_ui_guard, (
        "EC-09 desktop gap: MediaViewer and media_viewer_ui.rs do not enforce NoForwards/protected_content/can_save restrictions on Save/Forward/Copy actions"
    )


@td_e2e_test(
    "TEST-TD-T2-MEDIA-013", 2, ["TD-F59", "TD-F60"], "static",
    "EC-09: Downloads Manager excludes protected NoForwards media and Audio Player handles zero-duration/corrupt tracks safely.",
    edge_case="EC-09",
)
def test_t2_media_013_downloads_no_forwards_and_audio_corrupt_ec09(ctx: RunContext) -> None:
    dm_code = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/drawer/downloads_manager.rs")
    ap_code = read_source_cleaned(ctx.repo_root, "crates/gpui_telegram_desktop/src/views/stage/audio_player_bar.rs")
    dm_low = dm_code.lower()
    ap_low = ap_code.lower()
    has_dm_noforwards = any(tok in dm_low for tok in ("no_forwards", "protected_content", "is_protected"))
    assert has_dm_noforwards, (
        "EC-09 desktop gap: downloads_manager.rs does not exclude protected/NoForwards chat media"
    )
    has_zero_dur_guard = "duration_ms > 0" in ap_code and ".clamp(0.0, 1.0)" in ap_code
    has_corrupt_guard = any(
        tok in ap_low
        for tok in ("playback_error", "corrupt", "audio_error", "error_message", "is_finite", "is_nan")
    )
    assert has_zero_dur_guard and has_corrupt_guard, (
        "TD-F59 desktop gap: audio_player_bar.rs must guard zero-duration division AND handle corrupt/error audio tracks safely"
    )
