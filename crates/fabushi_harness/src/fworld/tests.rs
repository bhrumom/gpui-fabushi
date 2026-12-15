//! Unit and integration tests for `fabushi_harness::fworld`.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use super::*;

fn sample_world_input() -> FWorldBuildInput {
    let vertices = vec![
        FWorldVertex24::from_unpacked([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0], [220, 180, 140, 255]),
        FWorldVertex24::from_unpacked([10.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0], [180, 220, 140, 255]),
        FWorldVertex24::from_unpacked([0.0, 0.0, 10.0], [0.0, 1.0, 0.0], [0.0, 1.0], [140, 180, 220, 255]),
        FWorldVertex24::from_unpacked([0.0, 5.0, 0.0], [0.577, 0.577, -0.577], [0.5, 0.5], [255, 96, 48, 255]),
    ];
    let indices = vec![0, 1, 2, 0, 1, 3];
    let meshes = vec![
        FWorldMeshDesc {
            first_index: 0,
            index_count: 3,
            vertex_offset: 0,
            vertex_count: 3,
            bounds_center: [3.33, 0.0, 3.33],
            bounds_radius: 7.5,
            material_id: FWorldMaterialId::Terrain.as_u16(),
            flags: MESH_FLAG_CAST_SHADOW,
            lod_max_dist: 2000.0,
            pad: [0, 0],
        },
        FWorldMeshDesc {
            first_index: 3,
            index_count: 3,
            vertex_offset: 0,
            vertex_count: 4,
            bounds_center: [3.33, 1.66, 0.0],
            bounds_radius: 8.0,
            material_id: FWorldMaterialId::Train.as_u16(),
            flags: MESH_FLAG_CAST_SHADOW | MESH_FLAG_DOUBLE_SIDED,
            lod_max_dist: 1500.0,
            pad: [0, 0],
        },
    ];
    let mut train_inst = FWorldInstance64::identity(1, 2, FWorldMaterialId::Train.as_u16(), 8.0);
    train_inst.local_mat_3x4[3] = 12.0;
    train_inst.color_rgba8 = [245, 248, 255, 255];

    let instances = vec![
        FWorldInstance64::identity(0, 0, FWorldMaterialId::Terrain.as_u16(), 7.5),
        FWorldInstance64::identity(0, 1, FWorldMaterialId::Water.as_u16(), 7.5),
        train_inst,
    ];

    let q0 = [0.0, 0.0, 0.0, 1.0];
    // 90 deg yaw around +Y.
    let q1 = [0.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2];
    // Negated antipodal quaternion for q2 (180 deg yaw) to verify shortest-arc slerp.
    let q2 = [0.0, -1.0, 0.0, 0.0];
    let q3 = [0.0, -std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2];

    let camera_keys = vec![
        FWorldCameraKey { t_secs: 0.0, pos: [0.0, 20.0, 80.0], quat: q0, fov_deg: 50.0, phase: 0.0 },
        FWorldCameraKey { t_secs: 10.0, pos: [80.0, 30.0, 0.0], quat: q1, fov_deg: 55.0, phase: 0.5 },
        FWorldCameraKey { t_secs: 20.0, pos: [0.0, 40.0, -80.0], quat: q2, fov_deg: 60.0, phase: 1.0 },
        FWorldCameraKey { t_secs: 30.0, pos: [-80.0, 25.0, 0.0], quat: q3, fov_deg: 52.0, phase: 0.5 },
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
        // Node 1: continent slice rotates 180 deg around X during Great Turn.
        FWorldNodeKeyframe { t_secs: 0.0, pos: [0.0, 0.0, 0.0], quat: [0.0, 0.0, 0.0, 1.0], scale: [1.0, 1.0, 1.0] },
        FWorldNodeKeyframe { t_secs: 20.0, pos: [0.0, -5.0, 0.0], quat: [1.0, 0.0, 0.0, 0.0], scale: [1.0, 1.0, 1.0] },
        // Node 2: bullet train moves along +X.
        FWorldNodeKeyframe { t_secs: 0.0, pos: [0.0, 2.0, 0.0], quat: [0.0, 0.0, 0.0, 1.0], scale: [1.0, 1.0, 1.0] },
        FWorldNodeKeyframe { t_secs: 20.0, pos: [200.0, 2.0, 0.0], quat: [0.0, 0.0, 0.0, 1.0], scale: [1.0, 1.0, 1.0] },
    ];

    let lights = vec![
        FWorldLight { pos: [5.0, 4.0, 5.0], radius: 30.0, color_rgb: [1.0, 0.9, 0.7], intensity: 2.5 },
        FWorldLight { pos: [120.0, 6.0, 0.0], radius: 40.0, color_rgb: [0.4, 0.8, 1.0], intensity: 3.0 },
        FWorldLight { pos: [-90.0, 10.0, -30.0], radius: 25.0, color_rgb: [1.0, 0.5, 0.2], intensity: 1.8 },
        FWorldLight { pos: [10.0, 3.0, -8.0], radius: 20.0, color_rgb: [0.9, 1.0, 0.8], intensity: 1.5 },
        FWorldLight { pos: [500.0, 20.0, 500.0], radius: 50.0, color_rgb: [1.0, 1.0, 1.0], intensity: 4.0 },
    ];

    let meta = FWorldMetaJson {
        slug: "test-world-xxl".to_string(),
        app_id: "io.fabushi.showcase.test-world-xxl".to_string(),
        title: "Test World XXL".to_string(),
        source_fapp_sha256: "deadbeef".repeat(8),
        fog_rgb: [0.65, 0.75, 0.88],
        water_rgb: [0.06, 0.38, 0.55],
        cloud_altitude: -140.0,
        bookmarks: vec![FWorldBookmark {
            name: "Viaduct".to_string(),
            label: Some("高架桥".to_string()),
            t_secs: 10.0,
            pos: [80.0, 30.0, 0.0],
            target: Some([0.0, 0.0, 0.0]),
            quat: Some(q1),
            fov_deg: Some(55.0),
        }],
        extracted_mesh_count: 2,
        extracted_tri_count: 3,
        extracted_instance_count: 3,
        unique_color_buckets: 64,
        ..FWorldMetaJson::default()
    };

    FWorldBuildInput {
        flags: FBWORLD_FLAG_HAS_CLOUDS
            | FBWORLD_FLAG_HAS_WATER
            | FBWORLD_FLAG_HAS_GREAT_TURN
            | FBWORLD_FLAG_HAS_TRAIN,
        num_nodes: 3,
        tour_duration_secs: 40.0,
        sun_dir: [0.42, 0.82, 0.39],
        sky_zenith_rgb: [0.11, 0.30, 0.68],
        sky_horizon_rgb: [0.80, 0.88, 0.96],
        fog_density: 0.0004,
        meshes,
        vertices,
        indices,
        instances,
        camera_keys,
        node_track_headers,
        node_keyframes,
        lights,
        meta,
    }
}

