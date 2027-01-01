//! Fail-closed custom CA discovery, SPKI SHA-256 extraction, and chain verification
//! for the CEF 156 browser engine.
//!
//! Enables corporate/cloud TLS-interception proxies whose CA is configured via Fabushi
//! (`browser-egress-proxy.json`, `config.json` `ca_cert_path`), standard CA environment variables
//! (`FABUSHI_CA_CERT_FILE`, `GPUI_TELEGRAM_CA_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
//! `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`), or Linux local custom CA anchor directories without
//! ever enabling global `--ignore-certificate-errors`.

use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use sha2::{Digest, Sha256};

use crate::default_proxy::{BROWSER_EGRESS_PROXY_FILENAME, discover_app_dir};

const MAX_SPKI_PINS: usize = 32;
const MAX_SPKI_SOURCE_FILE_BYTES: u64 = 128 * 1024;
const MAX_LINUX_ETC_SSL_CERTS_FILE_BYTES: u64 = 64 * 1024;
const MAX_BUNDLE_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_VERIFY_CACHE_ENTRIES: usize = 256;
const MAX_CERT_DER_BYTES: usize = 64 * 1024;
const COMBINED_BUNDLE_FILENAME: &str = "fabushi-custom-ca-bundle.pem";

static VERIFY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct CustomCaStore {
    spki_pins: Vec<String>,
    bundle_path: Option<PathBuf>,
    temp_dir: PathBuf,
    source_count: usize,
    verify_cache: Mutex<HashMap<(String, [u8; 32]), bool>>,
}

impl CustomCaStore {
    pub fn discover(profile_root: &Path) -> Self {
        let app_dir = discover_app_dir(profile_root);
        let temp_dir = profile_root.join("Temp");
        let _ = fs::create_dir_all(&temp_dir);
        Self::discover_with(
            app_dir.as_deref(),
            &temp_dir,
            |k| std::env::var(k).ok(),
            true,
        )
    }

    fn discover_with<F>(
        app_dir: Option<&Path>,
        temp_dir: &Path,
        mut get_env: F,
        scan_linux_system: bool,
    ) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
        let mut push_unique = |path: PathBuf, extract_spki: bool| {
            if !path.is_file() {
                return;
            }
            let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if let Some(existing) = candidates
                .iter_mut()
                .find(|(p, _)| fs::canonicalize(p).unwrap_or_else(|_| p.clone()) == key)
            {
                existing.1 |= extract_spki;
            } else {
                candidates.push((path, extract_spki));
            }
        };

        // 1. Runtime handoff file (`browser-egress-proxy.json` `ca_cert_path`).
        if let Some(dir) = app_dir {
            if let Some(ca_path) = read_json_ca_path(&dir.join(BROWSER_EGRESS_PROXY_FILENAME)) {
                push_unique(PathBuf::from(ca_path), true);
            }
            // 2. Client config file (`config.json` `ca_cert_path`).
            if let Some(ca_path) = read_json_ca_path(&dir.join("config.json")) {
                push_unique(PathBuf::from(ca_path), true);
            }
        }

