use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_core::draft_journal::{
    DEFAULT_COALESCE_MS, DraftJournal, FlushReason, enforce_owner_only_0600,
};
use opencode_core::streaming::{
    CodeModeFlattener, ExecuteScriptPart, FLATTEN_THRESHOLD, FlattenedExecute, InnerToolCall,
    InnerToolStatus, LineReveal, LineRevealConfig, StepTiming, TurnTpsCalculator,
    snap_stream_slice,
};

fn unique_temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "opencode_core_test_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn snap_stream_slice_utf8_and_markdown_safety() {
    // UTF-8 multi-byte safety (CJK + emoji).
    let utf8 = "你好🚀世界";
    for idx in 0..=utf8.len() + 4 {
        let snapped = snap_stream_slice(utf8, idx);
        assert!(utf8.is_char_boundary(snapped));
    }
    assert_eq!(&utf8[..snap_stream_slice(utf8, 4)], "你");

    // Trailing unclosed * and ** snap back; closed *em* and **bold** stay intact.
    assert_eq!(&"hello **world**"[..snap_stream_slice("hello **world**", 7)], "hello ");
    assert_eq!(&"hello **world**"[..snap_stream_slice("hello **world**", 8)], "hello ");
    assert_eq!(
        &"hello **world**"[..snap_stream_slice("hello **world**", 14)],
        "hello **world"
    );
    assert_eq!(
        &"hello **world**"[..snap_stream_slice("hello **world**", 15)],
        "hello **world**"
    );
    assert_eq!(&"hi *em*"[..snap_stream_slice("hi *em*", 7)], "hi *em*");

    // Trailing unclosed backtick snaps back; closed inline code stays intact.
    assert_eq!(&"run `ls`"[..snap_stream_slice("run `ls`", 5)], "run ");
    assert_eq!(&"run `ls`"[..snap_stream_slice("run `ls`", 8)], "run `ls`");

    // Incomplete ``` fence opener snaps back until newline arrives.
    let fenced = "code:\n```rust\nlet x = 2 * 3;\n```";
    assert_eq!(&fenced[..snap_stream_slice(fenced, 9)], "code:\n");
    assert_eq!(&fenced[..snap_stream_slice(fenced, 13)], "code:\n");
    assert_eq!(&fenced[..snap_stream_slice(fenced, 14)], "code:\n```rust\n");
    // Inside fenced code block, `*` is NOT snapped as Markdown emphasis!
    assert_eq!(
        &fenced[..snap_stream_slice(fenced, 25)],
        "code:\n```rust\nlet x = 2 *"
    );

    // Partial [label](url link snaps back before `[` until closing `)` arrives.
    let link = "see [docs](https://example.com) now";
    assert_eq!(&link[..snap_stream_slice(link, 11)], "see ");
    assert_eq!(&link[..snap_stream_slice(link, 22)], "see ");
    assert_eq!(
        &link[..snap_stream_slice(link, 31)],
        "see [docs](https://example.com)"
    );
}

#[test]
fn line_reveal_ema_drip_80ms_drain_reduced_motion_and_seen_cache() {
    let cfg = LineRevealConfig::new(240.0, 80.0, false);
    assert_eq!(cfg.clamped_refresh_hz(), 120.0);
    assert_eq!(LineRevealConfig::new(30.0, 80.0, false).clamped_refresh_hz(), 60.0);

    let mut reveal = LineReveal::new(cfg);
    reveal.start_message("msg-1", "", false);
    reveal.push_delta("Streaming prose with smooth adaptive pacing ", Some(48.0));
    let step1 = reveal.tick(16.0).len();
    assert!(step1 > 0 && step1 < reveal.full_text().len());

    reveal.push_delta("and another delta chunk for linear drain.", Some(52.0));
    assert!(reveal.ema_batch_dt_ms() > 30.0 && reveal.ema_batch_dt_ms() < 70.0);
    reveal.finish();

    // Linearly drains over 80 ms: midway at 40 ms is partial, at 80 ms is 100% complete.
    let mid_len = reveal.tick(40.0).len();
    assert!(mid_len > step1 && mid_len < reveal.full_text().len());
    let done = reveal.tick(40.0).to_string();
    assert_eq!(done, reveal.full_text());
    assert!(!reveal.needs_animation_frame());
    assert!(reveal.has_seen("msg-1"));

    // Switching back to already-seen msg-1 immediately shows full text without replay!
    let full = reveal.full_text().to_string();
    reveal.start_message("msg-1", &full, false);
    assert_eq!(reveal.visible_text(), full);

    // reduced_motion flushes full text immediately.
    let mut rm = LineReveal::new(LineRevealConfig::new(60.0, 80.0, true));
    rm.start_message("msg-rm", "", false);
    rm.push_delta("Instant text **unclosed", Some(50.0));
    assert_eq!(rm.visible_text(), "Instant text **unclosed");
    assert!(!rm.needs_animation_frame());
}

