//! Integration & Visual Render Verification Tests for the Native `.fworld` v2 Engine.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::fworld::{
    CameraPose, FBWORLD_FLAG_HAS_CLOUDS, FBWORLD_FLAG_HAS_GREAT_TURN, FBWORLD_FLAG_HAS_TRAIN,
    FBWORLD_FLAG_HAS_WATER, FWorldBuildInput, FWorldCameraKey, FWorldInstance64, FWorldLight,
    FWorldMaterialId, FWorldMeshDesc, FWorldMetaJson, FWorldNodeKeyframe, FWorldNodeTrackHeader,
    FWorldStore, FWorldVertex24, MESH_FLAG_CAST_SHADOW, MESH_FLAG_DOUBLE_SIDED,
    NODE_TRACK_FLAG_GREAT_TURN, NODE_TRACK_FLAG_TRAIN, OwnedFWorld, encode_fworld_zstd,
    encode_oct_normal, mat4_mul_col_major,
};
use gpui_telegram_desktop::views::fworld_stage::{
    CpuRasterConfig, FWorldCameraController, FWorldCameraMode, FWorldInstance64C, FWorldLightC,
    FWorldMeshDescC, FWorldStageEngine, FWorldVertex24C, build_upload_desc,
    compute_inverse_view_proj, mat4_invert_col_major, render_fworld_frame_bgra,
    render_fworld_frame_rgba, render_fworld_snapshot_png, render_fworld_snapshot_png_with_pose,
    verify_zero_copy_alignment,
};

