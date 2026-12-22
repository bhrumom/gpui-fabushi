//! Zero-allocation byte-level AOT HTML/JS GPU workload profiler and static-at-boot
//! WebGL2 Governor configuration calculator (`scene_profiler`).

use serde::{Deserialize, Serialize};

/// Static GPU/WebGL2 workload profile derived from raw scene HTML/JS bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenePerfProfile {
    pub html_bytes: usize,
    pub shader_count: u32,
    pub uses_three_js: bool,
    pub uses_raw_webgl2: bool,
    pub has_effect_composer: bool,
    pub has_float_rt: bool,
    pub has_4k_shadows: bool,
    pub has_2k_shadows: bool,
    pub has_bloom: bool,
    pub has_ssao: bool,
    pub has_raymarch_or_ssr: bool,
    pub has_gl_finish: bool,
    pub has_preserve_drawing_buffer: bool,
    pub has_msaa: bool,
    pub has_canvas2d_upload: bool,
    pub multi_pass_count: u32,
    pub has_midpass_copy: bool,
    /// Normalized static GPU load estimate in `0..=100`.
    pub gpu_load_score: u8,
}

/// Deterministic static-at-boot WebGL2 Governor settings serialized into
/// `window.__FABUSHI_SHIM_CFG__.aot` BEFORE any scene/Three.js script executes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AotGovernorConfig {
    pub static_dpr_cap: f32,
    pub shadow_map_cap: u32,
    pub downgrade_float_rt: bool,
    pub disable_aa: bool,
    pub msaa_cap: u32,
    pub finish_to_flush: bool,
    pub cap_shader_loops: bool,
    pub gpu_load_score: u8,
}

#[inline]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() { return false; }
    let (first, limit) = (needle[0], haystack.len() - needle.len());
    let mut i = 0usize;
    while i <= limit {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle { return true; }
        i += 1;
    }
    false
}

#[inline]
fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() { return false; }
    let (lo, hi) = (needle[0].to_ascii_lowercase(), needle[0].to_ascii_uppercase());
    let limit = haystack.len() - needle.len();
    let mut i = 0usize;
    while i <= limit {
        let b = haystack[i];
        if (b == lo || b == hi) && haystack[i..i + needle.len()].eq_ignore_ascii_case(needle) { return true; }
        i += 1;
    }
    false
}

#[inline]
fn count_bytes(haystack: &[u8], needle: &[u8], cap: u32) -> u32 {
    if needle.is_empty() || haystack.len() < needle.len() || cap == 0 { return 0; }
    let (first, limit) = (needle[0], haystack.len() - needle.len());
    let (mut i, mut hits) = (0usize, 0u32);
    while i <= limit {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            hits += 1;
            if hits >= cap { return hits; }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    hits
}

fn has_token_near(haystack: &[u8], needle: &[u8], ctx: &[&[u8]], radius: usize) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() { return false; }
    let (first, limit) = (needle[0], haystack.len() - needle.len());
    let mut i = 0usize;
    while i <= limit {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            let win = &haystack[i.saturating_sub(radius)..(i + needle.len() + radius).min(haystack.len())];
            if ctx.iter().any(|tok| contains_ascii_ci(win, tok)) { return true; }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    false
}

/// Index HTML byte threshold (`16 KiB`) below which multi-file `.fapp` bundles aggregate
/// sibling `.js`/`.mjs` assets into [`ScenePerfProfile`] so small shell-HTML scenes (e.g.
/// `lanternfall`, `first-light`, `whopper-ad-recreation`) receive accurate GPU load scores.
pub const MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES: usize = 16 * 1024;
/// Maximum external `.js`/`.mjs` files scanned during multi-file bundle profiling.
pub const MAX_MULTI_FILE_PROFILE_JS_FILES: usize = 512;
/// Maximum aggregate JS bytes scanned during multi-file bundle profiling (8 MiB).
pub const MAX_MULTI_FILE_PROFILE_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Returns `true` when `rel_path` is a non-vendored `.js` or `.mjs` bundle script eligible
/// for multi-file GPU workload profiling (skips bundled Three.js core/module runtime files).
pub fn is_profileable_bundle_js_asset(rel_path: &str) -> bool {
    let clean = rel_path.trim();
    let lower_ext_ok = clean
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("js") || ext.eq_ignore_ascii_case("mjs"));
    if !lower_ext_ok {
        return false;
    }
    let file_name = clean.rsplit('/').next().unwrap_or(clean);
    !matches!(
        file_name.to_ascii_lowercase().as_str(),
        "three.module.js"
            | "three.module.min.js"
            | "three.core.js"
            | "three.core.min.js"
            | "three.min.js"
            | "three.js"
            | "three.cjs"
    )
}

