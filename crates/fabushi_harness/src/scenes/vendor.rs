//! Offline Three.js r180 ES module + addons vendor assets bundled with `fabushi_harness::scenes`.
//!
//! Three.js r180 splits its ES module build into `three.module.min.js` and its sibling
//! companion `three.core.min.js`, alongside 27 transitive `examples/jsm/*` addon modules
//! (postprocessing, controls, geometries, objects, CSM, shaders, math, utils). All files are
//! gzip-compressed offline and served under `/vendor/three@0.180.0/...` so both relative ES
//! module imports (`./three.core.min.js`, `../shaders/...`) and bare `'three'` imports
//! (normalized to relative `../../../three.module.js`) resolve deterministically offline and
//! behind restricted networks across macOS `WKWebView` and Windows/Linux `CefEngineSurface`.

use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;

/// Canonical directory prefix under which the Three.js r180 ES module pair is served.
pub const THREE_R180_VENDOR_PREFIX: &str = "/vendor/three@0.180.0";

/// Canonical directory prefix under which bundled Three.js r180 `examples/jsm/*` addons are served.
pub const THREE_R180_ADDONS_PREFIX: &str = "/vendor/three@0.180.0/examples/jsm";

/// Upstream MIT license attribution for bundled Three.js r180 (`mrdoob/three.js` tag `r180`).
pub const THREE_R180_MIT_LICENSE: &str =
    include_str!("../../assets/scenes/addons/THREE-MIT-LICENSE.txt");

const THREE_R180_MODULE_GZ: &[u8] =
    include_bytes!("../../assets/scenes/three_0_180_0.module.min.js.gz");
const THREE_R180_CORE_GZ: &[u8] =
    include_bytes!("../../assets/scenes/three_0_180_0.core.min.js.gz");

static THREE_R180_MODULE_CACHE: OnceLock<String> = OnceLock::new();
static THREE_R180_CORE_CACHE: OnceLock<String> = OnceLock::new();

fn gunzip_utf8(gz: &[u8]) -> String {
    let mut decoder = GzDecoder::new(gz);
    let mut out = String::new();
    decoder
        .read_to_string(&mut out)
        .expect("embedded gzipped Three.js vendor asset must decode to UTF-8");
    out
}

macro_rules! define_three_addons {
    ($(($const_name:ident, $cache_name:ident, $rel_path:literal, $asset_file:literal)),+ $(,)?) => {
        $(
            const $const_name: &[u8] = include_bytes!($asset_file);
            static $cache_name: OnceLock<String> = OnceLock::new();
        )+

        /// Canonical relative paths (under `examples/jsm/`) of every bundled Three.js r180 addon.
        pub const BUNDLED_THREE_R180_ADDON_PATHS: &[&str] = &[$($rel_path),+];

        fn lookup_addon_js(canonical_rel: &str) -> Option<&'static [u8]> {
            match canonical_rel {
                $(
                    $rel_path => Some(
                        $cache_name
                            .get_or_init(|| gunzip_utf8($const_name))
                            .as_bytes(),
                    ),
                )+
                _ => None,
            }
        }
    };
}

