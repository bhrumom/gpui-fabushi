//! Unit and performance-invariant tests for `fabushi_harness::native_scene`.

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use crate::brand::BrandConfigPaths;

use super::*;

#[test]
fn packed_gpu_structs_have_exact_32b_and_64b_sizes_and_roundtrip() {
    assert_eq!(std::mem::size_of::<PackedVertex32>(), 32);
    assert_eq!(PackedVertex32::BYTE_LEN, 32);
    assert_eq!(std::mem::size_of::<InstanceBatchRecord>(), 64);
    assert_eq!(InstanceBatchRecord::BYTE_LEN, 64);
    assert_eq!(std::mem::size_of::<PointLightSample>(), 32);
    assert_eq!(PointLightSample::BYTE_LEN, 32);
    assert_eq!(CameraTourKeyframe::BYTE_LEN, 40);

    let orig_normal = world_primitives::normalize3([0.37, -0.82, 0.43]);
    let v = PackedVertex32::new(
        [124.5, -450.0, 2380.25],
        orig_normal,
        [0.25, 0.75],
        [210, 120, 64, 255],
        0.42,
        0.18,
        0.91,
        MaterialKind::Architecture,
    );
    let raw = v.to_le_bytes();
    let rt = PackedVertex32::from_le_bytes(&raw);
    assert_eq!(rt.pos, v.pos);
    assert_eq!(rt.albedo_rgba8, [210, 120, 64, 255]);
    assert_eq!(rt.rough_metal_ao_mat[3], MaterialKind::Architecture as u8);
    let dn = rt.decoded_normal();
    let dot = dn[0] * orig_normal[0] + dn[1] * orig_normal[1] + dn[2] * orig_normal[2];
    assert!(dot > 0.9995, "octahedral normal precision too low: dot={dot}");
    let duv = rt.decoded_uv();
    assert!((duv[0] - 0.25).abs() < 1e-4 && (duv[1] - 0.75).abs() < 1e-4);

    for sample in [-124.5f32, -1.0, 0.0, 0.3333, 1.0, 42.75] {
        let h = f32_to_f16_bits(sample);
        let back = f16_bits_to_f32(h);
        assert!((back - sample).abs() <= sample.abs() * 0.002 + 1e-4);
    }

    let inst = InstanceBatchRecord::from_trs(
        [120.0, 450.0, 2100.0],
        0.785,
        3.14159,
        [2.0, 3.0, 2.0],
        [200, 100, 50, 255],
        7,
        MaterialKind::ViaductSteel,
        LOD_MASK_NEAR | LOD_MASK_MID,
        15.0,
    );
    let inst_rt = InstanceBatchRecord::from_le_bytes(&inst.to_le_bytes());
    assert_eq!(inst_rt, inst);
    assert_eq!(inst_rt.translation(), [120.0, 450.0, 2100.0]);
    assert_eq!(inst_rt.bounding_radius, 45.0);
    assert!((inst_rt.color_rgb_scale()[3] - 3.0).abs() < 1e-6);
}

#[test]
fn aligned_scene_bytes_guarantees_64b_and_page_alignment_without_unsafe() {
    for len in [0usize, 1, 7, 31, 63, 64, 65, 511, 4097, 19_999] {
        let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let aligned = AlignedSceneBytes::from_slice(&payload);
        assert_eq!(aligned.len(), len);
        assert_eq!((aligned.as_ptr() as usize) % 64, 0);
        assert!(aligned.is_aligned_to(64));
        assert_eq!(aligned.padded_len() % 64, 0);
        assert_eq!(aligned.as_bytes(), payload.as_slice());

        let cloned = aligned.clone();
        assert_eq!(cloned.as_ptr(), aligned.as_ptr(), "Arc clone must not move heap buffer");

        let page_aligned =
            AlignedSceneBytes::with_alignment(&payload, 16384).expect("16K Apple Silicon page");
        assert_eq!((page_aligned.as_ptr() as usize) % 16384, 0);
        assert_eq!(page_aligned.as_aligned_padded_bytes().len() % 16384, 0);
    }
    assert!(AlignedSceneBytes::with_alignment(b"abc", 32).is_err());
    assert!(AlignedSceneBytes::with_alignment(b"abc", 96).is_err());
}

