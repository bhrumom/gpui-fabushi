//! Comprehensive unit tests for NOCA-absorbed CUA subsystems:
//! `state_txn`, `visual_zoom`, `transfer_broker`, and `lite_mode`.

use std::io::Cursor;
use std::sync::Arc;

use image::{ImageBuffer, ImageFormat, Rgba};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::lite_mode::{
    FabushiLiteModeService, LiteModeError, LiteServiceKind, LiteSessionStatus, match_lite_route,
};
use super::state_txn::{
    AdmissionRejectionClass, DEFAULT_IDEMPOTENCY_TTL_MS, DEFAULT_STATE_TTL_MS,
    IdempotencyReserveOutcome, MutationIdempotencyLedger, OpaqueIdAuthority, OpaqueIdKind,
    StateLane, StateTransactionRegistry, StateTxnError, classify_admission_error_code,
};
use super::transfer_broker::{
    StagedTransferBroker, TransferBrokerError, TransferEntryKind, TransferManifestEntry,
    TransferState, validate_safe_transfer_path,
};
use super::visual_zoom::{
    VisualZoomError, ZoomScreenshotRequest, parse_png_ihdr_dimensions, zoom_screenshot_png,
};
use crate::storage::FabushiStateDb;

#[test]
fn state_txn_detects_service_restart_stale_epoch_and_owner_lost_tombstone() {
    let reg1 = StateTransactionRegistry::new(DEFAULT_STATE_TTL_MS);
    let reg2 = StateTransactionRegistry::new(DEFAULT_STATE_TTL_MS);

    let header = reg1.record_observation("sess_1", StateLane::Visual, "win_42", "desktop:main");
    assert_eq!(header.resource_epoch, 1);

    // State ID from reg1 must fail on reg2 with wrong_service_instance.
    let err = reg2
        .admit_transaction("sess_1", &header.state_id, StateLane::Visual, 1)
        .unwrap_err();
    assert_eq!(err.code(), "wrong_service_instance");
    assert_eq!(err.rejection_class(), AdmissionRejectionClass::Refresh);

    // Two concurrent transactions admitted at epoch 1: first commits -> epoch 2; second fails state_stale!
    let txn_a = reg1
        .admit_transaction("sess_1", &header.state_id, StateLane::Visual, 2)
        .unwrap();
    let txn_b = reg1
        .admit_transaction("sess_1", &header.state_id, StateLane::Visual, 1)
        .unwrap();
    assert_eq!(reg1.commit_mutation(&txn_a).unwrap(), 2);
    let stale_err = reg1.commit_mutation(&txn_b).unwrap_err();
    assert_eq!(stale_err.code(), "state_stale");

    // Root generation bump invalidates older states.
    let h2 = reg1.record_observation("sess_1", StateLane::Semantic, "win_42", "ax:win_42");
    reg1.bump_root_generation("win_42");
    assert!(matches!(
        reg1.admit_transaction("sess_1", &h2.state_id, StateLane::Semantic, 1),
        Err(StateTxnError::RootGone { .. })
    ));

    // Opaque ID verification rejects tampered tags.
    let auth = OpaqueIdAuthority::new();
    let id = auth.mint(OpaqueIdKind::State, "scope_a");
    assert!(auth.verify(OpaqueIdKind::State, "scope_a", &id));
    assert!(!auth.verify(OpaqueIdKind::State, "scope_b", &id));

    // Idempotency ledger: replay cached response, reject conflict, tombstone crashed owner.
    let idem = MutationIdempotencyLedger::new(reg1.service_instance_id(), DEFAULT_IDEMPOTENCY_TTL_MS);
    assert_eq!(
        idem.reserve("s1", "k1", "/actions", "sha_a").unwrap(),
        IdempotencyReserveOutcome::Acquired
    );
    assert_eq!(
        idem.reserve("s1", "k1", "/actions", "sha_a").unwrap(),
        IdempotencyReserveOutcome::AlreadyInFlight
    );
    assert!(matches!(
        idem.reserve("s1", "k1", "/actions", "sha_DIFFERENT"),
        Err(StateTxnError::IdempotencyConflict { .. })
    ));
    idem.complete("s1", "k1", json!({"ok": true}));
    assert_eq!(
        idem.reserve("s1", "k1", "/actions", "sha_a").unwrap(),
        IdempotencyReserveOutcome::Replayed(json!({"ok": true}))
    );

    assert_eq!(
        idem.reserve("s1", "k_crash", "/actions", "sha_b").unwrap(),
        IdempotencyReserveOutcome::Acquired
    );
    idem.mark_owner_lost("s1", "k_crash");
    assert!(matches!(
        idem.reserve("s1", "k_crash", "/actions", "sha_b"),
        Err(StateTxnError::IdempotencyOwnerLost { .. })
    ));
    assert_eq!(
        classify_admission_error_code("visual_target_occluded"),
        Some(AdmissionRejectionClass::Refresh)
    );
    assert_eq!(
        classify_admission_error_code("unsupported_capability"),
        Some(AdmissionRejectionClass::Correct)
    );
}