#[test]
fn abi_pod_struct_sizes_and_materials_match_spec() {
    assert_eq!(std::mem::size_of::<FWorldSectionEntry>(), 16);
    assert_eq!(std::mem::size_of::<FWorldMeshDesc>(), 48);
    assert_eq!(std::mem::size_of::<FWorldVertex24>(), 24);
    assert_eq!(std::mem::size_of::<FWorldInstance64>(), 64);
    assert_eq!(std::mem::size_of::<FWorldCameraKey>(), 40);
    assert_eq!(std::mem::size_of::<FWorldNodeTrackHeader>(), 16);
    assert_eq!(std::mem::size_of::<FWorldNodeKeyframe>(), 44);
    assert_eq!(std::mem::size_of::<FWorldLight>(), 32);

    for id in 0..MATERIAL_COUNT as u16 {
        let mat = FWorldMaterialId::from_u16(id).expect("valid material 0..=23");
        assert_eq!(mat.as_u16(), id);
        assert!(!mat.as_str().is_empty());
    }
    assert!(FWorldMaterialId::from_u16(24).is_none());
}

#[test]
fn octahedral_normal_roundtrip_is_accurate_across_all_octants() {
    let normals: [[f32; 3]; 14] = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [0.57735, 0.57735, 0.57735],
        [-0.57735, 0.57735, 0.57735],
        [0.57735, -0.57735, 0.57735],
        [-0.57735, -0.57735, 0.57735],
        [0.57735, 0.57735, -0.57735],
        [-0.57735, 0.57735, -0.57735],
        [0.57735, -0.57735, -0.57735],
        [-0.57735, -0.57735, -0.57735],
    ];
    for n in normals {
        let enc = encode_oct_normal(n);
        let dec = decode_oct_normal(enc);
        let dot = n[0] * dec[0] + n[1] * dec[1] + n[2] * dec[2];
        assert!(dot > 0.9999, "oct normal mismatch for {n:?}: got {dec:?}, dot={dot}");
    }
}

