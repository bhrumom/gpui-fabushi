//! Local Ahead-of-Time (AOT) `.fapp` -> `.fbworld` scene profiler and distiller.
//!
//! Runs 100% offline on CPU:
//! 1. Inspects any `.fapp` ZIP archive or installed directory to profile WebGL2/Three.js
//!    workload bottlenecks (`renderAt`, `preserveDrawingBuffer`, 4K CSM shadows, MSAA,
//!    `FloatType` RTs, raymarching/SSR/SSAO/Bloom, supersampling overrides) and computes
//!    an exact [`ScenePerfProfile`] + [`GovernorProfile`].
//! 2. Deterministically synthesizes a rich, valid `.fbworld` v1 binary scene via
//!    [`super::distiller_synth`].
//! 3. Exposes [`distill_mesh_and_splats`] for explicit creator / bot-authored 3D worlds.

use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zip::ZipArchive;

use super::distiller_synth::{
    SceneArchetype, build_default_orbit_tour, build_meshlets_from_mesh,
    build_radiance_grid_from_splats, contains_ci, detect_antialias_true,
    detect_preserve_drawing_buffer_true, detect_shadow_resolution, expand_bounds,
    extract_background_rgba, extract_palette_rgb, normalize3, now_epoch_ms,
    synthesize_world_archive,
};
use super::format::{
    CameraKeyframe, FbWorldArchive, GaussianSplatChunk, SceneSnapshotMeta, WorldFormatError,
    WorldHeader,
};
use super::metal_shaders::{ShaderBackendKind, build_default_shader_archive_section};

const MAX_ZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EXTRA_JS_FILES: usize = 8;

/// Recommended WebGL2 Governor tier derived from static `.fapp` workload profiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendedGovernorTier {
    Extreme,
    Turbo,
    Auto,
    Crisp,
}

impl RecommendedGovernorTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Extreme => "extreme",
            Self::Turbo => "turbo",
            Self::Auto => "auto",
            Self::Crisp => "crisp",
        }
    }
}

/// Actionable WebGL2 Governor configuration derived from static scene profiling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GovernorProfile {
    pub recommended_tier: RecommendedGovernorTier,
    pub force_disable_preserve_drawing_buffer: bool,
    pub max_shadow_map_size: u32,
    pub downgrade_float_rts_to_half: bool,
    pub max_msaa_samples: u8,
    pub cap_raymarch_steps: Option<u16>,
    pub far_shadow_cadence: u8,
    pub target_drs_min: f32,
    pub target_drs_max: f32,
    pub estimated_speedup_x: f32,
}

/// Complete offline workload analysis and `.fbworld` distillation summary for a `.fapp` scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenePerfProfile {
    pub app_id: String,
    pub slug: String,
    pub title: String,
    pub source_sha256: String,
    pub html_bytes: usize,
    pub uses_three_js: bool,
    pub has_offline_render_at: bool,
    pub has_preserve_drawing_buffer: bool,
    pub has_4k_shadows: bool,
    pub has_2k_shadows: bool,
    pub has_msaa: bool,
    pub has_float32_render_targets: bool,
    pub has_raymarch_or_volumetric: bool,
    pub has_ssr: bool,
    pub has_ssao: bool,
    pub has_bloom: bool,
    pub has_supersampling_override: bool,
    pub estimated_gpu_load_score: u8,
    pub tour_duration_secs: f32,
    pub palette_rgb: Vec<[u8; 3]>,
    pub governor: GovernorProfile,
    pub fbworld_ready: bool,
    pub distilled_splat_count: u32,
    pub distilled_meshlet_count: u32,
    pub distilled_bytes: usize,
}

/// Output of distilling a `.fapp` bundle into a verified `.fbworld` archive.
#[derive(Debug, Clone)]
pub struct DistillResult {
    pub profile: ScenePerfProfile,
    pub archive: FbWorldArchive,
    pub elapsed_us: u64,
}

/// Raw triangle mesh input for explicit [`distill_mesh_and_splats`] compilation.
#[derive(Debug, Clone, Default)]
pub struct RawTriangleMesh {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub colors: Vec<[u8; 3]>,
}