#[test]
fn code_mode_flattener_repeat_collapse_500_call_cap_and_images() {
    assert_eq!(FLATTEN_THRESHOLD, 10);

    // Streaming script stays as ScriptCard.
    let streaming = ExecuteScriptPart {
        is_streaming: true,
        tool_calls: vec![InnerToolCall {
            id: "1".into(),
            tool_name: "read".into(),
            args_summary: "src/lib.rs".into(),
            status: InnerToolStatus::Completed,
            output_preview: None,
        }],
        images: vec![],
        runtime_error: None,
    };
    assert!(matches!(
        CodeModeFlattener::flatten(&streaming),
        FlattenedExecute::ScriptCard {
            total_calls: 1,
            is_streaming: true,
            ..
        }
    ));

    // Consecutive identical calls collapse + trailing images attach to last Completed row.
    let repeated = ExecuteScriptPart {
        is_streaming: false,
        tool_calls: vec![
            InnerToolCall {
                id: "c1".into(),
                tool_name: "read".into(),
                args_summary: "  src/lib.rs  ".into(),
                status: InnerToolStatus::Completed,
                output_preview: Some("v1".into()),
            },
            InnerToolCall {
                id: "c2".into(),
                tool_name: "read".into(),
                args_summary: "src/lib.rs".into(),
                status: InnerToolStatus::Completed,
                output_preview: Some("v2".into()),
            },
            InnerToolCall {
                id: "c3".into(),
                tool_name: "shell".into(),
                args_summary: "cargo test".into(),
                status: InnerToolStatus::Errored,
                output_preview: Some("failed".into()),
            },
        ],
        images: vec!["media:img1".into()],
        runtime_error: Some("TypeError: boom".into()),
    };
    match CodeModeFlattener::flatten(&repeated) {
        FlattenedExecute::Flattened {
            rows,
            runtime_error,
        } => {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].repeat_count, 2);
            assert_eq!(rows[0].last_id, "c2");
            assert_eq!(rows[0].images, vec!["media:img1"]);
            assert!(rows[1].images.is_empty());
            assert_eq!(runtime_error.as_deref(), Some("TypeError: boom"));
        }
        other => panic!("expected Flattened, got {other:?}"),
    }

    // 500 distinct calls hit early-exit cap (> FLATTEN_THRESHOLD) -> ScriptCard.
    let fanout_500 = ExecuteScriptPart {
        is_streaming: false,
        tool_calls: (0..500)
            .map(|i| InnerToolCall {
                id: format!("id-{i}"),
                tool_name: "read".into(),
                args_summary: format!("file_{i}.rs"),
                status: InnerToolStatus::Completed,
                output_preview: None,
            })
            .collect(),
        images: vec![],
        runtime_error: None,
    };
    assert_eq!(
        CodeModeFlattener::flatten(&fanout_500),
        FlattenedExecute::ScriptCard {
            total_calls: 500,
            is_streaming: false,
            runtime_error: None,
        }
    );
}

#[test]
fn turn_tps_calculator_excludes_ttft_and_tool_wait() {
    assert_eq!(TurnTpsCalculator::compute(&[]), None);

    // Step 1: TTFT wait 0..5000ms (excluded!), streams 100 tokens over 5000..7000ms (2s).
    // Tool wait: 7000..27000ms (20s, excluded!).
    // Step 2: streams 300 tokens over 27000..30000ms (3s).
    // Weighted TPS = (100 + 300) / (2s + 3s) = 400 / 5s = 80.0 tok/s!
    let steps = [
        StepTiming {
            output_tokens: 100,
            first_token_ms: Some(5_000),
            streamed_ms: Some(7_000),
            finished: true,
        },
        StepTiming {
            output_tokens: 300,
            first_token_ms: Some(27_000),
            streamed_ms: Some(30_000),
            finished: true,
        },
    ];
    let tps = TurnTpsCalculator::compute(&steps).expect("valid TPS");
    assert!((tps - 80.0).abs() < 1e-9, "expected 80.0 tok/s, got {tps}");

    // Any unfinished step returns None.
    let unfinished = [
        steps[0],
        StepTiming {
            finished: false,
            ..steps[1]
        },
    ];
    assert_eq!(TurnTpsCalculator::compute(&unfinished), None);

    // Zero duration returns None.
    let zero_dur = [StepTiming {
        output_tokens: 50,
        first_token_ms: Some(1_000),
        streamed_ms: Some(1_000),
        finished: true,
    }];
    assert_eq!(TurnTpsCalculator::compute(&zero_dur), None);
}