#[test]
fn visual_zoom_crops_lanczos_remaps_coords_and_forbids_zoom_of_zoom() {
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_fn(200, 100, |x, y| Rgba([x as u8, y as u8, 255, 255]));
    let mut src_png = Vec::new();
    img.write_to(&mut Cursor::new(&mut src_png), ImageFormat::Png)
        .unwrap();
    assert_eq!(parse_png_ihdr_dimensions(&src_png).unwrap(), (200, 100));

    let res = zoom_screenshot_png(
        &src_png,
        &ZoomScreenshotRequest {
            observation_id: "obs_1".into(),
            x: 40,
            y: 20,
            width: 50,
            height: 25,
            output_width: 200,
            source_is_zoom: false,
        },
    )
    .unwrap();
    assert!(res.retained_evidence_only);
    assert_eq!(res.output_width, 200);
    assert_eq!(res.output_height, 100);
    assert_eq!(parse_png_ihdr_dimensions(&res.png_bytes).unwrap(), (200, 100));

    // Midpoint (100, 50) in zoomed image -> (40 + 25, 20 + 12.5) = (65.0, 32.5) in original!
    let (ox, oy) = res.coordinate_mapping.map_to_original(100.0, 50.0);
    assert!((ox - 65.0).abs() < 1e-6);
    assert!((oy - 32.5).abs() < 1e-6);

    // Zooming a zoom must fail closed.
    let err = zoom_screenshot_png(
        &res.png_bytes,
        &ZoomScreenshotRequest {
            observation_id: "obs_zoom".into(),
            x: 0,
            y: 0,
            width: 50,
            height: 50,
            output_width: 100,
            source_is_zoom: true,
        },
    )
    .unwrap_err();
    assert_eq!(err, VisualZoomError::ZoomOfZoomForbidden);
}