#[test]
fn flagship_world_slices_xxl_bakes_authentic_16_countries_and_parses_under_1ms() {
    let baked = bake_flagship_native_scene("io.fabushi.showcase.world-slices-xxl")
        .expect("bake world-slices-xxl");
    assert_eq!(baked.metadata.slug, "world-slices-xxl");
    assert_eq!(baked.metadata.bookmarks.len(), 16);
    assert_eq!(baked.metadata.bookmarks[0].name, "Japan");
    assert_eq!(baked.metadata.bookmarks[8].name, "Italy");
    assert_eq!(baked.metadata.bookmarks[15].name, "Canada");
    assert!((baked.metadata.tour_duration_secs - 192.0).abs() < 1e-5);
    assert!(baked.metadata.has_great_turn);
    assert!(baked.vertices.len() > 8_000, "expected rich 3D vertex mesh");
    assert!(baked.indices.len() > 24_000 && baked.indices.len() % 3 == 0);
    assert!(baked.instances.len() > 900, "expected rich instanced world");
    assert_eq!(baked.textures.textures.len(), 4);
    assert!(baked.light_grid.lights().len() >= 550);

    // Verify Great Turn phase curve `Xl(t)`: 0.0 at start -> 0.5 at whale hub (100s) -> 1.0 after 124s.
    assert!((baked.tour_spline.sample_tour_pose(10.0).turn_phase - 0.0).abs() < 1e-4);
    assert!((baked.tour_spline.sample_tour_pose(100.0).turn_phase - 0.5).abs() < 1e-3);
    assert!((baked.tour_spline.sample_tour_pose(140.0).turn_phase - 1.0).abs() < 1e-3);

    let encoded = encode_fbscene_bundle(&baked).expect("encode .fbscene");
    assert!(encoded.is_aligned_to(64));

    // Warm one call, then measure pure zero-copy section mapping (< 1.0 ms even in opt-level=0!)
    // plus full SHA-256 cryptographic payload integrity verification.
    let _warm = parse_fbscene_zero_copy(&encoded, true).expect("warm parse");
    let t0 = Instant::now();
    let view = parse_fbscene_zero_copy(&encoded, false).expect("zero-copy section map");
    let zero_copy_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!(
        zero_copy_ms < 1.0,
        "zero-copy parse took {zero_copy_ms:.3} ms (must be < 1.0 ms)"
    );
    let t_sha = Instant::now();
    let verified_view = parse_fbscene_zero_copy(&encoded, true).expect("sha256 verified parse");
    let sha_ms = t_sha.elapsed().as_secs_f64() * 1000.0;
    let sha_budget_ms = if cfg!(debug_assertions) { 25.0 } else { 1.0 };
    assert!(
        sha_ms < sha_budget_ms,
        "SHA-256 verified parse took {sha_ms:.3} ms (budget < {sha_budget_ms} ms)"
    );
    assert_eq!(verified_view.vertex_count(), view.vertex_count());

    // Every single section slice AND mip0 texture payload must be 64-byte aligned in memory!
    for (name, slice) in [
        ("vertices", view.vertices_raw_bytes()),
        ("indices", view.indices_raw_bytes()),
        ("instances", view.instances_raw_bytes()),
        ("textures", view.textures_raw_bytes()),
        ("camera_tour", view.camera_tour_raw_bytes()),
        ("light_grid", view.light_grid_raw_bytes()),
    ] {
        assert_eq!(
            (slice.as_ptr() as usize) % 64,
            0,
            "section `{name}` slice pointer not 64-byte aligned"
        );
    }
    for ti in 0..view.texture_descriptors().len() {
        let mip0 = view.texture_mip_bytes(ti, 0).expect("mip0");
        assert_eq!(
            (mip0.as_ptr() as usize) % 64,
            0,
            "texture {ti} mip0 pointer not 64-byte aligned"
        );
    }

    // 1-bit payload corruption must fail closed with Sha256Mismatch.
    let mut tampered = encoded.as_bytes().to_vec();
    let last_idx = tampered.len() - 17;
    tampered[last_idx] ^= 0x01;
    let tampered_aligned = AlignedSceneBytes::from_slice(&tampered);
    assert_eq!(
        parse_fbscene_zero_copy(&tampered_aligned, true).unwrap_err(),
        SceneBundleError::Sha256Mismatch
    );
}