define_three_addons!(
    (
        ADDON_ORBIT_CONTROLS_GZ,
        ADDON_ORBIT_CONTROLS_CACHE,
        "controls/OrbitControls.js",
        "../../assets/scenes/addons/controls/OrbitControls.js.gz"
    ),
    (
        ADDON_CSM_GZ,
        ADDON_CSM_CACHE,
        "csm/CSM.js",
        "../../assets/scenes/addons/csm/CSM.js.gz"
    ),
    (
        ADDON_CSM_FRUSTUM_GZ,
        ADDON_CSM_FRUSTUM_CACHE,
        "csm/CSMFrustum.js",
        "../../assets/scenes/addons/csm/CSMFrustum.js.gz"
    ),
    (
        ADDON_CSM_SHADER_GZ,
        ADDON_CSM_SHADER_CACHE,
        "csm/CSMShader.js",
        "../../assets/scenes/addons/csm/CSMShader.js.gz"
    ),
    (
        ADDON_CONVEX_GEOMETRY_GZ,
        ADDON_CONVEX_GEOMETRY_CACHE,
        "geometries/ConvexGeometry.js",
        "../../assets/scenes/addons/geometries/ConvexGeometry.js.gz"
    ),
    (
        ADDON_ROUNDED_BOX_GEOMETRY_GZ,
        ADDON_ROUNDED_BOX_GEOMETRY_CACHE,
        "geometries/RoundedBoxGeometry.js",
        "../../assets/scenes/addons/geometries/RoundedBoxGeometry.js.gz"
    ),
    (
        ADDON_CONVEX_HULL_GZ,
        ADDON_CONVEX_HULL_CACHE,
        "math/ConvexHull.js",
        "../../assets/scenes/addons/math/ConvexHull.js.gz"
    ),
    (
        ADDON_SIMPLEX_NOISE_GZ,
        ADDON_SIMPLEX_NOISE_CACHE,
        "math/SimplexNoise.js",
        "../../assets/scenes/addons/math/SimplexNoise.js.gz"
    ),
    (
        ADDON_REFLECTOR_GZ,
        ADDON_REFLECTOR_CACHE,
        "objects/Reflector.js",
        "../../assets/scenes/addons/objects/Reflector.js.gz"
    ),
    (
        ADDON_EFFECT_COMPOSER_GZ,
        ADDON_EFFECT_COMPOSER_CACHE,
        "postprocessing/EffectComposer.js",
        "../../assets/scenes/addons/postprocessing/EffectComposer.js.gz"
    ),
    (
        ADDON_GTAO_PASS_GZ,
        ADDON_GTAO_PASS_CACHE,
        "postprocessing/GTAOPass.js",
        "../../assets/scenes/addons/postprocessing/GTAOPass.js.gz"
    ),
    (
        ADDON_MASK_PASS_GZ,
        ADDON_MASK_PASS_CACHE,
        "postprocessing/MaskPass.js",
        "../../assets/scenes/addons/postprocessing/MaskPass.js.gz"
    ),
    (
        ADDON_OUTPUT_PASS_GZ,
        ADDON_OUTPUT_PASS_CACHE,
        "postprocessing/OutputPass.js",
        "../../assets/scenes/addons/postprocessing/OutputPass.js.gz"
    ),
    (
        ADDON_PASS_GZ,
        ADDON_PASS_CACHE,
        "postprocessing/Pass.js",
        "../../assets/scenes/addons/postprocessing/Pass.js.gz"
    ),
    (
        ADDON_RENDER_PASS_GZ,
        ADDON_RENDER_PASS_CACHE,
        "postprocessing/RenderPass.js",
        "../../assets/scenes/addons/postprocessing/RenderPass.js.gz"
    ),
    (
        ADDON_SMAA_PASS_GZ,
        ADDON_SMAA_PASS_CACHE,
        "postprocessing/SMAAPass.js",
        "../../assets/scenes/addons/postprocessing/SMAAPass.js.gz"
    ),
    (
        ADDON_SSAO_PASS_GZ,
        ADDON_SSAO_PASS_CACHE,
        "postprocessing/SSAOPass.js",
        "../../assets/scenes/addons/postprocessing/SSAOPass.js.gz"
    ),
    (
        ADDON_SHADER_PASS_GZ,
        ADDON_SHADER_PASS_CACHE,
        "postprocessing/ShaderPass.js",
        "../../assets/scenes/addons/postprocessing/ShaderPass.js.gz"
    ),
    (
        ADDON_UNREAL_BLOOM_PASS_GZ,
        ADDON_UNREAL_BLOOM_PASS_CACHE,
        "postprocessing/UnrealBloomPass.js",
        "../../assets/scenes/addons/postprocessing/UnrealBloomPass.js.gz"
    ),
    (
        ADDON_COPY_SHADER_GZ,
        ADDON_COPY_SHADER_CACHE,
        "shaders/CopyShader.js",
        "../../assets/scenes/addons/shaders/CopyShader.js.gz"
    ),
    (
        ADDON_FXAA_SHADER_GZ,
        ADDON_FXAA_SHADER_CACHE,
        "shaders/FXAAShader.js",
        "../../assets/scenes/addons/shaders/FXAAShader.js.gz"
    ),
    (
        ADDON_GTAO_SHADER_GZ,
        ADDON_GTAO_SHADER_CACHE,
        "shaders/GTAOShader.js",
        "../../assets/scenes/addons/shaders/GTAOShader.js.gz"
    ),
    (
        ADDON_GAMMA_CORRECTION_SHADER_GZ,
        ADDON_GAMMA_CORRECTION_SHADER_CACHE,
        "shaders/GammaCorrectionShader.js",
        "../../assets/scenes/addons/shaders/GammaCorrectionShader.js.gz"
    ),
    (
        ADDON_LUMINOSITY_HIGH_PASS_SHADER_GZ,
        ADDON_LUMINOSITY_HIGH_PASS_SHADER_CACHE,
        "shaders/LuminosityHighPassShader.js",
        "../../assets/scenes/addons/shaders/LuminosityHighPassShader.js.gz"
    ),
    (
        ADDON_OUTPUT_SHADER_GZ,
        ADDON_OUTPUT_SHADER_CACHE,
        "shaders/OutputShader.js",
        "../../assets/scenes/addons/shaders/OutputShader.js.gz"
    ),
    (
        ADDON_POISSON_DENOISE_SHADER_GZ,
        ADDON_POISSON_DENOISE_SHADER_CACHE,
        "shaders/PoissonDenoiseShader.js",
        "../../assets/scenes/addons/shaders/PoissonDenoiseShader.js.gz"
    ),
    (
        ADDON_SMAA_SHADER_GZ,
        ADDON_SMAA_SHADER_CACHE,
        "shaders/SMAAShader.js",
        "../../assets/scenes/addons/shaders/SMAAShader.js.gz"
    ),
    (
        ADDON_SSAO_SHADER_GZ,
        ADDON_SSAO_SHADER_CACHE,
        "shaders/SSAOShader.js",
        "../../assets/scenes/addons/shaders/SSAOShader.js.gz"
    ),
    (
        ADDON_BUFFER_GEOMETRY_UTILS_GZ,
        ADDON_BUFFER_GEOMETRY_UTILS_CACHE,
        "utils/BufferGeometryUtils.js",
        "../../assets/scenes/addons/utils/BufferGeometryUtils.js.gz"
    ),
);

