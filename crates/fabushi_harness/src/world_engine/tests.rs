//! Comprehensive verification suite for `fabushi_harness::world_engine`.

use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use std::time::Instant;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::distiller::{
    RawGaussianInput, RawTriangleMesh, RecommendedGovernorTier, distill_fapp_bytes,
    distill_fapp_dir, distill_mesh_and_splats,
};
use super::format::{
    CameraKeyframe, FBWORLD_ALIGNMENT, FBWORLD_MAGIC, FEATURE_GAUSSIAN_SPLATS, FEATURE_MESHLETS,
    FEATURE_RADIANCE_GRID, FEATURE_SHADER_ARCHIVE, FEATURE_SNAPSHOT_COW, FbWorldArchive,
    GAUSSIAN_SPLAT_BYTES, GaussianSplatChunk, MESHLET_CHUNK_BYTES, MeshletChunk,
    RADIANCE_CELL_BYTES, RadianceCell, SceneSnapshotMeta, WorldFormatError, WorldHeader,
    f16_to_f32, f32_to_f16, pack_quat_smallest3, unpack_quat_smallest3,
};
use super::gpu_kernel::{
    CameraPose, DrsPidController, FrustumPlanes, NativeWorldSession, SpatialRadianceCache,
    cull_meshlets, spacewarp_reproject,
};
use super::metal_shaders::{
    ShaderBackendKind, ShaderKernelKind, all_shader_descriptors,
    build_default_shader_archive_section, shader_cache_key,
};
use super::mmap_store::{WorldEngineStore, WorldStoreConfig, WorldStoreError};

fn sample_header() -> WorldHeader {
    WorldHeader {
        world_id: "io.fabushi.test.world".to_string(),
        title: "Test World".to_string(),
        bounds_min: [-5.0, -2.0, -5.0],
        bounds_max: [5.0, 4.0, 5.0],
        camera_tour: vec![
            CameraKeyframe {
                time_secs: 0.0,
                position: [0.0, 2.5, 8.0],
                target: [0.0, 0.5, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_deg: 48.0,
            },
            CameraKeyframe {
                time_secs: 10.0,
                position: [8.0, 3.0, 0.0],
                target: [0.0, 0.5, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_deg: 48.0,
            },
        ],
        vertex_count: 192,
        meshlet_count: 0,
        splat_count: 0,
        radiance_cell_count: 0,
        target_fps: 120,
        feature_flags: 0,
        background_rgba: [12, 18, 36, 255],
        ambient_rgb: [0.15, 0.18, 0.28],
        sun_direction: [0.4, 0.8, 0.45],
        sun_color: [1.0, 0.92, 0.82],
        source_fapp_sha256: "deadbeef01234567".to_string(),
    }
}

fn build_synthetic_fapp_zip(manifest_json: &str, html: &str) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("manifest.json", opts).expect("start manifest");
        zip.write_all(manifest_json.as_bytes()).expect("write manifest");
        zip.start_file("ui/web/index.html", opts).expect("start html");
        zip.write_all(html.as_bytes()).expect("write html");
        zip.finish().expect("finish zip");
    }
    cursor.into_inner()
}

