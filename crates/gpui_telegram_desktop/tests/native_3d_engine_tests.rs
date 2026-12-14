//! Integration tests for `gpui_telegram_desktop::views::scenes_native`
//! (Zero-WebView Native 3D Stage Engine, `.fbscene` C-ABI layout parity, Gribb-Hartmann frustum
//! culling + 3-tier distance LOD, tile-binned BGRA8 / Metal 3D rendering, 6DoF free-roam +
//! Aboard-Bullet-Train + Great-Turn controls, and `VideoTwinHandoffController` atomic pose handoff).

use std::sync::Arc;

use fabushi_harness::brand::BrandConfigPaths;
use fabushi_harness::native_scene::{
    BakedTextureKind, NativeSceneCacheLimits, NativeSceneCacheStore, PlaybackTrack,
};
use gpui_telegram_desktop::views::scenes_native::{
    CameraKeyCommandOutcome, FabushiNativeFrameUniforms, FabushiNativeInstance64,
    FabushiNativeMeshRange, FabushiNativePointLight, FabushiNativeVertex32, Native3DStageEngine,
    NativeCameraMode, build_mesh_ranges_for_bundle, extract_baked_texture_mip0,
    extract_metal_frustum_planes, halton_sequence, invert_mat4_col_major,
    is_native_3d_scene_candidate,
};

fn make_temp_cache_store() -> (tempfile::TempDir, Arc<NativeSceneCacheStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let brand_paths = BrandConfigPaths::for_home(dir.path().to_path_buf());
    let store = NativeSceneCacheStore::for_brand_paths(
        brand_paths,
        NativeSceneCacheLimits::default(),
    )
    .expect("open temp NativeSceneCacheStore");
    (dir, Arc::new(store))
}

#[test]
fn c_abi_layouts_and_zero_copy_fbscene_sections_match_bit_for_bit() {
    assert_eq!(std::mem::size_of::<FabushiNativeVertex32>(), 32);
    assert_eq!(std::mem::size_of::<FabushiNativeInstance64>(), 64);
    assert_eq!(std::mem::size_of::<FabushiNativeMeshRange>(), 32);
    assert_eq!(std::mem::size_of::<FabushiNativePointLight>(), 32);
    assert_eq!(std::mem::size_of::<FabushiNativeFrameUniforms>(), 592);

    assert!(is_native_3d_scene_candidate("world-slices-xxl"));
    assert!(is_native_3d_scene_candidate(
        "io.fabushi.showcase.world-slices-xxl"
    ));
    assert!(is_native_3d_scene_candidate("time-slices-xl"));
    assert!(!is_native_3d_scene_candidate("calculator-2d-widget"));

    let (_tmp, store) = make_temp_cache_store();
    let bundle = store
        .get_or_bake_flagship("io.fabushi.showcase.world-slices-xxl")
        .expect("bake world-slices-xxl .fbscene");

    assert_eq!((bundle.vertices_raw_bytes().as_ptr() as usize) % 64, 0);
    assert_eq!((bundle.indices_raw_bytes().as_ptr() as usize) % 64, 0);
    assert_eq!((bundle.instances_raw_bytes().as_ptr() as usize) % 64, 0);
    assert!(bundle.vertex_count() > 1_000);
    assert!(bundle.index_count() > 3_000);
    assert!(bundle.instance_count() >= 16);

    let mesh_ranges = build_mesh_ranges_for_bundle(&bundle);
    assert_eq!(mesh_ranges.len(), bundle.metadata().submeshes.len());
    assert!(mesh_ranges.iter().all(|m| m.index_count >= 3 && m.base_vertex == 0));

    let (seed_bytes, sw, sh) =
        extract_baked_texture_mip0(&bundle, BakedTextureKind::SeedNoise2D).expect("seed_tex mip0");
    assert_eq!(seed_bytes.len(), (sw * sh * 4) as usize);

    let (cum_bytes, cw, ch) =
        extract_baked_texture_mip0(&bundle, BakedTextureKind::CumulusVolume3DAtlas)
            .expect("cumulus_3d mip0");
    assert_eq!(cum_bytes.len(), (cw * ch * 4) as usize);
}

