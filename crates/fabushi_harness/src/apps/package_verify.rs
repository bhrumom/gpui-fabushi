//! Constant-time SHA-256 integrity checking, Ed25519 signature verification,
//! and static security scanning for `.fapp` archives.

use std::collections::{BTreeMap, BTreeSet};

use ed25519_dalek::{Signature, Verifier};

use super::manifest::{
    AppTrustTier, FabushiAppManifestV1, FappSignatureEnvelope, validate_safe_archive_rel_path,
};
use super::package::{
    FappVerificationPolicy, INTEGRITY_PATH, MAX_FAPP_FILES, PackageError, PackageSecurityFinding,
    PackageSecurityReport, SIGNATURE_PATH, verify_bytes_sha256_ct, verifying_key_from_hex,
};
use super::wasm_runtime::{WasmSandboxLimits, validate_wasm_module};
use crate::skills::scan_skill_content;
use crate::workflows::DurableWorkflow;

pub(super) fn parse_integrity_manifest(
    integrity_raw: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, String>, PackageError> {
    let mut declared: BTreeMap<String, String> = BTreeMap::new();
    for (idx, line) in integrity_raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let Some((hash_hex, rel_path)) = line.split_once("  ") else {
            return Err(PackageError::IntegrityMismatch {
                path: INTEGRITY_PATH.to_string(),
                reason: format!("malformed line {} in integrity.sha256", idx + 1),
            });
        };
        if hash_hex.len() != 64 || !hash_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PackageError::IntegrityMismatch {
                path: rel_path.to_string(),
                reason: "invalid SHA-256 hex digest".to_string(),
            });
        }
        let clean = validate_safe_archive_rel_path(rel_path).map_err(|reason| {
            PackageError::IntegrityMismatch {
                path: rel_path.to_string(),
                reason,
            }
        })?;
        if clean == INTEGRITY_PATH || clean == SIGNATURE_PATH {
            return Err(PackageError::IntegrityMismatch {
                path: clean,
                reason: "integrity.sha256 must not list integrity/signature metadata files"
                    .to_string(),
            });
        }
        if declared
            .insert(clean.clone(), hash_hex.to_ascii_lowercase())
            .is_some()
        {
            return Err(PackageError::IntegrityMismatch {
                path: clean,
                reason: "duplicate entry in integrity.sha256".to_string(),
            });
        }
    }

    let expected_paths: BTreeSet<&String> = files
        .keys()
        .filter(|p| p.as_str() != INTEGRITY_PATH && p.as_str() != SIGNATURE_PATH)
        .collect();
    for path in &expected_paths {
        if !declared.contains_key(*path) {
            return Err(PackageError::IntegrityMismatch {
                path: (*path).clone(),
                reason: "archive file missing from integrity.sha256".to_string(),
            });
        }
    }
    for path in declared.keys() {
        if !files.contains_key(path) {
            return Err(PackageError::IntegrityMismatch {
                path: path.clone(),
                reason: "file listed in integrity.sha256 is absent from archive".to_string(),
            });
        }
    }
    Ok(declared)
}