fn build_test_cube_mesh(
    first_index: u32,
    vertex_offset: u32,
    material_id: u16,
    color: [u8; 4],
    half: f32,
) -> (FWorldMeshDesc, Vec<FWorldVertex24>, Vec<u32>) {
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, 1.0],
            [
                [-half, -half, half],
                [half, -half, half],
                [half, half, half],
                [-half, half, half],
            ],
        ),
        (
            [0.0, 0.0, -1.0],
            [
                [half, -half, -half],
                [-half, -half, -half],
                [-half, half, -half],
                [half, half, -half],
            ],
        ),
        (
            [1.0, 0.0, 0.0],
            [
                [half, -half, half],
                [half, -half, -half],
                [half, half, -half],
                [half, half, half],
            ],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [-half, -half, -half],
                [-half, -half, half],
                [-half, half, half],
                [-half, half, -half],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [
                [-half, half, half],
                [half, half, half],
                [half, half, -half],
                [-half, half, -half],
            ],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [-half, -half, -half],
                [half, -half, -half],
                [half, -half, half],
                [-half, -half, half],
            ],
        ),
    ];

    let mut verts = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (fi, (n, corners)) in faces.iter().enumerate() {
        let base = (fi * 4) as u32;
        let oct = encode_oct_normal(*n);
        let uvs = [[0, 0], [65535, 0], [65535, 65535], [0, 65535]];
        for (ci, pos) in corners.iter().enumerate() {
            verts.push(FWorldVertex24 {
                pos: *pos,
                oct_normal: oct,
                uv_unorm16: uvs[ci],
                color_rgba8: color,
            });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    let mesh = FWorldMeshDesc {
        first_index,
        index_count: indices.len() as u32,
        vertex_offset,
        vertex_count: verts.len() as u32,
        bounds_center: [0.0, 0.0, 0.0],
        bounds_radius: half * 1.75,
        material_id,
        flags: MESH_FLAG_CAST_SHADOW | MESH_FLAG_DOUBLE_SIDED,
        lod_max_dist: 0.0,
        pad: [0, 0],
    };
    (mesh, verts, indices)
}

fn make_synthetic_multi_material_world() -> Arc<OwnedFWorld> {
    let mut meshes = Vec::new();
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut instances = Vec::new();

    let palette: [(u16, [u8; 4], [f32; 3], [f32; 3], u16); 6] = [
        (
            FWorldMaterialId::Terrain.as_u16(),
            [74, 148, 86, 255],
            [0.0, -3.0, 0.0],
            [26.0, 2.0, 26.0],
            0,
        ),
        (
            FWorldMaterialId::Water.as_u16(),
            [28, 148, 198, 220],
            [0.0, -1.6, 12.0],
            [30.0, 0.4, 10.0],
            0,
        ),
        (
            FWorldMaterialId::Town.as_u16(),
            [225, 196, 162, 255],
            [-8.0, 4.0, -4.0],
            [4.5, 9.0, 4.5],
            1,
        ),
        (
            FWorldMaterialId::Brick.as_u16(),
            [188, 76, 58, 255],
            [7.0, 3.0, -6.0],
            [4.0, 7.0, 4.0],
            1,
        ),
        (
            FWorldMaterialId::Leaf.as_u16(),
            [52, 164, 68, 255],
            [-14.0, 2.0, 4.0],
            [3.2, 4.0, 3.2],
            1,
        ),
        (
            FWorldMaterialId::Train.as_u16(),
            [236, 240, 248, 255],
            [0.0, 0.0, 0.0],
            [2.4, 1.8, 5.0],
            2,
        ),
    ];

    for (mi, &(mat_id, col, pos, scale, node_id)) in palette.iter().enumerate() {
        let (mesh, vs, is) = build_test_cube_mesh(
            indices.len() as u32,
            vertices.len() as u32,
            mat_id,
            col,
            1.0,
        );
        meshes.push(mesh);
        vertices.extend(vs);
        indices.extend(is);
        instances.push(FWorldInstance64 {
            local_mat_3x4: [
                scale[0], 0.0, 0.0, pos[0],
                0.0, scale[1], 0.0, pos[1],
                0.0, 0.0, scale[2], pos[2],
            ],
            bounds_radius: scale[0].max(scale[1]).max(scale[2]) * 1.8,
            mesh_id: mi as u32,
            node_id,
            material_id: mat_id,
            color_rgba8: [255, 255, 255, 255],
        });
    }

    let pose0 = CameraPose::from_look_at([0.0, 16.0, 38.0], [0.0, 2.0, 0.0], [0.0, 1.0, 0.0], 54.0, 0.0);
    let pose1 = CameraPose::from_look_at([32.0, 14.0, 18.0], [0.0, 2.0, 0.0], [0.0, 1.0, 0.0], 54.0, 0.5);
    let pose2 = CameraPose::from_look_at([-28.0, 18.0, 24.0], [0.0, 2.0, 0.0], [0.0, 1.0, 0.0], 54.0, 1.0);
    let camera_keys = vec![
        FWorldCameraKey { t_secs: 0.0, pos: pose0.pos, quat: pose0.quat, fov_deg: 54.0, phase: 0.0 },
        FWorldCameraKey { t_secs: 5.0, pos: pose1.pos, quat: pose1.quat, fov_deg: 54.0, phase: 0.5 },
        FWorldCameraKey { t_secs: 10.0, pos: pose2.pos, quat: pose2.quat, fov_deg: 54.0, phase: 1.0 },
    ];

    let node_track_headers = vec![
        FWorldNodeTrackHeader {
            node_id: 1,
            key_offset: 0,
            key_count: 2,
            flags: NODE_TRACK_FLAG_GREAT_TURN,
        },
        FWorldNodeTrackHeader {
            node_id: 2,
            key_offset: 2,
            key_count: 2,
            flags: NODE_TRACK_FLAG_TRAIN,
        },
    ];
    let node_keyframes = vec![
        FWorldNodeKeyframe {
            t_secs: 0.0,
            pos: [0.0, 0.0, 0.0],
            quat: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        },
        FWorldNodeKeyframe {
            t_secs: 10.0,
            pos: [0.0, 0.0, 0.0],
            quat: [0.0, 0.0, 1.0, 0.0],
            scale: [1.0, 1.0, 1.0],
        },
        FWorldNodeKeyframe {
            t_secs: 0.0,
            pos: [-16.0, 1.5, 4.0],
            quat: [0.0, 0.7071, 0.0, 0.7071],
            scale: [1.0, 1.0, 1.0],
        },
        FWorldNodeKeyframe {
            t_secs: 10.0,
            pos: [16.0, 1.5, 4.0],
            quat: [0.0, 0.7071, 0.0, 0.7071],
            scale: [1.0, 1.0, 1.0],
        },
    ];

    let lights = vec![FWorldLight {
        pos: [-8.0, 10.0, -4.0],
        radius: 30.0,
        color_rgb: [1.0, 0.78, 0.42],
        intensity: 2.0,
    }];

    let input = FWorldBuildInput {
        flags: FBWORLD_FLAG_HAS_CLOUDS
            | FBWORLD_FLAG_HAS_WATER
            | FBWORLD_FLAG_HAS_GREAT_TURN
            | FBWORLD_FLAG_HAS_TRAIN,
        num_nodes: 3,
        tour_duration_secs: 10.0,
        sun_dir: [0.48, 0.76, 0.44],
        sky_zenith_rgb: [0.14, 0.38, 0.82],
        sky_horizon_rgb: [0.76, 0.86, 0.96],
        fog_density: 0.0015,
        meshes,
        vertices,
        indices,
        instances,
        camera_keys,
        node_track_headers,
        node_keyframes,
        lights,
        meta: FWorldMetaJson {
            slug: "synthetic-test-world".to_string(),
            title: "Synthetic Multi-Material Test World".to_string(),
            fog_rgb: [0.76, 0.86, 0.96],
            water_rgb: [0.03, 0.24, 0.38],
            cloud_altitude: -24.0,
            ..Default::default()
        },
    };
    let zstd_bytes = encode_fworld_zstd(&input, 3).expect("encode synthetic fworld");
    Arc::new(OwnedFWorld::from_zstd_bytes(&zstd_bytes, true).expect("decode synthetic fworld"))
}

fn measure_image_color_buckets(img: &image::RgbaImage) -> usize {
    let mut buckets = HashSet::new();
    for px in img.pixels() {
        let key = ((px[0] >> 4) as u16) << 8 | ((px[1] >> 4) as u16) << 4 | ((px[2] >> 4) as u16);
        buckets.insert(key);
    }
    buckets.len()
}

fn workspace_market_worlds_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("assets")
        .join("market_worlds")
}

