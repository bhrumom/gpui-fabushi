#![forbid(unsafe_code)]

//! Flagship "全球法布施 / 禅房" (`com.fabushi.global-dharma`) `.fapp` bundle assets
//! and deterministic signed package builder.
//!
//! Produces a canonical `application/vnd.fabushi.app+zip` package conforming to
//! `fabushi.app/v1`, `fabushi.host.v1`, `integrity.sha256`, and `signature.ed25519`.

#[cfg(feature = "fapp")]
use std::collections::BTreeMap;

#[cfg(feature = "fapp")]
use ed25519_dalek::{Signer, SigningKey};
#[cfg(feature = "fapp")]
use sha2::{Digest, Sha256};

pub const FLAGSHIP_APP_ID: &str = "com.fabushi.global-dharma";
pub const FLAGSHIP_APP_SLUG: &str = "global-dharma";
pub const FLAGSHIP_APP_VERSION: &str = "1.6.10";
pub const FLAGSHIP_BUILTIN_KEY_ID: &str = "fabushi-official-v1";
pub const FLAGSHIP_DEFAULT_SIGNED_AT: &str = "2026-12-08T00:00:00Z";

/// Embedded canonical `fabushi.app/v1` manifest for 全球法布施 / 禅房.
pub fn flagship_manifest_json() -> &'static str {
    include_str!("../fapp/manifest.json")
}

/// Embedded static-scanner-clean `skills/SKILL.md` for 全球法布施 / 禅房.
pub fn flagship_skill_md() -> &'static str {
    include_str!("../fapp/skills/SKILL.md")
}

/// Embedded zero-token `DurableWorkflow` definition (`workflows/daily_merit_dedication.json`).
pub fn flagship_workflow_json() -> &'static str {
    include_str!("../fapp/workflows/daily_merit_dedication.json")
}

/// Embedded main L1 Declarative UI schema (`ui/schema.json`).
pub fn flagship_ui_schema_json() -> &'static str {
    include_str!("../fapp/ui/schema.json")
}

/// Embedded L1 live merit offering Message Card schema (`ui/message_card.json`).
pub fn flagship_message_card_schema_json() -> &'static str {
    include_str!("../fapp/ui/message_card.json")
}

/// Embedded L1 Context Inspector stats schema (`ui/context_inspector.json`).
pub fn flagship_context_inspector_schema_json() -> &'static str {
    include_str!("../fapp/ui/context_inspector.json")
}

/// Embedded SVG icon (`assets/icon.svg`).
pub fn flagship_icon_svg() -> &'static str {
    include_str!("../fapp/assets/icon.svg")
}

#[cfg(feature = "fapp")]
fn builtin_flagship_signing_seed() -> [u8; 32] {
    let digest = Sha256::digest(b"fabushi.flagship.official.embedded.ed25519.seed.v1:com.fabushi.global-dharma");
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&digest);
    seed
}

/// Returns the 64-char hex Ed25519 public key corresponding to the deterministic
/// built-in flagship signing key used by [`build_flagship_fapp_bytes`].
#[cfg(feature = "fapp")]
pub fn flagship_builtin_public_key_hex() -> String {
    let key = SigningKey::from_bytes(&builtin_flagship_signing_seed());
    hex::encode(key.verifying_key().to_bytes())
}

/// Splits the standalone single-file `hosted_bundle.html` into a strict-CSP compliant
/// `ui/web/index.html` + external `ui/web/app.js` pair (no inline `<script>` body) so
/// sandboxed offline WebViews (`script-src 'self' fabushi-app: ... 'wasm-unsafe-eval'`)
/// boot cleanly without ever relaxing CSP to `'unsafe-inline'`.
#[cfg(feature = "fapp")]
pub fn split_flagship_web_entry(html: &str) -> (Vec<u8>, Option<Vec<u8>>) {
    if let (Some(open_idx), Some(close_idx)) = (html.find("<script>"), html.rfind("</script>")) {
        let js_start = open_idx + "<script>".len();
        if close_idx > js_start {
            let js_body = html[js_start..close_idx].trim();
            let mut external_html = String::with_capacity(html.len() - (close_idx - js_start) + 48);
            external_html.push_str(&html[..open_idx]);
            external_html.push_str("<script src=\"/ui/web/app.js\"></script>");
            external_html.push_str(&html[close_idx + "</script>".len()..]);
            return (external_html.into_bytes(), Some(js_body.as_bytes().to_vec()));
        }
    }
    (html.as_bytes().to_vec(), None)
}