/// Uncompressed 3D Gaussian Splat input for [`distill_mesh_and_splats`].
#[derive(Debug, Clone, Copy)]
pub struct RawGaussianInput {
    pub position: [f32; 3],
    pub scale: [f32; 3],
    pub rotation_quat: [f32; 4],
    pub opacity: f32,
    pub color_rgb: [f32; 3],
    pub sh1_dir: [f32; 6],
}

/// Errors returned during local `.fapp` profiling or `.fbworld` distillation.
#[derive(Debug, Error)]
pub enum DistillError {
    #[error("distiller I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("distiller ZIP error: {0}")]
    Zip(String),
    #[error("distiller archive format error: {0}")]
    Format(#[from] WorldFormatError),
    #[error("missing expected entry in .fapp bundle: {0}")]
    MissingEntry(String),
}

#[derive(Debug, Clone, Default)]
struct ParsedManifestMeta {
    app_id: String,
    slug: String,
    title: String,
    description: String,
    web_index: String,
    tags: Vec<String>,
    tour_duration_secs: f32,
}

/// Profiles raw scene HTML/JS text and computes its exact [`ScenePerfProfile`] + [`GovernorProfile`].
pub fn profile_scene_html(
    app_id: &str,
    slug: &str,
    title: &str,
    source_sha256: &str,
    html: &str,
    tour_duration_secs: f32,
) -> ScenePerfProfile {
    let uses_three_js =
        html.contains("THREE.") || html.contains("WebGLRenderer") || html.contains("three@");
    let has_offline_render_at = html.contains("window.renderAt")
        || html.contains("function renderAt")
        || html.contains("renderAt(");
    let has_preserve_drawing_buffer = detect_preserve_drawing_buffer_true(html);
    let has_4k_shadows = detect_shadow_resolution(html, "4096");
    let has_2k_shadows = detect_shadow_resolution(html, "2048");
    let has_msaa = html.contains("renderbufferStorageMultisample")
        || html.contains("samples:")
        || html.contains("samples =")
        || detect_antialias_true(html);
    let has_float32_render_targets = html.contains("FloatType") || html.contains("RGBA32F");
    let has_raymarch_or_volumetric = contains_ci(html, "raymarch")
        || contains_ci(html, "volumetric")
        || contains_ci(html, "march_steps")
        || html.contains("uSteps")
        || (contains_ci(html, "cloud") && html.contains("for (int"));
    let has_ssr = html.contains("SSR")
        || contains_ci(html, "screenSpaceReflection")
        || (html.contains("uScene") && html.contains("uInvProj"))
        || (html.contains("tScene") && html.contains("reflect("));
    let has_ssao = html.contains("SSAO")
        || html.contains("AO_FRAG")
        || contains_ci(html, "ambientOcclusion");
    let has_bloom = html.contains("UnrealBloomPass")
        || html.contains("BloomPass")
        || contains_ci(html, "bloom");
    let has_supersampling_override = html.contains("2560")
        && html.contains("1440")
        && (html.contains("Math.sqrt") || html.contains("devicePixelRatio"));

    let mut score: u16 = if uses_three_js { 15 } else { 5 };
    if has_offline_render_at {
        score += 12;
    }
    if has_preserve_drawing_buffer {
        score += 10;
    }
    if has_4k_shadows {
        score += 18;
    } else if has_2k_shadows {
        score += 9;
    }
    if has_msaa {
        score += 9;
    }
    if has_float32_render_targets {
        score += 12;
    }
    if has_raymarch_or_volumetric {
        score += 12;
    }
    if has_ssr {
        score += 8;
    }
    if has_ssao {
        score += 7;
    }
    if has_bloom {
        score += 6;
    }
    if has_supersampling_override {
        score += 10;
    }
    if html.len() > 800_000 {
        score += 6;
    }
    let gpu_load_score = score.min(100) as u8;

    let governor = compute_governor_profile(
        gpu_load_score,
        has_preserve_drawing_buffer,
        has_float32_render_targets,
        has_raymarch_or_volumetric || has_ssr || has_ssao,
    );
    let palette_rgb = extract_palette_rgb(html);

    ScenePerfProfile {
        app_id: app_id.to_string(),
        slug: slug.to_string(),
        title: title.to_string(),
        source_sha256: source_sha256.to_string(),
        html_bytes: html.len(),
        uses_three_js,
        has_offline_render_at,
        has_preserve_drawing_buffer,
        has_4k_shadows,
        has_2k_shadows,
        has_msaa,
        has_float32_render_targets,
        has_raymarch_or_volumetric,
        has_ssr,
        has_ssao,
        has_bloom,
        has_supersampling_override,
        estimated_gpu_load_score: gpu_load_score,
        tour_duration_secs: if tour_duration_secs > 0.5 {
            tour_duration_secs
        } else {
            36.0
        },
        palette_rgb,
        governor,
        fbworld_ready: false,
        distilled_splat_count: 0,
        distilled_meshlet_count: 0,
        distilled_bytes: 0,
    }
}

/// Distills a local `.fapp` ZIP byte payload into a verified `.fbworld` v1 archive + profile.
pub fn distill_fapp_bytes(fapp_zip_bytes: &[u8]) -> Result<DistillResult, DistillError> {
    let started = Instant::now();
    let source_sha256 = hex::encode(
        ring::digest::digest(&ring::digest::SHA256, fapp_zip_bytes).as_ref(),
    );
    let mut zip = ZipArchive::new(Cursor::new(fapp_zip_bytes))
        .map_err(|e| DistillError::Zip(e.to_string()))?;

    let manifest_bytes = read_zip_entry_optional(&mut zip, "manifest.json")?;
    let meta = parse_manifest_meta(manifest_bytes.as_deref(), &source_sha256);

    let mut html_corpus = String::new();
    for candidate in [meta.web_index.as_str(), "ui/web/index.html", "index.html"] {
        if candidate.is_empty() {
            continue;
        }
        if let Some(bytes) = read_zip_entry_optional(&mut zip, candidate)? {
            html_corpus = String::from_utf8_lossy(&bytes).into_owned();
            break;
        }
    }

    if html_corpus.is_empty() {
        let mut fallback_html: Option<String> = None;
        for idx in 0..zip.len() {
            let entry_name = {
                let entry = zip
                    .by_index(idx)
                    .map_err(|e| DistillError::Zip(e.to_string()))?;
                entry
                    .name()
                    .map_err(|e| DistillError::Zip(e.to_string()))?
                    .into_owned()
            };
            if entry_name.ends_with(".html") {
                if let Some(bytes) = read_zip_entry_optional(&mut zip, &entry_name)? {
                    fallback_html = Some(String::from_utf8_lossy(&bytes).into_owned());
                    break;
                }
            }
        }
        html_corpus = fallback_html.ok_or_else(|| {
            DistillError::MissingEntry("ui/web/index.html (or any .html entry)".to_string())
        })?;
    }

    let mut js_names: Vec<String> = Vec::new();
    for idx in 0..zip.len() {
        if js_names.len() >= MAX_EXTRA_JS_FILES {
            break;
        }
        if let Ok(entry) = zip.by_index(idx) {
            if let Ok(name) = entry.name() {
                if name.starts_with("ui/web/")
                    && name.ends_with(".js")
                    && !name.contains("three.min")
                {
                    js_names.push(name.into_owned());
                }
            }
        }
    }
    for js_name in js_names {
        if let Some(bytes) = read_zip_entry_optional(&mut zip, &js_name)? {
            html_corpus.push('\n');
            html_corpus.push_str(&String::from_utf8_lossy(&bytes));
        }
    }

    finalize_distill(&meta, &source_sha256, &html_corpus, started)
}

/// Distills an installed `.fapp` directory on disk into a verified `.fbworld` v1 archive.
pub fn distill_fapp_dir(app_dir: &Path) -> Result<DistillResult, DistillError> {
    let started = Instant::now();
    let manifest_path = app_dir.join("manifest.json");
    let manifest_bytes = if manifest_path.is_file() {
        Some(fs::read(&manifest_path)?)
    } else {
        None
    };

    let mut hasher = Sha256::new();
    if let Some(ref mb) = manifest_bytes {
        hasher.update(mb);
    }
    let prelim_hash = hex::encode(Sha256::digest(
        manifest_bytes.as_deref().unwrap_or(b"fabushi-dir"),
    ));
    let meta = parse_manifest_meta(manifest_bytes.as_deref(), &prelim_hash);

    let mut html_corpus = String::new();
    for path in [
        app_dir.join(&meta.web_index),
        app_dir.join("ui/web/index.html"),
        app_dir.join("index.html"),
    ] {
        if path.is_file() {
            let bytes = read_file_bounded(&path, MAX_ZIP_ENTRY_BYTES)?;
            hasher.update(&bytes);
            html_corpus = String::from_utf8_lossy(&bytes).into_owned();
            break;
        }
    }
    if html_corpus.is_empty() {
        return Err(DistillError::MissingEntry(
            app_dir.join("ui/web/index.html").display().to_string(),
        ));
    }

    let web_dir = app_dir.join("ui/web");
    if web_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&web_dir) {
            let mut js_paths: Vec<_> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension().and_then(|e| e.to_str()) == Some("js")
                        && !p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .contains("three.min")
                })
                .collect();
            js_paths.sort();
            for p in js_paths.into_iter().take(MAX_EXTRA_JS_FILES) {
                if let Ok(bytes) = read_file_bounded(&p, MAX_ZIP_ENTRY_BYTES) {
                    hasher.update(&bytes);
                    html_corpus.push('\n');
                    html_corpus.push_str(&String::from_utf8_lossy(&bytes));
                }
            }
        }
    }

    let source_sha256 = hex::encode(hasher.finalize());
    finalize_distill(&meta, &source_sha256, &html_corpus, started)
}

