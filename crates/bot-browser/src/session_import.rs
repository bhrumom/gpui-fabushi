use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use aes::Aes128;
use aes_gcm::aead::Aead as GcmAead;
use aes_gcm::{Aes256Gcm, KeyInit as GcmKeyInit, Nonce as GcmNonce};
use base64::Engine as _;
use cbc::cipher::generic_array::GenericArray;
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use chrono::Utc;
use pbkdf2::pbkdf2_hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::e2ee_sync::{
    BrowserProfileSnapshot, EncryptedVaultBlob, UnlockedUserVaultKey, UserVaultCategory,
    validate_item_key,
};
use crate::engine::import_sources::ExternalBrowserEngine;
use crate::sidecar::ProfileNamespace;
use crate::types::{BotBrowserError, NormalizedOrigin};
use crate::vault::CredentialVault;

pub use crate::types::{BrowserCookie, SameSitePolicy};

pub type LocalStorageMap = BTreeMap<String, BTreeMap<String, String>>;

const CHROME_PBKDF2_SALT: &[u8] = b"saltysalt";
const CHROME_PBKDF2_ITERATIONS_MACOS: u32 = 1003;
const CHROME_PBKDF2_ITERATIONS_LINUX: u32 = 1;
const CHROME_LINUX_PEANUTS_PASSWORD: &str = "peanuts";
const CHROME_V10_IV: [u8; 16] = [0x20u8; 16];
const WEBKIT_UNIX_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfileData {
    #[serde(default)]
    pub cookies: Vec<BrowserCookie>,
    #[serde(default)]
    pub local_storage: LocalStorageMap,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl std::fmt::Debug for BrowserProfileData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserProfileData")
            .field("cookie_count", &self.cookies.len())
            .field("origin_count", &self.local_storage.len())
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

impl Zeroize for BrowserProfileData {
    fn zeroize(&mut self) {
        for cookie in &mut self.cookies {
            cookie.zeroize();
        }
        self.cookies.clear();
        for (_origin, kv) in &mut self.local_storage {
            for (_k, v) in kv.iter_mut() {
                v.zeroize();
            }
            kv.clear();
        }
        self.local_storage.clear();
        self.updated_at_ms.zeroize();
    }
}

impl Drop for BrowserProfileData {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for BrowserProfileData {}

#[derive(Debug, Clone)]
pub struct BrowserProfileStore {
    base_dir: PathBuf,
}

impl BrowserProfileStore {
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn profile_key(namespace: &str, origin: Option<&NormalizedOrigin>) -> String {
        ProfileNamespace::profile_key_for(namespace, origin)
    }

    pub fn profile_dir(&self, namespace: &str, origin: Option<&NormalizedOrigin>) -> PathBuf {
        ProfileNamespace::storage_dir_for(&self.base_dir, namespace, origin)
    }

    pub fn profile_dir_by_key(&self, item_key: &str) -> Result<PathBuf, BotBrowserError> {
        validate_item_key(item_key)?;
        if item_key == "."
            || item_key.contains('/')
            || item_key.contains('\\')
            || item_key.contains("..")
        {
            return Err(BotBrowserError::Storage(format!(
                "unsafe profile item_key `{item_key}`"
            )));
        }
        Ok(self.base_dir.join("profiles").join(item_key))
    }

    pub fn save_cookies(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        cookies: &[BrowserCookie],
    ) -> Result<PathBuf, BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        save_cookies_to_dir(&dir, cookies)
    }

    pub fn merge_cookies(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        incoming: &[BrowserCookie],
    ) -> Result<usize, BotBrowserError> {
        let mut existing = self.load_cookies(namespace, origin)?;
        for cookie in incoming {
            let mut normalized = cookie.clone();
            validate_and_normalize_cookie(&mut normalized)?;
            let key = cookie_dedup_key(&normalized);
            if let Some(pos) = existing.iter().position(|c| cookie_dedup_key(c) == key) {
                existing[pos] = normalized;
            } else {
                existing.push(normalized);
            }
        }
        self.save_cookies(namespace, origin, &existing)?;
        Ok(existing.len())
    }

    pub fn load_cookies(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        load_cookies_from_dir(&dir)
    }

    pub fn load_active_cookies(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        now_unix_secs: i64,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        let cookies = self.load_cookies(namespace, origin)?;
        Ok(cookies
            .into_iter()
            .filter(|c| !c.is_expired_at(now_unix_secs))
            .collect())
    }

    pub fn save_local_storage(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        storage: &LocalStorageMap,
    ) -> Result<PathBuf, BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        save_local_storage_to_dir(&dir, storage)
    }

    pub fn load_local_storage(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
    ) -> Result<LocalStorageMap, BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        load_local_storage_from_dir(&dir)
    }

    pub fn save_profile(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        data: &BrowserProfileData,
    ) -> Result<PathBuf, BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        save_cookies_to_dir(&dir, &data.cookies)?;
        save_local_storage_to_dir(&dir, &data.local_storage)?;
        Ok(dir)
    }

    pub fn load_profile(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
    ) -> Result<BrowserProfileData, BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        load_profile_from_dir(&dir)
    }

    pub fn clear_profile(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
    ) -> Result<(), BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    pub fn pack_profile_bundle(
        &self,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        max_bytes: usize,
    ) -> Result<Zeroizing<Vec<u8>>, BotBrowserError> {
        let dir = self.profile_dir(namespace, origin);
        BrowserProfileSnapshot::pack_storage_dir(&dir, None, max_bytes)
    }

    pub fn seal_to_vault_blob(
        &self,
        key: &UnlockedUserVaultKey,
        user_id: u64,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        revision: i64,
        max_bytes: usize,
    ) -> Result<EncryptedVaultBlob, BotBrowserError> {
        let item_key = Self::profile_key(namespace, origin);
        let bundle = self.pack_profile_bundle(namespace, origin, max_bytes)?;
        key.seal_item(
            user_id,
            UserVaultCategory::BrowserCookie,
            &item_key,
            revision,
            &bundle,
        )
    }

    pub fn restore_from_vault_blob(
        &self,
        key: &UnlockedUserVaultKey,
        user_id: u64,
        blob: &EncryptedVaultBlob,
    ) -> Result<(String, BrowserProfileData), BotBrowserError> {
        if blob.category != UserVaultCategory::BrowserCookie {
            return Err(BotBrowserError::Storage(format!(
                "expected browser_cookie vault blob, got {}",
                blob.category.as_str()
            )));
        }
        let target_dir = self.profile_dir_by_key(&blob.item_key)?;
        let bundle = key.open_item(user_id, blob)?;
        let root_cookies = BrowserProfileSnapshot::unpack_storage_dir(&bundle, &target_dir)?;
        if let Some(cookie_vals) = root_cookies {
            let cookies_path = target_dir.join("cookies.json");
            if !cookies_path.exists() {
                let mut parsed = Vec::with_capacity(cookie_vals.len());
                for (idx, val) in cookie_vals.into_iter().enumerate() {
                    let mut cookie: BrowserCookie = serde_json::from_value(val).map_err(|e| {
                        BotBrowserError::CookieImport(format!(
                            "invalid cookie object at index {idx} in vault bundle: {e}"
                        ))
                    })?;
                    validate_and_normalize_cookie(&mut cookie)?;
                    parsed.push(cookie);
                }
                save_cookies_to_dir(&target_dir, &parsed)?;
            }
        }
        let data = load_profile_from_dir(&target_dir)?;
        Ok((blob.item_key.clone(), data))
    }

    pub fn backup_to_credential_vault(
        &self,
        vault: &CredentialVault,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
        max_bytes: usize,
    ) -> Result<(), BotBrowserError> {
        let profile_key = Self::profile_key(namespace, origin);
        let bundle = self.pack_profile_bundle(namespace, origin, max_bytes)?;
        vault.store_profile_snapshot(&profile_key, origin, &bundle)
    }

    pub fn restore_from_credential_vault(
        &self,
        vault: &CredentialVault,
        namespace: &str,
        origin: Option<&NormalizedOrigin>,
    ) -> Result<bool, BotBrowserError> {
        let profile_key = Self::profile_key(namespace, origin);
        let Some(bundle) = vault.load_profile_snapshot(&profile_key, origin)? else {
            return Ok(false);
        };
        let target_dir = self.profile_dir(namespace, origin);
        let root_cookies = BrowserProfileSnapshot::unpack_storage_dir(&bundle, &target_dir)?;
        if let Some(cookie_vals) = root_cookies {
            let cookies_path = target_dir.join("cookies.json");
            if !cookies_path.exists() {
                let mut parsed = Vec::with_capacity(cookie_vals.len());
                for (idx, val) in cookie_vals.into_iter().enumerate() {
                    let mut cookie: BrowserCookie = serde_json::from_value(val).map_err(|e| {
                        BotBrowserError::CookieImport(format!(
                            "invalid cookie object at index {idx} in local vault snapshot: {e}"
                        ))
                    })?;
                    validate_and_normalize_cookie(&mut cookie)?;
                    parsed.push(cookie);
                }
                save_cookies_to_dir(&target_dir, &parsed)?;
            }
        }
        Ok(true)
    }
}

fn ensure_private_dir(dir: &Path) -> Result<(), BotBrowserError> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), BotBrowserError> {
    let parent = path.parent().ok_or_else(|| {
        BotBrowserError::Storage("target file has no parent directory".to_string())
    })?;
    ensure_private_dir(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| BotBrowserError::Io(e.error.to_string()))?;
    Ok(())
}

fn save_cookies_to_dir(dir: &Path, cookies: &[BrowserCookie]) -> Result<PathBuf, BotBrowserError> {
    ensure_private_dir(dir)?;
    let mut normalized = Vec::with_capacity(cookies.len());
    for cookie in cookies {
        let mut c = cookie.clone();
        validate_and_normalize_cookie(&mut c)?;
        normalized.push(c);
    }
    let json_bytes = Zeroizing::new(serde_json::to_vec_pretty(&normalized).map_err(|e| {
        BotBrowserError::Storage(format!("failed serializing cookies: {e}"))
    })?);
    let path = dir.join("cookies.json");
    write_private_atomic(&path, &json_bytes)?;
    Ok(path)
}

