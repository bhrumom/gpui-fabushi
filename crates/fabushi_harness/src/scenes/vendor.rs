//! Offline Three.js r180 ES module vendor assets bundled with `fabushi_harness::scenes`.
//!
//! Three.js r180 splits its ES module build into `three.module.min.js` and its sibling
//! companion `three.core.min.js`. Both files are bundled here and served together under the
//! same directory prefix (`/vendor/three@0.180.0/...`) so relative ES module imports
//! (`from "./three.core.min.js"`) resolve deterministically offline and behind restricted
//! networks across macOS `WKWebView` and Windows/Linux `CefEngineSurface`.

use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;

/// Canonical directory prefix under which the Three.js r180 ES module pair is served.
pub const THREE_R180_VENDOR_PREFIX: &str = "/vendor/three@0.180.0";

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

/// Resolves a Three.js r180 vendor filename (`three.module.js`, `three.module.min.js`,
/// `three.core.min.js`, `three.core.js`) to its UTF-8 JavaScript payload bytes.
pub fn resolve_vendor_three_asset(filename: &str) -> Option<&'static [u8]> {
    match filename.trim() {
        "three.module.js" | "three.module.min.js" => Some(three_module_js_bytes()),
        "three.core.min.js" | "three.core.js" => Some(three_core_js_bytes()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Extracts every static relative ES module specifier (`from "./..."` or `from './...'`)
    /// referenced by `js_source`.
    fn extract_relative_module_specifiers(js_source: &str) -> Vec<String> {
        let mut out = Vec::new();
        let bytes = js_source.as_bytes();
        let mut idx = 0;
        while idx + 6 < bytes.len() {
            if bytes[idx..].starts_with(b"from") {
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
                        let spec = &js_source[start..end];
                        if spec.starts_with("./") || spec.starts_with("../") {
                            if !out.iter().any(|s| s == spec) {
                                out.push(spec.to_string());
                            }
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

    #[test]
    fn bundled_three_r180_module_and_core_decode_and_resolve_all_relative_imports() {
        let module_js = bundled_three_r180_module_js();
        let core_js = bundled_three_r180_core_js();

        assert!(module_js.len() > 250_000);
        assert!(module_js.contains("WebGLRenderer"));
        assert!(core_js.len() > 300_000);
        assert!(core_js.contains("\"180\""));

        let module_specs = extract_relative_module_specifiers(module_js);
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

        let core_specs = extract_relative_module_specifiers(core_js);
        assert!(
            core_specs.is_empty(),
            "three.core.min.js must be leaf-complete with zero relative imports, found {core_specs:?}"
        );
    }
}