/// Explicitly compiles raw geometry and/or 3D Gaussian Splats into a `.fbworld` v1 archive.
pub fn distill_mesh_and_splats(
    world_id: impl Into<String>,
    title: impl Into<String>,
    mesh: Option<&RawTriangleMesh>,
    splats_in: &[RawGaussianInput],
    camera_tour: Vec<CameraKeyframe>,
    target_fps: u16,
) -> Result<FbWorldArchive, DistillError> {
    let world_id = world_id.into();
    let title = title.into();

    let mut meshlets = Vec::new();
    let mut vertex_count = 0u32;
    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];

    if let Some(m) = mesh {
        vertex_count = m.positions.len().min(u32::MAX as usize) as u32;
        for pos in &m.positions {
            expand_bounds(&mut bounds_min, &mut bounds_max, *pos);
        }
        meshlets = build_meshlets_from_mesh(m);
    }

    let mut splats = Vec::with_capacity(splats_in.len());
    for s in splats_in {
        expand_bounds(&mut bounds_min, &mut bounds_max, s.position);
        splats.push(GaussianSplatChunk::from_floats(
            s.position,
            s.scale,
            s.rotation_quat,
            s.opacity,
            s.color_rgb,
            s.sh1_dir,
        ));
    }

    if !bounds_min[0].is_finite() {
        bounds_min = [-4.0, -2.0, -4.0];
        bounds_max = [4.0, 4.0, 4.0];
    }

    let radiance_cells = build_radiance_grid_from_splats(&splats, bounds_min, bounds_max);
    let tour = if camera_tour.is_empty() {
        build_default_orbit_tour(bounds_min, bounds_max, 36.0)
    } else {
        camera_tour
    };

    let mut digest_hasher = Sha256::new();
    digest_hasher.update(world_id.as_bytes());
    digest_hasher.update(&(splats.len() as u64).to_le_bytes());
    digest_hasher.update(&(meshlets.len() as u64).to_le_bytes());
    let src_digest = hex::encode(digest_hasher.finalize());

    let header = WorldHeader {
        world_id,
        title,
        bounds_min,
        bounds_max,
        camera_tour: tour.clone(),
        vertex_count,
        meshlet_count: meshlets.len() as u32,
        splat_count: splats.len() as u32,
        radiance_cell_count: radiance_cells.len() as u32,
        target_fps: target_fps.clamp(30, 240),
        feature_flags: 0,
        background_rgba: [12, 18, 34, 255],
        ambient_rgb: [0.16, 0.20, 0.30],
        sun_direction: normalize3([0.55, 0.72, 0.42]),
        sun_color: [1.0, 0.92, 0.80],
        source_fapp_sha256: src_digest.clone(),
    };

    let shader_sec = build_default_shader_archive_section(ShaderBackendKind::Metal, "universal");
    let first_cam = tour[0];
    let snapshot = SceneSnapshotMeta {
        snapshot_id: format!("snap-{}", &src_digest[..12]),
        created_at_ms: now_epoch_ms(),
        camera_position: first_cam.position,
        camera_target: first_cam.target,
        camera_fov_deg: first_cam.fov_deg,
        tour_time_secs: 0.0,
        state_digest_sha256: src_digest,
        cow_parent_digest: None,
    };

    Ok(FbWorldArchive::build(
        header,
        &meshlets,
        &splats,
        &radiance_cells,
        Some(&shader_sec),
        Some(&snapshot),
    )?)
}