fn load_cookies_from_dir(dir: &Path) -> Result<Vec<BrowserCookie>, BotBrowserError> {
    let path = dir.join("cookies.json");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw = Zeroizing::new(fs::read_to_string(&path)?);
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    import_cookies_from_json(&raw)
}

fn save_local_storage_to_dir(
    dir: &Path,
    storage: &LocalStorageMap,
) -> Result<PathBuf, BotBrowserError> {
    let mut canonical_map: LocalStorageMap = BTreeMap::new();
    for (raw_origin, entries) in storage {
        let canonical = NormalizedOrigin::parse(raw_origin)?.as_str().to_string();
        let target = canonical_map.entry(canonical).or_default();
        for (k, v) in entries {
            target.insert(k.clone(), v.clone());
        }
    }
    let json_bytes = Zeroizing::new(serde_json::to_vec_pretty(&canonical_map).map_err(|e| {
        BotBrowserError::Storage(format!("failed serializing localStorage: {e}"))
    })?);
    let path = dir.join("storage").join("local_storage.json");
    write_private_atomic(&path, &json_bytes)?;
    Ok(path)
}

fn load_local_storage_from_dir(dir: &Path) -> Result<LocalStorageMap, BotBrowserError> {
    let path = dir.join("storage").join("local_storage.json");
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let raw = Zeroizing::new(fs::read_to_string(&path)?);
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let map: LocalStorageMap = serde_json::from_str(&raw).map_err(|_| {
        BotBrowserError::Storage("corrupted local_storage.json payload".to_string())
    })?;
    Ok(map)
}

fn load_profile_from_dir(dir: &Path) -> Result<BrowserProfileData, BotBrowserError> {
    let cookies = load_cookies_from_dir(dir)?;
    let local_storage = load_local_storage_from_dir(dir)?;
    Ok(BrowserProfileData {
        cookies,
        local_storage,
        updated_at_ms: Utc::now().timestamp_millis(),
    })
}

fn cookie_dedup_key(cookie: &BrowserCookie) -> (String, String, String) {
    (
        cookie.domain.trim_start_matches('.').to_ascii_lowercase(),
        cookie.path.clone(),
        cookie.name.clone(),
    )
}

pub fn import_cookies_from_text(input: &str) -> Result<Vec<BrowserCookie>, BotBrowserError> {
    import_cookies_from_json(input)
}

pub fn import_cookies_from_json(json_str: &str) -> Result<Vec<BrowserCookie>, BotBrowserError> {
    let stripped = json_str.trim_start_matches('\u{feff}').trim();
    if stripped.is_empty() {
        return Err(BotBrowserError::CookieImport(
            "cookie input is empty".to_string(),
        ));
    }

    if !stripped.starts_with('[') && !stripped.starts_with('{') {
        return import_cookies_from_netscape(stripped);
    }

    let root: serde_json::Value = serde_json::from_str(stripped)
        .map_err(|_| BotBrowserError::CookieImport("invalid cookie JSON syntax".to_string()))?;

    let items = match root {
        serde_json::Value::Array(arr) => arr,
        serde_json::Value::Object(mut obj) => {
            if let Some(serde_json::Value::Array(arr)) = obj.remove("cookies") {
                arr
            } else if let Some(serde_json::Value::Object(mut res)) = obj.remove("result") {
                if let Some(serde_json::Value::Array(arr)) = res.remove("cookies") {
                    arr
                } else {
                    return Err(BotBrowserError::CookieImport(
                        "unsupported cookie JSON result shape (expected result.cookies array)"
                            .to_string(),
                    ));
                }
            } else {
                return Err(BotBrowserError::CookieImport(
                    "unsupported cookie JSON object shape (expected array or {\"cookies\":[...]})"
                        .to_string(),
                ));
            }
        }
        _ => {
            return Err(BotBrowserError::CookieImport(
                "unsupported cookie JSON root type".to_string(),
            ));
        }
    };

    let mut cookies = Vec::with_capacity(items.len());
    for (idx, item) in items.into_iter().enumerate() {
        let explicit_host_only = item
            .get("hostOnly")
            .or_else(|| item.get("host_only"))
            .and_then(serde_json::Value::as_bool);
        let mut cookie: BrowserCookie = serde_json::from_value(item).map_err(|_| {
            BotBrowserError::CookieImport(format!(
                "invalid cookie object at index {idx}"
            ))
        })?;
        if explicit_host_only.is_none() {
            cookie.host_only =
                !cookie.domain.trim().starts_with('.') || cookie.name.starts_with("__Host-");
        }
        validate_and_normalize_cookie(&mut cookie)?;
        cookies.push(cookie);
    }
    Ok(cookies)
}

pub fn import_cookies_from_netscape(text: &str) -> Result<Vec<BrowserCookie>, BotBrowserError> {
    let stripped = text.trim_start_matches('\u{feff}');
    if stripped.trim().is_empty() {
        return Err(BotBrowserError::CookieImport(
            "Netscape cookie input is empty".to_string(),
        ));
    }

    let mut cookies = Vec::new();
    for (idx, raw_line) in stripped.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }

        let (http_only, body) = if line
            .as_bytes()
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"#HttpOnly_"))
        {
            (true, &line[10..])
        } else if line.trim_start().starts_with('#') {
            continue;
        } else {
            (false, line)
        };

        let fields: Vec<&str> = body.splitn(7, '\t').collect();
        if fields.len() != 7 {
            return Err(BotBrowserError::CookieImport(format!(
                "invalid Netscape cookie line {line_no}: expected 7 tab-separated fields"
            )));
        }

        let domain = fields[0].trim().to_string();
        let include_subdomains = parse_netscape_bool(fields[1], line_no, "include_subdomains")?;
        let path = fields[2].trim().to_string();
        let secure = parse_netscape_bool(fields[3], line_no, "secure")?;
        let exp_raw = fields[4].trim();
        let expires = if exp_raw.is_empty() {
            None
        } else {
            let parsed = exp_raw.parse::<f64>().map_err(|_| {
                BotBrowserError::CookieImport(format!(
                    "invalid Netscape cookie expiration on line {line_no}"
                ))
            })?;
            if !parsed.is_finite() || parsed <= 0.0 {
                None
            } else {
                Some(parsed.round() as i64)
            }
        };
        let name = fields[5].to_string();
        let value = fields[6].to_string();

        let mut cookie = BrowserCookie {
            name,
            value,
            domain,
            path,
            secure,
            http_only,
            same_site: None,
            expires,
            host_only: !include_subdomains,
            session: expires.is_none(),
        };
        validate_and_normalize_cookie(&mut cookie)?;
        cookies.push(cookie);
    }

    if cookies.is_empty() {
        return Err(BotBrowserError::CookieImport(
            "Netscape cookie file contained no cookie entries".to_string(),
        ));
    }
    Ok(cookies)
}

fn parse_netscape_bool(raw: &str, line_no: usize, field: &str) -> Result<bool, BotBrowserError> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "TRUE" => Ok(true),
        "FALSE" => Ok(false),
        _ => Err(BotBrowserError::CookieImport(format!(
            "invalid Netscape boolean for {field} on line {line_no}"
        ))),
    }
}

pub(crate) fn validate_and_normalize_cookie(
    cookie: &mut BrowserCookie,
) -> Result<(), BotBrowserError> {
    if cookie
        .name
        .chars()
        .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';' | '='))
    {
        return Err(BotBrowserError::CookieImport(
            "cookie name contains disallowed control characters".to_string(),
        ));
    }
    let trimmed_name = cookie.name.trim();
    if trimmed_name.is_empty() {
        return Err(BotBrowserError::CookieImport(
            "cookie name cannot be empty".to_string(),
        ));
    }
    cookie.name = trimmed_name.to_string();

    if cookie
        .value
        .chars()
        .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';'))
    {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' value contains disallowed control characters",
            cookie.name
        )));
    }

    let trimmed_domain = cookie.domain.trim().to_ascii_lowercase();
    if trimmed_domain.is_empty()
        || trimmed_domain
            .chars()
            .any(|c| c.is_whitespace() || c.is_ascii_control() || matches!(c, '\0' | ';'))
    {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' has invalid domain",
            cookie.name
        )));
    }
    if cookie.name.starts_with("__Host-")
        || crate::browser_sync::is_strictly_host_only_known_cookie(&trimmed_domain, &cookie.name)
    {
        cookie.host_only = true;
    }
    cookie.domain = if cookie.host_only {
        trimmed_domain.trim_start_matches('.').to_string()
    } else {
        trimmed_domain
    };
    if cookie.domain.is_empty() {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' has invalid domain",
            cookie.name
        )));
    }

    if cookie
        .path
        .chars()
        .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';'))
    {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' path contains disallowed control characters or ';'",
            cookie.name
        )));
    }
    let trimmed_path = cookie.path.trim();
    if trimmed_path.is_empty() {
        cookie.path = "/".to_string();
    } else if !trimmed_path.starts_with('/') {
        cookie.path = format!("/{trimmed_path}");
    } else {
        cookie.path = trimmed_path.to_string();
    }

    if cookie.expires.is_some_and(|e| e <= 0) {
        cookie.expires = None;
    }
    cookie.session = cookie.expires.is_none();

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ChromeImportProbe {
    Available {
        path: PathBuf,
        profile_name: String,
        size_bytes: u64,
        encrypted_v10: bool,
    },
    PermissionDeniedTcc {
        path: PathBuf,
        guidance: String,
    },
    NotFound,
}

fn tcc_guidance_message() -> String {
    if cfg!(target_os = "macos") {
        "macOS TCC denied read access to Chrome's Cookies database. Grant Full Disk Access in System Settings > Privacy & Security > Full Disk Access, or paste/import cookies JSON/Netscape manually."
            .to_string()
    } else {
        "Permission denied reading Chrome's Cookies database. Adjust file permissions or paste/import cookies JSON/Netscape manually."
            .to_string()
    }
}

pub fn classify_probe_io_error(path: &Path, err: &std::io::Error) -> ChromeImportProbe {
    if err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(1) | Some(13))
    {
        ChromeImportProbe::PermissionDeniedTcc {
            path: path.to_path_buf(),
            guidance: tcc_guidance_message(),
        }
    } else {
        ChromeImportProbe::NotFound
    }
}