/// Returns the decompressed bundled Three.js r180 ES module (`three.module.min.js`).
pub fn bundled_three_r180_module_js() -> &'static str {
    THREE_R180_MODULE_CACHE.get_or_init(|| gunzip_utf8(THREE_R180_MODULE_GZ))
}

/// Returns the decompressed bundled Three.js r180 core companion (`three.core.min.js`).
pub fn bundled_three_r180_core_js() -> &'static str {
    THREE_R180_CORE_CACHE.get_or_init(|| gunzip_utf8(THREE_R180_CORE_GZ))
}

/// Returns the UTF-8 bytes of the bundled Three.js r180 ES module (`three.module.min.js`).
pub fn three_module_js_bytes() -> &'static [u8] {
    bundled_three_r180_module_js().as_bytes()
}

/// Returns the UTF-8 bytes of the bundled Three.js r180 core companion (`three.core.min.js`).
pub fn three_core_js_bytes() -> &'static [u8] {
    bundled_three_r180_core_js().as_bytes()
}

/// Returns the list of all bundled Three.js r180 `examples/jsm/*` relative paths.
pub fn bundled_three_r180_addon_paths() -> &'static [&'static str] {
    BUNDLED_THREE_R180_ADDON_PATHS
}

/// Eagerly decompresses the Three.js r180 ES module, core companion, and all bundled addons into
/// their static `OnceLock` buffers so the first loopback HTTP request serves in microseconds.
pub fn prewarm_vendor_three_assets() {
    let _ = three_module_js_bytes();
    let _ = three_core_js_bytes();
    for &rel in BUNDLED_THREE_R180_ADDON_PATHS {
        let _ = lookup_addon_js(rel);
    }
}

/// Resolves a Three.js r180 `examples/jsm/*` addon relative path (e.g.
/// `"postprocessing/EffectComposer.js"`) to its UTF-8 JavaScript bytes.
pub fn resolve_vendor_three_addon(rel_path: &str) -> Option<&'static [u8]> {
    let trimmed = rel_path.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    let normalized = trimmed
        .strip_prefix("examples/jsm/")
        .or_else(|| trimmed.strip_prefix("addons/"))
        .unwrap_or(trimmed);
    lookup_addon_js(normalized)
}