        // 3. Explicit & standard CA environment variables.
        for key in [
            "FABUSHI_CA_CERT_FILE",
            "GPUI_TELEGRAM_CA_CERT_FILE",
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
        ] {
            if let Some(raw) = get_env(key) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    let p = PathBuf::from(trimmed);
                    let small = fs::metadata(&p)
                        .ok()
                        .is_some_and(|m| m.len() <= MAX_SPKI_SOURCE_FILE_BYTES);
                    push_unique(p, small);
                }
            }
        }

        // 4. Linux local custom CA discovery (excluding Mozilla public root stores).
        #[cfg(target_os = "linux")]
        if scan_linux_system {
            for p in discover_linux_local_custom_cas() {
                push_unique(p, true);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = scan_linux_system;

        let mut spki_pins: Vec<String> = Vec::new();
        let mut combined_pem = String::new();
        let mut source_count = 0usize;

        for (path, extract_spki) in &candidates {
            let Ok(meta) = fs::metadata(path) else {
                continue;
            };
            if meta.len() == 0 || meta.len() > MAX_BUNDLE_SOURCE_FILE_BYTES {
                continue;
            }
            let Ok(raw) = fs::read_to_string(path) else {
                continue;
            };
            let blocks = extract_pem_cert_blocks(&raw);
            if blocks.is_empty() {
                continue;
            }
            source_count += 1;
            for block in &blocks {
                combined_pem.push_str(block);
                if !block.ends_with('\n') {
                    combined_pem.push('\n');
                }
            }
            if *extract_spki && meta.len() <= MAX_SPKI_SOURCE_FILE_BYTES {
                for block in &blocks {
                    if spki_pins.len() >= MAX_SPKI_PINS {
                        break;
                    }
                    if let Some(der) = decode_pem_cert_der(block)
                        && let Some(pin) = spki_sha256_base64_from_cert_der(&der)
                        && !spki_pins.contains(&pin)
                    {
                        spki_pins.push(pin);
                    }
                }
            }
        }

        let bundle_path = if !combined_pem.is_empty() {
            write_private_pem_file(&temp_dir.join(COMBINED_BUNDLE_FILENAME), &combined_pem)
        } else {
            None
        };

        Self {
            spki_pins,
            bundle_path,
            temp_dir: temp_dir.to_path_buf(),
            source_count,
            verify_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.spki_pins.is_empty() && self.bundle_path.is_none()
    }

    pub fn spki_count(&self) -> usize {
        self.spki_pins.len()
    }

    pub fn source_count(&self) -> usize {
        self.source_count
    }

    /// Comma-separated Base64 SHA-256 SPKI pins for Chromium's
    /// `--ignore-certificate-errors-spki-list` flag.
    pub fn spki_list_arg(&self) -> Option<String> {
        (!self.spki_pins.is_empty()).then(|| self.spki_pins.join(","))
    }

    /// Fail-closed verification of a leaf certificate + issuer chain against the discovered
    /// custom CA bundle for `host` (enforcing chain signature, validity window, and hostname/IP SAN).
    pub fn verify_chain_for_host(
        &self,
        host: &str,
        leaf_der: &[u8],
        chain_ders: &[Vec<u8>],
    ) -> bool {
        let Some(ref bundle_path) = self.bundle_path else {
            return false;
        };
        let normalized_host = normalize_host(host);
        let Some(host_clean) = normalized_host else {
            return false;
        };
        if leaf_der.is_empty() || leaf_der.len() > MAX_CERT_DER_BYTES {
            return false;
        }

        let leaf_hash: [u8; 32] = Sha256::digest(leaf_der).into();
        let cache_key = (host_clean.clone(), leaf_hash);
        if let Ok(guard) = self.verify_cache.lock()
            && let Some(&cached) = guard.get(&cache_key)
        {
            return cached;
        }

        let verified = self.run_openssl_verify(bundle_path, &host_clean, leaf_der, chain_ders);

        if let Ok(mut guard) = self.verify_cache.lock() {
            if guard.len() >= MAX_VERIFY_CACHE_ENTRIES {
                guard.clear();
            }
            guard.insert(cache_key, verified);
        }
        verified
    }

    fn run_openssl_verify(
        &self,
        bundle_path: &Path,
        host: &str,
        leaf_der: &[u8],
        chain_ders: &[Vec<u8>],
    ) -> bool {
        let seq = VERIFY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let base_dir = if self.temp_dir.is_dir() {
            self.temp_dir.clone()
        } else {
            std::env::temp_dir()
        };
        let leaf_path = base_dir.join(format!("ca-verify-leaf-{pid}-{seq}.pem"));
        let chain_path = base_dir.join(format!("ca-verify-chain-{pid}-{seq}.pem"));

        let leaf_pem = encode_der_as_pem(leaf_der);
        if write_private_pem_file(&leaf_path, &leaf_pem).is_none() {
            return false;
        }

        let mut has_chain = false;
        if !chain_ders.is_empty() {
            let mut chain_pem = String::new();
            for der in chain_ders {
                if !der.is_empty() && der.len() <= MAX_CERT_DER_BYTES {
                    chain_pem.push_str(&encode_der_as_pem(der));
                }
            }
            if !chain_pem.is_empty() && write_private_pem_file(&chain_path, &chain_pem).is_some() {
                has_chain = true;
            }
        }

        let mut cmd = Command::new("openssl");
        cmd.arg("verify")
            .arg("-no-CAfile")
            .arg("-no-CApath")
            .arg("-CAfile")
            .arg(bundle_path);
        if host.parse::<IpAddr>().is_ok() {
            cmd.arg("-verify_ip").arg(host);
        } else {
            cmd.arg("-verify_hostname").arg(host);
        }
        if has_chain {
            cmd.arg("-untrusted").arg(&chain_path);
        }
        cmd.arg(&leaf_path);

        let ok = cmd
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);

        let _ = fs::remove_file(&leaf_path);
        if has_chain {
            let _ = fs::remove_file(&chain_path);
        }
        ok
    }
}