#[test]
fn c_abi_struct_sizes_and_zero_copy_alignment_match_fbwld002() {
    assert_eq!(std::mem::size_of::<FWorldMeshDescC>(), 48);
    assert_eq!(std::mem::size_of::<FWorldVertex24C>(), 24);
    assert_eq!(std::mem::size_of::<FWorldInstance64C>(), 64);
    assert_eq!(std::mem::size_of::<FWorldLightC>(), 32);

    let world = make_synthetic_multi_material_world();
    assert!(verify_zero_copy_alignment(&world));

    let desc = build_upload_desc(42, &world);
    assert_eq!(desc.world_id, 42);
    assert_eq!(desc.mesh_count, 6);
    assert_eq!(desc.instance_count, 6);
    assert_eq!(desc.num_nodes, 3);
    assert!(!desc.meshes.is_null());
    assert!(!desc.vertices.is_null());
    assert!(!desc.indices.is_null());
    assert!(!desc.instances.is_null());
}

#[test]
fn mat4_invert_roundtrips_metal_view_proj_to_identity() {
    let pose = CameraPose::from_look_at(
        [18.0, 24.0, 52.0],
        [0.0, 4.0, -5.0],
        [0.0, 1.0, 0.0],
        55.0,
        0.0,
    );
    let vp = pose.view_proj_metal_col_major(16.0 / 9.0, 0.25, 8000.0);
    let inv = mat4_invert_col_major(&vp).expect("vp must be invertible");
    let prod = mat4_mul_col_major(&vp, &inv);
    for col in 0..4 {
        for row in 0..4 {
            let expected = if col == row { 1.0 } else { 0.0 };
            let actual = prod[col * 4 + row];
            assert!(
                (actual - expected).abs() < 1e-3,
                "VP * inv(VP) mismatch at ({col},{row}): got {actual}, expected {expected}"
            );
        }
    }
    let inv2 = compute_inverse_view_proj(&pose, 16.0 / 9.0);
    assert_eq!(inv, inv2);
}