fn finalize_distill(
    meta: &ParsedManifestMeta,
    source_sha256: &str,
    html_corpus: &str,
    started: Instant,
) -> Result<DistillResult, DistillError> {
    let mut profile = profile_scene_html(
        &meta.app_id,
        &meta.slug,
        &meta.title,
        source_sha256,
        html_corpus,
        meta.tour_duration_secs,
    );
    let archetype = infer_archetype(meta, html_corpus);
    let bg_rgba = extract_background_rgba(html_corpus, &profile.palette_rgb);
    let archive = synthesize_world_archive(&profile, archetype, bg_rgba)?;

    profile.fbworld_ready = true;
    profile.distilled_splat_count = archive.splat_count() as u32;
    profile.distilled_meshlet_count = archive.meshlet_count() as u32;
    profile.distilled_bytes = archive.total_bytes();

    Ok(DistillResult {
        profile,
        archive,
        elapsed_us: started.elapsed().as_micros() as u64,
    })
}

fn compute_governor_profile(
    load_score: u8,
    has_preserve_db: bool,
    has_float32: bool,
    has_heavy_post: bool,
) -> GovernorProfile {
    if load_score >= 68 {
        GovernorProfile {
            recommended_tier: RecommendedGovernorTier::Extreme,
            force_disable_preserve_drawing_buffer: true,
            max_shadow_map_size: 1024,
            downgrade_float_rts_to_half: true,
            max_msaa_samples: 0,
            cap_raymarch_steps: Some(16),
            far_shadow_cadence: 6,
            target_drs_min: 0.55,
            target_drs_max: 0.90,
            estimated_speedup_x: 4.8,
        }
    } else if load_score >= 45 {
        GovernorProfile {
            recommended_tier: RecommendedGovernorTier::Turbo,
            force_disable_preserve_drawing_buffer: true,
            max_shadow_map_size: 1024,
            downgrade_float_rts_to_half: has_float32,
            max_msaa_samples: 0,
            cap_raymarch_steps: if has_heavy_post { Some(24) } else { None },
            far_shadow_cadence: 6,
            target_drs_min: 0.65,
            target_drs_max: 1.0,
            estimated_speedup_x: 2.8,
        }
    } else if load_score >= 22 {
        GovernorProfile {
            recommended_tier: RecommendedGovernorTier::Auto,
            force_disable_preserve_drawing_buffer: has_preserve_db,
            max_shadow_map_size: 2048,
            downgrade_float_rts_to_half: has_float32,
            max_msaa_samples: 2,
            cap_raymarch_steps: if has_heavy_post { Some(32) } else { None },
            far_shadow_cadence: 4,
            target_drs_min: 0.75,
            target_drs_max: 1.0,
            estimated_speedup_x: 1.7,
        }
    } else {
        GovernorProfile {
            recommended_tier: RecommendedGovernorTier::Crisp,
            force_disable_preserve_drawing_buffer: has_preserve_db,
            max_shadow_map_size: 4096,
            downgrade_float_rts_to_half: false,
            max_msaa_samples: 4,
            cap_raymarch_steps: None,
            far_shadow_cadence: 1,
            target_drs_min: 1.0,
            target_drs_max: 1.0,
            estimated_speedup_x: 1.1,
        }
    }
}