pub fn probe_chrome_cookies_at(path: &Path) -> ChromeImportProbe {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => return classify_probe_io_error(path, &err),
    };

    let Ok(meta) = file.metadata() else {
        return ChromeImportProbe::NotFound;
    };
    if !meta.is_file() {
        return ChromeImportProbe::NotFound;
    }

    let mut header = [0u8; 16];
    if let Err(err) = file.read(&mut header) {
        return classify_probe_io_error(path, &err);
    }

    let profile_name = derive_chrome_profile_name(path);
    ChromeImportProbe::Available {
        path: path.to_path_buf(),
        profile_name,
        size_bytes: meta.len(),
        encrypted_v10: cfg!(target_os = "macos")
            || cfg!(target_os = "linux")
            || cfg!(target_os = "windows"),
    }
}

fn derive_chrome_profile_name(path: &Path) -> String {
    let Some(parent) = path.parent() else {
        return "Default".to_string();
    };
    let parent_name = parent
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if parent_name.eq_ignore_ascii_case("Network") {
        parent
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Default".to_string())
    } else if !parent_name.is_empty() {
        parent_name
    } else {
        "Default".to_string()
    }
}

pub fn default_chrome_cookie_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let profiles = ["Default", "Profile 1", "Profile 2", "Profile 3"];
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let base = home.join("Library/Application Support/Google/Chrome");
            for prof in profiles {
                candidates.push(base.join(prof).join("Network/Cookies"));
                candidates.push(base.join(prof).join("Cookies"));
            }
        }
    } else if cfg!(target_os = "windows") {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            let base = local_app_data.join("Google/Chrome/User Data");
            for prof in profiles {
                candidates.push(base.join(prof).join("Network/Cookies"));
                candidates.push(base.join(prof).join("Cookies"));
            }
        }
    } else if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let chrome_base = home.join(".config/google-chrome");
        for prof in profiles {
            candidates.push(chrome_base.join(prof).join("Network/Cookies"));
            candidates.push(chrome_base.join(prof).join("Cookies"));
        }
        let chromium_base = home.join(".config/chromium");
        for prof in profiles {
            candidates.push(chromium_base.join(prof).join("Network/Cookies"));
            candidates.push(chromium_base.join(prof).join("Cookies"));
        }
    }
    candidates
}

pub fn probe_local_chrome_cookies() -> ChromeImportProbe {
    let mut first_denied = None;
    for candidate in default_chrome_cookie_candidates() {
        match probe_chrome_cookies_at(&candidate) {
            avail @ ChromeImportProbe::Available { .. } => return avail,
            denied @ ChromeImportProbe::PermissionDeniedTcc { .. } => {
                if first_denied.is_none() {
                    first_denied = Some(denied);
                }
            }
            ChromeImportProbe::NotFound => {}
        }
    }
    first_denied.unwrap_or(ChromeImportProbe::NotFound)
}

/// Maps a Chromium-family browser ID (`chrome`, `chromium`, `arc`, `brave`, `edge`, `vivaldi`,
/// `dia`, `comet`, `opera`, `helium`) to its OS Keychain / Secret Service `(service, account)` pairs.
pub fn macos_safe_storage_candidates_for_browser(
    browser_id: &str,
) -> Vec<(&'static str, &'static str)> {
    match browser_id.trim().to_ascii_lowercase().as_str() {
        "chrome" | "google-chrome" | "google chrome" => vec![
            ("Chrome Safe Storage", "Chrome"),
            ("Chrome Safe Storage", "Google Chrome"),
        ],
        "chromium" => vec![("Chromium Safe Storage", "Chromium")],
        "arc" => vec![
            ("Arc Safe Storage", "Arc"),
            ("Chrome Safe Storage", "Chrome"),
        ],
        "brave" | "brave-browser" => vec![
            ("Brave Safe Storage", "Brave"),
            ("Brave Safe Storage", "Brave Browser"),
        ],
        "edge" | "microsoft-edge" | "microsoft edge" => vec![
            ("Microsoft Edge Safe Storage", "Microsoft Edge"),
            ("Edge Safe Storage", "Edge"),
        ],
        "vivaldi" => vec![("Vivaldi Safe Storage", "Vivaldi")],
        "dia" => vec![("Dia Safe Storage", "Dia")],
        "comet" => vec![("Comet Safe Storage", "Comet")],
        "opera" => vec![
            ("Opera Safe Storage", "Opera"),
            ("Chrome Safe Storage", "Chrome"),
        ],
        "helium" => vec![
            ("Helium Safe Storage", "Helium"),
            ("Chromium Safe Storage", "Chromium"),
        ],
        _ => vec![
            ("Chrome Safe Storage", "Chrome"),
            ("Chromium Safe Storage", "Chromium"),
            ("Arc Safe Storage", "Arc"),
            ("Brave Safe Storage", "Brave"),
            ("Microsoft Edge Safe Storage", "Microsoft Edge"),
            ("Vivaldi Safe Storage", "Vivaldi"),
            ("Dia Safe Storage", "Dia"),
            ("Comet Safe Storage", "Comet"),
            ("Opera Safe Storage", "Opera"),
        ],
    }
}

#[cfg(target_os = "linux")]
fn linux_secret_service_candidates_for_browser(
    browser_id: Option<&str>,
) -> Vec<(&'static str, &'static str)> {
    let mut pairs = macos_safe_storage_candidates_for_browser(browser_id.unwrap_or(""));
    match browser_id
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "chrome" | "google-chrome" => {
            pairs.push(("chrome", "chrome"));
            pairs.push(("Chromium Safe Storage", "Chromium"));
        }
        "chromium" => pairs.push(("chromium", "chromium")),
        "brave" | "brave-browser" => pairs.push(("brave", "brave")),
        "edge" | "microsoft-edge" => pairs.push(("microsoft-edge", "microsoft-edge")),
        "vivaldi" => pairs.push(("vivaldi", "vivaldi")),
        "opera" => pairs.push(("opera", "opera")),
        _ => {
            pairs.push(("chrome", "chrome"));
            pairs.push(("chromium", "chromium"));
            pairs.push(("brave", "brave"));
            pairs.push(("microsoft-edge", "microsoft-edge"));
        }
    }
    pairs
}

/// Infers a Chromium browser ID (`chrome`, `arc`, `brave`, `edge`, `vivaldi`, `dia`, `comet`,
/// `opera`, `helium`, `chromium`) from a `Cookies` SQLite database path when not provided explicitly.
pub fn infer_browser_id_from_cookie_path(db_path: &Path) -> Option<&'static str> {
    let normalized = db_path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    if normalized.contains("/arc/") || normalized.contains("thebrowsercompany.arc") {
        Some("arc")
    } else if normalized.contains("brave-browser") || normalized.contains("bravesoftware") {
        Some("brave")
    } else if normalized.contains("microsoft edge")
        || normalized.contains("microsoft-edge")
        || normalized.contains("/microsoft/edge/")
    {
        Some("edge")
    } else if normalized.contains("/vivaldi/") {
        Some("vivaldi")
    } else if normalized.contains("/dia/") {
        Some("dia")
    } else if normalized.contains("/comet/") {
        Some("comet")
    } else if normalized.contains("opera") {
        Some("opera")
    } else if normalized.contains("helium") {
        Some("helium")
    } else if normalized.contains("/chromium/") {
        Some("chromium")
    } else if normalized.contains("google/chrome") || normalized.contains("google-chrome") {
        Some("chrome")
    } else {
        None
    }
}

fn resolve_chromium_local_state_path(cookies_db_path: &Path) -> Option<PathBuf> {
    let mut dir = cookies_db_path.parent()?;
    for _ in 0..4 {
        let candidate = dir.join("Local State");
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = match dir.parent() {
            Some(p) => p,
            None => break,
        };
    }
    None
}

/// Extracts and unwraps `os_crypt.encrypted_key` from a Windows Chromium `Local State` JSON file
/// using a caller-supplied DPAPI unwrapper (testable across all OSes).
pub fn extract_windows_os_crypt_key_from_local_state_with<F>(
    local_state_path: &Path,
    dpapi_unprotect: F,
) -> Result<Zeroizing<[u8; 32]>, BotBrowserError>
where
    F: FnOnce(&[u8]) -> Result<Zeroizing<Vec<u8>>, BotBrowserError>,
{
    let raw = Zeroizing::new(fs::read_to_string(local_state_path).map_err(|e| {
        BotBrowserError::CookieImport(format!(
            "failed reading Chromium Local State '{}': {e}",
            local_state_path.display()
        ))
    })?);
    let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
        BotBrowserError::CookieImport(format!("invalid Chromium Local State JSON: {e}"))
    })?;
    let enc_b64 = parsed
        .get("os_crypt")
        .and_then(|o| o.get("encrypted_key"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BotBrowserError::Keyring(
                "Chromium Local State is missing os_crypt.encrypted_key".to_string(),
            )
        })?;
    let decoded = Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(enc_b64)
            .map_err(|e| {
                BotBrowserError::Crypto(format!("invalid base64 os_crypt.encrypted_key: {e}"))
            })?,
    );
    let dpapi_blob = decoded.strip_prefix(b"DPAPI").ok_or_else(|| {
        BotBrowserError::Crypto(
            "Chromium os_crypt.encrypted_key missing expected 'DPAPI' prefix".to_string(),
        )
    })?;
    let plain = dpapi_unprotect(dpapi_blob)?;
    if plain.len() != 32 {
        return Err(BotBrowserError::Crypto(format!(
            "unexpected DPAPI-unwrapped Chromium key length: {} bytes (expected 32)",
            plain.len()
        )));
    }
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&plain);
    Ok(key)
}