#[test]
fn stage_engine_renders_authentic_shaded_3d_frames_with_frustum_culling_and_3_tier_lod() {
    let (_tmp, store) = make_temp_cache_store();
    let archive_path = _tmp.path().join("cache/fabushi_native_3d.metallib.bin");
    let mut engine = Native3DStageEngine::with_cache_store(Some(store), Some(archive_path));

    engine
        .activate_flagship_card("world-slices-xxl", 1_000, None)
        .expect("activate world-slices-xxl");

    // Settle past 55ms threshold so stage transitions to LiveNative3D and renders a full 3D frame.
    let snap = engine.tick_and_render(60, 480, 270);
    assert!(snap.has_presentable_frame);
    assert!(snap.handoff.track.is_live_native_3d());
    assert!(snap.telemetry.rendered_frames >= 1);

    let total_instances = engine
        .active_bundle()
        .expect("active bundle")
        .instance_count() as u32;
    assert!(
        snap.telemetry.visible_instances > 0,
        "expected visible 3D instances in frustum"
    );
    assert!(
        snap.telemetry.visible_instances < total_instances,
        "Gribb-Hartmann frustum culling + LOD mask must cull off-screen/non-matching LOD instances ({} visible vs {} total)",
        snap.telemetry.visible_instances,
        total_instances
    );
    assert_eq!(
        snap.telemetry.lod0_instances
            + snap.telemetry.lod1_instances
            + snap.telemetry.lod2_instances,
        snap.telemetry.visible_instances
    );

    // Verify rendered BGRA8 frame contains genuine varied 3D shading (sky + world geometry)
    let (bgra_a, w, h) = engine
        .render_cpu_reference_bgra(320, 180)
        .expect("reference bgra frame A");
    assert_eq!(bgra_a.len(), (w * h * 4) as usize);

    let unique_colors: std::collections::HashSet<[u8; 3]> = bgra_a
        .chunks_exact(4)
        .step_by(7)
        .map(|px| [px[0], px[1], px[2]])
        .collect();
    assert!(
        unique_colors.len() > 48,
        "rendered 3D frame must have rich multi-material shading, got only {} distinct sampled colors",
        unique_colors.len()
    );

    // Jump to Country #3 bookmark and verify rendered pixels genuinely change for the new 3D viewpoint!
    let jump = engine.handle_key_event("3", true, false);
    assert_eq!(jump, CameraKeyCommandOutcome::JumpedToBookmark(2));
    let _ = engine.tick_and_render(16, 320, 180);
    let (bgra_b, _, _) = engine
        .render_cpu_reference_bgra(320, 180)
        .expect("reference bgra frame B");
    let differing_bytes = bgra_a
        .iter()
        .zip(bgra_b.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        differing_bytes > bgra_a.len() / 10,
        "3D frame must update significantly after camera bookmark jump (differing bytes: {differing_bytes})"
    );
}

#[test]
fn rapid_swipe_flick_holds_video_twin_track_and_commits_zero_pose_delta_handoff() {
    let (_tmp, store) = make_temp_cache_store();
    let mut engine = Native3DStageEngine::with_cache_store(Some(store), None);

    // Rapid flick across 3 cards (< 180ms between swipes, < 55ms dwell per card)
    engine
        .activate_flagship_card("world-slices-xxl", 1_000, None)
        .expect("card 1");
    let s1 = engine.tick_and_render(16, 320, 180);
    assert!(s1.handoff.track.is_hardware_video_twin());
    let frames_after_initial_hold = engine.telemetry().rendered_frames;

    // Second 16ms tick while still < 55ms dwell must NOT spin continuous 3D renders
    let s1b = engine.tick_and_render(16, 320, 180);
    assert!(s1b.handoff.track.is_hardware_video_twin());
    assert_eq!(engine.telemetry().rendered_frames, frames_after_initial_hold);

    // Flick quickly to next card at t = 1_090ms (90ms swipe interval -> rapid_flick_streak >= 1)
    engine
        .activate_flagship_card("time-slices-xl", 1_090, None)
        .expect("card 2");
    assert_eq!(engine.handoff_controller().rapid_flick_streak(), 1);
    let s2 = engine.tick_and_render(20, 320, 180);
    assert!(s2.handoff.track.is_hardware_video_twin());

    // Settle past 55ms threshold (+40ms -> dwell = 60ms): atomic handoff to LiveNative3D!
    let s3 = engine.tick_and_render(40, 320, 180);
    match s3.handoff.track {
        PlaybackTrack::LiveNative3D {
            synced_pose,
            interactive,
        } => {
            assert!(!interactive);
            let expected_pose = engine
                .active_bundle()
                .expect("bundle")
                .sample_tour_pose(s3.handoff.live_tour_t_secs);
            let delta = synced_pose.pose_delta(&expected_pose);
            assert!(
                delta.is_exact_zero(),
                "handoff pose delta must be exact 0.0, got {delta:?}"
            );
        }
        other => panic!("expected LiveNative3D after 60ms dwell, got {other:?}"),
    }

    // Also test immediate pointer_down takeover at 12ms dwell (< 55ms)
    engine
        .activate_flagship_card("spectrum-slices", 2_000, None)
        .expect("card 3");
    engine.handle_pointer_down(160.0, 90.0);
    let s4 = engine.tick_and_render(12, 320, 180);
    assert_eq!(
        s4.camera_mode,
        NativeCameraMode::FreeRoam6DoF,
        "pointer_down must immediately engage interactive 6DoF free-roam"
    );
    assert!(matches!(
        s4.handoff.track,
        PlaybackTrack::LiveNative3D {
            interactive: true,
            ..
        }
    ));
}