fn infer_archetype(meta: &ParsedManifestMeta, html: &str) -> SceneArchetype {
    let probe = format!(
        "{} {} {} {}",
        meta.slug.to_ascii_lowercase(),
        meta.title.to_ascii_lowercase(),
        meta.description.to_ascii_lowercase(),
        meta.tags.join(" ").to_ascii_lowercase()
    );
    if probe.contains("world-slices")
        || probe.contains("earth")
        || probe.contains("planet")
        || probe.contains("globe")
        || probe.contains("圆盘")
    {
        SceneArchetype::PlanetaryDisc
    } else if probe.contains("city")
        || probe.contains("tokyo")
        || probe.contains("paris")
        || probe.contains("new-york")
        || probe.contains("bridge")
        || probe.contains("taj")
        || probe.contains("giza")
        || probe.contains("titan")
        || probe.contains("house")
    {
        SceneArchetype::CitySkyline
    } else if probe.contains("space")
        || probe.contains("token")
        || probe.contains("prism")
        || probe.contains("kaleidoscope")
        || probe.contains("light")
        || probe.contains("spectrum")
        || contains_ci(html, "nebula")
    {
        SceneArchetype::CosmicNebula
    } else {
        SceneArchetype::SculpturalTerrain
    }
}

fn parse_manifest_meta(raw: Option<&[u8]>, fallback_hash: &str) -> ParsedManifestMeta {
    let short = &fallback_hash[..8.min(fallback_hash.len())];
    let mut meta = ParsedManifestMeta {
        app_id: format!("io.fabushi.local.{short}"),
        slug: format!("world-{short}"),
        title: format!("Fabushi World {short}"),
        description: String::new(),
        web_index: "ui/web/index.html".to_string(),
        tags: Vec::new(),
        tour_duration_secs: 36.0,
    };
    let Some(bytes) = raw else {
        return meta;
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return meta;
    };
    if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
        meta.app_id = id.to_string();
    }
    if let Some(slug) = v.get("slug").and_then(|x| x.as_str()) {
        meta.slug = slug.to_string();
    }
    if let Some(name) = v.get("name").and_then(|x| x.as_str()) {
        meta.title = name.to_string();
    }
    if let Some(desc) = v.get("description").and_then(|x| x.as_str()) {
        meta.description = desc.to_string();
    }
    if let Some(web_idx) = v
        .get("entry")
        .and_then(|e| e.get("webIndex"))
        .and_then(|x| x.as_str())
    {
        meta.web_index = web_idx.to_string();
    }
    if let Some(arr) = v
        .get("listing")
        .and_then(|l| l.get("tags"))
        .and_then(|x| x.as_array())
    {
        meta.tags = arr
            .iter()
            .filter_map(|t| t.as_str().map(String::from))
            .collect();
    }
    if let Some(dur) = v
        .get("interactive")
        .and_then(|i| i.get("tour"))
        .and_then(|t| t.get("durationSecs"))
        .and_then(|x| x.as_f64())
    {
        meta.tour_duration_secs = dur as f32;
    }
    meta
}

fn read_zip_entry_optional<R: Read + std::io::Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
) -> Result<Option<Vec<u8>>, DistillError> {
    match zip.by_name(name) {
        Ok(entry) => {
            let mut buf = Vec::new();
            entry.take(MAX_ZIP_ENTRY_BYTES).read_to_end(&mut buf)?;
            Ok(Some(buf))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(err) => Err(DistillError::Zip(err.to_string())),
    }
}

fn read_file_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, DistillError> {
    let file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf)?;
    Ok(buf)
}