#[cfg(windows)]
fn windows_dpapi_unprotect(ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, BotBrowserError> {
    use std::ptr;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptUnprotectData(
            p_data_in: *mut DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *mut DataBlob,
            pv_reserved: *mut core::ffi::c_void,
            p_prompt_struct: *mut core::ffi::c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(hmem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    let cb_data = u32::try_from(ciphertext.len()).map_err(|_| {
        BotBrowserError::Crypto("DPAPI input blob exceeds 32-bit length".to_string())
    })?;
    let mut input_buf = Zeroizing::new(ciphertext.to_vec());
    let mut blob_in = DataBlob {
        cb_data,
        pb_data: input_buf.as_mut_ptr(),
    };
    let mut blob_out = DataBlob {
        cb_data: 0,
        pb_data: ptr::null_mut(),
    };
    // SAFETY: `blob_in` points to valid mutable buffer for the duration of the call; `blob_out`
    // is freed via `LocalFree` after copying and zeroizing its contents.
    let ok = unsafe {
        CryptUnprotectData(
            &mut blob_in,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut blob_out,
        )
    };
    if ok == 0 || blob_out.pb_data.is_null() {
        return Err(BotBrowserError::Keyring(
            "Windows DPAPI CryptUnprotectData failed for Chromium os_crypt key".to_string(),
        ));
    }
    let out_len = blob_out.cb_data as usize;
    let out = unsafe {
        let slice = std::slice::from_raw_parts_mut(blob_out.pb_data, out_len);
        let copied = Zeroizing::new(slice.to_vec());
        slice.zeroize();
        let _ = LocalFree(blob_out.pb_data as *mut core::ffi::c_void);
        copied
    };
    Ok(out)
}

pub trait ChromeKeyProvider: Send + Sync {
    fn chrome_safe_storage_password(&self) -> Result<Zeroizing<String>, BotBrowserError>;

    /// Browser-aware Safe Storage / Secret Service lookup (defaults to `chrome_safe_storage_password`).
    fn safe_storage_password_for_browser(
        &self,
        _browser_id: Option<&str>,
    ) -> Result<Zeroizing<String>, BotBrowserError> {
        self.chrome_safe_storage_password()
    }

    /// Returns a 32-byte Windows AES-256-GCM key unwrapped from Chromium `Local State` when
    /// running on Windows or using a Windows test provider (`StaticWindowsKeyProvider`).
    fn windows_aes_gcm_key(
        &self,
        _local_state_path: Option<&Path>,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, BotBrowserError> {
        Ok(None)
    }

    /// Whether Linux `v10` cookies may fall back to Chromium's hardcoded `"peanuts"` password
    /// (with `iterations = 1`). Disabled for `NoopChromeKeyProvider` so noop remains strictly noop.
    fn allows_linux_peanuts_fallback(&self) -> bool {
        false
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopChromeKeyProvider;

impl ChromeKeyProvider for NoopChromeKeyProvider {
    fn chrome_safe_storage_password(&self) -> Result<Zeroizing<String>, BotBrowserError> {
        Err(BotBrowserError::Keyring(
            "Chrome Safe Storage key provider disabled (NoopChromeKeyProvider)".to_string(),
        ))
    }
}

#[derive(Clone)]
pub struct StaticChromeKeyProvider(Zeroizing<String>);

impl StaticChromeKeyProvider {
    pub fn new(password: impl Into<String>) -> Self {
        Self(Zeroizing::new(password.into()))
    }
}

impl std::fmt::Debug for StaticChromeKeyProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("StaticChromeKeyProvider")
            .field(&"[REDACTED]")
            .finish()
    }
}

impl ChromeKeyProvider for StaticChromeKeyProvider {
    fn chrome_safe_storage_password(&self) -> Result<Zeroizing<String>, BotBrowserError> {
        Ok(self.0.clone())
    }
}

/// Cross-platform testable Windows AES-256-GCM key provider (supplying a 32-byte unwrapped
/// `os_crypt` key directly, or unwrapping `Local State` with a custom test DPAPI key).
#[derive(Clone)]
pub struct StaticWindowsKeyProvider(Zeroizing<[u8; 32]>);

impl StaticWindowsKeyProvider {
    pub fn new(aes_gcm_key: [u8; 32]) -> Self {
        Self(Zeroizing::new(aes_gcm_key))
    }
}

impl std::fmt::Debug for StaticWindowsKeyProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("StaticWindowsKeyProvider")
            .field(&"[REDACTED]")
            .finish()
    }
}

impl ChromeKeyProvider for StaticWindowsKeyProvider {
    fn chrome_safe_storage_password(&self) -> Result<Zeroizing<String>, BotBrowserError> {
        Err(BotBrowserError::Keyring(
            "StaticWindowsKeyProvider uses AES-256-GCM key rather than Safe Storage password"
                .to_string(),
        ))
    }

    fn windows_aes_gcm_key(
        &self,
        _local_state_path: Option<&Path>,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, BotBrowserError> {
        Ok(Some(self.0.clone()))
    }
}

fn query_system_safe_storage_password(
    browser_id: Option<&str>,
) -> Result<Zeroizing<String>, BotBrowserError> {
    if std::env::var("GPUI_OFFLINE_TEST").ok().as_deref() == Some("1") {
        return Err(BotBrowserError::Keyring(
            "SystemChromeKeyProvider disabled when GPUI_OFFLINE_TEST=1".to_string(),
        ));
    }
    #[cfg(target_os = "linux")]
    let candidates = linux_secret_service_candidates_for_browser(browser_id);
    #[cfg(not(target_os = "linux"))]
    let candidates = macos_safe_storage_candidates_for_browser(browser_id.unwrap_or(""));

    let mut last_err = None;
    for (service, user) in candidates {
        match keyring::Entry::new(service, user) {
            Ok(entry) => match entry.get_password() {
                Ok(pw) if !pw.is_empty() => return Ok(Zeroizing::new(pw)),
                Ok(_) => {}
                Err(e) => last_err = Some(e.to_string()),
            },
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    Err(BotBrowserError::Keyring(format!(
        "failed retrieving Safe Storage key for '{}': {}",
        browser_id.unwrap_or("chrome"),
        last_err.unwrap_or_else(|| "entry not found".to_string())
    )))
}

fn query_system_windows_aes_gcm_key(
    local_state_path: Option<&Path>,
) -> Result<Option<Zeroizing<[u8; 32]>>, BotBrowserError> {
    #[cfg(windows)]
    {
        if std::env::var("GPUI_OFFLINE_TEST").ok().as_deref() == Some("1") {
            return Err(BotBrowserError::Keyring(
                "SystemChromeKeyProvider disabled when GPUI_OFFLINE_TEST=1".to_string(),
            ));
        }
        let Some(path) = local_state_path else {
            return Ok(None);
        };
        let key = extract_windows_os_crypt_key_from_local_state_with(path, windows_dpapi_unprotect)?;
        Ok(Some(key))
    }
    #[cfg(not(windows))]
    {
        let _ = local_state_path;
        Ok(None)
    }
}

/// System OS keyring / DPAPI provider bound to a specific Chromium browser ID (`chrome`, `arc`,
/// `brave`, `edge`, `vivaldi`, `dia`, `comet`, `opera`, `chromium`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSystemKeyProvider {
    browser_id: Option<String>,
}

impl BrowserSystemKeyProvider {
    pub fn for_browser(browser_id: impl Into<String>) -> Self {
        let trimmed = browser_id.into().trim().to_ascii_lowercase();
        Self {
            browser_id: (!trimmed.is_empty()).then_some(trimmed),
        }
    }

    pub fn browser_id(&self) -> Option<&str> {
        self.browser_id.as_deref()
    }
}

impl ChromeKeyProvider for BrowserSystemKeyProvider {
    fn chrome_safe_storage_password(&self) -> Result<Zeroizing<String>, BotBrowserError> {
        query_system_safe_storage_password(self.browser_id.as_deref())
    }

    fn safe_storage_password_for_browser(
        &self,
        browser_id: Option<&str>,
    ) -> Result<Zeroizing<String>, BotBrowserError> {
        query_system_safe_storage_password(self.browser_id.as_deref().or(browser_id))
    }

    fn windows_aes_gcm_key(
        &self,
        local_state_path: Option<&Path>,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, BotBrowserError> {
        query_system_windows_aes_gcm_key(local_state_path)
    }

    fn allows_linux_peanuts_fallback(&self) -> bool {
        true
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemChromeKeyProvider;

impl SystemChromeKeyProvider {
    /// Creates a browser-specific key provider targeting `"Arc Safe Storage"`,
    /// `"Brave Safe Storage"`, `"Microsoft Edge Safe Storage"`, `"Vivaldi Safe Storage"`, etc.
    pub fn for_browser(browser_id: impl Into<String>) -> BrowserSystemKeyProvider {
        BrowserSystemKeyProvider::for_browser(browser_id)
    }
}

impl ChromeKeyProvider for SystemChromeKeyProvider {
    fn chrome_safe_storage_password(&self) -> Result<Zeroizing<String>, BotBrowserError> {
        query_system_safe_storage_password(None)
    }

    fn safe_storage_password_for_browser(
        &self,
        browser_id: Option<&str>,
    ) -> Result<Zeroizing<String>, BotBrowserError> {
        query_system_safe_storage_password(browser_id)
    }

    fn windows_aes_gcm_key(
        &self,
        local_state_path: Option<&Path>,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, BotBrowserError> {
        query_system_windows_aes_gcm_key(local_state_path)
    }

    fn allows_linux_peanuts_fallback(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone, Default)]
pub struct ChromeImportOptions {
    pub domain_filter: Option<String>,
    pub include_expired: bool,
    pub skip_undecryptable: bool,
}

#[derive(Clone)]
pub struct ChromeImportReport {
    pub cookies: Vec<BrowserCookie>,
    pub probe: ChromeImportProbe,
    pub imported_count: usize,
    pub skipped_encrypted_count: usize,
    pub skipped_expired_count: usize,
    pub used_key_provider: bool,
    /// Number of Chrome 127+ Windows App-Bound Encryption (`v20`) cookies detected and skipped.
    pub skipped_app_bound_v20_count: usize,
    /// Actionable remediation guidance (e.g., Chrome Extension Bridge recommendation for `v20`).
    pub diagnostic_guidance: Option<String>,
}

impl std::fmt::Debug for ChromeImportReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChromeImportReport")
            .field("cookies_count", &self.cookies.len())
            .field("probe", &self.probe)
            .field("imported_count", &self.imported_count)
            .field("skipped_encrypted_count", &self.skipped_encrypted_count)
            .field("skipped_expired_count", &self.skipped_expired_count)
            .field("skipped_app_bound_v20_count", &self.skipped_app_bound_v20_count)
            .field("used_key_provider", &self.used_key_provider)
            .field("diagnostic_guidance", &self.diagnostic_guidance)
            .finish()
    }
}

impl Zeroize for ChromeImportReport {
    fn zeroize(&mut self) {
        for c in &mut self.cookies {
            c.zeroize();
        }
        self.cookies.clear();
        self.imported_count.zeroize();
        self.skipped_encrypted_count.zeroize();
        self.skipped_expired_count.zeroize();
        self.skipped_app_bound_v20_count.zeroize();
        self.used_key_provider.zeroize();
    }
}

impl Drop for ChromeImportReport {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for ChromeImportReport {}

/// Combined read-only browser login migration report (cookies + `localStorage`).
/// Automatically zeroizes all imported cookie values and `localStorage` entries on drop.
#[derive(Clone)]
pub struct FullBrowserImportReport {
    pub cookies_report: ChromeImportReport,
    pub local_storage: LocalStorageMap,
    pub local_storage_origins_count: usize,
    pub local_storage_entries_count: usize,
}

impl std::fmt::Debug for FullBrowserImportReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FullBrowserImportReport")
            .field("cookies_report", &self.cookies_report)
            .field("local_storage_origins_count", &self.local_storage_origins_count)
            .field("local_storage_entries_count", &self.local_storage_entries_count)
            .finish()
    }
}

impl Zeroize for FullBrowserImportReport {
    fn zeroize(&mut self) {
        self.cookies_report.zeroize();
        for (_origin, kv) in &mut self.local_storage {
            for (_k, v) in kv.iter_mut() {
                v.zeroize();
            }
            kv.clear();
        }
        self.local_storage.clear();
        self.local_storage_origins_count.zeroize();
        self.local_storage_entries_count.zeroize();
    }
}

impl Drop for FullBrowserImportReport {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for FullBrowserImportReport {}

fn app_bound_v20_guidance_message(count: usize) -> String {
    format!(
        "Detected {count} Chrome 127+ App-Bound Encrypted (v20) cookie(s) which Windows restricts to the Chrome executable and cannot be decrypted offline. Connect the Fabushi Chrome Extension Bridge to reuse live Chrome login sessions without offline cookie decryption."
    )
}

fn empty_import_report(probe: ChromeImportProbe) -> ChromeImportReport {
    ChromeImportReport {
        cookies: Vec::new(),
        probe,
        imported_count: 0,
        skipped_encrypted_count: 0,
        skipped_expired_count: 0,
        used_key_provider: false,
        skipped_app_bound_v20_count: 0,
        diagnostic_guidance: None,
    }
}

pub fn import_cookies_from_chrome_sqlite(
    db_path: &Path,
    key_provider: &dyn ChromeKeyProvider,
    options: &ChromeImportOptions,
) -> Result<ChromeImportReport, BotBrowserError> {
    let inferred = infer_browser_id_from_cookie_path(db_path);
    import_cookies_from_chromium_profile_opt(inferred, db_path, key_provider, options)
}

/// Imports cookies from a Chromium-family `Cookies` SQLite DB using explicit `browser_id`
/// (`chrome`, `arc`, `brave`, `edge`, `vivaldi`, `dia`, `comet`, `opera`, `chromium`) for OS
/// Keychain / Secret Service / Windows DPAPI lookup.
pub fn import_cookies_from_chromium_profile(
    browser_id: &str,
    db_path: &Path,
    key_provider: &dyn ChromeKeyProvider,
    options: &ChromeImportOptions,
) -> Result<ChromeImportReport, BotBrowserError> {
    let trimmed = browser_id.trim();
    let id_opt = (!trimmed.is_empty())
        .then_some(trimmed)
        .or_else(|| infer_browser_id_from_cookie_path(db_path));
    import_cookies_from_chromium_profile_opt(id_opt, db_path, key_provider, options)
}

fn import_cookies_from_chromium_profile_opt(
    browser_id: Option<&str>,
    db_path: &Path,
    key_provider: &dyn ChromeKeyProvider,
    options: &ChromeImportOptions,
) -> Result<ChromeImportReport, BotBrowserError> {
    let probe = probe_chrome_cookies_at(db_path);
    match &probe {
        ChromeImportProbe::Available { .. } => {}
        ChromeImportProbe::PermissionDeniedTcc { guidance, .. } => {
            return Err(BotBrowserError::PermissionDenied(guidance.clone()));
        }
        ChromeImportProbe::NotFound => {
            return Ok(empty_import_report(probe));
        }
    }

    let tmp_dir = TempDir::new()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp_dir.path(), fs::Permissions::from_mode(0o700))?;
    }

    let copied_db = tmp_dir.path().join("Cookies");
    fs::copy(db_path, &copied_db)?;
    for suffix in ["-wal", "-shm"] {
        let side_src = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        if side_src.is_file() {
            let side_dst = tmp_dir.path().join(format!("Cookies{suffix}"));
            let _ = fs::copy(&side_src, &side_dst);
        }
    }

    let conn = Connection::open_with_flags(
        &copied_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| {
        BotBrowserError::CookieImport(format!("failed opening Chrome Cookies sqlite: {e}"))
    })?;

    let meta_version: i64 = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);

    let mut stmt = conn
        .prepare(
            "SELECT host_key, name, value, encrypted_value, path, expires_utc, is_secure, is_httponly, samesite
             FROM cookies",
        )
        .map_err(|e| {
            BotBrowserError::CookieImport(format!("failed querying Chrome cookies table: {e}"))
        })?;

    let rows = stmt
        .query_map([], |row| {
            Ok(ChromeCookieRow {
                host_key: row.get(0)?,
                name: row.get(1)?,
                value: row.get(2)?,
                encrypted_value: row.get(3)?,
                path: row.get(4)?,
                expires_utc: row.get(5)?,
                is_secure: row.get::<_, i64>(6)? != 0,
                is_httponly: row.get::<_, i64>(7)? != 0,
                samesite: row.get(8)?,
            })
        })
        .map_err(|e| {
            BotBrowserError::CookieImport(format!("failed reading Chrome cookies rows: {e}"))
        })?;

    let normalized_filter = normalize_domain_filter(options.domain_filter.as_deref());
    let local_state_path = resolve_chromium_local_state_path(db_path);
    let now_unix_secs = Utc::now().timestamp();

    // Cached keys (populated lazily on first encrypted cookie).
    let mut windows_gcm_checked = false;
    let mut cached_windows_gcm_key: Option<Zeroizing<[u8; 32]>> = None;
    let mut cached_pw: Option<Zeroizing<String>> = None;
    let mut cached_aes_key_macos: Option<Zeroizing<[u8; 16]>> = None;
    let mut cached_aes_key_linux: Option<Zeroizing<[u8; 16]>> = None;
    let mut cached_peanuts_key: Option<Zeroizing<[u8; 16]>> = None;
    let mut used_key_provider = false;
    let mut skipped_encrypted_count = 0usize;
    let mut skipped_app_bound_v20_count = 0usize;
    let mut skipped_expired_count = 0usize;
    let mut cookies = Vec::new();

    for row_res in rows {
        let row = row_res.map_err(|e| {
            BotBrowserError::CookieImport(format!("failed decoding Chrome cookie row: {e}"))
        })?;

        if !host_matches_domain_filter(&row.host_key, normalized_filter.as_ref()) {
            continue;
        }

        let expires = convert_chrome_expires_utc(row.expires_utc);
        if !options.include_expired && expires.is_some_and(|e| e <= now_unix_secs) {
            skipped_expired_count += 1;
            continue;
        }

        let resolved_value: Zeroizing<String> = if !row.value.is_empty() {
            Zeroizing::new(row.value)
        } else if row.encrypted_value.starts_with(b"v20") {
            skipped_app_bound_v20_count += 1;
            skipped_encrypted_count += 1;
            if !options.skip_undecryptable {
                return Err(BotBrowserError::CookieImport(app_bound_v20_guidance_message(
                    skipped_app_bound_v20_count,
                )));
            }
            continue;
        } else if row.encrypted_value.starts_with(b"v10") || row.encrypted_value.starts_with(b"v11")
        {
            let tag = &row.encrypted_value[..3];
            let payload = &row.encrypted_value[3..];

            if !windows_gcm_checked {
                windows_gcm_checked = true;
                match key_provider.windows_aes_gcm_key(local_state_path.as_deref()) {
                    Ok(Some(key32)) => {
                        used_key_provider = true;
                        cached_windows_gcm_key = Some(key32);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        if cfg!(windows) {
                            if options.skip_undecryptable {
                                skipped_encrypted_count += 1;
                                continue;
                            }
                            return Err(e);
                        }
                    }
                }
            }

            if let Some(ref gcm_key) = cached_windows_gcm_key {
                match decrypt_chrome_aes_gcm_cookie(gcm_key, payload, &row.host_key, meta_version) {
                    Ok(plain) => plain,
                    Err(e) => {
                        if options.skip_undecryptable {
                            skipped_encrypted_count += 1;
                            continue;
                        }
                        return Err(e);
                    }
                }
            } else {
                // Linux `v10` uses Chromium's hardcoded "peanuts" password with 1 PBKDF2 iteration
                // when system fallback is allowed; try that first on Linux before querying keyring.
                let mut decrypted: Option<Zeroizing<String>> = None;
                if cfg!(target_os = "linux")
                    && tag == b"v10"
                    && key_provider.allows_linux_peanuts_fallback()
                {
                    let peanuts_key = cached_peanuts_key.get_or_insert_with(|| {
                        derive_chrome_pbkdf2_key(
                            CHROME_LINUX_PEANUTS_PASSWORD,
                            CHROME_PBKDF2_ITERATIONS_LINUX,
                        )
                    });
                    if let Ok(plain) =
                        decrypt_chrome_v10_cookie(peanuts_key, payload, &row.host_key, meta_version)
                    {
                        decrypted = Some(plain);
                    }
                }

                if let Some(plain) = decrypted {
                    plain
                } else {
                    let pw = match cached_pw.as_ref() {
                        Some(p) => p,
                        None => match key_provider.safe_storage_password_for_browser(browser_id) {
                            Ok(p) => {
                                used_key_provider = true;
                                cached_pw.insert(p)
                            }
                            Err(e) => {
                                if options.skip_undecryptable {
                                    skipped_encrypted_count += 1;
                                    continue;
                                }
                                return Err(e);
                            }
                        },
                    };

                    let (primary_iter, secondary_iter) = if cfg!(target_os = "linux") {
                        (CHROME_PBKDF2_ITERATIONS_LINUX, CHROME_PBKDF2_ITERATIONS_MACOS)
                    } else {
                        (CHROME_PBKDF2_ITERATIONS_MACOS, CHROME_PBKDF2_ITERATIONS_LINUX)
                    };
                    let primary_key = if primary_iter == CHROME_PBKDF2_ITERATIONS_LINUX {
                        cached_aes_key_linux
                            .get_or_insert_with(|| derive_chrome_pbkdf2_key(pw, primary_iter))
                    } else {
                        cached_aes_key_macos
                            .get_or_insert_with(|| derive_chrome_pbkdf2_key(pw, primary_iter))
                    };
                    match decrypt_chrome_v10_cookie(primary_key, payload, &row.host_key, meta_version)
                    {
                        Ok(plain) => plain,
                        Err(primary_err) => {
                            let secondary_key = if secondary_iter == CHROME_PBKDF2_ITERATIONS_LINUX {
                                cached_aes_key_linux.get_or_insert_with(|| {
                                    derive_chrome_pbkdf2_key(pw, secondary_iter)
                                })
                            } else {
                                cached_aes_key_macos.get_or_insert_with(|| {
                                    derive_chrome_pbkdf2_key(pw, secondary_iter)
                                })
                            };
                            match decrypt_chrome_v10_cookie(
                                secondary_key,
                                payload,
                                &row.host_key,
                                meta_version,
                            ) {
                                Ok(plain) => plain,
                                Err(_) => {
                                    if options.skip_undecryptable {
                                        skipped_encrypted_count += 1;
                                        continue;
                                    }
                                    return Err(primary_err);
                                }
                            }
                        }
                    }
                }
            }
        } else if !row.encrypted_value.is_empty() {
            match String::from_utf8(row.encrypted_value) {
                Ok(s) => Zeroizing::new(s),
                Err(_) if options.skip_undecryptable => {
                    skipped_encrypted_count += 1;
                    continue;
                }
                Err(_) => {
                    return Err(BotBrowserError::CookieImport(format!(
                        "undecryptable non-v10 cookie payload for '{}'",
                        row.name
                    )));
                }
            }
        } else {
            Zeroizing::new(String::new())
        };

        let same_site = match row.samesite {
            0 => Some(SameSitePolicy::None),
            1 => Some(SameSitePolicy::Lax),
            2 => Some(SameSitePolicy::Strict),
            _ => None,
        };

        let mut cookie = BrowserCookie {
            name: row.name,
            value: resolved_value.to_string(),
            domain: row.host_key.clone(),
            path: row.path,
            secure: row.is_secure,
            http_only: row.is_httponly,
            same_site,
            expires,
            host_only: !row.host_key.starts_with('.'),
            session: expires.is_none(),
        };
        validate_and_normalize_cookie(&mut cookie)?;
        cookies.push(cookie);
    }

    let imported_count = cookies.len();
    let diagnostic_guidance = (skipped_app_bound_v20_count > 0)
        .then(|| app_bound_v20_guidance_message(skipped_app_bound_v20_count));
    Ok(ChromeImportReport {
        cookies,
        probe,
        imported_count,
        skipped_encrypted_count,
        skipped_expired_count,
        used_key_provider,
        skipped_app_bound_v20_count,
        diagnostic_guidance,
    })
}

/// Read-only import of Firefox (`moz_cookies`) cookies from `cookies.sqlite` via an isolated temp
/// copy so live Firefox profiles are never locked or mutated.
pub fn import_cookies_from_firefox_sqlite(
    db_path: &Path,
    options: &ChromeImportOptions,
) -> Result<ChromeImportReport, BotBrowserError> {
    let probe = probe_chrome_cookies_at(db_path);
    match &probe {
        ChromeImportProbe::Available { .. } => {}
        ChromeImportProbe::PermissionDeniedTcc { guidance, .. } => {
            return Err(BotBrowserError::PermissionDenied(guidance.clone()));
        }
        ChromeImportProbe::NotFound => {
            return Ok(empty_import_report(probe));
        }
    }

    let tmp_dir = TempDir::new()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp_dir.path(), fs::Permissions::from_mode(0o700))?;
    }
    let copied_db = tmp_dir.path().join("cookies.sqlite");
    fs::copy(db_path, &copied_db)?;
    for suffix in ["-wal", "-shm"] {
        let side_src = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        if side_src.is_file() {
            let side_dst = tmp_dir.path().join(format!("cookies.sqlite{suffix}"));
            let _ = fs::copy(&side_src, &side_dst);
        }
    }

    let conn = Connection::open_with_flags(
        &copied_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| {
        BotBrowserError::CookieImport(format!("failed opening Firefox cookies.sqlite: {e}"))
    })?;

    let mut has_samesite = false;
    if let Ok(mut info_stmt) = conn.prepare("PRAGMA table_info(moz_cookies)") {
        if let Ok(cols) = info_stmt.query_map([], |r| r.get::<_, String>(1)) {
            for col in cols.flatten() {
                if col.eq_ignore_ascii_case("sameSite") {
                    has_samesite = true;
                    break;
                }
            }
        }
    }

    let sql = if has_samesite {
        "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, COALESCE(sameSite, -1) FROM moz_cookies"
    } else {
        "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, -1 FROM moz_cookies"
    };

    let mut stmt = conn.prepare(sql).map_err(|e| {
        BotBrowserError::CookieImport(format!("failed querying Firefox moz_cookies table: {e}"))
    })?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)? != 0,
                row.get::<_, i64>(6)? != 0,
                row.get::<_, i64>(7)?,
            ))
        })
        .map_err(|e| {
            BotBrowserError::CookieImport(format!("failed reading Firefox moz_cookies rows: {e}"))
        })?;

    let normalized_filter = normalize_domain_filter(options.domain_filter.as_deref());
    let now_unix_secs = Utc::now().timestamp();
    let mut skipped_expired_count = 0usize;
    let mut cookies = Vec::new();

    for row_res in rows {
        let (host, name, value, path, raw_expiry, is_secure, is_httponly, samesite) =
            row_res.map_err(|e| {
                BotBrowserError::CookieImport(format!("failed decoding Firefox cookie row: {e}"))
            })?;
        if !host_matches_domain_filter(&host, normalized_filter.as_ref()) {
            continue;
        }
        let expires = if raw_expiry <= 0 {
            None
        } else if raw_expiry > 10_000_000_000 {
            Some(raw_expiry / 1_000)
        } else {
            Some(raw_expiry)
        };
        if !options.include_expired && expires.is_some_and(|e| e <= now_unix_secs) {
            skipped_expired_count += 1;
            continue;
        }
        let same_site = match samesite {
            0 => Some(SameSitePolicy::None),
            1 => Some(SameSitePolicy::Lax),
            2 => Some(SameSitePolicy::Strict),
            _ => None,
        };
        let mut cookie = BrowserCookie {
            name,
            value,
            domain: host.clone(),
            path,
            secure: is_secure,
            http_only: is_httponly,
            same_site,
            expires,
            host_only: !host.starts_with('.'),
            session: expires.is_none(),
        };
        if validate_and_normalize_cookie(&mut cookie).is_ok() {
            cookies.push(cookie);
        }
    }

    let imported_count = cookies.len();
    Ok(ChromeImportReport {
        cookies,
        probe,
        imported_count,
        skipped_encrypted_count: 0,
        skipped_expired_count,
        used_key_provider: false,
        skipped_app_bound_v20_count: 0,
        diagnostic_guidance: None,
    })
}