#[test]
fn interactive_6dof_free_roam_aboard_train_great_turn_and_auto_tour_resume_work() {
    let (_tmp, store) = make_temp_cache_store();
    let mut engine = Native3DStageEngine::with_cache_store(Some(store), None);
    engine
        .activate_flagship_card("world-slices-xxl", 5_000, None)
        .expect("activate world-slices-xxl");
    let _ = engine.tick_and_render(60, 320, 180);

    let start_pos = engine.camera_rig().pose().pos;

    // Hold W + E with Shift sprint and advance 100ms
    assert_eq!(
        engine.handle_key_event("w", true, true),
        CameraKeyCommandOutcome::MovementUpdated
    );
    assert_eq!(
        engine.handle_key_event("e", true, true),
        CameraKeyCommandOutcome::MovementUpdated
    );
    let snap_roam = engine.tick_and_render(100, 320, 180);
    assert_eq!(snap_roam.camera_mode, NativeCameraMode::FreeRoam6DoF);
    assert!(
        snap_roam.camera_pose.pos[1] > start_pos[1],
        "E key must elevate camera Y ({} -> {})",
        start_pos[1],
        snap_roam.camera_pose.pos[1]
    );
    let _ = engine.handle_key_event("w", false, false);
    let _ = engine.handle_key_event("e", false, false);

    // Pointer orbit changes orientation quaternion
    let quat_before = engine.camera_rig().pose().quat;
    engine.handle_pointer_down(100.0, 100.0);
    assert!(engine.handle_pointer_move(165.0, 124.0));
    engine.handle_pointer_up();
    let quat_after = engine.camera_rig().pose().quat;
    assert_ne!(quat_before, quat_after);

    // `B` key triggers Great-Turn phase animation toward 0.5 -> 1.0
    let turn_before = engine.camera_rig().pose().turn_phase;
    assert_eq!(
        engine.handle_key_event("b", true, false),
        CameraKeyCommandOutcome::TriggeredGreatTurn
    );
    let snap_turn = engine.tick_and_render(120, 320, 180);
    assert!(
        (snap_turn.camera_pose.turn_phase - turn_before).abs() > 0.02,
        "Great-Turn phase must animate after pressing B"
    );

    // `C` key mounts camera aboard the moving bullet train on the sky-bridge viaduct
    assert_eq!(
        engine.handle_key_event("c", true, false),
        CameraKeyCommandOutcome::ToggledAboardTrain(true)
    );
    let snap_train_a = engine.tick_and_render(16, 320, 180);
    assert_eq!(snap_train_a.camera_mode, NativeCameraMode::AboardBulletTrain);
    let snap_train_b = engine.tick_and_render(120, 320, 180);
    assert_ne!(
        snap_train_a.camera_pose.pos, snap_train_b.camera_pose.pos,
        "aboard-train camera must travel along viaduct track"
    );

    // `T` key resumes guided Auto-Tour
    assert_eq!(
        engine.handle_key_event("t", true, false),
        CameraKeyCommandOutcome::ResumedAutoTour
    );
    let snap_tour = engine.tick_and_render(16, 320, 180);
    assert_eq!(snap_tour.camera_mode, NativeCameraMode::AutoTour);
}

#[test]
fn metal_clip_space_frustum_planes_matrix_inverse_and_halton_jitter_are_accurate() {
    for phase in 1..=16 {
        let jx = halton_sequence(phase, 2);
        let jy = halton_sequence(phase, 3);
        assert!(jx > 0.0 && jx < 1.0);
        assert!(jy > 0.0 && jy < 1.0);
    }

    let pose = fabushi_harness::native_scene::CameraPose {
        t_secs: 0.0,
        pos: [0.0, 20.0, 100.0],
        quat: [0.0, 0.0, 0.0, 1.0], // looking toward -Z
        fov_deg: 60.0,
        turn_phase: 0.0,
    };
    let vp = pose.view_proj_metal_col_major(16.0 / 9.0, 1.0, 1000.0);
    let inv_vp = invert_mat4_col_major(&vp).expect("invertible view_proj");

    // Verify vp * inv_vp == Identity
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += vp[k * 4 + row] * inv_vp[col * 4 + k];
            }
            let expected = if col == row { 1.0 } else { 0.0 };
            assert!(
                (sum - expected).abs() < 1e-3,
                "vp * inv_vp[{row},{col}] = {sum}, expected {expected}"
            );
        }
    }

    let planes = extract_metal_frustum_planes(&vp);
    let inside = |p: [f32; 3], r: f32| -> bool {
        planes
            .iter()
            .all(|pl| pl[0] * p[0] + pl[1] * p[1] + pl[2] * p[2] + pl[3] >= -r)
    };
    // Point 50m directly ahead (-Z from z=100 is z=50, y=20) is inside
    assert!(inside([0.0, 20.0, 50.0], 1.0));
    // Point behind camera (z=150) is outside near plane
    assert!(!inside([0.0, 20.0, 150.0], 1.0));
    // Point beyond far=1000m (z=-1200) is outside far plane
    assert!(!inside([0.0, 20.0, -1200.0], 1.0));
}