#[test]
fn fbworld_roundtrip_alignment_and_corruption_rejection() {
    let q = [0.25, -0.5, 0.5, 0.661_437_8];
    let packed = pack_quat_smallest3(q);
    let unpacked = unpack_quat_smallest3(packed);
    let dot = (q[0] * unpacked[0] + q[1] * unpacked[1] + q[2] * unpacked[2] + q[3] * unpacked[3])
        .abs();
    assert!(dot > 0.998, "quaternion codec drift too high: dot={dot}");

    for val in [0.001f32, 0.25, 1.5, 12.75, 1024.0] {
        let rt = f16_to_f32(f32_to_f16(val));
        assert!((rt - val).abs() / val.max(1e-3) < 0.01, "f16 roundtrip failed for {val}: {rt}");
    }

    let meshlets = vec![MeshletChunk::from_unit_cone(
        [0.0, 0.0, 0.0],
        1.25,
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        0.5,
        0,
        64,
        64,
        1,
        0,
    )];
    let splats = vec![
        GaussianSplatChunk::from_floats(
            [0.0, 0.5, 0.0],
            [0.8, 0.6, 0.8],
            q,
            0.95,
            [0.95, 0.45, 0.2],
            [0.2, 0.1, -0.1, 0.3, 0.2, 0.1],
        ),
        GaussianSplatChunk::from_floats(
            [1.2, 0.8, -0.4],
            [0.5, 0.5, 0.5],
            [0.0, 0.0, 0.0, 1.0],
            0.85,
            [0.2, 0.75, 0.95],
            [0.1, 0.2, 0.3, -0.1, 0.1, 0.2],
        ),
    ];
    let cells = vec![RadianceCell::from_probe(
        [0, 0, 0],
        [0.4, 0.5, 0.6],
        12,
        [0.0, 1.0, 0.0],
        0.9,
    )];
    let shader = build_default_shader_archive_section(ShaderBackendKind::Metal, "arm64");
    let snap = SceneSnapshotMeta {
        snapshot_id: "snap-test".to_string(),
        created_at_ms: 1_700_000_000_000,
        camera_position: [0.0, 2.5, 8.0],
        camera_target: [0.0, 0.5, 0.0],
        camera_fov_deg: 48.0,
        tour_time_secs: 1.5,
        state_digest_sha256: "abc123".to_string(),
        cow_parent_digest: None,
    };

    let built = FbWorldArchive::build(
        sample_header(),
        &meshlets,
        &splats,
        &cells,
        Some(&shader),
        Some(&snap),
    )
    .expect("build archive");

    assert_eq!(&built.as_bytes()[0..8], &FBWORLD_MAGIC);
    assert!(built.aligned_bytes().is_cache_line_aligned());
    assert_eq!((built.splat_section_bytes().as_ptr() as usize) % FBWORLD_ALIGNMENT, 0);
    assert_eq!((built.meshlet_section_bytes().as_ptr() as usize) % FBWORLD_ALIGNMENT, 0);
    assert_eq!(built.splat_section_bytes().len(), splats.len() * GAUSSIAN_SPLAT_BYTES);
    assert_eq!(built.meshlet_section_bytes().len(), meshlets.len() * MESHLET_CHUNK_BYTES);
    assert_eq!(built.radiance_section_bytes().len(), cells.len() * RADIANCE_CELL_BYTES);
    assert_eq!(
        built.header().feature_flags
            & (FEATURE_MESHLETS
                | FEATURE_GAUSSIAN_SPLATS
                | FEATURE_RADIANCE_GRID
                | FEATURE_SHADER_ARCHIVE
                | FEATURE_SNAPSHOT_COW),
        FEATURE_MESHLETS
            | FEATURE_GAUSSIAN_SPLATS
            | FEATURE_RADIANCE_GRID
            | FEATURE_SHADER_ARCHIVE
            | FEATURE_SNAPSHOT_COW
    );

    let reparsed = FbWorldArchive::from_bytes(built.as_bytes()).expect("reparse archive");
    assert_eq!(reparsed.content_sha256_hex(), built.content_sha256_hex());
    assert_eq!(reparsed.splat_count(), 2);
    assert_eq!(reparsed.meshlet_count(), 1);
    assert_eq!(reparsed.radiance_cell_count(), 1);
    assert_eq!(reparsed.splat_at(0), Some(splats[0]));
    assert_eq!(reparsed.meshlet_at(0), Some(meshlets[0]));
    assert_eq!(reparsed.radiance_cell_at(0), Some(cells[0]));
    assert_eq!(reparsed.shader_archive().expect("shader"), Some(shader));
    assert_eq!(reparsed.snapshot_meta().expect("snap"), Some(snap));

    // Corruption rejection (must return typed errors, never panic).
    assert!(matches!(
        FbWorldArchive::from_bytes(&built.as_bytes()[..32]),
        Err(WorldFormatError::TooShort { .. })
    ));
    let mut bad_magic = built.as_bytes().to_vec();
    bad_magic[0] = b'X';
    assert!(matches!(
        FbWorldArchive::from_bytes(&bad_magic),
        Err(WorldFormatError::InvalidMagic(_))
    ));
    let mut bad_ver = built.as_bytes().to_vec();
    bad_ver[8..12].copy_from_slice(&99u32.to_le_bytes());
    assert!(matches!(
        FbWorldArchive::from_bytes(&bad_ver),
        Err(WorldFormatError::UnsupportedVersion(99))
    ));
    let mut bit_flip = built.as_bytes().to_vec();
    let last = bit_flip.len() - 1;
    bit_flip[last] ^= 0x01;
    assert!(matches!(
        FbWorldArchive::from_bytes(&bit_flip),
        Err(WorldFormatError::DigestMismatch { .. })
    ));
}