#[test]
fn zstd_encode_decode_roundtrip_preserves_alignment_and_rejects_tampering() {
    let input = sample_world_input();
    let compressed = encode_fworld_zstd(&input, 3).expect("encode zstd");
    let world = OwnedFWorld::from_zstd_bytes(&compressed, true).expect("decode zstd");

    // 64-byte alignment on main payload, every GPU section slice, and cloned copies.
    assert_eq!(world.payload_bytes().as_ptr() as usize % 64, 0);
    assert_eq!(world.meshes_raw_bytes().as_ptr() as usize % 64, 0);
    assert_eq!(world.vertices_raw_bytes().as_ptr() as usize % 64, 0);
    assert_eq!(world.indices_raw_bytes().as_ptr() as usize % 64, 0);
    assert_eq!(world.instances_raw_bytes().as_ptr() as usize % 64, 0);
    assert_eq!(world.lights_raw_bytes().as_ptr() as usize % 64, 0);
    let cloned = world.clone();
    assert_eq!(cloned.payload_bytes().as_ptr() as usize % 64, 0);

    // Data fidelity.
    assert_eq!(world.header().version, FBWORLD_VERSION);
    assert!(world.header().has_clouds());
    assert!(world.header().has_water());
    assert!(world.header().has_great_turn());
    assert!(world.header().has_train());
    assert_eq!(world.meshes().len(), 2);
    assert_eq!(world.num_vertices(), 4);
    assert_eq!(world.num_indices(), 6);
    assert_eq!(world.num_instances(), 3);
    assert_eq!(world.total_world_triangles(), 3);
    assert_eq!(world.camera_keys().len(), 4);
    assert_eq!(world.node_track_headers().len(), 2);
    assert_eq!(world.node_keyframes().len(), 4);
    assert_eq!(world.lights().len(), 5);
    assert_eq!(world.meta().slug, "test-world-xxl");
    assert_eq!(world.meta().bookmarks.len(), 1);
    assert_eq!(world.instance(2).expect("inst 2").translation(), [12.0, 0.0, 0.0]);
    assert_eq!(world.mesh_vertex(&world.meshes()[1], 3).unwrap().color_rgba8, [255, 96, 48, 255]);

    // 1-bit tamper in payload (after byte 128) must fail SHA-256 verification.
    let mut tampered = AlignedWorldBytes::from_slice(world.payload_bytes());
    let last_idx = tampered.len() - 1;
    tampered.as_mut_slice()[last_idx] ^= 0x01;
    let err = OwnedFWorld::from_raw_aligned(tampered, true)
        .expect_err("tampered payload must fail SHA-256");
    assert!(matches!(err, FWorldError::Sha256Mismatch { .. }));

    // Bad magic must be rejected.
    let mut bad_magic = AlignedWorldBytes::from_slice(world.payload_bytes());
    bad_magic.as_mut_slice()[0] = b'X';
    assert!(matches!(
        OwnedFWorld::from_raw_aligned(bad_magic, false),
        Err(FWorldError::InvalidMagic)
    ));

    // Unaligned section offset must be rejected.
    let mut bad_align = AlignedWorldBytes::from_slice(world.payload_bytes());
    bad_align.as_mut_slice()[FBWORLD_HEADER_BYTES] ^= 0x01;
    assert!(matches!(
        OwnedFWorld::from_raw_aligned(bad_align, false),
        Err(FWorldError::InvalidAlignment { section: 0, .. })
    ));
}