pub(super) fn verify_integrity_manifest(
    integrity_raw: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, String>, PackageError> {
    let declared = parse_integrity_manifest(integrity_raw, files)?;
    for (path, expected_hash) in &declared {
        let bytes = &files[path];
        if !verify_bytes_sha256_ct(bytes, expected_hash) {
            return Err(PackageError::IntegrityMismatch {
                path: path.clone(),
                reason: "SHA-256 digest mismatch (tampered payload)".to_string(),
            });
        }
    }
    Ok(declared)
}

pub(super) fn verify_package_signature(
    manifest: &FabushiAppManifestV1,
    integrity_bytes: &[u8],
    sig_file_bytes: Option<&Vec<u8>>,
    policy: &FappVerificationPolicy,
) -> Result<(Option<FappSignatureEnvelope>, Option<String>), PackageError> {
    let Some(raw_sig) = sig_file_bytes else {
        if manifest.trust_tier == AppTrustTier::LocalDev && policy.allow_unsigned_local_dev {
            return Ok((None, None));
        }
        return Err(PackageError::MissingSignature {
            tier: manifest.trust_tier.as_str().to_string(),
        });
    };

    let envelope: FappSignatureEnvelope = serde_json::from_slice(raw_sig)
        .map_err(|e| PackageError::InvalidSignature(format!("invalid signature JSON: {e}")))?;
    if !envelope.algorithm.eq_ignore_ascii_case("ed25519") {
        return Err(PackageError::InvalidSignature(format!(
            "unsupported signature algorithm `{}`",
            envelope.algorithm
        )));
    }
    if envelope.signed_target != INTEGRITY_PATH {
        return Err(PackageError::InvalidSignature(format!(
            "unexpected signedTarget `{}`",
            envelope.signed_target
        )));
    }

    let embedded_vk = verifying_key_from_hex(&envelope.public_key)?;
    let sig_raw = hex::decode(envelope.signature.trim())
        .map_err(|e| PackageError::InvalidSignature(format!("invalid signature hex: {e}")))?;
    let sig_arr: [u8; 64] = sig_raw
        .try_into()
        .map_err(|_| PackageError::InvalidSignature("Ed25519 signature must be 64 bytes".into()))?;
    let sig = Signature::from_bytes(&sig_arr);

    let trusted_key = policy.trusted_public_keys.get(&envelope.key_id);
    let verify_key = match trusted_key {
        Some(pinned) => {
            if pinned.to_bytes() != embedded_vk.to_bytes() {
                return Err(PackageError::InvalidSignature(format!(
                    "publicKey mismatch for pinned keyId `{}`",
                    envelope.key_id
                )));
            }
            pinned
        }
        None => {
            let self_signed_ok = match manifest.trust_tier {
                AppTrustTier::LocalDev => policy.allow_unsigned_local_dev,
                AppTrustTier::Community => policy.allow_self_signed_community,
                AppTrustTier::Official | AppTrustTier::Verified => false,
            };
            if !self_signed_ok {
                return Err(PackageError::UntrustedPublisherKey {
                    key_id: envelope.key_id.clone(),
                    tier: manifest.trust_tier.as_str().to_string(),
                });
            }
            &embedded_vk
        }
    };

    verify_key
        .verify(integrity_bytes, &sig)
        .map_err(|_| PackageError::InvalidSignature("Ed25519 signature check failed".into()))?;

    let verified_key_id = Some(envelope.key_id.clone());
    Ok((Some(envelope), verified_key_id))
}

pub(super) fn scan_verified_package_files(
    manifest: &FabushiAppManifestV1,
    files: &BTreeMap<String, Vec<u8>>,
    wasm_limits: &WasmSandboxLimits,
) -> Result<PackageSecurityReport, PackageError> {
    let mut findings = Vec::new();
    let mut scanned_skills = BTreeMap::new();

    // 1. Validate declared entry files exist and verify WASM/UI/Workflows.
    if let Some(wasm_path) = &manifest.entry.logic_wasm {
        let wasm_bytes = files
            .get(wasm_path)
            .ok_or_else(|| PackageError::MissingRequiredFile {
                path: wasm_path.clone(),
            })?;
        validate_wasm_module(wasm_bytes, wasm_limits).map_err(|source| {
            PackageError::InvalidWasmModule {
                path: wasm_path.clone(),
                source,
            }
        })?;
    }
    if let Some(ui_path) = &manifest.entry.ui_schema {
        let ui_bytes = files
            .get(ui_path)
            .ok_or_else(|| PackageError::MissingRequiredFile {
                path: ui_path.clone(),
            })?;
        let val: serde_json::Value = serde_json::from_slice(ui_bytes).map_err(|e| {
            PackageError::InvalidUiSchema {
                path: ui_path.clone(),
                reason: e.to_string(),
            }
        })?;
        if !val.is_object() {
            return Err(PackageError::InvalidUiSchema {
                path: ui_path.clone(),
                reason: "ui/schema.json root must be a JSON object".to_string(),
            });
        }
    }
    if let Some(web_index) = &manifest.entry.web_index {
        if !files.contains_key(web_index) {
            return Err(PackageError::MissingRequiredFile {
                path: web_index.clone(),
            });
        }
    }
    for skill in &manifest.contributions.skills {
        if !files.contains_key(&skill.path) {
            return Err(PackageError::MissingRequiredFile {
                path: skill.path.clone(),
            });
        }
    }
    for wf in &manifest.contributions.workflows {
        let wf_bytes = files
            .get(&wf.path)
            .ok_or_else(|| PackageError::MissingRequiredFile {
                path: wf.path.clone(),
            })?;
        serde_json::from_slice::<DurableWorkflow>(wf_bytes).map_err(|e| {
            PackageError::InvalidWorkflow {
                path: wf.path.clone(),
                reason: e.to_string(),
            }
        })?;
    }

    // 2. Scan ALL bundled SKILL.md files with fabushi_harness::skills::scan_skill_content.
    for (path, bytes) in files {
        let is_skill = path.ends_with("SKILL.md")
            || (path.starts_with("skills/") && path.ends_with(".md"));
        if is_skill {
            let content = std::str::from_utf8(bytes).map_err(|_| {
                PackageError::SecurityScanBlocked {
                    reasons: vec![format!("{path}: SKILL.md must be valid UTF-8")],
                }
            })?;
            let report = scan_skill_content(content);
            if report.is_blocked() {
                for reason in report.blocking_reasons() {
                    findings.push(PackageSecurityFinding {
                        file: path.clone(),
                        rule_id: "skill.scanner".to_string(),
                        blocked: true,
                        message: reason,
                    });
                }
            }
            scanned_skills.insert(path.clone(), report);
        }

        // 3. Validate any `.wasm` file present in archive.
        if path.ends_with(".wasm") && manifest.entry.logic_wasm.as_deref() != Some(path.as_str()) {
            validate_wasm_module(bytes, wasm_limits).map_err(|source| {
                PackageError::InvalidWasmModule {
                    path: path.clone(),
                    source,
                }
            })?;
        }

        // 4. Static scan ALL bundled HTML files for dangerous schemes & disallowed hosts.
        if path.ends_with(".html") || path.ends_with(".htm") {
            if let Ok(text) = std::str::from_utf8(bytes) {
                scan_web_html_security(path, text, manifest, &mut findings);
            }
        }

        // 5. Static scan ALL bundled automation scripts (`scripts/*`).
        if super::archive_automations::is_bundled_script_path(path) {
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    for issue in
                        super::archive_automations::scan_script_content_safety(path, text)
                    {
                        findings.push(PackageSecurityFinding {
                            file: issue.path,
                            rule_id: issue.rule_id,
                            blocked: true,
                            message: issue.message,
                        });
                    }
                }
                Err(_) => {
                    findings.push(PackageSecurityFinding {
                        file: path.clone(),
                        rule_id: "script.invalid_utf8".to_string(),
                        blocked: true,
                        message: "bundled script must be valid UTF-8".to_string(),
                    });
                }
            }
        }
    }

    // 6. Validate automations.json / automations/*.json / workflows/*.json and platform boundaries.
    let discovered_scripts = match super::archive_automations::discover_plugin_scripts(files) {
        Ok(s) => s,
        Err(PackageError::SecurityScanBlocked { reasons }) => {
            for r in reasons {
                findings.push(PackageSecurityFinding {
                    file: "scripts/".to_string(),
                    rule_id: "script.safety".to_string(),
                    blocked: true,
                    message: r,
                });
            }
            Vec::new()
        }
        Err(other) => return Err(other),
    };
    let discovered_automations =
        match super::archive_automations::discover_plugin_automations(files, &manifest.slug) {
            Ok(a) => a,
            Err(PackageError::SecurityScanBlocked { reasons }) => {
                for r in reasons {
                    findings.push(PackageSecurityFinding {
                        file: super::archive_automations::AUTOMATIONS_MANIFEST_PATH.to_string(),
                        rule_id: "automation.safety".to_string(),
                        blocked: true,
                        message: r,
                    });
                }
                Vec::new()
            }
            Err(other) => return Err(other),
        };
    if let Err(reason) = super::archive_automations::check_platform_compatibility_for_automations(
        manifest,
        &discovered_automations,
        &discovered_scripts,
    ) {
        findings.push(PackageSecurityFinding {
            file: "manifest.json".to_string(),
            rule_id: "automation.platform_mismatch".to_string(),
            blocked: true,
            message: reason,
        });
    }

    let passed = !findings.iter().any(|f| f.blocked);
    Ok(PackageSecurityReport {
        passed,
        findings,
        scanned_skills,
    })
}