#[test]
fn mmap_store_atomic_persistence_fast_open_and_lru() {
    let dir = tempfile::tempdir().expect("tempdir");
    let archive = distill_mesh_and_splats(
        "io.fabushi.cache.test",
        "Cache Test",
        None,
        &[RawGaussianInput {
            position: [0.0, 0.0, 0.0],
            scale: [0.6, 0.6, 0.6],
            rotation_quat: [0.0, 0.0, 0.0, 1.0],
            opacity: 0.9,
            color_rgb: [0.8, 0.4, 0.2],
            sh1_dir: [0.0; 6],
        }],
        Vec::new(),
        120,
    )
    .expect("distill");

    let cfg = WorldStoreConfig {
        root_dir: dir.path().to_path_buf(),
        max_ram_bytes: archive.total_bytes() + 512,
        max_disk_bytes: 10 * 1024 * 1024,
    };
    let store = WorldEngineStore::open(cfg).expect("open store");

    // Path traversal keys must fail closed.
    assert!(matches!(
        store.get_world("../escape"),
        Err(WorldStoreError::InvalidKey(_))
    ));
    assert!(matches!(
        store.put_world("bad/key", &archive),
        Err(WorldStoreError::InvalidKey(_))
    ));

    store.put_world("world_a", &archive).expect("put a");
    assert!(store.contains_world("world_a"));

    // Warm RAM open should be sub-millisecond.
    let ram_t0 = Instant::now();
    let hit = store.get_world("world_a").expect("get a").expect("present");
    let ram_us = ram_t0.elapsed().as_micros();
    assert_eq!(hit.content_sha256_hex(), archive.content_sha256_hex());
    assert!(ram_us < 2_000, "RAM cache open took {ram_us}us (> 2ms)");

    // Cold disk open after RAM flush.
    store.clear_ram_cache();
    let disk_t0 = Instant::now();
    let disk_hit = store.get_world("world_a").expect("disk a").expect("present");
    let disk_ms = disk_t0.elapsed().as_millis();
    assert_eq!(disk_hit.content_sha256_hex(), archive.content_sha256_hex());
    assert!(disk_ms < 50, "Cold disk open unexpectedly slow: {disk_ms}ms");

    // RAM LRU eviction when adding second entry over tight max_ram_bytes.
    store.put_world("world_b", &archive).expect("put b");
    let tel = store.telemetry();
    assert!(tel.ram_hits >= 1);
    assert!(tel.disk_hits >= 1);
    assert!(tel.evictions >= 1, "expected RAM LRU eviction: {tel:?}");

    // Persistent shader binary cache round-trip.
    let skey = shader_cache_key(
        ShaderKernelKind::GaussianSplatTile,
        ShaderBackendKind::Metal,
        "apple-m3-max",
    );
    store
        .put_shader_binary(&skey, "metal", b"MTLBIN_PAYLOAD_V1")
        .expect("put shader");
    store.clear_ram_cache();
    let loaded_bin = store
        .get_shader_binary(&skey, "metal")
        .expect("get shader")
        .expect("binary present");
    assert_eq!(&*loaded_bin, b"MTLBIN_PAYLOAD_V1");
}