/// Resolves a Three.js r180 vendor path (core module pair `three.module(.min)?.js`,
/// `three.core(.min)?.js`, optional `build/` prefix, or `examples/jsm/<addon>` / `addons/<addon>`)
/// to its UTF-8 JavaScript payload bytes.
pub fn resolve_vendor_three_asset(path: &str) -> Option<&'static [u8]> {
    let trimmed = path.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    match trimmed {
        "three.module.js"
        | "three.module.min.js"
        | "build/three.module.js"
        | "build/three.module.min.js" => Some(three_module_js_bytes()),
        "three.core.min.js"
        | "three.core.js"
        | "build/three.core.min.js"
        | "build/three.core.js" => Some(three_core_js_bytes()),
        other => {
            if let Some(sub) = other
                .strip_prefix("examples/jsm/")
                .or_else(|| other.strip_prefix("addons/"))
            {
                resolve_vendor_three_addon(sub)
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Strips `/* ... */` and `// ...` comments while preserving string literals so JSDoc examples
    /// do not pollute static ES module import scans.
    fn strip_js_comments(src: &str) -> String {
        let mut out = String::with_capacity(src.len());
        let bytes = src.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'"' || b == b'\'' || b == b'`' {
                let quote = b;
                out.push(b as char);
                i += 1;
                while i < bytes.len() {
                    let cur = bytes[i];
                    out.push(cur as char);
                    i += 1;
                    if cur == b'\\' && i < bytes.len() {
                        out.push(bytes[i] as char);
                        i += 1;
                    } else if cur == quote {
                        break;
                    }
                }
            } else if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            } else if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            } else {
                out.push(b as char);
                i += 1;
            }
        }
        out
    }

    /// Extracts every static ES module specifier (`from "..."` or `from"..."`) referenced by `js_source`.
    fn extract_module_specifiers(js_source: &str, relative_only: bool) -> Vec<String> {
        let clean = strip_js_comments(js_source);
        let mut out = Vec::new();
        let bytes = clean.as_bytes();
        let mut idx = 0;
        while idx + 6 < bytes.len() {
            let boundary = idx == 0
                || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
            if boundary && bytes[idx..].starts_with(b"from") {
                let mut pos = idx + 4;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                    let quote = bytes[pos];
                    let start = pos + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end] != quote {
                        end += 1;
                    }
                    if end < bytes.len() {
                        let spec = &clean[start..end];
                        let include = !spec.is_empty()
                            && (!relative_only
                                || spec.starts_with("./")
                                || spec.starts_with("../"));
                        if include && !out.iter().any(|s| s == spec) {
                            out.push(spec.to_string());
                        }
                        idx = end + 1;
                        continue;
                    }
                }
            }
            idx += 1;
        }
        out
    }

    /// Normalizes a POSIX relative specifier against a base vendor path (e.g. `examples/jsm/postprocessing`).
    fn resolve_vendor_relative_path(base_dir: &str, rel_spec: &str) -> Option<String> {
        let mut parts: Vec<&str> = base_dir
            .split('/')
            .filter(|seg| !seg.is_empty())
            .collect();
        for seg in rel_spec.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                other => parts.push(other),
            }
        }
        Some(parts.join("/"))
    }

    #[test]
    fn bundled_three_r180_module_and_core_decode_and_resolve_all_relative_imports() {
        let module_js = bundled_three_r180_module_js();
        let core_js = bundled_three_r180_core_js();

        assert!(module_js.len() > 250_000);
        assert!(module_js.contains("WebGLRenderer"));
        assert!(core_js.len() > 300_000);
        assert!(core_js.contains("\"180\""));

        let module_specs = extract_module_specifiers(module_js, true);
        assert!(
            !module_specs.is_empty(),
            "Three.js r180 module must reference ./three.core.min.js"
        );
        for spec in &module_specs {
            let filename = spec.trim_start_matches("./");
            let resolved = resolve_vendor_three_asset(filename)
                .unwrap_or_else(|| panic!("missing bundled vendor asset for `{spec}`"));
            assert!(!resolved.is_empty());
        }

        let core_specs = extract_module_specifiers(core_js, true);
        assert!(
            core_specs.is_empty(),
            "three.core.min.js must be leaf-complete with zero relative imports, found {core_specs:?}"
        );
    }

    #[test]
    fn bundled_three_r180_addons_have_complete_offline_transitive_closure() {
        assert_eq!(bundled_three_r180_addon_paths().len(), 29);
        assert!(resolve_vendor_three_addon("geometries/ConvexGeometry.js").is_some());
        assert!(resolve_vendor_three_addon("math/ConvexHull.js").is_some());
        assert!(THREE_R180_MIT_LICENSE.contains("MIT License"));

        for &addon_rel in bundled_three_r180_addon_paths() {
            let direct = resolve_vendor_three_addon(addon_rel)
                .unwrap_or_else(|| panic!("missing direct addon `{addon_rel}`"));
            let via_vendor = resolve_vendor_three_asset(&format!("examples/jsm/{addon_rel}"))
                .unwrap_or_else(|| panic!("missing examples/jsm lookup for `{addon_rel}`"));
            assert_eq!(direct.len(), via_vendor.len());
            assert!(!direct.is_empty());

            let js = std::str::from_utf8(direct).expect("valid UTF-8 addon JS");
            let base_dir = format!(
                "examples/jsm/{}",
                addon_rel.rsplit_once('/').map_or("", |(dir, _)| dir)
            );
            for spec in extract_module_specifiers(js, false) {
                assert!(
                    spec.starts_with("./") || spec.starts_with("../"),
                    "addon `{addon_rel}` must not have bare specifier `{spec}`"
                );
                let target = resolve_vendor_relative_path(&base_dir, &spec)
                    .unwrap_or_else(|| panic!("spec `{spec}` escaped vendor root from `{addon_rel}`"));
                assert!(
                    resolve_vendor_three_asset(&target).is_some(),
                    "unresolved transitive import `{spec}` -> `{target}` from `{addon_rel}`"
                );
            }
        }

        // Security: reject traversal & control characters.
        assert!(resolve_vendor_three_addon("../three.module.js").is_none());
        assert!(resolve_vendor_three_asset("examples/jsm/../../etc/passwd").is_none());
        assert!(resolve_vendor_three_asset("build/three.module.js").is_some());
    }
}