/// Imports both cookies (Chromium or Firefox) and Chromium `Local Storage/leveldb` entries from a
/// detected external browser profile without mutating or locking the source profile.
pub fn import_browser_profile_full(
    browser_id: &str,
    engine: ExternalBrowserEngine,
    profile_dir: &Path,
    cookies_db: Option<&Path>,
    key_provider: &dyn ChromeKeyProvider,
    options: &ChromeImportOptions,
) -> Result<FullBrowserImportReport, BotBrowserError> {
    let cookies_report = match (engine, cookies_db) {
        (ExternalBrowserEngine::Chromium, Some(db)) => {
            import_cookies_from_chromium_profile(browser_id, db, key_provider, options)?
        }
        (ExternalBrowserEngine::Firefox, Some(db)) => {
            import_cookies_from_firefox_sqlite(db, options)?
        }
        _ => empty_import_report(ChromeImportProbe::NotFound),
    };

    let local_storage = if engine == ExternalBrowserEngine::Chromium {
        import_local_storage_from_chromium_profile(profile_dir, options.domain_filter.as_deref())
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let local_storage_origins_count = local_storage.len();
    let local_storage_entries_count = local_storage.values().map(BTreeMap::len).sum();

    Ok(FullBrowserImportReport {
        cookies_report,
        local_storage,
        local_storage_origins_count,
        local_storage_entries_count,
    })
}

fn normalize_domain_filter(filter: Option<&str>) -> Option<(String, String)> {
    filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|f| {
            let norm = f.trim_start_matches('.').to_ascii_lowercase();
            let dot = format!(".{norm}");
            (norm, dot)
        })
}