/// Profiles one or more raw HTML/JS byte slices with zero heap allocation and computes a
/// deterministic `0..=100` static GPU workload score.
pub fn profile_scene_chunks<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> ScenePerfProfile {
    let mut html_bytes = 0usize;
    let mut shader_mat_count = 0u32;
    let mut create_shader_count = 0u32;
    let mut frag_shader_count = 0u32;
    let mut uses_three_js = false;
    let mut uses_raw_webgl2 = false;
    let mut has_effect_composer = false;
    let mut has_float_rt = false;
    let mut has_4k_shadows = false;
    let mut has_2k_shadows = false;
    let mut has_bloom = false;
    let mut has_ssao = false;
    let mut saw_screen_pos = false;
    let mut saw_occ = false;
    let mut has_raymarch_or_ssr = false;
    let mut has_gl_finish = false;
    let mut has_preserve_drawing_buffer = false;
    let mut has_msaa = false;
    let mut saw_canvas2d_token = false;
    let mut render_calls = 0u32;
    let mut set_rt_calls = 0u32;
    let mut has_midpass_copy = false;

    let shadow_ctx: &[&[u8]] = &[
        b"shadow",
        b"depthTexture",
        b"mapSize",
        b"DEPTH_COMPONENT",
        b"new G1(",
        b"WebGLRenderTarget",
    ];

    for b in chunks {
        if b.is_empty() {
            continue;
        }
        html_bytes = html_bytes.saturating_add(b.len());
        if shader_mat_count < 256 {
            shader_mat_count = shader_mat_count
                .saturating_add(count_bytes(b, b"ShaderMaterial", 256 - shader_mat_count))
                .min(256);
        }
        if create_shader_count < 256 {
            create_shader_count = create_shader_count
                .saturating_add(count_bytes(b, b"createShader", 256 - create_shader_count))
                .min(256);
        }
        if frag_shader_count < 256 {
            frag_shader_count = frag_shader_count
                .saturating_add(count_bytes(b, b"fragmentShader", 256 - frag_shader_count))
                .min(256);
        }
        if !uses_three_js {
            uses_three_js = [
                b"THREE.".as_slice(),
                b"WebGLRenderer",
                b"three@",
                b"isWebGLRenderTarget",
                b"isBufferGeometry",
            ]
            .iter()
            .any(|t| contains_bytes(b, t));
        }
        if !uses_raw_webgl2 {
            uses_raw_webgl2 = [
                b"getContext(\"webgl2\"".as_slice(),
                b"getContext('webgl2'",
                b"getContext(\"webgl\"",
                b"getContext('webgl'",
                b"getContext(\"experimental-webgl\"",
                b"getContext('experimental-webgl'",
                b"WEBGL_debug_renderer_info",
            ]
            .iter()
            .any(|t| contains_bytes(b, t));
        }
        if !has_effect_composer {
            has_effect_composer = [
                b"EffectComposer".as_slice(),
                b"UnrealBloomPass",
                b"ShaderPass",
                b"OutputPass",
            ]
            .iter()
            .any(|t| contains_bytes(b, t));
        }
        if !has_float_rt {
            has_float_rt = [
                b"FloatType".as_slice(),
                b"RGBA32F",
                b"RGB32F",
                b"EXT_color_buffer_float",
            ]
            .iter()
            .any(|t| contains_bytes(b, t));
        }
        if !has_4k_shadows {
            has_4k_shadows = has_token_near(b, b"4096", shadow_ctx, 160);
        }
        if !has_2k_shadows {
            has_2k_shadows = has_token_near(b, b"2048", shadow_ctx, 160);
        }
        if !has_bloom {
            has_bloom = contains_bytes(b, b"UnrealBloomPass")
                || contains_bytes(b, b"BloomPass")
                || contains_ascii_ci(b, b"bloom");
        }
        if !has_ssao {
            has_ssao = contains_bytes(b, b"SSAO")
                || contains_bytes(b, b"GTAO")
                || contains_bytes(b, b"AO_FRAG")
                || contains_ascii_ci(b, b"ambientOcclusion");
            if !has_ssao {
                saw_screen_pos |= contains_bytes(b, b"screenPos(");
                saw_occ |= contains_bytes(b, b"occ");
                has_ssao = saw_screen_pos && saw_occ;
            }
        }
        if !has_raymarch_or_ssr {
            has_raymarch_or_ssr = [
                b"raymarch".as_slice(),
                b"volumetric",
                b"march_steps",
                b"screenSpaceReflection",
            ]
            .iter()
            .any(|t| contains_ascii_ci(b, t))
                || [b"uSteps".as_slice(), b"SSR", b"traceViewRay"]
                    .iter()
                    .any(|t| contains_bytes(b, t));
        }
        if !has_gl_finish {
            has_gl_finish = contains_bytes(b, b".finish()");
        }
        if !has_preserve_drawing_buffer {
            has_preserve_drawing_buffer = contains_bytes(b, b"preserveDrawingBuffer");
        }
        if !has_msaa {
            has_msaa = contains_bytes(b, b"renderbufferStorageMultisample")
                || contains_bytes(b, b"samples:")
                || contains_bytes(b, b"samples =")
                || has_token_near(b, b"antialias", &[b":true", b": true", b":!0"], 24);
        }
        if !saw_canvas2d_token {
            saw_canvas2d_token = [
                b"getContext(\"2d\"".as_slice(),
                b"getContext('2d'",
                b"CanvasTexture",
            ]
            .iter()
            .any(|t| contains_bytes(b, t));
        }
        if render_calls < 64 {
            render_calls = render_calls
                .saturating_add(count_bytes(b, b".render(", 64 - render_calls))
                .min(64);
        }
        if set_rt_calls < 64 {
            set_rt_calls = set_rt_calls
                .saturating_add(count_bytes(b, b"setRenderTarget(", 64 - set_rt_calls))
                .min(64);
        }
        if !has_midpass_copy {
            has_midpass_copy = [
                b"copyTextureToTexture".as_slice(),
                b"copyFramebufferToTexture",
                b"copyTexSubImage2D",
            ]
            .iter()
            .any(|t| contains_bytes(b, t));
        }
    }

    let shader_count = shader_mat_count.max(create_shader_count).max(frag_shader_count);
    let has_webgl = uses_three_js || uses_raw_webgl2;
    let has_canvas2d_upload = has_webgl && saw_canvas2d_token;
    let multi_pass_count = render_calls.saturating_add(set_rt_calls);

    let mut score: u16 = if has_webgl { 14 } else { 4 };
    score += if shader_count >= 25 { 18 } else if shader_count >= 10 { 12 } else if shader_count >= 4 { 6 } else { 0 };
    if has_effect_composer { score += 10; }
    if has_float_rt { score += 12; }
    score += if has_4k_shadows { 16 } else if has_2k_shadows { 9 } else { 0 };
    if has_bloom { score += 6; }
    if has_ssao { score += 8; }
    if has_raymarch_or_ssr { score += 12; }
    if has_gl_finish { score += 6; }
    if has_preserve_drawing_buffer { score += 8; }
    if has_msaa { score += 8; }
    if has_canvas2d_upload { score += 8; }
    score += if multi_pass_count >= 6 { 10 } else if multi_pass_count >= 3 { 6 } else if multi_pass_count >= 2 { 3 } else { 0 };
    if has_midpass_copy { score += 7; }
    score += if html_bytes >= 1_200_000 { 10 } else if html_bytes >= 400_000 { 5 } else { 0 };

    ScenePerfProfile {
        html_bytes, shader_count, uses_three_js, uses_raw_webgl2, has_effect_composer, has_float_rt,
        has_4k_shadows, has_2k_shadows, has_bloom, has_ssao, has_raymarch_or_ssr, has_gl_finish,
        has_preserve_drawing_buffer, has_msaa, has_canvas2d_upload, multi_pass_count,
        has_midpass_copy, gpu_load_score: score.min(100) as u8,
    }
}