#[test]
fn draft_journal_coalescing_hide_flush_crash_recovery_and_0600_hygiene() {
    let dir = unique_temp_dir("draft_journal");
    let journal_path = dir.join("draft_journal.json");

    let mut journal = DraftJournal::new(&journal_path, DEFAULT_COALESCE_MS);
    let r1 = journal.record_edit("chat:1", "hello", 1_000);
    let r2 = journal.record_edit("chat:1", "hello world", 1_100);
    let r3 = journal.record_edit("chat:2", "second chat", 1_150);
    assert_eq!((r1, r2, r3), (1, 2, 3));

    // Coalescing window (250ms from first dirty at 1000ms).
    assert!(!journal.should_flush(1_249));
    assert!(!journal.tick_flush(1_249).unwrap());
    assert!(journal.should_flush(1_250));
    assert!(journal.tick_flush(1_250).unwrap());
    assert_eq!(journal.last_flush_reason(), Some(FlushReason::Coalesced));
    assert!(!journal.is_dirty());

    // Immediate hide flush before coalesce deadline.
    let r4 = journal.record_edit("chat:3", "saved on hide", 2_000);
    assert_eq!(r4, 4);
    assert!(!journal.should_flush(2_050));
    assert!(journal.flush_now(FlushReason::Hide).unwrap());
    assert_eq!(journal.last_flush_reason(), Some(FlushReason::Hide));
    assert!(!dir.join("draft_journal.json.tmp").exists());

    // Simulate a torn/corrupt crash tail (truncated JSON + invalid UTF-8 bytes).
    {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&journal_path)
            .unwrap();
        f.write_all(b"{\"chat_key\":\"chat:9\",\"text\":\"trunc")
            .unwrap();
        f.write_all(&[0xff, 0xfe, b'\n']).unwrap();
    }

    // Recovery survives corrupt tail and filters strictly by min_rev.
    let all = DraftJournal::recover_from_disk(&journal_path).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].chat_key, "chat:1");
    assert_eq!(all[0].text, "hello world");
    assert_eq!(all[2].chat_key, "chat:3");
    assert_eq!(all[2].text, "saved on hide");

    let newer = DraftJournal::recover_from_disk_since(&journal_path, 2).unwrap();
    assert_eq!(newer.len(), 2);
    assert_eq!(newer[0].draft_rev, 3);
    assert_eq!(newer[1].draft_rev, 4);

    // Verify 0600 enforcement on SQLite .db + -wal + -shm sidecars!
    let db_path = dir.join("opencode.db");
    let wal_path = dir.join("opencode.db-wal");
    let shm_path = dir.join("opencode.db-shm");
    fs::write(&db_path, b"db").unwrap();
    fs::write(&wal_path, b"wal").unwrap();
    fs::write(&shm_path, b"shm").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let loose = fs::Permissions::from_mode(0o644);
        fs::set_permissions(&db_path, loose.clone()).unwrap();
        fs::set_permissions(&wal_path, loose.clone()).unwrap();
        fs::set_permissions(&shm_path, loose).unwrap();

        enforce_owner_only_0600(&db_path).unwrap();

        for p in [&db_path, &wal_path, &shm_path, &journal_path] {
            let mode = fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "expected 0600 on {}", p.display());
        }
    }
    #[cfg(not(unix))]
    {
        enforce_owner_only_0600(&db_path).unwrap();
    }

    // Open existing journal from disk, verify monotonic rev & clear_draft tombstone semantics.
    let mut reopened = DraftJournal::open(&journal_path).unwrap();
    assert_eq!(reopened.current_rev(), 4);
    assert_eq!(reopened.get("chat:3").unwrap().text, "saved on hide");
    let r5 = reopened.clear_draft("chat:3", 3_000);
    assert_eq!(r5, 5);
    assert!(reopened.flush_now(FlushReason::Close).unwrap());
    let after_clear = DraftJournal::recover_from_disk(&journal_path).unwrap();
    let chat3 = after_clear.iter().find(|e| e.chat_key == "chat:3").unwrap();
    assert_eq!(chat3.text, "");
    assert_eq!(chat3.draft_rev, 5);

    let _ = fs::remove_dir_all(&dir);
}