fn host_matches_domain_filter(host: &str, filter: Option<&(String, String)>) -> bool {
    let Some((norm_filter, dot_filter)) = filter else {
        return true;
    };
    let norm_host = host.trim().trim_start_matches('.').to_ascii_lowercase();
    norm_host == *norm_filter || norm_host.ends_with(dot_filter.as_str())
}

fn derive_chrome_pbkdf2_key(password: &str, iterations: u32) -> Zeroizing<[u8; 16]> {
    let mut derived = Zeroizing::new([0u8; 16]);
    pbkdf2_hmac::<Sha1>(
        password.as_bytes(),
        CHROME_PBKDF2_SALT,
        iterations,
        &mut *derived,
    );
    derived
}

fn strip_v24_host_hash_and_decode<'a>(
    mut payload: &'a [u8],
    host_key: &str,
    meta_version: i64,
) -> Result<Zeroizing<String>, BotBrowserError> {
    if meta_version >= 24 && payload.len() >= 32 {
        let host_hash = Sha256::digest(host_key.as_bytes());
        if payload[..32] == host_hash[..] {
            payload = &payload[32..];
        }
    }
    let decoded = std::str::from_utf8(payload).map_err(|_| {
        BotBrowserError::Crypto("decrypted Chrome cookie value is not valid UTF-8".to_string())
    })?;
    Ok(Zeroizing::new(decoded.to_string()))
}