/// Profiles raw scene HTML/JS bytes with zero heap allocation and computes a deterministic
/// `0..=100` static GPU workload score.
pub fn profile_scene_html(html: &str) -> ScenePerfProfile {
    profile_scene_chunks([html.as_bytes()])
}

/// Profiles `index_html`, aggregating sibling `.js`/`.mjs` chunks whenever
/// `index_html.len() < MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES` (16 KiB).
pub fn profile_scene_html_with_assets<'a>(
    index_html: &'a str,
    extra_js_chunks: impl IntoIterator<Item = &'a [u8]>,
) -> ScenePerfProfile {
    if index_html.len() >= MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES {
        return profile_scene_html(index_html);
    }
    let mut remaining = MAX_MULTI_FILE_PROFILE_TOTAL_BYTES;
    let bounded = extra_js_chunks
        .into_iter()
        .take(MAX_MULTI_FILE_PROFILE_JS_FILES)
        .map_while(|chunk| {
            if remaining == 0 {
                return None;
            }
            let take_len = chunk.len().min(remaining);
            remaining -= take_len;
            Some(&chunk[..take_len])
        });
    profile_scene_chunks(std::iter::once(index_html.as_bytes()).chain(bounded))
}

/// Profiles a verified `.fapp` archive, automatically aggregating sibling `.js`/`.mjs` files
/// when its `web_index` HTML is smaller than [`MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES`].
pub fn profile_verified_fapp_package(
    pkg: &crate::apps::package::VerifiedFappPackage,
) -> ScenePerfProfile {
    let web_index = pkg
        .manifest
        .entry
        .web_index
        .as_deref()
        .unwrap_or("ui/web/index.html");
    let Some(entry_bytes) = pkg.files.get(web_index) else {
        return ScenePerfProfile::default();
    };
    let index_html = String::from_utf8_lossy(entry_bytes);
    profile_scene_html_with_assets(
        &index_html,
        pkg.files
            .iter()
            .filter(|(rel, _)| is_profileable_bundle_js_asset(rel))
            .map(|(_, bytes)| bytes.as_slice()),
    )
}