/// Collects all deterministic payload files (excluding `integrity.sha256` and `signature.ed25519`)
/// for the flagship "全球法布施 / 禅房" `.fapp` archive.
#[cfg(feature = "fapp")]
pub fn flagship_payload_files() -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    files.insert(
        "manifest.json".to_string(),
        flagship_manifest_json().as_bytes().to_vec(),
    );
    files.insert(
        "logic/plugin.wasm".to_string(),
        include_bytes!("../assets/fabushi_miniapp.wasm").to_vec(),
    );
    files.insert(
        "ui/schema.json".to_string(),
        flagship_ui_schema_json().as_bytes().to_vec(),
    );
    files.insert(
        "ui/message_card.json".to_string(),
        flagship_message_card_schema_json().as_bytes().to_vec(),
    );
    files.insert(
        "ui/context_inspector.json".to_string(),
        flagship_context_inspector_schema_json().as_bytes().to_vec(),
    );
    let (index_html_bytes, app_js_opt) =
        split_flagship_web_entry(include_str!("../assets/hosted_bundle.html"));
    files.insert("ui/web/index.html".to_string(), index_html_bytes);
    if let Some(app_js_bytes) = app_js_opt {
        files.insert("ui/web/app.js".to_string(), app_js_bytes);
    }
    files.insert(
        "skills/SKILL.md".to_string(),
        flagship_skill_md().as_bytes().to_vec(),
    );
    files.insert(
        "workflows/daily_merit_dedication.json".to_string(),
        flagship_workflow_json().as_bytes().to_vec(),
    );
    files.insert(
        "assets/icon.svg".to_string(),
        flagship_icon_svg().as_bytes().to_vec(),
    );
    files.insert(
        "assets/earth_texture.jpg".to_string(),
        include_bytes!("../assets/earth_texture.jpg").to_vec(),
    );
    files.insert(
        "assets/home_world_lightfield.webp".to_string(),
        include_bytes!("../assets/home_world_lightfield.webp").to_vec(),
    );
    files.insert(
        "assets/zen_room_backdrop_2d.webp".to_string(),
        include_bytes!("../assets/zen_room_backdrop_2d.webp").to_vec(),
    );
    files.insert(
        "assets/concap.csv".to_string(),
        include_bytes!("../assets/concap.csv").to_vec(),
    );
    files.insert(
        "assets/geoip_targets.csv".to_string(),
        include_bytes!("../assets/geoip_targets.csv").to_vec(),
    );
    files.insert(
        "assets/r2-files-list.json".to_string(),
        include_bytes!("../assets/r2-files-list.json").to_vec(),
    );
    files
}

/// Returns the deterministic SHA-256 hex digests of the critical runtime web & WASM assets
/// bundled in this build (`ui/web/index.html`, `ui/web/app.js`, `logic/plugin.wasm`).
///
/// Hosts compare these digests against `InstalledAppRecord::file_hashes` so upgrading Fabushi
/// automatically refreshes existing on-disk `~/.fabushi/apps/com.fabushi.global-dharma` installs
/// even when `FLAGSHIP_APP_VERSION` remains stable.
#[cfg(feature = "fapp")]
pub fn flagship_runtime_asset_digests() -> [(&'static str, String); 3] {
    let (index_html_bytes, app_js_opt) =
        split_flagship_web_entry(include_str!("../assets/hosted_bundle.html"));
    let app_js_bytes = app_js_opt.unwrap_or_default();
    let wasm_bytes = include_bytes!("../assets/fabushi_miniapp.wasm");
    [
        (
            "ui/web/index.html",
            hex::encode(Sha256::digest(&index_html_bytes)),
        ),
        ("ui/web/app.js", hex::encode(Sha256::digest(&app_js_bytes))),
        (
            "logic/plugin.wasm",
            hex::encode(Sha256::digest(wasm_bytes)),
        ),
    ]
}

/// Computes the canonical `integrity.sha256` body (`<64-hex-sha256>  <rel_path>\n` sorted)
/// covering every archive file except `integrity.sha256` and `signature.ed25519`.
#[cfg(feature = "fapp")]
pub fn compute_integrity_manifest(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut out = String::new();
    for (path, bytes) in files {
        if path == "integrity.sha256" || path == "signature.ed25519" {
            continue;
        }
        let digest = hex::encode(Sha256::digest(bytes));
        out.push_str(&digest);
        out.push_str("  ");
        out.push_str(path);
        out.push('\n');
    }
    out
}

/// Produces the canonical `signature.ed25519` UTF-8 JSON envelope signing the exact
/// raw bytes of `integrity.sha256`.
#[cfg(feature = "fapp")]
pub fn sign_integrity_bytes(
    integrity_bytes: &[u8],
    signing_key_seed: &[u8; 32],
    key_id: &str,
    signed_at: &str,
) -> Result<String, String> {
    if key_id.trim().is_empty() {
        return Err("key_id cannot be empty".to_string());
    }
    let signing_key = SigningKey::from_bytes(signing_key_seed);
    let sig = signing_key.sign(integrity_bytes);
    let pub_hex = hex::encode(signing_key.verifying_key().to_bytes());
    let sig_hex = hex::encode(sig.to_bytes());
    let payload = serde_json::json!({
        "algorithm": "ed25519",
        "keyId": key_id,
        "publicKey": pub_hex,
        "signature": sig_hex,
        "signedTarget": "integrity.sha256",
        "signedAt": signed_at
    });
    serde_json::to_string_pretty(&payload)
        .map(|mut s| {
            s.push('\n');
            s
        })
        .map_err(|e| format!("serialize signature.ed25519: {e}"))
}

#[cfg(feature = "fapp")]
fn validate_archive_rel_path(path: &str) -> Result<(), String> {
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
    {
        return Err(format!("invalid archive path '{path}'"));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("unsafe archive path segment in '{path}'"));
        }
    }
    Ok(())
}