#[inline]
fn find_ascii_ci(haystack: &[u8], start: usize, needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() || haystack.len().saturating_sub(start) < needle_lower.len() {
        return None;
    }
    let first = needle_lower[0];
    let limit = haystack.len() - needle_lower.len();
    let mut i = start;
    while i <= limit {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i..i + needle_lower.len()].eq_ignore_ascii_case(needle_lower)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn scan_web_html_security(
    path: &str,
    html: &str,
    manifest: &FabushiAppManifestV1,
    findings: &mut Vec<PackageSecurityFinding>,
) {
    let bytes = html.as_bytes();
    for forbidden in ["file://", "chrome://", "tauri://", "electron://", "smb://"] {
        if find_ascii_ci(bytes, 0, forbidden.as_bytes()).is_some() {
            findings.push(PackageSecurityFinding {
                file: path.to_string(),
                rule_id: "web.forbidden_scheme".to_string(),
                blocked: true,
                message: format!("HTML references forbidden local/privileged scheme `{forbidden}`"),
            });
        }
    }
    // Check external `<script src="...">` URLs against SSRF & manifest allow_hosts with 0 full-HTML copy.
    let mut cursor = 0usize;
    while let Some(tag_pos) = find_ascii_ci(bytes, cursor, b"<script") {
        let after_tag = tag_pos + b"<script".len();
        let Some(rel_end) = bytes[after_tag..].iter().position(|&b| b == b'>') else {
            break;
        };
        let tag_end = after_tag + rel_end;
        let attrs = &bytes[after_tag..tag_end];
        for (marker, quote) in [(b"src=\"" as &[u8], b'"'), (b"src='" as &[u8], b'\'')] {
            if let Some(idx) = find_ascii_ci(attrs, 0, marker) {
                let val_start = after_tag + idx + marker.len();
                if let Some(rel_q) = bytes[val_start..tag_end].iter().position(|&b| b == quote) {
                    let src_raw = html[val_start..val_start + rel_q].trim();
                    if src_raw.len() >= 7
                        && (src_raw.as_bytes()[..7].eq_ignore_ascii_case(b"http://")
                            || (src_raw.len() >= 8
                                && src_raw.as_bytes()[..8].eq_ignore_ascii_case(b"https://")))
                    {
                        let src = src_raw.to_ascii_lowercase();
                        if !browser_policy::is_public_http_url(&src) {
                            findings.push(PackageSecurityFinding {
                                file: path.to_string(),
                                rule_id: "web.ssrf_script_src".to_string(),
                                blocked: true,
                                message: format!("script src `{src}` blocked by browser_policy"),
                            });
                        } else if let Ok(parsed) = url::Url::parse(&src)
                            && let Some(host) = parsed.host_str()
                            && !is_host_allowed_by_policy(host, &manifest.network)
                        {
                            findings.push(PackageSecurityFinding {
                                file: path.to_string(),
                                rule_id: "web.unlisted_script_host".to_string(),
                                blocked: true,
                                message: format!(
                                    "external script host `{host}` not in manifest.network.allowHosts"
                                ),
                            });
                        }
                    }
                }
            }
        }
        cursor = tag_end + 1;
    }
}

/// Checks whether `host` is permitted by `policy` (exact match, or dot-boundary subdomain when enabled).
pub fn is_host_allowed_by_policy(
    host: &str,
    policy: &super::manifest::AppNetworkPolicy,
) -> bool {
    let target = host.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    for raw_allowed in &policy.allow_hosts {
        let allowed = raw_allowed.trim().to_ascii_lowercase();
        if allowed.is_empty() {
            continue;
        }
        if target == allowed {
            return true;
        }
        if policy.allow_subdomains && target.ends_with(&format!(".{allowed}")) {
            return true;
        }
    }
    false
}

/// Pre-validates raw PKZIP Central Directory structure before `zip::ZipArchive::new`,
/// closing Trojan-Zip attacks where a ZIP library silently deduplicates duplicate Central
/// Directory filenames or ignores Local File Header vs Central Directory filename mismatches.
pub(super) fn verify_raw_zip_central_directory(bytes: &[u8]) -> Result<(), PackageError> {
    if bytes.len() < 22 {
        return Err(PackageError::Zip("archive shorter than PKZIP EOCD".to_string()));
    }
    let min_eocd = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut scan = bytes.len() - 22;
    loop {
        if &bytes[scan..scan + 4] == b"PK\x05\x06" {
            let comment_len = u16::from_le_bytes([bytes[scan + 20], bytes[scan + 21]]) as usize;
            if scan + 22 + comment_len == bytes.len() {
                eocd_pos = Some(scan);
                break;
            }
        }
        if scan == min_eocd {
            break;
        }
        scan -= 1;
    }
    let eocd = eocd_pos
        .ok_or_else(|| PackageError::Zip("PKZIP End-of-Central-Directory not found".to_string()))?;

    let disk_num = u16::from_le_bytes([bytes[eocd + 4], bytes[eocd + 5]]);
    let cd_disk = u16::from_le_bytes([bytes[eocd + 6], bytes[eocd + 7]]);
    if disk_num != 0 || cd_disk != 0 {
        return Err(PackageError::Zip(
            "multi-disk or ZIP64 archives are not supported for .fapp".to_string(),
        ));
    }
    let entries_on_disk = u16::from_le_bytes([bytes[eocd + 8], bytes[eocd + 9]]) as usize;
    let total_entries = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
    if entries_on_disk != total_entries || total_entries == 0xFFFF {
        return Err(PackageError::Zip(
            "inconsistent or ZIP64 central directory entry count".to_string(),
        ));
    }
    if total_entries > MAX_FAPP_FILES {
        return Err(PackageError::TooManyFiles {
            count: total_entries,
            max: MAX_FAPP_FILES,
        });
    }
    let cd_size = u32::from_le_bytes([
        bytes[eocd + 12],
        bytes[eocd + 13],
        bytes[eocd + 14],
        bytes[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= eocd)
        .ok_or_else(|| PackageError::Zip("central directory extends past EOCD".to_string()))?;

    let mut pos = cd_offset;
    let mut seen_names: BTreeSet<&[u8]> = BTreeSet::new();
    for idx in 0..total_entries {
        if pos + 46 > cd_end || &bytes[pos..pos + 4] != b"PK\x01\x02" {
            return Err(PackageError::Zip(format!(
                "corrupt central directory header at entry #{idx}"
            )));
        }
        let name_len = u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[pos + 30], bytes[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[pos + 32], bytes[pos + 33]]) as usize;
        let local_off = u32::from_le_bytes([
            bytes[pos + 42],
            bytes[pos + 43],
            bytes[pos + 44],
            bytes[pos + 45],
        ]) as usize;

        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|&e| e <= cd_end)
            .ok_or_else(|| PackageError::Zip("central directory filename out of bounds".into()))?;
        let cd_name = &bytes[name_start..name_end];
        if !seen_names.insert(cd_name) {
            return Err(PackageError::DuplicateArchiveEntry {
                path: String::from_utf8_lossy(cd_name).into_owned(),
            });
        }

        // Verify matching Local File Header filename (blocks Trojan-Zip local/CD differential).
        if local_off + 30 > cd_offset || &bytes[local_off..local_off + 4] != b"PK\x03\x04" {
            return Err(PackageError::Zip(format!(
                "invalid local file header offset for entry #{idx}"
            )));
        }
        let lh_name_len =
            u16::from_le_bytes([bytes[local_off + 26], bytes[local_off + 27]]) as usize;
        let lh_name_start = local_off + 30;
        let lh_name_end = lh_name_start
            .checked_add(lh_name_len)
            .filter(|&e| e <= cd_offset)
            .ok_or_else(|| PackageError::Zip("local file header filename out of bounds".into()))?;
        if &bytes[lh_name_start..lh_name_end] != cd_name {
            return Err(PackageError::UnsafeArchiveEntry {
                path: String::from_utf8_lossy(cd_name).into_owned(),
                reason: "local header filename differs from central directory (Trojan-Zip rejected)"
                    .to_string(),
            });
        }

        pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|&e| e <= cd_end)
            .ok_or_else(|| PackageError::Zip("central directory entry overflows bounds".into()))?;
    }
    if pos != cd_end {
        return Err(PackageError::Zip(
            "trailing unparsed bytes inside central directory".to_string(),
        ));
    }
    Ok(())
}