#[test]
fn camera_controller_supports_tour_orbit_6dof_great_turn_train_ride_and_bookmarks() {
    let world = make_synthetic_multi_material_world();
    let mut cam = FWorldCameraController::new();
    cam.reset_for_world(&world);
    assert_eq!(cam.mode(), FWorldCameraMode::AutoTour);

    for _ in 0..15 {
        cam.tick(&world, 0.1);
    }
    assert!((cam.tour_time_secs() - 1.5).abs() < 1e-4);

    // Pause / resume
    cam.toggle_pause();
    assert!(cam.is_tour_paused());
    cam.tick(&world, 0.1);
    assert!((cam.tour_time_secs() - 1.5).abs() < 1e-4);
    cam.toggle_pause();

    // Drag instantly switches to FreeExplore
    cam.on_mouse_drag(&world, 45.0, -18.0);
    assert_eq!(cam.mode(), FWorldCameraMode::FreeExplore);

    // 6DoF flight moves camera position
    let before_pos = cam.evaluate_pose(&world).pos;
    assert!(cam.set_move_key(&world, "w", true));
    cam.set_boost(true);
    cam.tick(&world, 0.05);
    let after_pos = cam.evaluate_pose(&world).pos;
    let moved_sq = (after_pos[0] - before_pos[0]).powi(2)
        + (after_pos[1] - before_pos[1]).powi(2)
        + (after_pos[2] - before_pos[2]).powi(2);
    assert!(moved_sq > 1.0, "WASD flight must move camera position");
    cam.set_move_key(&world, "w", false);

    // Great-Turn toggle (`B`)
    assert!(cam.toggle_great_turn(&world));
    assert!(cam.turn_phase_override().is_some());
    assert!(cam.is_great_turn_active());

    // Ride moving train car (`C`)
    assert!(cam.toggle_ride_train(&world));
    assert!(matches!(cam.mode(), FWorldCameraMode::RideNode { node_id: 2 }));

    // Resume Auto-Tour (`T`)
    cam.resume_auto_tour();
    assert_eq!(cam.mode(), FWorldCameraMode::AutoTour);

    // Bookmark jump (`1..9`)
    assert!(cam.jump_to_bookmark(&world, 2));
    assert_eq!(cam.mode(), FWorldCameraMode::FreeExplore);
}

#[test]
fn stage_engine_renders_synthetic_world_to_bgra_and_gpui_element() {
    let world = make_synthetic_multi_material_world();
    let store = FWorldStore::with_dirs(None, Vec::new());
    let mut engine = FWorldStageEngine::new(store);
    engine.set_active_world("synthetic-test-world", Arc::clone(&world));
    assert!(engine.is_active());
    assert_eq!(engine.active_slug(), Some("synthetic-test-world"));

    assert!(engine.tick_and_render(320, 180, 0.016));
    assert!(engine.render_gpui_element().is_some());

    let stats = engine.stats();
    assert_eq!(stats.mesh_count, 6);
    assert_eq!(stats.instance_count, 6);
    assert!(stats.has_great_turn);
    assert!(stats.has_train);
    assert!(stats.frames_rendered >= 1);

    let badge_zh = engine.format_hud_badge("zh-CN");
    assert!(badge_zh.contains(".fworld 原生引擎"));

    assert!(engine.handle_key_down("b", false));
    assert!(engine.stats().great_turn_active);
    assert!(engine.handle_key_down("c", false));
    assert!(engine.stats().riding_train);
    assert!(engine.handle_key_down("t", false));
    assert_eq!(engine.stats().camera_mode, FWorldCameraMode::AutoTour);

    // Also test direct RGBA vs BGRA channel swap consistency
    let pose = world.sample_camera_pose(0.0);
    let mats = world.evaluate_node_matrices(0.0, None);
    let mut rgba = Vec::new();
    let mut bgra = Vec::new();
    let s1 = render_fworld_frame_rgba(&world, &pose, &mats, 160, 90, CpuRasterConfig::interactive(), &mut rgba);
    let s2 = render_fworld_frame_bgra(&world, &pose, &mats, 160, 90, CpuRasterConfig::interactive(), &mut bgra);
    assert!(s1.non_sky_pixels > 500, "must render real geometry pixels");
    assert_eq!(s1.non_sky_pixels, s2.non_sky_pixels);
    for (r_px, b_px) in rgba.chunks_exact(4).zip(bgra.chunks_exact(4)) {
        assert_eq!(r_px[0], b_px[2]);
        assert_eq!(r_px[1], b_px[1]);
        assert_eq!(r_px[2], b_px[0]);
        assert_eq!(r_px[3], b_px[3]);
    }
}