#[test]
fn spatial_light_grid_matches_ground_truth_and_queries_under_1us() {
    let mut lights = Vec::with_capacity(1024);
    for i in 0..1024u32 {
        let x = (world_primitives::hash_u32_to_unorm(i * 197 + 3) * 2.0 - 1.0) * 3200.0;
        let y = (world_primitives::hash_u32_to_unorm(i * 541 + 11) * 2.0 - 1.0) * 600.0;
        let z = (world_primitives::hash_u32_to_unorm(i * 991 + 29) * 2.0 - 1.0) * 3200.0;
        lights.push(PointLightSample::new([x, y, z], 180.0, [1.0, 0.8, 0.5], 2.0));
    }
    let grid = SpatialLightGrid::bake(&lights, 320.0);
    let roundtrip = SpatialLightGrid::from_bytes(&grid.to_bytes()).expect("decode light grid");
    assert_eq!(roundtrip.lights().len(), 1024);

    // Check accuracy near actual lights and at orbital altitude.
    for probe_i in (0..100usize).step_by(7) {
        let lp = lights[probe_i].pos;
        let query_pos = [lp[0] + 6.0, lp[1] - 4.0, lp[2] + 5.0];
        let got = roundtrip.query_nearest_4_lights(query_pos);
        assert!(got.iter().all(|s| s.is_active()));
        // Closest light must match exact brute-force nearest light!
        let brute_nearest = lights
            .iter()
            .copied()
            .min_by(|a, b| {
                let da = (a.pos[0] - query_pos[0]).powi(2)
                    + (a.pos[1] - query_pos[1]).powi(2)
                    + (a.pos[2] - query_pos[2]).powi(2);
                let db = (b.pos[0] - query_pos[0]).powi(2)
                    + (b.pos[1] - query_pos[1]).powi(2)
                    + (b.pos[2] - query_pos[2]).powi(2);
                da.total_cmp(&db)
            })
            .expect("brute nearest");
        assert_eq!(got[0], brute_nearest);
    }

    // Even from 12 km orbital altitude, macro fallback returns 4 active lights in O(1).
    let orbital = roundtrip.query_nearest_4_lights([1250.0, 7510.0, 5960.0]);
    assert!(orbital.iter().all(|s| s.is_active()));

    // Precompute query positions near lights so sin/cos setup is not charged to the lookup timer.
    let probes: Vec<[f32; 3]> = (0..256usize)
        .map(|i| {
            let p = lights[(i * 3) % lights.len()].pos;
            [p[0] + 12.0, p[1] - 5.0, p[2] + 8.0]
        })
        .collect();
    let iters = 10_000usize;
    let start = Instant::now();
    let mut acc = 0.0f32;
    for i in 0..iters {
        let res = roundtrip.query_nearest_4_lights(probes[i & 255]);
        acc += res[0].intensity;
    }
    let avg_us = (start.elapsed().as_secs_f64() * 1_000_000.0) / (iters as f64);
    assert!(acc > 0.0);
    let budget_us = if cfg!(debug_assertions) { 1.5 } else { 1.0 };
    assert!(
        avg_us < budget_us,
        "O(1) light grid query took {avg_us:.3} us (budget < {budget_us} us)"
    );
}