fn read_json_ca_path(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let s = val.get("ca_cert_path")?.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

fn write_private_pem_file(path: &Path, content: &str) -> Option<PathBuf> {
    use std::io::Write as _;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path).ok()?;
    file.write_all(content.as_bytes()).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Some(path.to_path_buf())
}

fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    if trimmed.chars().any(|c| {
        c.is_ascii_control()
            || c.is_whitespace()
            || matches!(c, '/' | '\\' | '@' | '?' | '#' | ';' | ',')
    }) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

#[cfg(target_os = "linux")]
fn discover_linux_local_custom_cas() -> Vec<PathBuf> {
    let mut found = Vec::new();

    // Known cloud egress TLS-interception anchor.
    let hatch = PathBuf::from("/etc/ssl/certs/hatch-egress-ca.pem");
    if hatch.is_file() {
        found.push(hatch);
    }

    // Standard Linux local custom CA anchor directories (always user/admin-installed).
    for dir_str in [
        "/usr/local/share/ca-certificates",
        "/etc/pki/ca-trust/source/anchors",
        "/etc/ca-certificates/trust-source/anchors",
    ] {
        let dir = Path::new(dir_str);
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if is_pem_or_crt_file(&path)
                    && fs::metadata(&path)
                        .ok()
                        .is_some_and(|m| m.is_file() && m.len() <= MAX_SPKI_SOURCE_FILE_BYTES)
                {
                    found.push(path);
                }
            }
        }
    }

    // Local custom `.pem`/`.crt` files placed directly in `/etc/ssl/certs/` (excluding Mozilla
    // public roots symlinked from `/usr/share/ca-certificates/` and large aggregate bundles).
    let etc_ssl = Path::new("/etc/ssl/certs");
    if let Ok(entries) = fs::read_dir(etc_ssl) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_local_etc_ssl_certs_candidate(&path) {
                continue;
            }
            if fs::metadata(&path)
                .ok()
                .is_some_and(|m| m.is_file() && m.len() <= MAX_LINUX_ETC_SSL_CERTS_FILE_BYTES)
            {
                found.push(path);
            }
        }
    }

    found
}

#[cfg(any(target_os = "linux", test))]
fn is_pem_or_crt_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pem") || ext.eq_ignore_ascii_case("crt"))
}

#[cfg(any(target_os = "linux", test))]
fn is_local_etc_ssl_certs_candidate(path: &Path) -> bool {
    if !is_pem_or_crt_file(path) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "ca-certificates.crt" | "ca-bundle.crt" | "ca-bundle.trust.crt" | "cert.pem"
    ) {
        return false;
    }
    // Skip symlinks pointing to distro Mozilla root certificates under `/usr/share/ca-certificates`.
    if let Ok(target) = fs::read_link(path) {
        if target.to_string_lossy().contains("/usr/share/ca-certificates/") {
            return false;
        }
    }
    if let Ok(canon) = fs::canonicalize(path) {
        if canon.to_string_lossy().contains("/usr/share/ca-certificates/") {
            return false;
        }
    }
    true
}