#[test]
fn meshlet_frustum_and_backface_cone_culling_works() {
    let cam = CameraPose {
        position: [0.0, 0.0, 10.0],
        target: [0.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        fov_deg: 60.0,
        near: 0.5,
        far: 100.0,
    };
    let vp = cam.view_proj_matrix(16.0 / 9.0);
    let frustum = FrustumPlanes::from_view_proj(&vp);

    let meshlets = vec![
        // 0: In front and facing camera (cone axis +Z, view_dir is -Z -> dot = -1 < 0.25 -> visible).
        MeshletChunk::from_unit_cone(
            [0.0, 0.0, 0.0],
            1.0,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            0.25,
            0,
            64,
            64,
            0,
            0,
        ),
        // 1: Behind camera -> frustum culled.
        MeshletChunk::from_unit_cone(
            [0.0, 0.0, 25.0],
            1.0,
            [0.0, 0.0, 25.0],
            [0.0, 0.0, 1.0],
            1.0,
            192,
            64,
            64,
            0,
            0,
        ),
        // 2: Far outside right frustum -> frustum culled.
        MeshletChunk::from_unit_cone(
            [80.0, 0.0, 0.0],
            1.0,
            [80.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            1.0,
            384,
            64,
            64,
            0,
            0,
        ),
        // 3: Inside frustum, but cone points away (-Z, same as view_dir -> dot = +1 >= 0.25 -> cone culled).
        MeshletChunk::from_unit_cone(
            [0.0, 0.0, 0.0],
            1.0,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            0.25,
            576,
            64,
            64,
            0,
            0,
        ),
    ];

    let res = cull_meshlets(&meshlets, &frustum, cam.position);
    assert_eq!(res.visible_indices, vec![0]);
    assert_eq!(res.frustum_culled, 2);
    assert_eq!(res.cone_culled, 1);
}

#[test]
fn tile_3dgs_rasterizer_and_spacewarp_produce_accurate_non_blank_frames() {
    let splats = vec![
        RawGaussianInput {
            position: [0.0, 0.0, 0.0],
            scale: [1.1, 1.1, 1.1],
            rotation_quat: [0.0, 0.0, 0.0, 1.0],
            opacity: 0.98,
            color_rgb: [0.98, 0.35, 0.15],
            sh1_dir: [0.2, 0.1, 0.0, 0.2, 0.1, 0.0],
        },
        RawGaussianInput {
            position: [-1.4, 0.6, 0.5],
            scale: [0.8, 0.8, 0.8],
            rotation_quat: [0.0, 0.0, 0.0, 1.0],
            opacity: 0.95,
            color_rgb: [0.15, 0.82, 0.95],
            sh1_dir: [0.1, 0.2, 0.2, 0.1, 0.1, 0.2],
        },
    ];
    let archive = distill_mesh_and_splats(
        "io.fabushi.render.test",
        "Render Test",
        None,
        &splats,
        vec![CameraKeyframe {
            time_secs: 0.0,
            position: [0.0, 0.4, 6.0],
            target: [0.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            fov_deg: 50.0,
        }],
        120,
    )
    .expect("build");

    let mut session = NativeWorldSession::new(archive);
    let core = session.render_core_frame(160, 96).clone();
    assert_eq!(core.bgra.len(), 160 * 96 * 4);
    assert_eq!(core.depth.len(), 160 * 96);
    assert_eq!(core.motion_vectors.len(), 160 * 96);
    assert_eq!(core.visible_splats, 2);

    // Verify finite depth hits and genuine color contrast against sky.
    let finite_depth_px = core.depth.iter().filter(|d| d.is_finite()).count();
    assert!(finite_depth_px > 100, "expected splat depth coverage, got {finite_depth_px}");
    let first_px = &core.bgra[0..4];
    let varied_px = core
        .bgra
        .chunks_exact(4)
        .filter(|px| px[0] != first_px[0] || px[1] != first_px[1] || px[2] != first_px[2])
        .count();
    assert!(varied_px > 200, "rendered frame looks flat/blank: varied_px={varied_px}");

    // Identity Spacewarp must be bit-exact.
    let vp0 = session.camera().view_proj_matrix(160.0 / 96.0);
    let mut warped_same = Vec::new();
    let _us = spacewarp_reproject(&core, &vp0, &vp0, &mut warped_same);
    assert_eq!(warped_same, core.bgra);

    // Small orbit -> Spacewarp produces shifted pixels and updates stats cleanly.
    session.orbit_drag(18.0, -4.0);
    let warped_frame = session.render_next_frame(160, 96, 0.0, true);
    assert!(warped_frame.is_spacewarped);
    assert_eq!(warped_frame.bgra.len(), core.bgra.len());
    let moved_px = warped_frame
        .bgra
        .chunks_exact(4)
        .zip(core.bgra.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(moved_px > 50, "expected visible pixel shift after Spacewarp orbit");

    // Snapshot & restore round-trip.
    let snap = session.snapshot_meta();
    let saved_cam = session.camera();
    session.orbit_drag(120.0, 30.0);
    assert_ne!(session.camera(), saved_cam);
    session.restore_snapshot(&snap);
    assert_eq!(session.camera().position, saved_cam.position);
}

#[test]
fn spatial_radiance_cache_drs_pid_and_shader_catalog_work() {
    let mut cache = SpatialRadianceCache::from_cells(
        &[RadianceCell::from_probe(
            [0, 0, 0],
            [0.2, 0.4, 0.8],
            4,
            [0.0, 1.0, 0.0],
            0.8,
        )],
        2.0,
        [0.1, 0.1, 0.1],
    );
    let initial = cache.query([0.5, 0.5, 0.5]);
    assert!(initial[2] > 0.7 && initial[0] < 0.3);
    cache.update_ema([0.5, 0.5, 0.5], [1.0, 0.0, 0.0], 0.5);
    let updated = cache.query([0.5, 0.5, 0.5]);
    assert!(updated[0] > initial[0] + 0.3);

    let mut drs = DrsPidController::new(60, 0.55, 1.0);
    let start_scale = drs.current_scale();
    for _ in 0..8 {
        drs.update(32.0);
    }
    let lowered = drs.current_scale();
    assert!(lowered < start_scale - 0.15, "DRS did not scale down under overload: {lowered}");
    for _ in 0..12 {
        drs.update(5.0);
    }
    assert!(drs.current_scale() > lowered, "DRS did not recover with GPU headroom");

    for backend in [ShaderBackendKind::Metal, ShaderBackendKind::Wgsl] {
        let catalog = all_shader_descriptors(backend);
        assert_eq!(catalog.len(), 5);
        for item in &catalog {
            assert!(item.source.contains(item.entry_point));
            assert_eq!(item.source_sha256.len(), 64);
            if backend == ShaderBackendKind::Metal {
                assert!(item.source.contains("#include <metal_stdlib>"));
            } else {
                assert!(item.source.contains("@compute"));
            }
        }
    }
    let k1 = shader_cache_key(ShaderKernelKind::MeshletCull, ShaderBackendKind::Metal, "m3");
    let k2 = shader_cache_key(ShaderKernelKind::MeshletCull, ShaderBackendKind::Metal, "m4");
    assert_ne!(k1, k2);
}

#[test]
fn aot_distiller_handles_synthetic_zip_dir_mesh_and_real_world_slices_fapp() {
    let manifest = r#"{
        "id": "io.fabushi.test.city",
        "slug": "cyber-city",
        "name": "Cyber City",
        "entry": { "webIndex": "ui/web/index.html" },
        "interactive": { "tour": { "durationSecs": 45.0 } }
    }"#;
    let html = r#"<!doctype html><html><head><style>body{background:#101828;color:#ff8844;}</style></head>
        <body><script>
        const r = new THREE.WebGLRenderer({ antialias: true, preserveDrawingBuffer: true });
        const rt = new THREE.WebGLRenderTarget(2560, 1440, { type: THREE.FloatType, samples: 4 });
        const shadowSize = 4096; // CSM shadow map
        const AO_FRAG = 'for (int i = 0; i < 48; i++) { /* volumetric cloud raymarch + SSR + Bloom */ }';
        const ss = Math.min(1.25, Math.sqrt(2560*1440 / (w*h)));
        const c1 = 0x22ccff, c2 = 0xff44aa;
        window.renderAt = function(t) {};
        </script></body></html>"#;

    let zip_bytes = build_synthetic_fapp_zip(manifest, html);
    let res = distill_fapp_bytes(&zip_bytes).expect("distill synthetic zip");
    assert!(res.profile.uses_three_js);
    assert!(res.profile.has_offline_render_at);
    assert!(res.profile.has_preserve_drawing_buffer);
    assert!(res.profile.has_4k_shadows);
    assert!(res.profile.has_msaa);
    assert!(res.profile.has_float32_render_targets);
    assert!(res.profile.has_ssr);
    assert!(res.profile.has_ssao);
    assert!(res.profile.has_bloom);
    assert!(res.profile.has_supersampling_override);
    assert_eq!(res.profile.governor.recommended_tier, RecommendedGovernorTier::Extreme);
    assert!(res.profile.fbworld_ready);
    assert!(res.archive.splat_count() > 200);
    assert!(res.archive.meshlet_count() >= 32);

    // Also test distill_fapp_dir on disk and explicit mesh distillation.
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(tmp.path().join("ui/web")).expect("mkdir");
    fs::write(tmp.path().join("manifest.json"), manifest).expect("write m");
    fs::write(tmp.path().join("ui/web/index.html"), html).expect("write h");
    let dir_res = distill_fapp_dir(tmp.path()).expect("distill dir");
    assert_eq!(dir_res.profile.slug, "cyber-city");

    let mesh = RawTriangleMesh {
        positions: vec![
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        colors: Vec::new(),
    };
    let mesh_archive =
        distill_mesh_and_splats("mesh-1", "Quad Mesh", Some(&mesh), &[], Vec::new(), 60)
            .expect("mesh distill");
    assert_eq!(mesh_archive.meshlet_count(), 1);
    assert_eq!(mesh_archive.header().vertex_count, 4);

    // Real bundled world-slices-xl-sonnet.fapp end-to-end verification (when present in workspace).
    let real_fapp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets/market_plugins/world-slices-xl-sonnet.fapp");
    if real_fapp.is_file() {
        let bytes = fs::read(&real_fapp).expect("read world-slices-xl-sonnet.fapp");
        let cache_dir = tempfile::tempdir().expect("cache dir");
        let store = WorldEngineStore::open_at(cache_dir.path()).expect("open store");

        let (mut sess, prof) =
            NativeWorldSession::from_fapp_bytes(&bytes, Some(&store)).expect("distill real fapp");
        assert_eq!(prof.slug, "world-slices-xl-sonnet");
        assert!(prof.uses_three_js);
        assert!(prof.has_offline_render_at);
        assert!(prof.has_preserve_drawing_buffer);
        assert!(prof.has_4k_shadows);
        assert!(prof.has_float32_render_targets);
        assert!(prof.has_ssr);
        assert!(prof.has_bloom);
        assert_eq!(prof.governor.recommended_tier, RecommendedGovernorTier::Extreme);
        assert!(prof.distilled_splat_count >= 1000);

        // Cached store open must hit RAM in < 2ms, and full session reopen must reuse RAM cache.
        let cached_t0 = Instant::now();
        let cached_arc = store
            .get_world(&prof.source_sha256)
            .expect("cached get_world")
            .expect("world cached");
        let store_open_us = cached_t0.elapsed().as_micros();
        assert_eq!(cached_arc.splat_count(), prof.distilled_splat_count as usize);
        let tel_after_get = store.telemetry();
        assert!(tel_after_get.ram_hits >= 1);
        assert!(
            store_open_us < 2_000 && tel_after_get.last_open_us < 2_000,
            "cached store.get_world exceeded 2ms (elapsed={store_open_us}us, tel={}us)",
            tel_after_get.last_open_us
        );

        let t0 = Instant::now();
        let (_sess2, prof2) =
            NativeWorldSession::from_fapp_bytes(&bytes, Some(&store)).expect("cached open");
        let reopen_us = t0.elapsed().as_micros();
        assert_eq!(prof2.source_sha256, prof.source_sha256);
        assert!(store.telemetry().ram_hits >= 2, "expected second RAM cache hit");
        assert!(
            reopen_us < 25_000,
            "cached NativeWorldSession::from_fapp_bytes unexpectedly slow ({reopen_us}us)"
        );

        let frame = sess.render_next_frame(160, 96, 0.016, true);
        assert!(!frame.is_spacewarped);
        assert!(frame.visible_splats > 100);
        let warp = sess.render_next_frame(160, 96, 0.008, true);
        assert!(warp.is_spacewarped);
    }
}