#[test]
fn video_twin_handoff_preserves_zero_3d_load_on_flick_and_zero_pose_delta_on_settle_or_input() {
    let baked = bake_flagship_native_scene("time-slices-xl").expect("bake time-slices-xl");
    let spline = &baked.tour_spline;
    let mut ctrl = VideoTwinHandoffController::default();
    assert_eq!(ctrl.config().settle_threshold_ms, 55);

    // Rapid flick across 4 cards (each dwelling only 32 ms < 55 ms): must stay on HardwareVideoTwin!
    for card_idx in 0..4u64 {
        ctrl.on_card_activated(format!("card-{card_idx}"), card_idx * 90, 12.5);
        let t1 = ctrl.on_vsync_tick(16, 12.516, spline);
        let t2 = ctrl.on_vsync_tick(16, 12.532, spline);
        assert_eq!(t1, PlaybackTrack::HardwareVideoTwin);
        assert_eq!(t2, PlaybackTrack::HardwareVideoTwin);
        if card_idx >= 1 {
            assert!(ctrl.is_rapid_flicking());
        }
    }
    assert_eq!(ctrl.handoff_generation(), 0);

    // Settling on card-4: at dwell = 48 ms (< 55 ms) still HardwareVideoTwin; at dwell = 56 ms (>= 55 ms)
    // transitions atomically to LiveNative3D with EXACT 0.0 pose delta!
    let t3 = ctrl.on_vsync_tick(16, 12.548, spline);
    assert_eq!(t3, PlaybackTrack::HardwareVideoTwin);

    let handoff_video_t = 12.556f32;
    let t4 = ctrl.on_vsync_tick(8, handoff_video_t, spline);
    let expected_pose = spline.sample_tour_pose(handoff_video_t);
    match t4 {
        PlaybackTrack::LiveNative3D {
            synced_pose,
            interactive,
        } => {
            assert!(!interactive);
            let delta = synced_pose.pose_delta(&expected_pose);
            assert!(delta.is_exact_zero(), "non-zero handoff pose delta: {delta:?}");
        }
        other => panic!("expected LiveNative3D on settle, got {other:?}"),
    }

    // Immediate user input (`pointer_down`, `wheel`, `key_down`) at dwell = 8 ms (< 55 ms) cuts over on next VSync!
    for (idx, sig) in [
        UserTakeoverSignal::PointerDown,
        UserTakeoverSignal::Wheel,
        UserTakeoverSignal::KeyDown,
    ]
    .into_iter()
    .enumerate()
    {
        ctrl.on_card_activated(format!("interactive-{idx}"), 1_000 + idx as u64 * 500, 33.25);
        ctrl.notify_user_input(sig);
        let vt = 33.258f32;
        let track = ctrl.on_vsync_tick(8, vt, spline);
        let exact = spline.sample_tour_pose(vt);
        match track {
            PlaybackTrack::LiveNative3D {
                synced_pose,
                interactive,
            } => {
                assert!(interactive);
                assert!(synced_pose.pose_delta(&exact).is_exact_zero());
            }
            other => panic!("expected immediate interactive LiveNative3D, got {other:?}"),
        }
    }
}

#[test]
fn cache_store_persists_atomically_under_fabushi_brand_dir_and_sanitizes_keys() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = BrandConfigPaths::for_home(tmp.path());
    let store = NativeSceneCacheStore::for_brand_paths(
        paths,
        NativeSceneCacheLimits {
            max_ram_bytes: 64 * 1024 * 1024,
            max_ram_entries: 2,
            max_disk_bytes: 64 * 1024 * 1024,
            max_disk_entries: 2,
        },
    )
    .expect("open store");
    assert_eq!(
        store.write_dir(),
        tmp.path().join(".fabushi/cache/native_scenes")
    );

    for bad in ["", "../escape", "a/b", r"a\b", ".hidden", "..", "bad$key"] {
        assert!(sanitize_native_scene_cache_key(bad).is_err(), "accepted {bad}");
    }

    let b1 = store
        .get_or_bake_flagship("world-slices-xl")
        .expect("bake xl");
    assert_eq!(b1.metadata().bookmarks.len(), 8);
    assert!(b1.aligned_bytes().is_aligned_to(64));

    // Reopen fresh store over same `~/.fabushi` directory to prove warm disk persistence + SHA-256 load.
    let store2 = NativeSceneCacheStore::for_brand_paths(
        BrandConfigPaths::for_home(tmp.path()),
        NativeSceneCacheLimits::default(),
    )
    .expect("reopen store");
    let disk_hit = store2
        .get("world-slices-xl")
        .expect("disk read")
        .expect("must hit persisted .fbscene");
    assert_eq!(disk_hit.header().payload_sha256, b1.header().payload_sha256);

    // Verify `.fapp` ZIP metadata/tour extraction works both for real bundled `.fapp` (if present) and synthetic `.fapp`.
    let repo_fapp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/market_plugins/world-slices-xxl.fapp");
    if repo_fapp.is_file() {
        let from_fapp =
            bake_native_scene_from_fapp_path(&repo_fapp).expect("bake from world-slices-xxl.fapp");
        assert_eq!(from_fapp.metadata.slug, "world-slices-xxl");
        assert!((from_fapp.metadata.tour_duration_secs - 192.0).abs() < 1e-4);
    }

    let mut zip_buf = Vec::new();
    {
        let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("manifest.json", opts).expect("start manifest");
        zw.write_all(
            br#"{"id":"io.fabushi.demo.crystal-harbor","slug":"crystal-harbor","name":"Crystal Harbor 3D","interactive":{"tour":{"durationSecs":48.0,"loops":true}}}"#,
        )
        .expect("write manifest");
        zw.start_file("ui/web/index.html", opts).expect("start html");
        zw.write_all(b"<!doctype html><canvas id='c'></canvas>")
            .expect("write html");
        zw.finish().expect("finish zip");
    }
    let custom = store2
        .get_or_bake_fapp_bytes("crystal-harbor", &zip_buf)
        .expect("bake generic fapp");
    assert_eq!(custom.metadata().slug, "crystal-harbor");
    assert!((custom.metadata().tour_duration_secs - 48.0).abs() < 1e-4);
}