#[cfg(feature = "fapp")]
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Packs a sorted map of validated POSIX relative paths into a deterministic standard ZIP
/// archive (STORED method 0, UTF-8 flag `0x0800`, fixed DOS timestamp `1980-01-01 00:00:00`,
/// POSIX regular file mode `0644`).
#[cfg(feature = "fapp")]
pub fn pack_deterministic_zip(files: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
    if files.len() > 1024 {
        return Err(format!("too many archive files: {} > 1024", files.len()));
    }
    let mut out = Vec::new();
    let mut central_dir = Vec::new();
    let mut total_uncompressed: u64 = 0;

    for (path, data) in files {
        validate_archive_rel_path(path)?;
        let name_bytes = path.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("archive path too long: '{path}'"))?;
        if data.len() > 32 * 1024 * 1024 {
            return Err(format!("archive entry '{path}' exceeds 32 MiB limit"));
        }
        total_uncompressed = total_uncompressed.saturating_add(data.len() as u64);
        if total_uncompressed > 128 * 1024 * 1024 {
            return Err("total uncompressed size exceeds 128 MiB limit".to_string());
        }

        let data_len = u32::try_from(data.len())
            .map_err(|_| format!("archive entry '{path}' exceeds u32 size"))?;
        let local_offset = u32::try_from(out.len())
            .map_err(|_| "archive offset exceeds 4 GiB ZIP32 limit".to_string())?;
        let crc = crc32_ieee(data);

        // Local File Header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed 2.0
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        out.extend_from_slice(&0u16.to_le_bytes()); // method 0 = STORED
        out.extend_from_slice(&0u16.to_le_bytes()); // DOS time 00:00:00
        out.extend_from_slice(&0x0021u16.to_le_bytes()); // DOS date 1980-01-01
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central Directory File Header
        central_dir.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central_dir.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes()); // UNIX + 2.0
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0x0021u16.to_le_bytes());
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&(0o100644u32 << 16).to_le_bytes()); // POSIX regular file
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| "central directory offset exceeds ZIP32 limit".to_string())?;
    let cd_size = u32::try_from(central_dir.len())
        .map_err(|_| "central directory size exceeds ZIP32 limit".to_string())?;
    let entry_count = u16::try_from(files.len())
        .map_err(|_| "entry count exceeds ZIP32 limit".to_string())?;

    out.extend_from_slice(&central_dir);

    // End of Central Directory Record
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    Ok(out)
}

/// Builds a deterministic, Ed25519-signed `.fapp` artifact for "全球法布施 / 禅房"
/// (`com.fabushi.global-dharma` v1.4.0) using the caller-provided 32-byte Ed25519 seed.
#[cfg(feature = "fapp")]
pub fn build_flagship_fapp_bytes_signed(
    signing_key_seed: &[u8; 32],
    key_id: &str,
    signed_at: &str,
) -> Result<Vec<u8>, String> {
    let mut files = flagship_payload_files();
    let integrity = compute_integrity_manifest(&files);
    let signature = sign_integrity_bytes(integrity.as_bytes(), signing_key_seed, key_id, signed_at)?;
    files.insert("integrity.sha256".to_string(), integrity.into_bytes());
    files.insert("signature.ed25519".to_string(), signature.into_bytes());
    pack_deterministic_zip(&files)
}