fn extract_pem_cert_blocks(pem: &str) -> Vec<String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut blocks = Vec::new();
    let mut rest = pem;
    while let Some(start) = rest.find(BEGIN) {
        let after_start = &rest[start..];
        let Some(end_rel) = after_start.find(END) else {
            break;
        };
        let end_idx = end_rel + END.len();
        blocks.push(after_start[..end_idx].to_owned());
        rest = &after_start[end_idx..];
    }
    blocks
}

fn decode_pem_cert_der(block: &str) -> Option<Vec<u8>> {
    let b64: String = block
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("-----") && !line.is_empty())
        .collect();
    if b64.is_empty() {
        return None;
    }
    BASE64_STD.decode(b64.as_bytes()).ok()
}

fn encode_der_as_pem(der: &[u8]) -> String {
    let encoded = BASE64_STD.encode(der);
    let mut out = String::with_capacity(encoded.len() + 80);
    out.push_str("-----BEGIN CERTIFICATE-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        if let Ok(s) = std::str::from_utf8(chunk) {
            out.push_str(s);
            out.push('\n');
        }
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

/// Reads one ASN.1 DER TLV at `data[pos..]`, returning `(tag, full_tlv_slice, value_slice, next_pos)`.
fn read_der_tlv(data: &[u8], pos: usize) -> Option<(u8, &[u8], &[u8], usize)> {
    let tag = *data.get(pos)?;
    let len_byte = *data.get(pos + 1)?;
    let (val_start, len) = if len_byte & 0x80 == 0 {
        (pos + 2, len_byte as usize)
    } else {
        let num_bytes = (len_byte & 0x7f) as usize;
        if num_bytes == 0 || num_bytes > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..num_bytes {
            len = (len << 8) | (*data.get(pos + 2 + i)? as usize);
        }
        (pos + 2 + num_bytes, len)
    };
    let end = val_start.checked_add(len)?;
    if end > data.len() {
        return None;
    }
    Some((tag, &data[pos..end], &data[val_start..end], end))
}

/// Extracts the full DER-encoded `SubjectPublicKeyInfo` SEQUENCE from an X.509 certificate DER.
fn extract_spki_der(cert_der: &[u8]) -> Option<&[u8]> {
    let (cert_tag, _, cert_val, _) = read_der_tlv(cert_der, 0)?;
    if cert_tag != 0x30 {
        return None;
    }
    let (tbs_tag, _, tbs_val, _) = read_der_tlv(cert_val, 0)?;
    if tbs_tag != 0x30 {
        return None;
    }
    let mut p = 0usize;
    // Optional [0] EXPLICIT version
    if tbs_val.get(p) == Some(&0xA0) {
        let (_, _, _, next) = read_der_tlv(tbs_val, p)?;
        p = next;
    }
    // Skip serialNumber, signature, issuer, validity, subject (5 elements)
    for _ in 0..5 {
        let (_, _, _, next) = read_der_tlv(tbs_val, p)?;
        p = next;
    }
    // Next element is SubjectPublicKeyInfo (SEQUENCE)
    let (spki_tag, spki_full, _, _) = read_der_tlv(tbs_val, p)?;
    if spki_tag != 0x30 {
        return None;
    }
    Some(spki_full)
}

pub(crate) fn spki_sha256_base64_from_cert_der(cert_der: &[u8]) -> Option<String> {
    let spki = extract_spki_der(cert_der)?;
    let digest = Sha256::digest(spki);
    Some(BASE64_STD.encode(digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_host_filters_invalid_chars() {
        assert_eq!(normalize_host("Gemini.Google.COM."), Some("gemini.google.com".to_owned()));
        assert_eq!(normalize_host("[::1]"), Some("::1".to_owned()));
        assert_eq!(normalize_host("bad/host"), None);
        assert_eq!(normalize_host(""), None);
    }

    #[test]
    fn etc_ssl_certs_filter_skips_aggregate_bundles() {
        assert!(!is_local_etc_ssl_certs_candidate(Path::new(
            "/etc/ssl/certs/ca-certificates.crt"
        )));
        assert!(!is_local_etc_ssl_certs_candidate(Path::new(
            "/etc/ssl/certs/ca-bundle.crt"
        )));
        assert!(!is_local_etc_ssl_certs_candidate(Path::new(
            "/etc/ssl/certs/12345678.0"
        )));
        assert!(is_local_etc_ssl_certs_candidate(Path::new(
            "/etc/ssl/certs/hatch-egress-ca.pem"
        )));
    }

    #[test]
    fn der_spki_extraction_and_store_fail_closed_on_empty() {
        let tmp = std::env::temp_dir().join(format!(
            "fabushi_custom_ca_empty_{}_{}",
            std::process::id(),
            VERIFY_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let store = CustomCaStore::discover_with(None, &tmp, |_| None, false);
        assert!(store.is_empty());
        assert!(store.spki_list_arg().is_none());
        assert!(!store.verify_chain_for_host("gemini.google.com", &[0x30, 0x00], &[]));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn spki_pin_and_openssl_verify_roundtrip() {
        // Skip gracefully if `openssl` binary is absent in the test environment.
        if Command::new("openssl").arg("version").output().is_err() {
            return;
        }
        let tmp = std::env::temp_dir().join(format!(
            "fabushi_custom_ca_openssl_{}_{}",
            std::process::id(),
            VERIFY_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let ca_key = tmp.join("ca.key");
        let ca_pem = tmp.join("ca.pem");
        let leaf_key = tmp.join("leaf.key");
        let leaf_csr = tmp.join("leaf.csr");
        let leaf_ext = tmp.join("leaf.ext");
        let leaf_der_path = tmp.join("leaf.der");

        let status = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-keyout",
            ])
            .arg(&ca_key)
            .args(["-out"])
            .arg(&ca_pem)
            .args(["-days", "2", "-subj", "/CN=Fabushi Test CA"])
            .status()
            .unwrap();
        assert!(status.success());

        // Compute expected SPKI pin via openssl CLI.
        let pub_der = Command::new("openssl")
            .args(["x509", "-in"])
            .arg(&ca_pem)
            .args(["-pubkey", "-noout"])
            .output()
            .unwrap();
        assert!(pub_der.status.success());
        let mut pkey = Command::new("openssl")
            .args(["pkey", "-pubin", "-outform", "der"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write as _;
        pkey.stdin
            .as_mut()
            .unwrap()
            .write_all(&pub_der.stdout)
            .unwrap();
        let pkey_out = pkey.wait_with_output().unwrap();
        assert!(pkey_out.status.success());
        let expected_pin = BASE64_STD.encode(Sha256::digest(&pkey_out.stdout));

        // Discover from env var.
        let ca_pem_str = ca_pem.to_string_lossy().into_owned();
        let store = CustomCaStore::discover_with(
            None,
            &tmp,
            |k| (k == "FABUSHI_CA_CERT_FILE").then(|| ca_pem_str.clone()),
            false,
        );
        assert_eq!(store.spki_list_arg().as_deref(), Some(expected_pin.as_str()));

        // Sign a leaf certificate for `gemini.google.com` using the test CA.
        fs::write(&leaf_ext, "subjectAltName=DNS:gemini.google.com\n").unwrap();
        assert!(
            Command::new("openssl")
                .args([
                    "req",
                    "-newkey",
                    "ec",
                    "-pkeyopt",
                    "ec_paramgen_curve:prime256v1",
                    "-nodes",
                    "-keyout",
                ])
                .arg(&leaf_key)
                .args(["-out"])
                .arg(&leaf_csr)
                .args(["-subj", "/CN=gemini.google.com"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("openssl")
                .args(["x509", "-req", "-in"])
                .arg(&leaf_csr)
                .args(["-CA"])
                .arg(&ca_pem)
                .args(["-CAkey"])
                .arg(&ca_key)
                .args(["-CAcreateserial", "-extfile"])
                .arg(&leaf_ext)
                .args(["-days", "2", "-outform", "DER", "-out"])
                .arg(&leaf_der_path)
                .status()
                .unwrap()
                .success()
        );
        let leaf_der = fs::read(&leaf_der_path).unwrap();

        assert!(store.verify_chain_for_host("gemini.google.com", &leaf_der, &[]));
        assert!(!store.verify_chain_for_host("evil.example.com", &leaf_der, &[]));

        let _ = fs::remove_dir_all(&tmp);
    }
}