#[test]
fn spline_looping_continuity_metal_matrices_and_python_baker_interoperability() {
    let baked = bake_flagship_native_scene("world-slices-xxl").expect("bake xxl");
    let p_end = baked.tour_spline.sample_tour_pose(191.99);
    let p_wrap = baked.tour_spline.sample_tour_pose(0.01);
    let delta = p_end.pose_delta(&p_wrap);
    assert!(
        delta.pos_l2 < 12.0 && delta.quat_angle_rad < 0.15,
        "loop wrap discontinuity too large: {delta:?}"
    );

    let fwd = p_wrap.forward();
    let up = p_wrap.up();
    let right = p_wrap.right();
    // Orthonormal right-handed basis check.
    let dot_fu = fwd[0] * up[0] + fwd[1] * up[1] + fwd[2] * up[2];
    let dot_fr = fwd[0] * right[0] + fwd[1] * right[1] + fwd[2] * right[2];
    assert!(dot_fu.abs() < 1e-4 && dot_fr.abs() < 1e-4);
    let vp = p_wrap.view_proj_metal_col_major(16.0 / 9.0, 0.1, 46_000.0);
    assert!(vp.iter().all(|v| v.is_finite()));

    // Verify two-way binary compatibility with `scripts/bake_native_3d_scenes.py`.
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/bake_native_3d_scenes.py");
    if script.is_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let rust_fbscene = tmp.path().join("rust-xxl.fbscene");
        let encoded = encode_fbscene_bundle(&baked).expect("encode");
        std::fs::write(&rust_fbscene, encoded.as_bytes()).expect("write rust fbscene");

        let status = std::process::Command::new("python3")
            .arg(&script)
            .arg("--verify-file")
            .arg(&rust_fbscene)
            .status()
            .expect("spawn python3 --verify-file");
        assert!(status.success(), "Python verifier rejected Rust .fbscene");

        let py_out = tmp.path().join("py_out");
        let bake_status = std::process::Command::new("python3")
            .arg(&script)
            .arg("--bake-flagships")
            .arg("--out-dir")
            .arg(&py_out)
            .status()
            .expect("spawn python3 --bake-flagships");
        assert!(bake_status.success(), "Python baker failed");

        let py_raw = std::fs::read(py_out.join("world-slices-xxl-v1.fbscene")).expect("read py");
        let py_bundle = OwnedNativeSceneBundle::from_aligned_bytes(
            AlignedSceneBytes::from_slice(&py_raw),
            true,
        )
        .expect("Rust must zero-copy parse Python-baked .fbscene");
        assert_eq!(py_bundle.metadata().slug, "world-slices-xxl");
        assert_eq!(py_bundle.metadata().bookmarks.len(), 16);
    }
}