#[test]
fn camera_spline_slerp_and_metal_projection_are_smooth_and_exact() {
    let input = sample_world_input();
    let world = OwnedFWorld::from_raw_aligned(encode_fworld_raw(&input).unwrap(), true).unwrap();

    let p0 = world.sample_camera_pose(0.0);
    let p_wrap = world.sample_camera_pose(40.0);
    for i in 0..3 {
        assert!((p0.pos[i] - p_wrap.pos[i]).abs() < 1e-4, "loop wrap mismatch");
    }

    // Midpoint between q1 (90 deg yaw) and antipodal q2 (-180 deg) must take shortest arc (135 deg),
    // keeping quaternion unit length and finite forward/right/up orthonormal basis.
    let mid = world.sample_camera_pose(15.0);
    let q_len = (mid.quat[0].powi(2)
        + mid.quat[1].powi(2)
        + mid.quat[2].powi(2)
        + mid.quat[3].powi(2))
    .sqrt();
    assert!((q_len - 1.0).abs() < 1e-4);
    let fwd = mid.forward();
    let right = mid.right();
    let up = mid.up();
    assert!((fwd[0] * right[0] + fwd[1] * right[1] + fwd[2] * right[2]).abs() < 1e-4);
    assert!((fwd[0] * up[0] + fwd[1] * up[1] + fwd[2] * up[2]).abs() < 1e-4);

    // Verify Metal RH projection maps z_view = -near -> 0.0 and z_view = -far -> 1.0.
    let cam = CameraPose::from_look_at([0.0, 0.0, 0.0], [0.0, 0.0, -10.0], [0.0, 1.0, 0.0], 60.0, 0.0);
    assert!((cam.forward()[2] + 1.0).abs() < 1e-5);
    assert!((cam.right()[0] - 1.0).abs() < 1e-5);
    assert!((cam.up()[1] - 1.0).abs() < 1e-5);

    let near = 1.0f32;
    let far = 1000.0f32;
    let vp = cam.view_proj_metal_col_major(16.0 / 9.0, near, far);
    let project = |pt: [f32; 3]| -> [f32; 3] {
        let x = vp[0] * pt[0] + vp[4] * pt[1] + vp[8] * pt[2] + vp[12];
        let y = vp[1] * pt[0] + vp[5] * pt[1] + vp[9] * pt[2] + vp[13];
        let z = vp[2] * pt[0] + vp[6] * pt[1] + vp[10] * pt[2] + vp[14];
        let w = vp[3] * pt[0] + vp[7] * pt[1] + vp[11] * pt[2] + vp[15];
        [x / w, y / w, z / w]
    };
    let ndc_near = project([0.0, 0.0, -near]);
    let ndc_far = project([0.0, 0.0, -far]);
    assert!(ndc_near[2].abs() < 1e-5, "near plane must map to z=0, got {}", ndc_near[2]);
    assert!((ndc_far[2] - 1.0).abs() < 1e-5, "far plane must map to z=1, got {}", ndc_far[2]);
}

#[test]
fn rig_node_evaluation_interpolates_and_supports_great_turn_override() {
    let input = sample_world_input();
    let world = OwnedFWorld::from_raw_aligned(encode_fworld_raw(&input).unwrap(), true).unwrap();

    // At t = 10s, train node 2 is halfway from x=0 to x=200 (x=100).
    let mats = world.evaluate_node_matrices(10.0, None);
    assert_eq!(mats.len(), 3);
    assert_eq!(mats[0], mat4_identity());
    assert!((mats[2][12] - 100.0).abs() < 1e-3, "train x={}", mats[2][12]);
    assert!((mats[1][13] - (-2.5)).abs() < 1e-3, "continent y={}", mats[1][13]);

    // Overriding turn phase to 1.0 flips continent node 1 to y=-5 while train stays at t=10s (x=100).
    let mats_flipped = world.evaluate_node_matrices(10.0, Some(1.0));
    assert!((mats_flipped[1][13] - (-5.0)).abs() < 1e-3);
    assert!((mats_flipped[2][12] - 100.0).abs() < 1e-3);
    assert_eq!(world.train_node_ids(), vec![2]);

    // Sanity check latency stays far below 1ms even in unoptimized debug builds.
    let mut scratch = Vec::new();
    let start = Instant::now();
    for step in 0..100 {
        world.evaluate_node_matrices_into(step as f32 * 0.25, None, &mut scratch);
    }
    let avg_us = start.elapsed().as_micros() / 100;
    assert!(avg_us < 500, "evaluate_node_matrices_into unexpectedly slow: {avg_us} us");
}