#[test]
fn real_compiled_fworld_bundles_render_rich_960x540_png_previews() {
    let worlds_dir = workspace_market_worlds_dir();
    let xxl_path = worlds_dir.join("world-slices-xxl.fworld");
    let gemini_path = worlds_dir.join("world-slices-xl-gemini.fworld");

    assert!(
        xxl_path.is_file(),
        "Expected compiled real world at {}",
        xxl_path.display()
    );
    assert!(
        gemini_path.is_file(),
        "Expected compiled real world at {}",
        gemini_path.display()
    );

    // 1. Load & render `world-slices-xxl.fworld` at t = 0s (opening bullet-train launch)
    let xxl_bytes = std::fs::read(&xxl_path).expect("read world-slices-xxl.fworld");
    let xxl = OwnedFWorld::from_zstd_bytes(&xxl_bytes, true)
        .expect("decode & SHA-256 verify world-slices-xxl.fworld");
    assert!(verify_zero_copy_alignment(&xxl));
    assert!(xxl.header().num_meshes >= 10, "xxl must have real extracted meshes");
    assert!(
        xxl.total_world_triangles() >= 20_000,
        "xxl must have >= 20,000 real triangles, got {}",
        xxl.total_world_triangles()
    );

    let out_xxl_t0 = Path::new("/tmp/fworld_preview_xxl_t0.png");
    let stats_xxl_t0 = render_fworld_snapshot_png(&xxl, 0.0, 960, 540, out_xxl_t0)
        .expect("render world-slices-xxl t=0 PNG");
    let img_xxl_t0 = image::open(out_xxl_t0)
        .expect("open xxl t0 PNG")
        .into_rgba8();
    assert_eq!(img_xxl_t0.dimensions(), (960, 540));
    let buckets_xxl_t0 = measure_image_color_buckets(&img_xxl_t0);
    assert!(
        stats_xxl_t0.non_sky_pixels >= 15_000,
        "xxl t=0 must render rich geometry coverage (got {} non-sky px, {} tris)",
        stats_xxl_t0.non_sky_pixels,
        stats_xxl_t0.drawn_triangles
    );
    assert!(
        buckets_xxl_t0 >= 48,
        "xxl t=0 must have rich color entropy (got {buckets_xxl_t0} buckets)"
    );

    // 2. Render `world-slices-xxl.fworld` riding a moving bullet train car (sweeping chase camera)
    let out_xxl_train = Path::new("/tmp/fworld_preview_xxl_train.png");
    let train_t = 12.0;
    let mut cam = FWorldCameraController::new();
    cam.reset_for_world(&xxl);
    cam.set_tour_time(train_t);
    let train_pose = if cam.toggle_ride_train(&xxl) {
        cam.evaluate_pose(&xxl)
    } else {
        xxl.sample_camera_pose(train_t)
    };
    let train_mats = xxl.evaluate_node_matrices(train_t, None);
    let stats_xxl_train =
        render_fworld_snapshot_png_with_pose(&xxl, &train_pose, &train_mats, 960, 540, out_xxl_train)
            .expect("render world-slices-xxl train PNG");
    let img_xxl_train = image::open(out_xxl_train)
        .expect("open xxl train PNG")
        .into_rgba8();
    assert_eq!(img_xxl_train.dimensions(), (960, 540));
    let buckets_xxl_train = measure_image_color_buckets(&img_xxl_train);
    assert!(
        stats_xxl_train.non_sky_pixels >= 10_000,
        "xxl train preview must render rich geometry coverage (got {} non-sky px)",
        stats_xxl_train.non_sky_pixels
    );
    assert!(
        buckets_xxl_train >= 48,
        "xxl train preview must have rich color entropy (got {buckets_xxl_train} buckets)"
    );
    assert_ne!(
        img_xxl_t0.as_raw(),
        img_xxl_train.as_raw(),
        "t0 and train preview frames must be distinct camera perspectives"
    );

    // 2b. Render `world-slices-xxl.fworld` grand 8-continent overview at t = 12s (Egypt/World vista)
    let out_xxl_overview = Path::new("/tmp/fworld_preview_xxl_overview.png");
    let stats_xxl_ov = render_fworld_snapshot_png(&xxl, 12.0, 960, 540, out_xxl_overview)
        .expect("render world-slices-xxl overview PNG");
    let img_xxl_ov = image::open(out_xxl_overview)
        .expect("open xxl overview PNG")
        .into_rgba8();
    assert_eq!(img_xxl_ov.dimensions(), (960, 540));
    let buckets_xxl_ov = measure_image_color_buckets(&img_xxl_ov);
    assert!(
        stats_xxl_ov.non_sky_pixels >= 25_000,
        "xxl overview must render full continent geometry (got {} non-sky px)",
        stats_xxl_ov.non_sky_pixels
    );
    assert!(
        buckets_xxl_ov >= 48,
        "xxl overview must have rich color entropy (got {buckets_xxl_ov} buckets)"
    );

    // 3. Load & render `world-slices-xl-gemini.fworld` at t = 0s
    let gemini_bytes = std::fs::read(&gemini_path).expect("read world-slices-xl-gemini.fworld");
    let gemini = OwnedFWorld::from_zstd_bytes(&gemini_bytes, true)
        .expect("decode & SHA-256 verify world-slices-xl-gemini.fworld");
    assert!(verify_zero_copy_alignment(&gemini));
    assert!(gemini.header().num_meshes >= 10, "gemini must have real extracted meshes");
    assert!(
        gemini.total_world_triangles() >= 20_000,
        "gemini must have >= 20,000 real triangles, got {}",
        gemini.total_world_triangles()
    );

    let out_gemini_t0 = Path::new("/tmp/fworld_preview_gemini_t0.png");
    let stats_gemini = render_fworld_snapshot_png(&gemini, 0.0, 960, 540, out_gemini_t0)
        .expect("render world-slices-xl-gemini t=0 PNG");
    let img_gemini = image::open(out_gemini_t0)
        .expect("open gemini t0 PNG")
        .into_rgba8();
    assert_eq!(img_gemini.dimensions(), (960, 540));
    let buckets_gemini = measure_image_color_buckets(&img_gemini);
    assert!(
        stats_gemini.non_sky_pixels >= 15_000,
        "gemini t=0 must render rich geometry coverage (got {} non-sky px, {} tris)",
        stats_gemini.non_sky_pixels,
        stats_gemini.drawn_triangles
    );
    assert!(
        buckets_gemini >= 48,
        "gemini t=0 must have rich color entropy (got {buckets_gemini} buckets)"
    );

    eprintln!(
        "[fworld_engine_tests] VERIFIED PNG PREVIEWS:\n  xxl_t0: {} tris, {} non-sky px, {} color buckets, {:.1} ms -> {}\n  xxl_train: {} tris, {} non-sky px, {} color buckets, {:.1} ms -> {}\n  xxl_overview: {} tris, {} non-sky px, {} color buckets, {:.1} ms -> {}\n  gemini_t0: {} tris, {} non-sky px, {} color buckets, {:.1} ms -> {}",
        stats_xxl_t0.drawn_triangles,
        stats_xxl_t0.non_sky_pixels,
        buckets_xxl_t0,
        stats_xxl_t0.render_ms,
        out_xxl_t0.display(),
        stats_xxl_train.drawn_triangles,
        stats_xxl_train.non_sky_pixels,
        buckets_xxl_train,
        stats_xxl_train.render_ms,
        out_xxl_train.display(),
        stats_xxl_ov.drawn_triangles,
        stats_xxl_ov.non_sky_pixels,
        buckets_xxl_ov,
        stats_xxl_ov.render_ms,
        out_xxl_overview.display(),
        stats_gemini.drawn_triangles,
        stats_gemini.non_sky_pixels,
        buckets_gemini,
        stats_gemini.render_ms,
        out_gemini_t0.display(),
    );
}