fn decrypt_chrome_aes_gcm_cookie(
    aes_key: &[u8; 32],
    payload: &[u8],
    host_key: &str,
    meta_version: i64,
) -> Result<Zeroizing<String>, BotBrowserError> {
    // 12-byte nonce + ciphertext + 16-byte GCM tag.
    if payload.len() < 12 + 16 {
        return Err(BotBrowserError::Crypto(
            "invalid Windows Chrome AES-256-GCM cookie payload length".to_string(),
        ));
    }
    let (nonce_bytes, ct_and_tag) = payload.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(aes_key).map_err(|e| {
        BotBrowserError::Crypto(format!("failed initializing AES-256-GCM cipher: {e}"))
    })?;
    let plain = Zeroizing::new(
        cipher
            .decrypt(GcmNonce::from_slice(nonce_bytes), ct_and_tag)
            .map_err(|_| {
                BotBrowserError::Crypto(
                    "AES-256-GCM authentication failed decrypting Windows Chrome cookie".to_string(),
                )
            })?,
    );
    strip_v24_host_hash_and_decode(&plain, host_key, meta_version)
}

struct ChromeCookieRow {
    host_key: String,
    name: String,
    value: String,
    encrypted_value: Vec<u8>,
    path: String,
    expires_utc: i64,
    is_secure: bool,
    is_httponly: bool,
    samesite: i64,
}

fn convert_chrome_expires_utc(expires_utc: i64) -> Option<i64> {
    if expires_utc <= 0 {
        return None;
    }
    if expires_utc > 10_000_000_000_000 {
        let unix_secs = (expires_utc / 1_000_000) - WEBKIT_UNIX_EPOCH_OFFSET_SECS;
        if unix_secs <= 0 {
            None
        } else {
            Some(unix_secs)
        }
    } else {
        Some(expires_utc)
    }
}

fn decrypt_chrome_v10_cookie(
    aes_key: &[u8; 16],
    ciphertext: &[u8],
    host_key: &str,
    meta_version: i64,
) -> Result<Zeroizing<String>, BotBrowserError> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return Err(BotBrowserError::Crypto(
            "invalid Chrome v10 cookie ciphertext block length".to_string(),
        ));
    }

    let mut buf = Zeroizing::new(ciphertext.to_vec());
    let mut dec = cbc::Decryptor::<Aes128>::new_from_slices(aes_key, &CHROME_V10_IV).map_err(|e| {
        BotBrowserError::Crypto(format!("failed initializing AES-128-CBC decryptor: {e}"))
    })?;
    for chunk in buf.chunks_exact_mut(16) {
        dec.decrypt_block_mut(GenericArray::from_mut_slice(chunk));
    }

    let pad_len = *buf.last().unwrap_or(&0) as usize;
    if pad_len == 0 || pad_len > 16 || pad_len > buf.len() {
        return Err(BotBrowserError::Crypto(
            "invalid PKCS#7 padding in decrypted Chrome cookie".to_string(),
        ));
    }
    let unpadded_len = buf.len() - pad_len;
    if !buf[unpadded_len..].iter().all(|&b| b as usize == pad_len) {
        return Err(BotBrowserError::Crypto(
            "corrupted PKCS#7 padding in decrypted Chrome cookie".to_string(),
        ));
    }
    buf.truncate(unpadded_len);

    strip_v24_host_hash_and_decode(&buf, host_key, meta_version)
}

// ============================================================================
// Read-Only Chromium `Local Storage/leveldb` Reader (zero external LevelDB deps)
// ============================================================================

const LEVELDB_TABLE_MAGIC: [u8; 8] = [0x57, 0xfb, 0x80, 0x8b, 0x24, 0x75, 0x47, 0xdb];
const LEVELDB_LOG_BLOCK_SIZE: usize = 32_768;
const MAX_LEVELDB_FILES: usize = 256;
const MAX_LEVELDB_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LEVELDB_BLOCK_BYTES: usize = 8 * 1024 * 1024;
const MAX_LOCAL_STORAGE_ENTRIES: usize = 10_000;
const MAX_LOCAL_STORAGE_VALUE_BYTES: usize = 256 * 1024;

/// Read-only extractor for Chromium `<profile_dir>/Local Storage/leveldb` (`.ldb`/`.sst` + `.log`),
/// decoding `http(s)` origin key-value pairs so SPA tokens (Notion/Linear/Slack/ChatGPT) migrate
/// cleanly alongside cookies without locking or modifying the running source browser.
pub fn import_local_storage_from_chromium_profile(
    profile_dir: &Path,
    domain_filter: Option<&str>,
) -> Result<LocalStorageMap, BotBrowserError> {
    let leveldb_dir = if profile_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("leveldb"))
    {
        profile_dir.to_path_buf()
    } else {
        profile_dir.join("Local Storage").join("leveldb")
    };
    if !leveldb_dir.is_dir() {
        return Ok(BTreeMap::new());
    }

    let filter = normalize_domain_filter(domain_filter);
    let mut ldb_files = Vec::new();
    let mut log_files = Vec::new();
    let entries = fs::read_dir(&leveldb_dir).map_err(|e| {
        if e.kind() == ErrorKind::PermissionDenied {
            BotBrowserError::PermissionDenied(format!(
                "permission denied reading Chromium Local Storage at {}",
                leveldb_dir.display()
            ))
        } else {
            BotBrowserError::Io(e.to_string())
        }
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_LEVELDB_FILE_BYTES {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("ldb") | Some("sst") => ldb_files.push(path),
            Some("log") => log_files.push(path),
            _ => {}
        }
    }
    ldb_files.sort();
    log_files.sort();

    // Track latest sequence per (canonical_origin, storage_key) -> (seq, is_put, value).
    let mut latest: BTreeMap<(String, String), (u64, bool, Option<Zeroizing<String>>)> =
        BTreeMap::new();
    let mut scanned = 0usize;

    for path in ldb_files.into_iter().take(MAX_LEVELDB_FILES) {
        scanned += 1;
        if let Ok(bytes) = fs::read(&path) {
            let buf = Zeroizing::new(bytes);
            parse_leveldb_table_local_storage(&buf, filter.as_ref(), &mut latest);
        }
    }
    for path in log_files
        .into_iter()
        .take(MAX_LEVELDB_FILES.saturating_sub(scanned))
    {
        if let Ok(bytes) = fs::read(&path) {
            let buf = Zeroizing::new(bytes);
            parse_leveldb_log_local_storage(&buf, filter.as_ref(), &mut latest);
        }
    }

    let mut out: LocalStorageMap = BTreeMap::new();
    let mut total_entries = 0usize;
    for ((origin, key), (_seq, is_put, maybe_val)) in latest {
        if total_entries >= MAX_LOCAL_STORAGE_ENTRIES {
            break;
        }
        if is_put {
            if let Some(val) = maybe_val {
                out.entry(origin).or_default().insert(key, val.to_string());
                total_entries += 1;
            }
        }
    }
    Ok(out)
}