#[test]
fn transfer_broker_enforces_safe_paths_explicit_overwrite_and_idempotent_chunks() {
    let dir = TempDir::new().unwrap();
    let broker = StagedTransferBroker::new(dir.path()).unwrap();

    // Unsafe path rejection: traversal, Windows reserved names, stage/backup prefixes.
    assert!(validate_safe_transfer_path("../escape", false).is_err());
    assert!(validate_safe_transfer_path("dir/CON.txt", false).is_err());
    assert!(validate_safe_transfer_path(".stage-123/a", false).is_err());
    assert!(validate_safe_transfer_path("ok/file.txt", false).is_ok());

    let content = b"fabushi-verified-payload-bytes";
    let sha = hex::encode(Sha256::digest(content));
    let manifest = vec![
        TransferManifestEntry {
            path: ".".into(),
            kind: TransferEntryKind::Dir,
            size: 0,
            sha256: None,
        },
        TransferManifestEntry {
            path: "out.bin".into(),
            kind: TransferEntryKind::File,
            size: content.len() as u64,
            sha256: Some(sha),
        },
    ];

    // overwrite=true MUST fail without explicit approval even when task_approve_tools=true!
    let overwrite_denied = broker
        .begin_transfer("task1", "call_ov", "dest_pkg", true, true, None, manifest.clone())
        .unwrap_err();
    assert_eq!(overwrite_denied, TransferBrokerError::OverwriteApprovalRequired);

    // First transfer succeeds with idempotent chunk write & SHA-256 verification.
    let rec = broker
        .begin_transfer("task1", "call_1", "dest_pkg", false, true, None, manifest.clone())
        .unwrap();
    assert_eq!(
        broker
            .write_chunk("task1", &rec.transfer_id, "out.bin", 0, &content[..10])
            .unwrap(),
        10
    );
    // Re-writing same prefix idempotently succeeds; conflicting bytes fail.
    assert_eq!(
        broker
            .write_chunk("task1", &rec.transfer_id, "out.bin", 0, &content[..10])
            .unwrap(),
        10
    );
    assert!(matches!(
        broker.write_chunk("task1", &rec.transfer_id, "out.bin", 0, b"DIFF_BYTES"),
        Err(TransferBrokerError::ChunkConflict { .. })
    ));
    assert_eq!(
        broker
            .write_chunk("task1", &rec.transfer_id, "out.bin", 10, &content[10..])
            .unwrap(),
        content.len() as u64
    );
    let done = broker.finish_transfer("task1", &rec.transfer_id).unwrap();
    assert_eq!(done.state, TransferState::Completed);

    // Overwriting with explicit approval creates backup and atomically replaces destination!
    let rec2 = broker
        .begin_transfer(
            "task1",
            "call_2",
            "dest_pkg",
            true,
            true,
            Some(("req_99".into(), "call_2".into())),
            manifest,
        )
        .unwrap();
    broker
        .write_chunk("task1", &rec2.transfer_id, "out.bin", 0, content)
        .unwrap();
    let replaced = broker.finish_transfer("task1", &rec2.transfer_id).unwrap();
    assert_eq!(replaced.state, TransferState::Completed);
    assert!(replaced.backup_rel_path.is_some());
}

#[test]
fn lite_mode_enforces_route_allowlist_single_session_and_redaction() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(FabushiStateDb::open(dir.path().join("lite.db")).unwrap());
    let svc = FabushiLiteModeService::new(db);

    assert!(match_lite_route(LiteServiceKind::Computer, "POST", "/mouse/click").is_ok());
    assert!(match_lite_route(LiteServiceKind::Terminal, "GET", "/operation/op_123").is_ok());
    assert!(matches!(
        match_lite_route(LiteServiceKind::Computer, "GET", "/../etc/passwd"),
        Err(LiteModeError::InvalidPath { .. })
    ));
    assert!(matches!(
        match_lite_route(LiteServiceKind::Browser, "POST", "/unlisted/route"),
        Err(LiteModeError::UnknownRoute { .. })
    ));

    let s1 = svc.start_session(Some("lite_a"), false).unwrap();
    assert_eq!(s1.status, LiteSessionStatus::Running);
    // Starting second session without force fails.
    assert!(matches!(
        svc.start_session(Some("lite_b"), false),
        Err(LiteModeError::SessionAlreadyRunning { .. })
    ));
    // Starting with force interrupts lite_a and starts lite_b.
    let s2 = svc.start_session(Some("lite_b"), true).unwrap();
    assert_eq!(s2.session_id, "lite_b");
    let old = svc.session_status(Some("lite_a"), 10).unwrap();
    assert_eq!(old.status, LiteSessionStatus::Interrupted);
    assert_eq!(old.replaced_by.as_deref(), Some("lite_b"));

    let (_, log_entry) = svc
        .record_request(
            LiteServiceKind::Computer,
            "POST",
            "/actions",
            Some(&json!({ "api_key": "sk-secret-sentinel-999", "x": 10 })),
            Some(200),
            12,
            None,
        )
        .unwrap();
    assert!(!log_entry.redacted_body.as_deref().unwrap().contains("sk-secret-sentinel-999"));
    assert!(log_entry.redacted_body.as_deref().unwrap().contains("[redacted]"));

    let ended = svc.terminate_active_session(LiteSessionStatus::Succeeded).unwrap();
    assert_eq!(ended.status, LiteSessionStatus::Succeeded);
}