/// Computes the deterministic static-at-boot [`AotGovernorConfig`] for a profiled scene and
/// requested `dpr_mode` (`auto` | `turbo` | `extreme` | `crisp`).
pub fn compute_aot_governor_config(profile: &ScenePerfProfile, dpr_mode: &str) -> AotGovernorConfig {
    let s = profile.gpu_load_score;
    match dpr_mode.trim().to_ascii_lowercase().as_str() {
        "crisp" | "native" | "2x" => AotGovernorConfig {
            static_dpr_cap: 2.0, shadow_map_cap: 4096, downgrade_float_rt: false,
            disable_aa: false, msaa_cap: 16, finish_to_flush: true, cap_shader_loops: false, gpu_load_score: s,
        },
        "extreme" | "drs" | "max_fps" | "maxfps" => AotGovernorConfig {
            static_dpr_cap: if s >= 88 { 0.62 } else if s >= 55 { 0.72 } else { 0.9 },
            shadow_map_cap: 512, downgrade_float_rt: true, disable_aa: true, msaa_cap: 0,
            finish_to_flush: true, cap_shader_loops: true, gpu_load_score: s,
        },
        "turbo" | "1x" | "fast" => AotGovernorConfig {
            static_dpr_cap: if s >= 88 { 0.75 } else if s >= 55 { 0.85 } else { 1.0 },
            shadow_map_cap: 1024, downgrade_float_rt: true, disable_aa: true, msaa_cap: 0,
            finish_to_flush: true, cap_shader_loops: true, gpu_load_score: s,
        },
        _ if s >= 88 => AotGovernorConfig {
            static_dpr_cap: 0.88, shadow_map_cap: 1024, downgrade_float_rt: true,
            disable_aa: true, msaa_cap: 0, finish_to_flush: true, cap_shader_loops: true, gpu_load_score: s,
        },
        _ if s >= 55 => AotGovernorConfig {
            static_dpr_cap: 1.0, shadow_map_cap: 1024, downgrade_float_rt: true,
            disable_aa: true, msaa_cap: 0, finish_to_flush: true, cap_shader_loops: true, gpu_load_score: s,
        },
        _ if s >= 30 => AotGovernorConfig {
            static_dpr_cap: 1.25, shadow_map_cap: 2048, downgrade_float_rt: true,
            disable_aa: false, msaa_cap: 2, finish_to_flush: true, cap_shader_loops: true, gpu_load_score: s,
        },
        _ => AotGovernorConfig {
            static_dpr_cap: 1.5, shadow_map_cap: 2048, downgrade_float_rt: false,
            disable_aa: false, msaa_cap: 2, finish_to_flush: true, cap_shader_loops: false, gpu_load_score: s,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_light_medium_heavy_and_ultra_heavy_scenes_deterministically() {
        let light = profile_scene_html("<!doctype html><html><body><canvas></canvas><script>c.getContext('2d');</script></body></html>");
        assert!(light.gpu_load_score < 30 && !light.has_canvas2d_upload);
        let la = compute_aot_governor_config(&light, "auto");
        assert_eq!((la.static_dpr_cap, la.shadow_map_cap, la.downgrade_float_rt, la.finish_to_flush), (1.5, 2048, false, true));

        let med = profile_scene_html(
            r#"<script>const r = new THREE.WebGLRenderer({ antialias: true }); const rt = new THREE.WebGLRenderTarget(1024,1024,{type:THREE.FloatType}); const b = new UnrealBloomPass();</script>"#,
        );
        assert!((30..=54).contains(&med.gpu_load_score), "med score={}", med.gpu_load_score);
        assert_eq!(compute_aot_governor_config(&med, "auto").static_dpr_cap, 1.25);

        let heavy = profile_scene_html(
            r#"<script>const r = new THREE.WebGLRenderer({ preserveDrawingBuffer: true, antialias: true }); const dr = new G1(4096, 4096, { depthTexture: new Go(4096, 4096) }); gl.getExtension('EXT_color_buffer_float'); function traceViewRay(){} const bloom=1; gl.finish();</script>"#,
        );
        assert!((55..=87).contains(&heavy.gpu_load_score), "heavy score={}", heavy.gpu_load_score);
        let ha = compute_aot_governor_config(&heavy, "auto");
        assert_eq!((ha.static_dpr_cap, ha.shadow_map_cap, ha.downgrade_float_rt, ha.disable_aa, ha.msaa_cap), (1.0, 1024, true, true, 0));
        assert_eq!(compute_aot_governor_config(&heavy, "turbo").static_dpr_cap, 0.85);
        assert_eq!((compute_aot_governor_config(&heavy, "extreme").static_dpr_cap, compute_aot_governor_config(&heavy, "extreme").shadow_map_cap), (0.72, 512));

        let ultra_html = format!(
            concat!(
                "<script>const r = new THREE.WebGLRenderer({{preserveDrawingBuffer:true,antialias:true}});",
                "const hud = c2.getContext(\"2d\"); const tex = new THREE.CanvasTexture(c2);",
                "gl.getExtension('EXT_color_buffer_float'); new G1(2048,2048,{{depthTexture:new Go(2048,2048)}});",
                "r.setRenderTarget(dr); r.render(k1,So); r.setRenderTarget(Sf); r.render(k1,Lo);",
                "r.setRenderTarget(io); r.render(k1,uo); r.copyTextureToTexture(io.texture,Pi.texture); r.render(no,ao);",
                "function traceViewRay(){{}} const bloom=1; const ssao='SSAO'; gl.finish();{}</script>"
            ),
            "new ShaderMaterial({fragmentShader:'void main(){}'});".repeat(26)
        );
        let ultra = profile_scene_html(&ultra_html);
        assert!(
            ultra.uses_three_js
                && ultra.has_canvas2d_upload
                && ultra.multi_pass_count >= 6
                && ultra.has_midpass_copy
                && ultra.shader_count >= 26
        );
        assert!(ultra.gpu_load_score >= 88, "ultra score={}", ultra.gpu_load_score);

        let ua = compute_aot_governor_config(&ultra, "auto");
        assert_eq!((ua.static_dpr_cap, ua.shadow_map_cap, ua.downgrade_float_rt, ua.disable_aa, ua.msaa_cap), (0.88, 1024, true, true, 0));
        assert_eq!((compute_aot_governor_config(&ultra, "turbo").static_dpr_cap, compute_aot_governor_config(&ultra, "turbo").shadow_map_cap), (0.75, 1024));
        assert_eq!((compute_aot_governor_config(&ultra, "extreme").static_dpr_cap, compute_aot_governor_config(&ultra, "extreme").shadow_map_cap), (0.62, 512));
        let uc = compute_aot_governor_config(&ultra, "crisp");
        assert_eq!((uc.static_dpr_cap, uc.shadow_map_cap, uc.downgrade_float_rt, uc.finish_to_flush, uc.cap_shader_loops), (2.0, 4096, false, true, false));
    }
}