fn read_varint64(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift <= 63 {
        let byte = buf[*pos];
        *pos += 1;
        result |= ((byte & 0x7f) as u64) << shift;
        if (byte & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

fn snappy_decompress_bounded(input: &[u8], max_out: usize) -> Option<Zeroizing<Vec<u8>>> {
    let mut pos = 0usize;
    let uncompressed_len = usize::try_from(read_varint64(input, &mut pos)?).ok()?;
    if uncompressed_len > max_out {
        return None;
    }
    let mut out = Zeroizing::new(Vec::with_capacity(uncompressed_len.min(65_536)));
    while pos < input.len() {
        let tag = input[pos];
        pos += 1;
        match tag & 0x03 {
            0 => {
                let len_code = (tag >> 2) as usize;
                let lit_len = if len_code < 60 {
                    len_code + 1
                } else {
                    let extra = len_code - 59;
                    if extra == 0 || extra > 4 || pos + extra > input.len() {
                        return None;
                    }
                    let mut n = 0usize;
                    for i in 0..extra {
                        n |= (input[pos + i] as usize) << (i * 8);
                    }
                    pos += extra;
                    n.checked_add(1)?
                };
                if pos.checked_add(lit_len)? > input.len()
                    || out.len().checked_add(lit_len)? > uncompressed_len
                {
                    return None;
                }
                out.extend_from_slice(&input[pos..pos + lit_len]);
                pos += lit_len;
            }
            1 => {
                if pos >= input.len() {
                    return None;
                }
                let copy_len = (((tag >> 2) & 0x07) as usize) + 4;
                let offset = (((tag as usize) & 0xe0) << 3) | (input[pos] as usize);
                pos += 1;
                snappy_copy_from_output(&mut out, offset, copy_len, uncompressed_len)?;
            }
            2 => {
                if pos + 2 > input.len() {
                    return None;
                }
                let copy_len = ((tag >> 2) as usize) + 1;
                let offset = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
                pos += 2;
                snappy_copy_from_output(&mut out, offset, copy_len, uncompressed_len)?;
            }
            3 => {
                if pos + 4 > input.len() {
                    return None;
                }
                let copy_len = ((tag >> 2) as usize) + 1;
                let offset = u32::from_le_bytes([
                    input[pos],
                    input[pos + 1],
                    input[pos + 2],
                    input[pos + 3],
                ]) as usize;
                pos += 4;
                snappy_copy_from_output(&mut out, offset, copy_len, uncompressed_len)?;
            }
            _ => unreachable!(),
        }
    }
    if out.len() == uncompressed_len {
        Some(out)
    } else {
        None
    }
}

fn snappy_copy_from_output(
    out: &mut Vec<u8>,
    offset: usize,
    copy_len: usize,
    max_len: usize,
) -> Option<()> {
    if offset == 0 || offset > out.len() || out.len().checked_add(copy_len)? > max_len {
        return None;
    }
    for _ in 0..copy_len {
        let b = out[out.len() - offset];
        out.push(b);
    }
    Some(())
}

fn read_leveldb_block(file: &[u8], offset: u64, size: u64) -> Option<Zeroizing<Vec<u8>>> {
    let off = usize::try_from(offset).ok()?;
    let sz = usize::try_from(size).ok()?;
    if sz > MAX_LEVELDB_BLOCK_BYTES || off.checked_add(sz)?.checked_add(5)? > file.len() {
        return None;
    }
    let raw = &file[off..off + sz];
    let compression = file[off + sz];
    match compression {
        0 => Some(Zeroizing::new(raw.to_vec())),
        1 => snappy_decompress_bounded(raw, MAX_LEVELDB_BLOCK_BYTES),
        _ => None,
    }
}

fn iter_leveldb_block_entries<F>(block: &[u8], mut on_entry: F)
where
    F: FnMut(&[u8], &[u8]),
{
    if block.len() < 4 {
        return;
    }
    let num_restarts = u32::from_le_bytes([
        block[block.len() - 4],
        block[block.len() - 3],
        block[block.len() - 2],
        block[block.len() - 1],
    ]) as usize;
    let Some(restarts_bytes) = num_restarts.checked_mul(4).and_then(|n| n.checked_add(4)) else {
        return;
    };
    if restarts_bytes > block.len() {
        return;
    }
    let limit = block.len() - restarts_bytes;
    let mut pos = 0usize;
    let mut prev_key = Zeroizing::new(Vec::new());

    while pos < limit {
        let Some(shared) = read_varint64(block, &mut pos).and_then(|v| usize::try_from(v).ok())
        else {
            break;
        };
        let Some(non_shared) =
            read_varint64(block, &mut pos).and_then(|v| usize::try_from(v).ok())
        else {
            break;
        };
        let Some(val_len) = read_varint64(block, &mut pos).and_then(|v| usize::try_from(v).ok())
        else {
            break;
        };
        if shared > prev_key.len()
            || pos.checked_add(non_shared).and_then(|p| p.checked_add(val_len))
                .is_none_or(|end| end > limit)
        {
            break;
        }
        prev_key.truncate(shared);
        prev_key.extend_from_slice(&block[pos..pos + non_shared]);
        pos += non_shared;
        let val = &block[pos..pos + val_len];
        pos += val_len;
        on_entry(&prev_key, val);
    }
}

fn parse_leveldb_table_local_storage(
    file: &[u8],
    filter: Option<&(String, String)>,
    latest: &mut BTreeMap<(String, String), (u64, bool, Option<Zeroizing<String>>)>,
) {
    if file.len() < 48 || file[file.len() - 8..] != LEVELDB_TABLE_MAGIC {
        return;
    }
    let footer = &file[file.len() - 48..file.len() - 8];
    let mut fpos = 0usize;
    // Skip metaindex BlockHandle (offset, size), then read index BlockHandle.
    if read_varint64(footer, &mut fpos).is_none() || read_varint64(footer, &mut fpos).is_none() {
        return;
    }
    let Some(index_off) = read_varint64(footer, &mut fpos) else {
        return;
    };
    let Some(index_sz) = read_varint64(footer, &mut fpos) else {
        return;
    };
    let Some(index_block) = read_leveldb_block(file, index_off, index_sz) else {
        return;
    };

    let mut data_handles = Vec::new();
    iter_leveldb_block_entries(&index_block, |_k, handle_bytes| {
        let mut hpos = 0usize;
        if let (Some(off), Some(sz)) = (
            read_varint64(handle_bytes, &mut hpos),
            read_varint64(handle_bytes, &mut hpos),
        ) {
            data_handles.push((off, sz));
        }
    });

    for (off, sz) in data_handles {
        let Some(data_block) = read_leveldb_block(file, off, sz) else {
            continue;
        };
        iter_leveldb_block_entries(&data_block, |internal_key, val| {
            if internal_key.len() < 8 {
                return;
            }
            let user_key = &internal_key[..internal_key.len() - 8];
            let trailer = u64::from_le_bytes(
                internal_key[internal_key.len() - 8..]
                    .try_into()
                    .unwrap_or([0u8; 8]),
            );
            let value_type = (trailer & 0xff) as u8;
            let seq = trailer >> 8;
            ingest_chromium_ls_record(user_key, val, seq, value_type == 1, filter, latest);
        });
    }
}

fn parse_leveldb_log_local_storage(
    file: &[u8],
    filter: Option<&(String, String)>,
    latest: &mut BTreeMap<(String, String), (u64, bool, Option<Zeroizing<String>>)>,
) {
    let mut block_start = 0usize;
    let mut frag = Zeroizing::new(Vec::new());
    let mut in_frag = false;

    while block_start < file.len() {
        let block_end = (block_start + LEVELDB_LOG_BLOCK_SIZE).min(file.len());
        let mut pos = block_start;
        while pos + 7 <= block_end {
            let len = u16::from_le_bytes([file[pos + 4], file[pos + 5]]) as usize;
            let rec_type = file[pos + 6];
            pos += 7;
            if rec_type == 0 && len == 0 {
                break;
            }
            if pos + len > block_end {
                in_frag = false;
                frag.clear();
                break;
            }
            let slice = &file[pos..pos + len];
            pos += len;
            match rec_type {
                1 => {
                    in_frag = false;
                    frag.clear();
                    parse_leveldb_write_batch(slice, filter, latest);
                }
                2 => {
                    frag.clear();
                    if slice.len() <= MAX_LEVELDB_BLOCK_BYTES {
                        frag.extend_from_slice(slice);
                        in_frag = true;
                    } else {
                        in_frag = false;
                    }
                }
                3 if in_frag => {
                    if frag.len().saturating_add(slice.len()) <= MAX_LEVELDB_BLOCK_BYTES {
                        frag.extend_from_slice(slice);
                    } else {
                        in_frag = false;
                        frag.clear();
                    }
                }
                4 if in_frag => {
                    if frag.len().saturating_add(slice.len()) <= MAX_LEVELDB_BLOCK_BYTES {
                        frag.extend_from_slice(slice);
                        parse_leveldb_write_batch(&frag, filter, latest);
                    }
                    in_frag = false;
                    frag.clear();
                }
                _ => {
                    in_frag = false;
                    frag.clear();
                }
            }
        }
        block_start += LEVELDB_LOG_BLOCK_SIZE;
    }
}

fn parse_leveldb_write_batch(
    batch: &[u8],
    filter: Option<&(String, String)>,
    latest: &mut BTreeMap<(String, String), (u64, bool, Option<Zeroizing<String>>)>,
) {
    if batch.len() < 12 {
        return;
    }
    let base_seq = u64::from_le_bytes(batch[0..8].try_into().unwrap_or([0u8; 8]));
    let count = u32::from_le_bytes(batch[8..12].try_into().unwrap_or([0u8; 4]));
    let mut pos = 12usize;
    for idx in 0..count {
        if pos >= batch.len() {
            break;
        }
        let tag = batch[pos];
        pos += 1;
        let Some(klen) = read_varint64(batch, &mut pos).and_then(|v| usize::try_from(v).ok()) else {
            break;
        };
        if pos.checked_add(klen).is_none_or(|e| e > batch.len()) {
            break;
        }
        let user_key = &batch[pos..pos + klen];
        pos += klen;
        let seq = base_seq.saturating_add(idx as u64);
        match tag {
            1 => {
                let Some(vlen) =
                    read_varint64(batch, &mut pos).and_then(|v| usize::try_from(v).ok())
                else {
                    break;
                };
                if pos.checked_add(vlen).is_none_or(|e| e > batch.len()) {
                    break;
                }
                let val = &batch[pos..pos + vlen];
                pos += vlen;
                ingest_chromium_ls_record(user_key, val, seq, true, filter, latest);
            }
            0 => {
                ingest_chromium_ls_record(user_key, &[], seq, false, filter, latest);
            }
            _ => break,
        }
    }
}

fn decode_chromium_dom_string(raw: &[u8]) -> Option<Zeroizing<String>> {
    if raw.is_empty() || raw.len() > MAX_LOCAL_STORAGE_VALUE_BYTES {
        return None;
    }
    match raw[0] {
        0x01 => {
            // 8-bit Latin-1 / ISO-8859-1 encoding used by Chromium LocalStorageImpl.
            let decoded: String = raw[1..].iter().map(|&b| char::from(b)).collect();
            Some(Zeroizing::new(decoded))
        }
        0x00 => {
            // UTF-16LE encoding used by Chromium LocalStorageImpl.
            let body = &raw[1..];
            if body.len() % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = body
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let decoded = String::from_utf16(&units).ok()?;
            Some(Zeroizing::new(decoded))
        }
        _ => std::str::from_utf8(raw)
            .ok()
            .map(|s| Zeroizing::new(s.to_string())),
    }
}

fn ingest_chromium_ls_record(
    user_key: &[u8],
    val_bytes: &[u8],
    seq: u64,
    is_put: bool,
    filter: Option<&(String, String)>,
    latest: &mut BTreeMap<(String, String), (u64, bool, Option<Zeroizing<String>>)>,
) {
    if !(user_key.starts_with(b"_http://") || user_key.starts_with(b"_https://")) {
        return;
    }
    let Some(nul_rel) = user_key[1..].iter().position(|&b| b == 0) else {
        return;
    };
    let origin_bytes = &user_key[1..1 + nul_rel];
    let key_encoded = &user_key[1 + nul_rel + 1..];
    if key_encoded.is_empty() {
        return;
    }
    let Ok(origin_raw) = std::str::from_utf8(origin_bytes) else {
        return;
    };
    let Ok(origin) = NormalizedOrigin::parse(origin_raw) else {
        return;
    };
    if !host_matches_domain_filter(origin.host(), filter) {
        return;
    }
    let Some(decoded_key) = decode_chromium_dom_string(key_encoded) else {
        return;
    };
    if decoded_key.is_empty() {
        return;
    }
    let decoded_val = if is_put {
        if val_bytes.is_empty() {
            Some(Zeroizing::new(String::new()))
        } else {
            let Some(v) = decode_chromium_dom_string(val_bytes) else {
                return;
            };
            Some(v)
        }
    } else {
        None
    };

    let map_key = (origin.as_str().to_string(), decoded_key.to_string());
    if let Some(existing) = latest.get(&map_key) {
        if existing.0 > seq {
            return;
        }
    } else if latest.len() >= MAX_LOCAL_STORAGE_ENTRIES * 2 {
        return;
    }
    latest.insert(map_key, (seq, is_put, decoded_val));
}