/// Builds a deterministic, unsigned `.fapp` artifact (with `integrity.sha256`, no `signature.ed25519`)
/// suitable for `localDev` workflows or external offline signing pipelines.
#[cfg(feature = "fapp")]
pub fn build_flagship_fapp_bytes_unsigned() -> Result<Vec<u8>, String> {
    let mut files = flagship_payload_files();
    let integrity = compute_integrity_manifest(&files);
    files.insert("integrity.sha256".to_string(), integrity.into_bytes());
    pack_deterministic_zip(&files)
}

/// Builds the deterministic signed flagship `.fapp` package bytes for "全球法布施 / 禅房"
/// (`com.fabushi.global-dharma` v1.4.0) ready for Desktop, Server, Mobile, Extension, and tests.
#[cfg(feature = "fapp")]
pub fn build_flagship_fapp_bytes() -> Result<Vec<u8>, String> {
    let seed = builtin_flagship_signing_seed();
    build_flagship_fapp_bytes_signed(&seed, FLAGSHIP_BUILTIN_KEY_ID, FLAGSHIP_DEFAULT_SIGNED_AT)
}

#[cfg(all(test, feature = "fapp"))]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    #[test]
    fn flagship_manifest_and_bundled_json_parse_cleanly() {
        let manifest: serde_json::Value =
            serde_json::from_str(flagship_manifest_json()).expect("valid manifest.json");
        assert_eq!(manifest["schema"], "fabushi.app/v1");
        assert_eq!(manifest["id"], FLAGSHIP_APP_ID);
        assert_eq!(manifest["slug"], FLAGSHIP_APP_SLUG);
        assert_eq!(manifest["version"], FLAGSHIP_APP_VERSION);
        assert_eq!(manifest["trustTier"], "official");
        assert!(manifest["contributions"]["navRail"].is_array());
        assert_eq!(
            manifest["contributions"]["slashCommands"].as_array().unwrap().len(),
            2
        );
        let ai_tools = manifest["contributions"]["aiTools"]
            .as_array()
            .expect("aiTools array");
        assert_eq!(ai_tools.len(), 6);
        assert!(ai_tools.iter().any(|t| t["name"] == "stop_dharma"));
        assert!(ai_tools.iter().any(|t| t["name"] == "configure_broadcast"));
        let dedicate = ai_tools
            .iter()
            .find(|t| t["name"] == "dedicate_merit")
            .expect("dedicate_merit tool");
        assert!(dedicate["inputSchema"]["properties"]["customTitle"].is_object());
        assert!(dedicate["inputSchema"]["properties"]["customText"].is_object());
        assert!(dedicate["inputSchema"]["properties"]["speedPreset"].is_object());
        assert!(dedicate["inputSchema"]["properties"]["globalConcurrency"].is_object());
        assert!(dedicate["inputSchema"]["properties"]["looping"].is_object());
        for drifted in ["阿弥陀经", "大悲咒", "药师经"] {
            assert!(
                !flagship_manifest_json().contains(drifted),
                "fapp/manifest.json must not contain drifted sutra {drifted}"
            );
            assert!(
                !flagship_ui_schema_json().contains(drifted),
                "fapp/ui/schema.json must not contain drifted sutra {drifted}"
            );
        }

        let wf: serde_json::Value =
            serde_json::from_str(flagship_workflow_json()).expect("valid workflow json");
        assert_eq!(wf["workflow_id"], "daily_merit_dedication");
        assert_eq!(wf["nodes"].as_array().unwrap().len(), 3);

        let ui: serde_json::Value =
            serde_json::from_str(flagship_ui_schema_json()).expect("valid ui/schema.json");
        assert!(!ui["widgets"].as_array().unwrap().is_empty());

        let card: serde_json::Value =
            serde_json::from_str(flagship_message_card_schema_json()).expect("valid card json");
        assert!(card["title"].as_str().unwrap().contains("功德回向卡"));

        let insp: serde_json::Value =
            serde_json::from_str(flagship_context_inspector_schema_json())
                .expect("valid inspector json");
        assert!(insp["title"].as_str().unwrap().contains("统计"));

        assert!(flagship_skill_md().contains("com.fabushi.global-dharma"));
        assert!(flagship_icon_svg().contains("<svg"));
    }

    #[test]
    fn build_flagship_fapp_bytes_is_deterministic_and_verifies_ed25519() {
        let b1 = build_flagship_fapp_bytes().expect("build 1");
        let b2 = build_flagship_fapp_bytes().expect("build 2");
        assert_eq!(b1, b2, "flagship .fapp build must be bit-for-bit deterministic");
        assert!(b1.starts_with(b"PK\x03\x04"), "must be valid ZIP archive");

        let files = flagship_payload_files();
        assert!(files.contains_key("manifest.json"));
        assert!(files.contains_key("logic/plugin.wasm"));
        assert!(files.contains_key("ui/schema.json"));
        assert!(files.contains_key("ui/web/index.html"));
        assert!(files.contains_key("ui/web/app.js"));
        assert!(files.contains_key("skills/SKILL.md"));
        assert!(files.contains_key("workflows/daily_merit_dedication.json"));

        let index_html = std::str::from_utf8(&files["ui/web/index.html"]).expect("utf8 index");
        assert!(
            index_html.contains("<script src=\"/ui/web/app.js\"></script>"),
            "offline ui/web/index.html must reference external /ui/web/app.js under strict CSP"
        );
        assert!(
            !index_html.contains("<script>"),
            "offline ui/web/index.html must not contain inline <script> blocked by strict CSP"
        );
        let app_js = std::str::from_utf8(&files["ui/web/app.js"]).expect("utf8 app.js");
        assert!(app_js.contains("fetchWasmBytes"));
        assert!(app_js.contains("xhrArrayBuffer"));

        let integrity = compute_integrity_manifest(&files);
        assert_eq!(integrity.lines().count(), files.len());
        let seed = builtin_flagship_signing_seed();
        let sig_json = sign_integrity_bytes(
            integrity.as_bytes(),
            &seed,
            FLAGSHIP_BUILTIN_KEY_ID,
            FLAGSHIP_DEFAULT_SIGNED_AT,
        )
        .expect("sign integrity");
        let sig_val: serde_json::Value = serde_json::from_str(&sig_json).unwrap();
        assert_eq!(sig_val["algorithm"], "ed25519");
        assert_eq!(sig_val["signedTarget"], "integrity.sha256");
        assert_eq!(sig_val["publicKey"], flagship_builtin_public_key_hex());

        let pub_bytes: [u8; 32] = hex::decode(sig_val["publicKey"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let sig_bytes: [u8; 64] = hex::decode(sig_val["signature"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let vk = VerifyingKey::from_bytes(&pub_bytes).unwrap();
        let sig = Signature::from_bytes(&sig_bytes);
        vk.verify(integrity.as_bytes(), &sig)
            .expect("Ed25519 signature must verify against raw integrity.sha256 bytes");
    }

    #[test]
    fn deterministic_zip_rejects_zip_slip_paths() {
        let mut bad = BTreeMap::new();
        bad.insert("../evil.txt".to_string(), b"nope".to_vec());
        assert!(pack_deterministic_zip(&bad).is_err());

        let mut bad_abs = BTreeMap::new();
        bad_abs.insert("/etc/passwd".to_string(), b"nope".to_vec());
        assert!(pack_deterministic_zip(&bad_abs).is_err());
    }

    #[test]
    fn flagship_web_bundle_enforces_low_power_and_focus_hygiene_invariants() {
        let files = flagship_payload_files();
        let index_html = std::str::from_utf8(&files["ui/web/index.html"]).expect("utf8 index");
        let app_js = std::str::from_utf8(&files["ui/web/app.js"]).expect("utf8 app.js");
        let wasm_bytes = &files["logic/plugin.wasm"];

        assert!(
            wasm_bytes.starts_with(b"\0asm\x01\0\0\0"),
            "logic/plugin.wasm must have valid WASM magic header"
        );
        for export_name in [
            "fabushi_wasm_tick_frame",
            "fabushi_wasm_tick_lite",
            "fabushi_wasm_snapshot",
            "fabushi_wasm_set_composer_text",
            "fabushi_wasm_drag_scene",
        ] {
            assert!(
                wasm_bytes
                    .windows(export_name.len())
                    .any(|w| w == export_name.as_bytes()),
                "logic/plugin.wasm must export {export_name}"
            );
        }

        for forbidden in ["backdrop-filter", "ctx.filter", "requestAnimationFrame", "setInterval"] {
            assert!(
                !index_html.contains(forbidden) && !app_js.contains(forbidden),
                "flagship web bundle must not regress power-hungry primitive `{forbidden}`"
            );
        }

        for required in [
            "host.visibilityChanged",
            "host.focusChanged",
            "fabushi:hostVisibility",
            "fabushi:host-visibility",
            "fabushi:hostFocus",
            "__FABUSHI_HOST_STATE__",
            "__FABUSHI_HOST_LIFECYCLE__",
            "canRestoreMiniAppFocus",
            "blurActiveMiniAppInput",
            "withFocusRestoreSuppressed",
            "fabushi_wasm_tick_lite",
            "fabushi_wasm_set_composer_text",
            "fabushi_wasm_drag_scene",
            "ensureGlobeLut",
            "getPerfStats",
            "getSchedulerState",
        ] {
            assert!(
                app_js.contains(required),
                "flagship ui/web/app.js missing required perf/focus hook `{required}`"
            );
        }
    }

    #[test]
    fn flagship_web_bundle_preserves_loop_switch_and_real_continuous_loop() {
        let files = flagship_payload_files();
        let app_js = std::str::from_utf8(&files["ui/web/app.js"]).expect("utf8 app.js");
        for required in [
            "btn-loop-toggle",
            "toggleLoopMode",
            "toggle_looping",
            "loopActive",
            "loop_waiting",
            "loop_count",
            "_loopContinuation",
            "clearBroadcastLoopTimer",
        ] {
            assert!(
                app_js.contains(required),
                "flagship ui/web/app.js missing required loop toggle/orchestration hook `{required}`"
            );
        }
        assert!(
            !app_js.contains("chip-loop-toggle"),
            "flagship ui/web/app.js must keep a single clean loop toggle without duplicate chips"
        );
    }

    #[test]
    fn flagship_v1_6_bundles_global_249_targets_https_no_cors_and_offline_udp() {
        let manifest: serde_json::Value =
            serde_json::from_str(flagship_manifest_json()).expect("valid manifest.json");
        let opt_caps = manifest["capabilities"]["optional"]
            .as_array()
            .expect("optional capabilities array");
        assert!(
            opt_caps.iter().any(|c| c == "net.udp"),
            "manifest.json must declare optional net.udp capability for offline .fapp UDP broadcast"
        );
        let allow_hosts = manifest["network"]["allowHosts"]
            .as_array()
            .expect("allowHosts array");
        for host in ["httpbin.org", "jsonplaceholder.typicode.com"] {
            assert!(
                allow_hosts.iter().any(|h| h == host),
                "manifest.json allowHosts must include `{host}`"
            );
        }

        let files = flagship_payload_files();
        assert!(
            files.contains_key("assets/geoip_targets.csv"),
            "flagship .fapp must include assets/geoip_targets.csv"
        );
        let csv_str = std::str::from_utf8(&files["assets/geoip_targets.csv"]).expect("utf8 csv");
        assert!(
            csv_str.lines().count() >= 250,
            "geoip_targets.csv must include header + >=249 country IPs"
        );

        let wasm_bytes = &files["logic/plugin.wasm"];
        assert!(
            wasm_bytes
                .windows(b"fabushi_wasm_global_targets".len())
                .any(|w| w == b"fabushi_wasm_global_targets"),
            "logic/plugin.wasm must export fabushi_wasm_global_targets"
        );

        let app_js = std::str::from_utf8(&files["ui/web/app.js"]).expect("utf8 app.js");
        for required in [
            "fabushi_wasm_global_targets",
            "mode: 'no-cors'",
            "net.udp.send",
            "net.udp.loopback",
            "net.udp.fieldBroadcast",
            "resolveDirectBroadcastTransport",
            "broadcast/direct-receipt",
            "getGlobalTargetsCount",
            "getDirectTransport",
            "xfer-loc",
            "xfer-trail",
            "projectLatLngOnGlobe",
            "drawGlobePillTag",
            "home-mode-strip",
            "btn-mode-loopback",
            "btn-mode-field",
            "btn-speed-gear",
            "BROADCAST_PRESETS",
            "fabushi_configure_broadcast",
            "configure_broadcast",
            "本地转经轮",
            "本地场能",
        ] {
            assert!(
                app_js.contains(required),
                "flagship ui/web/app.js missing global/local broadcast UI symbol `{required}`"
            );
        }
        for forbidden in ["已连接 ·", "1 节点", "1 个节点"] {
            assert!(
                !app_js.contains(forbidden),
                "flagship ui/web/app.js must not regress misleading single-node UI copy `{forbidden}`"
            );
        }
    }

    #[test]
    fn flagship_v1_6_5_declares_closed_source_protection_and_freemium_monetization() {
        let manifest: serde_json::Value =
            serde_json::from_str(flagship_manifest_json()).expect("valid manifest.json");
        assert_eq!(manifest["version"], FLAGSHIP_APP_VERSION);
        assert_eq!(manifest["license"], "LicenseRef-Proprietary");
        assert!(
            !manifest["listing"]["allowRemix"].as_bool().unwrap_or(false),
            "flagship manifest must not enable allowRemix"
        );
        assert_eq!(manifest["sourcePolicy"]["visibility"], "closed");
        assert_eq!(manifest["sourcePolicy"]["allowAiRead"], false);
        assert_eq!(manifest["sourcePolicy"]["allowAiDerive"], false);
        assert_eq!(manifest["sourcePolicy"]["requireAttribution"], true);
        assert_eq!(manifest["monetization"]["pricingModel"], "freemium");
        assert_eq!(manifest["monetization"]["requireEntitlementForDownload"], false);
        assert_eq!(manifest["monetization"]["requireEntitlementForLaunch"], false);
    }

    #[test]
    fn flagship_web_bundle_hardens_sleep_drift_rpc_and_loop_auto_recovery() {
        let files = flagship_payload_files();
        let app_js = std::str::from_utf8(&files["ui/web/app.js"]).expect("utf8 app.js");
        for required in [
            "wakeGraceUsed",
            "method.startsWith('net.udp.')",
            "25_000",
            "isAbortError",
            "isRecoverableSleepOrRpcError",
            "recoveryAttempts",
            "isLoopContinuation",
            "RECOVERY_BACKOFF_MS",
            "activeBroadcast.running",
            "activeBroadcast.loopActive",
        ] {
            assert!(
                app_js.contains(required),
                "flagship ui/web/app.js missing required sleep-drift / loop-recovery hook `{required}`"
            );
        }
    }

    #[test]
    fn flagship_v1_6_6_enforces_zero_copy_udp_staging_frame_budget_and_zero_thrash_hud() {
        // 1. Byte-for-byte mirror invariant between host_shell.html and hosted_bundle.html.
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let hosted_path = manifest_dir.join("assets/hosted_bundle.html");
        let shell_path = manifest_dir.join("../fabushi_miniapp_wasm/host_shell.html");
        let hosted_bytes = std::fs::read(&hosted_path).expect("read hosted_bundle.html");
        let shell_bytes = std::fs::read(&shell_path).expect("read host_shell.html");
        assert_eq!(
            hosted_bytes, shell_bytes,
            "crates/fabushi_miniapp/assets/hosted_bundle.html must be byte-identical to crates/fabushi_miniapp_wasm/host_shell.html"
        );

        // 2. Version parity across manifest.json, SKILL.md, and FLAGSHIP_APP_VERSION.
        let manifest: serde_json::Value =
            serde_json::from_str(flagship_manifest_json()).expect("valid manifest.json");
        assert_eq!(manifest["version"], FLAGSHIP_APP_VERSION);
        assert!(
            flagship_skill_md().contains(&format!("version: {FLAGSHIP_APP_VERSION}")),
            "fapp/skills/SKILL.md version must match FLAGSHIP_APP_VERSION ({FLAGSHIP_APP_VERSION})"
        );

        let files = flagship_payload_files();
        let index_html = std::str::from_utf8(&files["ui/web/index.html"]).expect("utf8 index.html");
        let app_js = std::str::from_utf8(&files["ui/web/app.js"]).expect("utf8 app.js");

        // 3. CSS containment & unfocused animation pause.
        assert!(
            index_html.contains(".tx-card{") && index_html.contains("contain:layout style paint"),
            "index.html must apply layout/style/paint containment to .tx-card"
        );
        assert!(
            index_html.contains("body.is-unfocused .tx-title>span:first-child{animation-play-state:paused}"),
            "index.html must pause pulseDot animation while unfocused"
        );

        // 4. Required v1.6.6 perf & zero-copy staging symbols.
        for required in [
            "net.udp.stagePayload",
            "net.udp.sendBatch",
            "payloadRef",
            "PAYLOAD_NOT_FOUND",
            "repeatCount",
            "lastScenePaintAt",
            "isTabHiddenOrBackground",
            "hudDirtyWhileHidden",
            "makePrayerWheelSprite",
            "REACHED_BUCKET_COLORS",
            "pillTagCache",
            "clearToastLite",
            "maybePushBridgeStatus",
            "want_scene: !isSceneBlocked()",
            "include_leaderboard:",
            "suppressHudRenderDepth",
        ] {
            assert!(
                app_js.contains(required),
                "flagship ui/web/app.js missing v1.6.6 perf optimization symbol `{required}`"
            );
        }

        // 5. Dead/regressive patterns must remain eliminated.
        for forbidden in [
            "liveEls.xtr.innerHTML = ''",
            "function drawCanvas(",
            "fabushi_wasm_tick_frame(",
        ] {
            assert!(
                !app_js.contains(forbidden),
                "flagship ui/web/app.js must not reintroduce dead/thrashing pattern `{forbidden}`"
            );
        }

        // 6. WebMCP tool deduplication: each canonical fabushi_* tool appears once in flagshipTools.
        for tool_name in [
            "name: 'fabushi_get_status'",
            "name: 'fabushi_list_sutras'",
            "name: 'fabushi_read_sutra'",
            "name: 'fabushi_send_dharma'",
            "name: 'fabushi_configure_broadcast'",
            "name: 'fabushi_stop_dharma'",
            "name: 'fabushi_start_zen_practice'",
            "name: 'fabushi_record_practice'",
            "name: 'fabushi_switch_tab'",
            "name: 'fabushi_open_sheet'",
        ] {
            assert_eq!(
                app_js.matches(tool_name).count(),
                1,
                "flagship ui/web/app.js must define `{tool_name}` exactly once (no duplicate shadowed tool schemas)"
            );
        }

        // 7. v1.6.7 boot & tool-scope regression guards:
        //    - `sutrasDesc` must be defined before `miniapp://fabushi/sutras` resource registration
        //      (otherwise Desktop WebMCP bridge with `registerResource` throws ReferenceError before `boot()`).
        //    - `executeSendDharma` must declare `targetCodes`/`explicitField`/`explicitLoopback`
        //      outside its `try { ... } finally { ... }` block.
        //    - Boot health/nodes probes must carry a bounded timeout and `#boot-loader` must clear
        //      on first WASM snapshot even if initially hidden.
        assert!(
            app_js.contains("const sutrasDesc = CANONICAL_SUTRAS.join('、');"),
            "registerFabushiWebMcpTools must define `sutrasDesc` before registering resources"
        );
        assert!(
            app_js.contains("let explicitField = false;\n    let explicitLoopback = false;\n    let targetCodes = ['ALL'];"),
            "executeSendDharma must declare explicitField/explicitLoopback/targetCodes outside try/finally"
        );
        assert!(
            app_js.contains("isTabHiddenOrBackground() && !document.getElementById('boot-loader')"),
            "applyResult must clear initial #boot-loader even if tab boots hidden"
        );
        assert!(
            app_js.contains("timeoutMs: 5000"),
            "boot server health/nodes probes must enforce bounded timeoutMs"
        );

        // 8. v1.6.8 full-file zero-truncation delivery guards:
        //    - Large files (> 1 MiB, up to 100 MiB) stage once via net.udp.stageBegin/stageChunk/stageCommit.
        //    - Global broadcast, Local Prayer Wheel, and Local Field Energy must NEVER truncate to 64 KiB
        //      or gate full-file delivery on `targets.length <= 5`.
        for required in [
            "net.udp.stageBegin",
            "net.udp.stageChunk",
            "net.udp.stageCommit",
            "net.udp.stageAbort",
            "stageLargeSourceChunked",
            "sendFullFileToCountry",
            "MAX_LOOPBACK_RPC_BYTES",
            "country_repeats:",
        ] {
            assert!(
                app_js.contains(required),
                "flagship ui/web/app.js missing v1.6.8 full-file delivery hook `{required}`"
            );
        }
        for forbidden_truncation in ["LOCAL_PULSE_LIMIT", "targets.length <= 5"] {
            assert!(
                !app_js.contains(forbidden_truncation),
                "flagship ui/web/app.js must NOT reintroduce truncation pattern `{forbidden_truncation}`"
            );
        }

        // 9. v1.6.9 bandwidth-based speed tiers & free rate control (no per-country dwell limit):
        for required in [
            "speed_limit_kbps",
            "formatSpeedLimitKbps",
            "SPEED_SLIDER_STOPS_KBPS",
            "createBandwidthPacer",
            "cfg-num-speed",
            "cfg-speed-unlimited",
        ] {
            assert!(
                app_js.contains(required),
                "flagship ui/web/app.js missing v1.6.9 bandwidth-tier symbol `{required}`"
            );
        }
        for forbidden_dwell_ui in ["单国停留时长", "cfg-inp-country_dwell_ms"] {
            assert!(
                !app_js.contains(forbidden_dwell_ui),
                "flagship ui/web/app.js must NOT reintroduce removed per-country dwell UI `{forbidden_dwell_ui}`"
            );
        }
        let manifest_str = flagship_manifest_json();
        assert!(manifest_str.contains("\"speedLimitKbps\""));
        assert!(manifest_str.contains("\"speed_limit_kbps\""));
        assert!(manifest_str.contains("\"speedLimitMbps\""));
        assert!(!manifest_str.contains("\"countryDwellMs\""));
        assert!(!manifest_str.contains("\"country_dwell_ms\""));
    }
}