#[test]
fn spatial_light_grid_returns_nearest_four_deduplicated_lights() {
    let mut lights = Vec::new();
    for i in 0..64 {
        let x = (i as f32) * 15.0;
        lights.push(FWorldLight {
            pos: [x, 5.0, 0.0],
            radius: 40.0,
            color_rgb: [1.0, 0.8, 0.6],
            intensity: 2.0,
        });
    }
    let grid = SpatialLightGrid::from_lights(&lights, 32.0);
    let nearest = grid.query_nearest_4([152.0, 5.0, 0.0]);
    // Nearest positions to x=152 are 150 (idx 10), 165 (idx 11), 135 (idx 9), 180 (idx 12).
    assert_eq!(nearest[0].pos[0], 150.0);
    assert_eq!(nearest[1].pos[0], 165.0);
    assert_eq!(nearest[2].pos[0], 135.0);
    assert_eq!(nearest[3].pos[0], 180.0);

    // Empty grid must return zeroed lights without panicking.
    let empty = SpatialLightGrid::from_lights(&[], 64.0);
    assert_eq!(empty.query_nearest_4([0.0, 0.0, 0.0]), [FWorldLight::zero(); 4]);
}

#[test]
fn store_enforces_path_safety_sha256_atomic_cache_lru_and_honest_resolution() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache_dir = dir.path().join("cache");
    let bundled_dir = dir.path().join("bundled");
    fs::create_dir_all(&bundled_dir).expect("mkdir bundled");

    let store = FWorldStore::with_limits(
        Some(cache_dir.clone()),
        vec![bundled_dir.clone()],
        2,
        64 * 1024 * 1024,
    );

    // Path traversal slugs MUST be rejected.
    for bad in ["", "../secret", "a/b", r"a\b", ".hidden", "foo.bar", "bad slug"] {
        assert!(validate_fworld_slug(bad).is_err(), "expected invalid slug for `{bad}`");
    }

    // Millisecond-0 packaged DMG discovery: even with an empty cache/bundled dir, the compile-time
    // embedded `BUILTIN_FWORLD_MANIFEST_JSON` resolves all real compiled worlds + SHA-256 digests.
    assert!(!BUILTIN_FWORLD_MANIFEST_JSON.is_empty());
    let builtin = builtin_fworld_manifest();
    assert!(
        builtin.worlds.len() >= 14,
        "expected >= 14 compiled worlds in BUILTIN_FWORLD_MANIFEST_JSON, got {}",
        builtin.worlds.len()
    );
    assert_eq!(
        store
            .resolve_fworld_slug_for_item("io.fabushi.showcase.world-slices-xxl", "world-slices-xxl")
            .as_deref(),
        Some("world-slices-xxl")
    );
    assert!(
        !store.has_local_fworld("world-slices-xxl"),
        "empty cache/bundled dir must report not-yet-downloaded locally"
    );
    let builtin_xxl = store
        .manifest_entry("world-slices-xxl")
        .expect("builtin manifest entry for world-slices-xxl");
    assert_eq!(builtin_xxl.sha256.len(), 64);

    // Honest resolution: non-compiled items NEVER resolve to a .fworld slug.
    assert!(store.resolve_fworld_slug_for_item("com.fabushi.global-dharma", "global-dharma").is_none());
    assert!(store.resolve_fworld_slug_for_item("community.fabushi-studio.neon-snake", "neon-snake").is_none());
    assert!(store.resolve_fworld_slug_for_item("io.fabushi.showcase.uncompiled-world", "uncompiled-world").is_none());

    // Store downloaded worlds atomically and verify LRU eviction (cap = 2).
    let mut input = sample_world_input();
    for slug in ["world-alpha", "world-beta", "world-gamma"] {
        input.meta.slug = slug.to_string();
        let bytes = encode_fworld_zstd(&input, 3).expect("encode");
        let digest = hex::encode(sha2::Sha256::digest(&bytes));
        // Wrong SHA-256 must fail closed BEFORE writing to disk.
        let bad_err = store
            .store_downloaded_world(slug, &bytes, Some(&"0".repeat(64)))
            .expect_err("wrong sha256 must fail");
        assert!(matches!(bad_err, FWorldError::Sha256Mismatch { .. }));
        assert!(!cache_dir.join(format!("{slug}.fworld")).exists());

        let loaded = store
            .store_downloaded_world(slug, &bytes, Some(&digest))
            .expect("store valid world");
        assert_eq!(loaded.meta().slug, slug);
        assert!(cache_dir.join(format!("{slug}.fworld")).exists());
    }

    let stats = store.cache_stats();
    assert_eq!(stats.cached_worlds, 2);
    assert!(store.get_cached("world-alpha").is_none(), "oldest world must be evicted");
    assert!(store.get_cached("world-beta").is_some());
    assert!(store.get_cached("world-gamma").is_some());

    // After storing, honest resolver finds `world-alpha` on disk AND remote manifests cleanly
    // supersede built-in manifest entries (e.g. refreshed SHA-256 from cloud server).
    assert_eq!(
        store.resolve_fworld_slug_for_item("io.fabushi.showcase.world-alpha", "world-alpha").as_deref(),
        Some("world-alpha")
    );
    let updated_sha = "a".repeat(64);
    store.register_remote_manifest(FWorldManifest {
        schema: "fabushi.market-worlds-manifest/v2".to_string(),
        version: 2,
        worlds: vec![
            FWorldManifestEntry {
                slug: "world-slices-xxl".to_string(),
                app_id: "io.fabushi.showcase.world-slices-xxl".to_string(),
                file: "world-slices-xxl.fworld".to_string(),
                sha256: updated_sha.clone(),
                ..FWorldManifestEntry::default()
            },
            FWorldManifestEntry {
                slug: "cloud-new-world".to_string(),
                app_id: "io.fabushi.showcase.cloud-new-world".to_string(),
                file: "cloud-new-world.fworld".to_string(),
                ..FWorldManifestEntry::default()
            },
        ],
    });
    assert_eq!(
        store
            .manifest_entry("world-slices-xxl")
            .expect("overridden entry")
            .sha256,
        updated_sha
    );
    assert_eq!(
        store
            .resolve_fworld_slug_for_item("io.fabushi.showcase.cloud-new-world", "")
            .as_deref(),
        Some("cloud-new-world")
    );
}

#[test]
fn integration_loads_real_compiled_market_worlds_if_present() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("market_worlds");
    if !manifest_dir.is_dir() {
        return;
    }
    let entries: Vec<PathBuf> = fs::read_dir(&manifest_dir)
        .expect("read assets/market_worlds")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("fworld"))
        .collect();
    for path in entries {
        let compressed = fs::read(&path).expect("read .fworld");
        let world = OwnedFWorld::from_zstd_bytes(&compressed, true)
            .unwrap_or_else(|e| panic!("failed decoding {}: {e}", path.display()));
        assert_eq!(world.payload_bytes().as_ptr() as usize % 64, 0);
        assert!(world.meshes().len() >= 1, "{} had 0 meshes", path.display());
        let _pose = world.sample_camera_pose(0.0);
        let _pose_mid = world.sample_camera_pose(world.header().tour_duration_secs * 0.5);
        let mats = world.evaluate_node_matrices(1.0, None);
        assert_eq!(mats[0], mat4_identity());
        let _lights = world.query_nearest_4_lights([0.0, 10.0, 0.0]);
    }
}

use sha2::Digest as _;
