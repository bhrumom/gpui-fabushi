//! Persistent SQLite + CredentialVault fingerprint profile registry for Fabushi Bot-First
//! Fingerprint Browser (v2.57.0).
//!
//! Security invariants:
//! - Plaintext proxy passwords NEVER touch SQLite, JSON specs, wire snapshots, or `Debug` logs.
//! - Proxy credentials live exclusively inside [`CredentialVault`] under opaque
//!   `credential_ref = "vault:proxy:<profile_id>"` backed by OS Keyring or a strict `0o600`
//!   [`FileMasterKeyStore`] (fail-closed; never silently degrades to an in-memory key).
//! - Every profile carries an immutable 256-bit `noise_seed_hex` generated via OS CSPRNG
//!   (`getrandom`) and auto-syncs `chromium_major` against the running CEF engine version.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use browser_policy::{
    AuditGrade, ExitGeoHint, FingerprintAuditReport, FingerprintProfileSpec,
    FingerprintTemplateSummary, HardwareSpec, LocaleGeoSpec, NoiseMode, OsFamily,
    ProxyProfileSpec, ProxyProtocol, ScreenGeometrySpec, WebGlSpec, WebRtcPolicyMode,
    audit_fingerprint_profile, instantiate_template, is_valid_noise_seed_hex,
    list_template_summaries, select_template_for_os, validate_account_proxy_spec,
};
use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::e2ee_sync::{EncryptedVaultBlob, UnlockedUserVaultKey, UserVaultCategory};
use crate::types::BotBrowserError;
use crate::vault::{CredentialVault, FileMasterKeyStore, SystemKeyringMasterKeyStore};

pub const DEFAULT_CHROMIUM_MAJOR: u32 = 156;
pub const PROXY_CREDENTIAL_REF_PREFIX: &str = "vault:proxy:";
pub const FINGERPRINT_PROFILES_DB_FILENAME: &str = "fingerprint_profiles.db";
pub const FINGERPRINT_PROFILES_DIR_NAME: &str = "fingerprint-profiles";
pub const FINGERPRINT_PROFILE_E2EE_SCHEMA_VERSION: u32 = 1;
const SCHEMA_USER_VERSION: i32 = 1;
const DEFAULT_COLOR_HUES: &[u16] = &[210, 158, 28, 276, 342, 188, 44, 128];
const KEYRING_OPEN_TIMEOUT: Duration = Duration::from_secs(3);

fn open_keyring_vault_with_timeout(
    vault_db_path: &Path,
    timeout: Duration,
) -> Result<CredentialVault, BotBrowserError> {
    let vault_db_path = vault_db_path.to_path_buf();
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("fabushi-fp-keyring".into())
        .spawn(move || {
            let keyring_store = SystemKeyringMasterKeyStore::default();
            let result = CredentialVault::open(&vault_db_path, &keyring_store);
            let _ = tx.send(result);
        })
        .map_err(|e| BotBrowserError::Keyring(format!("failed to start keyring opener: {e}")))?;
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(BotBrowserError::Keyring(format!(
            "OS keyring timed out after {}ms",
            timeout.as_millis()
        ))),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(BotBrowserError::Keyring(
            "OS keyring opener exited before returning a result".into(),
        )),
    }
}

/// Returns the canonical opaque vault reference for a profile's proxy credentials.
pub fn proxy_credential_ref_for_profile(profile_id: &str) -> String {
    format!("{PROXY_CREDENTIAL_REF_PREFIX}{}", profile_id.trim())
}

/// Derives a collision-resistant, path-traversal-proof directory slug for `profile_id`.
pub fn sanitize_profile_slug(profile_id: &str) -> String {
    let trimmed = profile_id.trim();
    let mut clean = String::with_capacity(trimmed.len().min(48));
    let mut needs_hash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            if clean.len() < 48 {
                clean.push(ch.to_ascii_lowercase());
            } else {
                needs_hash = true;
            }
        } else {
            needs_hash = true;
            if !clean.ends_with('-') && !clean.is_empty() && clean.len() < 48 {
                clean.push('-');
            }
        }
    }
    let clean = clean.trim_matches('-').to_owned();
    if clean.is_empty() || needs_hash || clean == "." || clean == ".." {
        let mut hasher = Sha256::new();
        hasher.update(trimmed.as_bytes());
        let digest = hasher.finalize();
        let suffix: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        if clean.is_empty() || clean == "." || clean == ".." {
            format!("fp-{suffix}")
        } else {
            format!("{clean}-{suffix}")
        }
    } else {
        clean
    }
}

/// Generates a fresh 256-bit (64 lowercase hex chars) non-zero profile noise seed via OS CSPRNG.
pub fn generate_noise_seed_hex() -> Result<String, BotBrowserError> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| {
        BotBrowserError::Crypto(format!("failed to generate fingerprint noise seed: {e}"))
    })?;
    if bytes.iter().all(|&b| b == 0) {
        bytes[0] = 1;
    }
    Ok(hex::encode(bytes))
}

/// Decrypted upstream proxy credentials resolved exclusively for [`crate::proxy_bridge::LocalProxyBridge`]
/// or outbound proxy probes. Never serializable to public DTOs and always redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ProxyCredentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for ProxyCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyCredentials")
            .field("username", &"[REDACTED]")
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct StoredProxyCredentials {
    username: String,
    password: String,
}

/// Redacted persistent metadata + canonical [`FingerprintProfileSpec`] for a browser identity.
/// Contains zero plaintext proxy passwords.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FingerprintProfileRecord {
    pub spec: FingerprintProfileSpec,
    pub color_hue: u16,
    pub notes: String,
    #[serde(default)]
    pub bound_space_ids: Vec<String>,
    #[serde(default)]
    pub bound_bot_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_geo: Option<ExitGeoHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_proxy_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_audit_score: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_audit_grade: Option<AuditGrade>,
    pub storage_dir: PathBuf,
    #[serde(default)]
    pub e2ee_synced: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at_ms: Option<i64>,
}

/// Write-only creation input for [`FingerprintProfileManager::create_profile`].
/// `proxy_username` and `proxy_password` are redacted in `Debug` and zeroized on drop.
#[derive(Clone, Default)]
pub struct CreateFingerprintProfileInput {
    pub name: Option<String>,
    pub template_id: Option<String>,
    pub os_family: Option<OsFamily>,
    pub notes: Option<String>,
    pub color_hue: Option<u16>,
    pub proxy: Option<ProxyProfileSpec>,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
    pub timezone: Option<String>,
    pub locale: Option<String>,
    pub accept_language: Option<String>,
    pub auto_from_proxy: Option<bool>,
    pub webrtc_mode: Option<WebRtcPolicyMode>,
    pub tags: Option<Vec<String>>,
    pub bot_accessible: Option<bool>,
    pub chromium_major: Option<u32>,
}

impl fmt::Debug for CreateFingerprintProfileInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateFingerprintProfileInput")
            .field("name", &self.name)
            .field("template_id", &self.template_id)
            .field("os_family", &self.os_family)
            .field("color_hue", &self.color_hue)
            .field("proxy", &self.proxy)
            .field(
                "proxy_username",
                &self.proxy_username.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "proxy_password",
                &self.proxy_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("timezone", &self.timezone)
            .field("locale", &self.locale)
            .field("webrtc_mode", &self.webrtc_mode)
            .field("tags", &self.tags)
            .field("bot_accessible", &self.bot_accessible)
            .field("chromium_major", &self.chromium_major)
            .finish()
    }
}

/// Partial update patch for [`FingerprintProfileManager::update_profile`].
/// `proxy_username` and `proxy_password` are redacted in `Debug` and zeroized upon consumption.
#[derive(Clone, Default)]
pub struct UpdateFingerprintProfilePatch {
    pub name: Option<String>,
    pub notes: Option<String>,
    pub color_hue: Option<u16>,
    pub proxy: Option<ProxyProfileSpec>,
    pub proxy_username: Option<String>,
    pub proxy_password: Option<String>,
    pub clear_proxy_credentials: bool,
    pub screen: Option<ScreenGeometrySpec>,
    pub hardware: Option<HardwareSpec>,
    pub webgl: Option<WebGlSpec>,
    pub canvas_mode: Option<NoiseMode>,
    pub audio_mode: Option<NoiseMode>,
    pub client_rects_mode: Option<NoiseMode>,
    pub font_measure_noise: Option<NoiseMode>,
    pub locale_geo: Option<LocaleGeoSpec>,
    pub timezone: Option<String>,
    pub locale: Option<String>,
    pub accept_language: Option<String>,
    pub auto_from_proxy: Option<bool>,
    pub webrtc_mode: Option<WebRtcPolicyMode>,
    pub tags: Option<Vec<String>>,
    pub bot_accessible: Option<bool>,
    pub e2ee_synced: Option<bool>,
}

impl fmt::Debug for UpdateFingerprintProfilePatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateFingerprintProfilePatch")
            .field("name", &self.name)
            .field("color_hue", &self.color_hue)
            .field("proxy", &self.proxy)
            .field(
                "proxy_username",
                &self.proxy_username.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "proxy_password",
                &self.proxy_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("clear_proxy_credentials", &self.clear_proxy_credentials)
            .field("webrtc_mode", &self.webrtc_mode)
            .field("tags", &self.tags)
            .field("bot_accessible", &self.bot_accessible)
            .finish()
    }
}

/// Client-side E2EE sync payload sealed under [`UserVaultCategory::FingerprintProfile`].
/// Never logged or returned in AI/UI responses; proxy secrets are zeroized on drop.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct FingerprintProfileE2eePayload {
    pub schema_version: u32,
    pub spec: FingerprintProfileSpec,
    pub color_hue: u16,
    pub notes: String,
    #[serde(default)]
    pub bound_space_ids: Vec<String>,
    #[serde(default)]
    pub bound_bot_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_password: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub deleted: bool,
}

impl Drop for FingerprintProfileE2eePayload {
    fn drop(&mut self) {
        if let Some(ref mut u) = self.proxy_username {
            u.zeroize();
        }
        if let Some(ref mut p) = self.proxy_password {
            p.zeroize();
        }
    }
}

impl fmt::Debug for FingerprintProfileE2eePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FingerprintProfileE2eePayload")
            .field("schema_version", &self.schema_version)
            .field("profile_id", &self.spec.profile_id)
            .field("name", &self.spec.name)
            .field(
                "proxy_username",
                &self.proxy_username.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "proxy_password",
                &self.proxy_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("deleted", &self.deleted)
            .finish()
    }
}

/// Thread-safe persistent manager for Fabushi fingerprint profiles and vault-sealed proxy creds.
pub struct FingerprintProfileManager {
    data_dir: PathBuf,
    db_path: PathBuf,
    conn: Mutex<Connection>,
    vault: Arc<CredentialVault>,
    runtime_chromium_major: AtomicU32,
}

impl fmt::Debug for FingerprintProfileManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FingerprintProfileManager")
            .field("data_dir", &self.data_dir)
            .field("db_path", &self.db_path)
            .field(
                "runtime_chromium_major",
                &self.runtime_chromium_major.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl FingerprintProfileManager {
    /// Opens (or initializes) `<data_dir>/fingerprint_profiles.db` paired with `vault`.
    pub fn open(
        data_dir: impl AsRef<Path>,
        vault: Arc<CredentialVault>,
    ) -> Result<Self, BotBrowserError> {
        let data_dir = data_dir.as_ref().to_path_buf();
        ensure_private_dir(&data_dir)?;
        let db_path = data_dir.join(FINGERPRINT_PROFILES_DB_FILENAME);
        prepare_private_sqlite_file(&db_path)?;

        let conn = Connection::open(&db_path).map_err(|e| {
            BotBrowserError::Storage(format!(
                "failed to open fingerprint_profiles db at {}: {e}",
                db_path.display()
            ))
        })?;
        init_schema(&conn)?;
        #[cfg(unix)]
        {
            let _ = enforce_private_file_permissions(&db_path);
            for suffix in ["-wal", "-shm"] {
                let mut side = db_path.as_os_str().to_os_string();
                side.push(suffix);
                let side_path = PathBuf::from(side);
                if side_path.exists() {
                    let _ = enforce_private_file_permissions(&side_path);
                }
            }
        }

        Ok(Self {
            data_dir,
            db_path,
            conn: Mutex::new(conn),
            vault,
            runtime_chromium_major: AtomicU32::new(DEFAULT_CHROMIUM_MAJOR),
        })
    }

    /// Production fail-closed opener backed by native OS Keyring first, then a strict `0o600`
    /// `FileMasterKeyStore` under `<data_dir>/vault-master.key`. Never falls back to memory keys.
    /// Keyring access is bounded so a hung OS credential prompt cannot stall callers indefinitely.
    pub fn open_default(data_dir: impl AsRef<Path>) -> Result<Self, BotBrowserError> {
        let data_dir = data_dir.as_ref();
        ensure_private_dir(data_dir)?;
        let vault_db_path = data_dir.join("vault.db");
        let vault = match open_keyring_vault_with_timeout(&vault_db_path, KEYRING_OPEN_TIMEOUT) {
            Ok(v) => v,
            Err(keyring_err) => {
                tracing::debug!(
                    error = %keyring_err,
                    "OS keyring unavailable for fingerprint profile vault; using 0o600 file master key store"
                );
                let file_store = FileMasterKeyStore::new(data_dir.join("vault-master.key"));
                CredentialVault::open(&vault_db_path, &file_store)?
            }
        };
        Self::open(data_dir, Arc::new(vault))
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn profiles_root_dir(&self) -> PathBuf {
        self.data_dir.join(FINGERPRINT_PROFILES_DIR_NAME)
    }

    pub fn profile_storage_dir(&self, profile_id: &str) -> PathBuf {
        self.profiles_root_dir()
            .join(sanitize_profile_slug(profile_id))
    }

    pub fn runtime_chromium_major(&self) -> u32 {
        self.runtime_chromium_major.load(Ordering::Acquire)
    }

    /// Updates the live runtime Chromium major version (e.g. from `EngineCapabilities.chromium_major`)
    /// so all subsequently loaded or created profiles stay UA + Client Hints aligned.
    pub fn set_runtime_chromium_major(&self, major: u32) {
        if (90..=300).contains(&major) {
            self.runtime_chromium_major.store(major, Ordering::Release);
        }
    }

    /// Lists curated built-in device fingerprint templates from Layer 0 `browser-policy`.
    pub fn list_templates() -> Vec<FingerprintTemplateSummary> {
        list_template_summaries()
    }

    pub fn list_profiles(&self) -> Result<Vec<FingerprintProfileRecord>, BotBrowserError> {
        let runtime_major = self.runtime_chromium_major();
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT profile_id, spec_json, color_hue, notes, bound_space_ids_json,
                        bound_bot_ids_json, last_exit_geo_json, last_proxy_latency_ms,
                        last_audit_score, last_audit_grade, e2ee_synced,
                        created_at_ms, updated_at_ms, last_used_at_ms
                 FROM fingerprint_profiles
                 ORDER BY updated_at_ms DESC, profile_id ASC",
            )
            .map_err(|e| BotBrowserError::Storage(format!("prepare list profiles: {e}")))?;

        let rows = stmt
            .query_map([], |row| {
                Ok(RawProfileRow {
                    profile_id: row.get(0)?,
                    spec_json: row.get(1)?,
                    color_hue: row.get(2)?,
                    notes: row.get(3)?,
                    bound_space_ids_json: row.get(4)?,
                    bound_bot_ids_json: row.get(5)?,
                    last_exit_geo_json: row.get(6)?,
                    last_proxy_latency_ms: row.get(7)?,
                    last_audit_score: row.get(8)?,
                    last_audit_grade: row.get(9)?,
                    e2ee_synced: row.get(10)?,
                    created_at_ms: row.get(11)?,
                    updated_at_ms: row.get(12)?,
                    last_used_at_ms: row.get(13)?,
                })
            })
            .map_err(|e| BotBrowserError::Storage(format!("query list profiles: {e}")))?;

        let mut records = Vec::new();
        for row in rows {
            let raw = row.map_err(|e| BotBrowserError::Storage(format!("decode profile row: {e}")))?;
            records.push(self.decode_row(raw, runtime_major)?);
        }
        Ok(records)
    }

    pub fn get_profile(
        &self,
        profile_id: &str,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let pid = validate_profile_id(profile_id)?;
        let runtime_major = self.runtime_chromium_major();
        let conn = self.conn.lock();
        let raw = load_raw_row(&conn, pid)?;
        self.decode_row(raw, runtime_major)
    }

    pub fn create_profile(
        &self,
        mut input: CreateFingerprintProfileInput,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let proxy_username = input.proxy_username.take().map(Zeroizing::new);
        let proxy_password = input.proxy_password.take().map(Zeroizing::new);
        let profile_id = format!("fp_{}", Uuid::new_v4().simple());
        let seed_hex = generate_noise_seed_hex()?;
        let runtime_major = input
            .chromium_major
            .filter(|&m| (90..=300).contains(&m))
            .unwrap_or_else(|| self.runtime_chromium_major());

        let template_id = if let Some(ref tid) = input.template_id {
            let trimmed = tid.trim();
            if trimmed.is_empty() {
                select_template_for_os(input.os_family.unwrap_or(OsFamily::MacOs), &seed_hex)
                    .id
                    .to_owned()
            } else {
                trimmed.to_owned()
            }
        } else {
            select_template_for_os(input.os_family.unwrap_or(OsFamily::MacOs), &seed_hex)
                .id
                .to_owned()
        };

        let display_name = input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("Profile {}", &profile_id[3..9]));

        let mut spec =
            instantiate_template(&template_id, &profile_id, &display_name, runtime_major, &seed_hex)
                .map_err(|e| BotBrowserError::Storage(format!("instantiate fingerprint template: {e}")))?;

        if let Some(ref tz) = input.timezone {
            let trimmed = tz.trim();
            if !trimmed.is_empty() {
                spec.locale_geo.timezone = trimmed.to_owned();
            }
        }
        if let Some(ref loc) = input.locale {
            apply_locale_to_spec(&mut spec.locale_geo, loc, input.accept_language.as_deref());
        } else if let Some(ref al) = input.accept_language {
            let trimmed = al.trim();
            if !trimmed.is_empty() {
                spec.locale_geo.accept_language = trimmed.to_owned();
            }
        }
        if let Some(auto) = input.auto_from_proxy {
            spec.locale_geo.auto_from_proxy = auto;
        }
        if let Some(webrtc) = input.webrtc_mode {
            spec.webrtc_mode = webrtc;
        }
        if let Some(ref tags) = input.tags {
            spec.tags = sanitize_string_list(tags);
        }
        if let Some(bot_accessible) = input.bot_accessible {
            spec.bot_accessible = bot_accessible;
        }

        let proxy_spec = input.proxy.clone().unwrap_or_else(ProxyProfileSpec::direct);
        let prepared_proxy = self.prepare_and_validate_proxy(
            &profile_id,
            proxy_spec,
            proxy_username.as_deref().map(String::as_str),
            proxy_password.as_deref().map(String::as_str),
            false,
        )?;
        spec.proxy = prepared_proxy.spec;

        if let Some(ref creds) = prepared_proxy.creds_to_store {
            self.store_proxy_creds_in_vault(&profile_id, creds)?;
        }

        let audit = audit_fingerprint_profile(&spec, runtime_major, None);
        let now_ms = Utc::now().timestamp_millis();
        let color_hue = input.color_hue.map(|h| h % 360).unwrap_or_else(|| {
            let idx = (spec.domain_seed("color") as usize) % DEFAULT_COLOR_HUES.len();
            DEFAULT_COLOR_HUES[idx]
        });
        let storage_dir = self.profile_storage_dir(&profile_id);
        let _ = ensure_private_dir(&storage_dir);

        let record = FingerprintProfileRecord {
            spec,
            color_hue,
            notes: input.notes.clone().unwrap_or_default().trim().to_owned(),
            bound_space_ids: Vec::new(),
            bound_bot_ids: Vec::new(),
            last_exit_geo: None,
            last_proxy_latency_ms: None,
            last_audit_score: Some(audit.score),
            last_audit_grade: Some(audit.grade),
            storage_dir,
            e2ee_synced: false,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            last_used_at_ms: None,
        };

        if let Err(err) = self.upsert_record(&record) {
            if prepared_proxy.creds_to_store.is_some() {
                let _ = self
                    .vault
                    .delete_profile_snapshot(&proxy_credential_ref_for_profile(&profile_id));
            }
            return Err(err);
        }

        Ok(record)
    }

    pub fn update_profile(
        &self,
        profile_id: &str,
        mut patch: UpdateFingerprintProfilePatch,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let proxy_username = patch.proxy_username.take().map(Zeroizing::new);
        let proxy_password = patch.proxy_password.take().map(Zeroizing::new);
        let mut record = self.get_profile(profile_id)?;
        let runtime_major = self.runtime_chromium_major();

        if let Some(ref name) = patch.name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err(BotBrowserError::Storage(
                    "profile name cannot be empty".to_owned(),
                ));
            }
            record.spec.name = trimmed.to_owned();
        }
        if let Some(ref notes) = patch.notes {
            record.notes = notes.trim().to_owned();
        }
        if let Some(hue) = patch.color_hue {
            record.color_hue = hue % 360;
        }
        if let Some(ref screen) = patch.screen {
            record.spec.screen = screen.clone();
        }
        if let Some(ref hardware) = patch.hardware {
            record.spec.hardware = hardware.clone();
        }
        if let Some(ref webgl) = patch.webgl {
            record.spec.webgl = webgl.clone();
        }
        if let Some(mode) = patch.canvas_mode {
            record.spec.canvas_mode = mode;
        }
        if let Some(mode) = patch.audio_mode {
            record.spec.audio_mode = mode;
        }
        if let Some(mode) = patch.client_rects_mode {
            record.spec.client_rects_mode = mode;
        }
        if let Some(mode) = patch.font_measure_noise {
            record.spec.fonts.measure_noise = mode;
        }
        if let Some(ref lg) = patch.locale_geo {
            record.spec.locale_geo = lg.clone();
        }
        if let Some(ref tz) = patch.timezone {
            let trimmed = tz.trim();
            if !trimmed.is_empty() {
                record.spec.locale_geo.timezone = trimmed.to_owned();
            }
        }
        if let Some(ref loc) = patch.locale {
            apply_locale_to_spec(
                &mut record.spec.locale_geo,
                loc,
                patch.accept_language.as_deref(),
            );
        } else if let Some(ref al) = patch.accept_language {
            let trimmed = al.trim();
            if !trimmed.is_empty() {
                record.spec.locale_geo.accept_language = trimmed.to_owned();
            }
        }
        if let Some(auto) = patch.auto_from_proxy {
            record.spec.locale_geo.auto_from_proxy = auto;
        }
        if let Some(webrtc) = patch.webrtc_mode {
            record.spec.webrtc_mode = webrtc;
        }
        if let Some(ref tags) = patch.tags {
            record.spec.tags = sanitize_string_list(tags);
        }
        if let Some(bot_accessible) = patch.bot_accessible {
            record.spec.bot_accessible = bot_accessible;
        }
        if let Some(synced) = patch.e2ee_synced {
            record.e2ee_synced = synced;
        }

        let proxy_touched = patch.proxy.is_some()
            || proxy_username.is_some()
            || proxy_password.is_some()
            || patch.clear_proxy_credentials;
        if proxy_touched {
            let next_proxy = patch.proxy.clone().unwrap_or_else(|| record.spec.proxy.clone());
            let prepared = self.prepare_and_validate_proxy(
                &record.spec.profile_id,
                next_proxy,
                proxy_username.as_deref().map(String::as_str),
                proxy_password.as_deref().map(String::as_str),
                patch.clear_proxy_credentials,
            )?;
            record.spec.proxy = prepared.spec;
            if let Some(ref creds) = prepared.creds_to_store {
                self.store_proxy_creds_in_vault(&record.spec.profile_id, creds)?;
            } else if prepared.delete_existing_creds {
                let _ = self.vault.delete_profile_snapshot(&proxy_credential_ref_for_profile(
                    &record.spec.profile_id,
                ));
            }
        }

        record.spec.sync_chromium_major(runtime_major);
        let audit = audit_fingerprint_profile(
            &record.spec,
            runtime_major,
            record.last_exit_geo.as_ref(),
        );
        record.last_audit_score = Some(audit.score);
        record.last_audit_grade = Some(audit.grade);
        record.updated_at_ms = Utc::now().timestamp_millis();

        self.upsert_record(&record)?;
        Ok(record)
    }

    pub fn delete_profile(
        &self,
        profile_id: &str,
        remove_storage_dir: bool,
    ) -> Result<bool, BotBrowserError> {
        let pid = validate_profile_id(profile_id)?;
        let affected = {
            let conn = self.conn.lock();
            conn.execute(
                "DELETE FROM fingerprint_profiles WHERE profile_id = ?1",
                params![pid],
            )
            .map_err(|e| BotBrowserError::Storage(format!("delete fingerprint profile: {e}")))?
        };
        let _ = self
            .vault
            .delete_profile_snapshot(&proxy_credential_ref_for_profile(pid));
        if remove_storage_dir {
            let dir = self.profile_storage_dir(pid);
            if dir.exists() && dir.starts_with(self.profiles_root_dir()) {
                let _ = fs::remove_dir_all(&dir);
            }
        }
        Ok(affected > 0)
    }

    pub fn clone_profile(
        &self,
        source_profile_id: &str,
        new_name: Option<String>,
        copy_proxy_credentials: bool,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let source = self.get_profile(source_profile_id)?;
        let new_id = format!("fp_{}", Uuid::new_v4().simple());
        let fresh_seed = generate_noise_seed_hex()?;
        let runtime_major = self.runtime_chromium_major();

        let mut spec = source.spec.clone();
        spec.profile_id = new_id.clone();
        spec.name = new_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{} (Copy)", source.spec.name));
        spec.noise_seed_hex = fresh_seed;
        spec.sync_chromium_major(runtime_major);

        let mut copied_creds: Option<Zeroizing<ProxyCredentials>> = None;
        if spec.proxy.is_proxied() && spec.proxy.has_credentials {
            if copy_proxy_credentials {
                if let Some(src_creds) = self.resolve_proxy_credentials(source_profile_id)? {
                    spec.proxy.credential_ref = Some(proxy_credential_ref_for_profile(&new_id));
                    spec.proxy.has_credentials = true;
                    copied_creds = Some(src_creds);
                } else {
                    spec.proxy.credential_ref = None;
                    spec.proxy.has_credentials = false;
                }
            } else {
                spec.proxy.credential_ref = None;
                spec.proxy.has_credentials = false;
            }
        } else {
            spec.proxy.credential_ref = None;
            spec.proxy.has_credentials = false;
        }
        validate_account_proxy_spec(&spec.proxy).map_err(|e| {
            BotBrowserError::PermissionDenied(format!("cloned proxy validation failed ({}): {e}", e.code()))
        })?;

        if let Some(ref creds) = copied_creds {
            self.store_proxy_creds_in_vault(&new_id, creds)?;
        }

        let audit = audit_fingerprint_profile(&spec, runtime_major, None);
        let now_ms = Utc::now().timestamp_millis();
        let storage_dir = self.profile_storage_dir(&new_id);
        let _ = ensure_private_dir(&storage_dir);

        let record = FingerprintProfileRecord {
            spec,
            color_hue: source.color_hue,
            notes: source.notes,
            bound_space_ids: Vec::new(),
            bound_bot_ids: Vec::new(),
            last_exit_geo: None,
            last_proxy_latency_ms: None,
            last_audit_score: Some(audit.score),
            last_audit_grade: Some(audit.grade),
            storage_dir,
            e2ee_synced: false,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            last_used_at_ms: None,
        };

        if let Err(err) = self.upsert_record(&record) {
            if copied_creds.is_some() {
                let _ = self
                    .vault
                    .delete_profile_snapshot(&proxy_credential_ref_for_profile(&new_id));
            }
            return Err(err);
        }
        Ok(record)
    }

    pub fn regenerate_seed(
        &self,
        profile_id: &str,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let mut record = self.get_profile(profile_id)?;
        let runtime_major = self.runtime_chromium_major();
        let mut next_seed = generate_noise_seed_hex()?;
        if next_seed == record.spec.noise_seed_hex {
            next_seed = generate_noise_seed_hex()?;
        }
        record.spec.noise_seed_hex = next_seed;
        record.spec.sync_chromium_major(runtime_major);
        let audit = audit_fingerprint_profile(
            &record.spec,
            runtime_major,
            record.last_exit_geo.as_ref(),
        );
        record.last_audit_score = Some(audit.score);
        record.last_audit_grade = Some(audit.grade);
        record.updated_at_ms = Utc::now().timestamp_millis();
        self.upsert_record(&record)?;
        Ok(record)
    }

    pub fn touch_profile_used(&self, profile_id: &str) -> Result<(), BotBrowserError> {
        let pid = validate_profile_id(profile_id)?;
        let now_ms = Utc::now().timestamp_millis();
        let conn = self.conn.lock();
        let affected = conn
            .execute(
                "UPDATE fingerprint_profiles SET last_used_at_ms = ?1 WHERE profile_id = ?2",
                params![now_ms, pid],
            )
            .map_err(|e| BotBrowserError::Storage(format!("touch profile last_used_at_ms: {e}")))?;
        if affected == 0 {
            return Err(BotBrowserError::Storage(format!(
                "fingerprint profile not found: {pid}"
            )));
        }
        Ok(())
    }

    /// Binds `space_id` exclusively to `profile_id` (unbinding it from any other profile first).
    pub fn bind_space(
        &self,
        profile_id: &str,
        space_id: &str,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let pid = validate_profile_id(profile_id)?;
        let sid = validate_binding_id(space_id, "space_id")?;

        let all = self.list_profiles()?;
        let mut target: Option<FingerprintProfileRecord> = None;
        for mut rec in all {
            if rec.spec.profile_id == pid {
                if !rec.bound_space_ids.iter().any(|s| s == sid) {
                    rec.bound_space_ids.push(sid.to_owned());
                    rec.updated_at_ms = Utc::now().timestamp_millis();
                    self.upsert_record(&rec)?;
                }
                target = Some(rec);
            } else if rec.bound_space_ids.iter().any(|s| s == sid) {
                rec.bound_space_ids.retain(|s| s != sid);
                rec.updated_at_ms = Utc::now().timestamp_millis();
                self.upsert_record(&rec)?;
            }
        }
        target.ok_or_else(|| {
            BotBrowserError::Storage(format!("fingerprint profile not found: {pid}"))
        })
    }

    pub fn unbind_space(
        &self,
        profile_id: &str,
        space_id: &str,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let sid = validate_binding_id(space_id, "space_id")?;
        let mut record = self.get_profile(profile_id)?;
        let before = record.bound_space_ids.len();
        record.bound_space_ids.retain(|s| s != sid);
        if record.bound_space_ids.len() != before {
            record.updated_at_ms = Utc::now().timestamp_millis();
            self.upsert_record(&record)?;
        }
        Ok(record)
    }

    pub fn bind_bot(
        &self,
        profile_id: &str,
        bot_id: &str,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let bid = validate_binding_id(bot_id, "bot_id")?;
        let mut record = self.get_profile(profile_id)?;
        if !record.bound_bot_ids.iter().any(|b| b == bid) {
            record.bound_bot_ids.push(bid.to_owned());
            record.updated_at_ms = Utc::now().timestamp_millis();
            self.upsert_record(&record)?;
        }
        Ok(record)
    }

    pub fn unbind_bot(
        &self,
        profile_id: &str,
        bot_id: &str,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let bid = validate_binding_id(bot_id, "bot_id")?;
        let mut record = self.get_profile(profile_id)?;
        let before = record.bound_bot_ids.len();
        record.bound_bot_ids.retain(|b| b != bid);
        if record.bound_bot_ids.len() != before {
            record.updated_at_ms = Utc::now().timestamp_millis();
            self.upsert_record(&record)?;
        }
        Ok(record)
    }

    pub fn profiles_for_bot(
        &self,
        bot_id: &str,
    ) -> Result<Vec<FingerprintProfileRecord>, BotBrowserError> {
        let bid = bot_id.trim();
        if bid.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .list_profiles()?
            .into_iter()
            .filter(|rec| rec.bound_bot_ids.iter().any(|b| b == bid))
            .collect())
    }

    pub fn bot_accessible_profiles(
        &self,
    ) -> Result<Vec<FingerprintProfileRecord>, BotBrowserError> {
        Ok(self
            .list_profiles()?
            .into_iter()
            .filter(|rec| rec.spec.bot_accessible)
            .collect())
    }

    pub fn profile_for_space(
        &self,
        space_id: &str,
    ) -> Result<Option<FingerprintProfileRecord>, BotBrowserError> {
        let sid = space_id.trim();
        if sid.is_empty() {
            return Ok(None);
        }
        Ok(self
            .list_profiles()?
            .into_iter()
            .find(|rec| rec.bound_space_ids.iter().any(|s| s == sid)))
    }

    pub fn set_proxy_with_credentials(
        &self,
        profile_id: &str,
        proxy: ProxyProfileSpec,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let clear_creds = !proxy.is_proxied()
            || (!proxy.has_credentials && username.is_none() && password.is_none());
        self.update_profile(
            profile_id,
            UpdateFingerprintProfilePatch {
                proxy: Some(proxy),
                proxy_username: username.map(ToOwned::to_owned),
                proxy_password: password.map(ToOwned::to_owned),
                clear_proxy_credentials: clear_creds,
                ..Default::default()
            },
        )
    }

    /// Resolves decrypted proxy credentials from `CredentialVault` strictly for internal
    /// [`crate::proxy_bridge::LocalProxyBridge`] startup or outbound proxy probing.
    pub fn resolve_proxy_credentials(
        &self,
        profile_id: &str,
    ) -> Result<Option<Zeroizing<ProxyCredentials>>, BotBrowserError> {
        let pid = validate_profile_id(profile_id)?;
        let cred_ref = proxy_credential_ref_for_profile(pid);
        let Some(raw) = self.vault.load_profile_snapshot(&cred_ref, None)? else {
            return Ok(None);
        };
        let mut stored: StoredProxyCredentials = serde_json::from_slice(&raw).map_err(|e| {
            BotBrowserError::Crypto(format!("failed to decode vaulted proxy credentials: {e}"))
        })?;
        Ok(Some(Zeroizing::new(ProxyCredentials {
            username: std::mem::take(&mut stored.username),
            password: std::mem::take(&mut stored.password),
        })))
    }

    /// Records a live exit-IP geo probe result, optionally auto-aligning timezone/locale/geo
    /// when `auto_align_locale_geo && record.spec.locale_geo.auto_from_proxy`, runs the Layer 0
    /// consistency auditor, and persists the updated record.
    pub fn record_exit_geo_and_audit(
        &self,
        profile_id: &str,
        exit_geo: Option<ExitGeoHint>,
        latency_ms: Option<u64>,
        auto_align_locale_geo: bool,
    ) -> Result<(FingerprintProfileRecord, FingerprintAuditReport), BotBrowserError> {
        let mut record = self.get_profile(profile_id)?;
        let runtime_major = self.runtime_chromium_major();

        if auto_align_locale_geo && record.spec.locale_geo.auto_from_proxy {
            if let Some(ref geo) = exit_geo {
                align_locale_geo_from_exit_hint(&mut record.spec.locale_geo, geo);
            }
        }
        record.last_exit_geo = exit_geo;
        record.last_proxy_latency_ms = latency_ms;
        record.spec.sync_chromium_major(runtime_major);

        let report = audit_fingerprint_profile(
            &record.spec,
            runtime_major,
            record.last_exit_geo.as_ref(),
        );
        record.last_audit_score = Some(report.score);
        record.last_audit_grade = Some(report.grade);
        record.updated_at_ms = Utc::now().timestamp_millis();

        self.upsert_record(&record)?;
        Ok((record, report))
    }

    /// Audits `profile_id` against `runtime_chromium_major` (defaults to the manager's live CEF
    /// major) and optional `exit_geo_override` (falling back to the last recorded exit geo).
    pub fn audit_profile(
        &self,
        profile_id: &str,
        runtime_chromium_major: Option<u32>,
        exit_geo_override: Option<&ExitGeoHint>,
    ) -> Result<FingerprintAuditReport, BotBrowserError> {
        let mut record = self.get_profile(profile_id)?;
        let major = runtime_chromium_major
            .filter(|&m| (90..=300).contains(&m))
            .unwrap_or_else(|| self.runtime_chromium_major());
        let effective_geo = exit_geo_override.or(record.last_exit_geo.as_ref());
        let report = audit_fingerprint_profile(&record.spec, major, effective_geo);
        record.last_audit_score = Some(report.score);
        record.last_audit_grade = Some(report.grade);
        let _ = self.upsert_record(&record);
        Ok(report)
    }

    /// Exports a profile (plus vaulted proxy credentials when present) for client-side E2EE sync.
    pub fn export_e2ee_payload(
        &self,
        profile_id: &str,
    ) -> Result<FingerprintProfileE2eePayload, BotBrowserError> {
        let record = self.get_profile(profile_id)?;
        let creds = if record.spec.proxy.has_credentials {
            self.resolve_proxy_credentials(profile_id)?
        } else {
            None
        };
        let (proxy_username, proxy_password) = match creds {
            Some(c) => (Some(c.username.clone()), Some(c.password.clone())),
            None => (None, None),
        };
        Ok(FingerprintProfileE2eePayload {
            schema_version: FINGERPRINT_PROFILE_E2EE_SCHEMA_VERSION,
            spec: record.spec,
            color_hue: record.color_hue,
            notes: record.notes,
            bound_space_ids: record.bound_space_ids,
            bound_bot_ids: record.bound_bot_ids,
            proxy_username,
            proxy_password,
            created_at_ms: record.created_at_ms,
            updated_at_ms: record.updated_at_ms,
            deleted: false,
        })
    }

    /// Builds an E2EE deletion tombstone payload so deleting a fingerprint profile propagates to
    /// other signed-in devices.
    pub fn build_deleted_e2ee_payload(
        profile_id: &str,
        deleted_at_ms: i64,
    ) -> Result<FingerprintProfileE2eePayload, BotBrowserError> {
        let pid = validate_profile_id(profile_id)?;
        let tpl = select_template_for_os(OsFamily::MacOs, pid);
        let spec = instantiate_template(
            tpl.id,
            pid,
            "",
            DEFAULT_CHROMIUM_MAJOR,
            "0000000000000000000000000000000000000000000000000000000000000001",
        )
        .map_err(|e| BotBrowserError::Storage(format!("build deleted tombstone spec: {e}")))?;
        Ok(FingerprintProfileE2eePayload {
            schema_version: FINGERPRINT_PROFILE_E2EE_SCHEMA_VERSION,
            spec,
            color_hue: 0,
            notes: String::new(),
            bound_space_ids: Vec::new(),
            bound_bot_ids: Vec::new(),
            proxy_username: None,
            proxy_password: None,
            created_at_ms: deleted_at_ms,
            updated_at_ms: deleted_at_ms,
            deleted: true,
        })
    }

    /// Imports a decrypted client-side E2EE profile payload with LWW `updated_at_ms` conflict
    /// resolution, re-validating proxy & seed invariants and re-sealing proxy credentials locally
    /// in [`CredentialVault`].
    pub fn import_e2ee_payload(
        &self,
        payload: &FingerprintProfileE2eePayload,
    ) -> Result<Option<FingerprintProfileRecord>, BotBrowserError> {
        let pid = validate_profile_id(&payload.spec.profile_id)?;
        let existing_local = self.get_profile(pid).ok();
        if payload.deleted {
            if let Some(ref local) = existing_local {
                if payload.updated_at_ms > 0 && local.updated_at_ms > payload.updated_at_ms {
                    // Local profile was modified/recreated more recently than the remote tombstone.
                    return Ok(Some(local.clone()));
                }
            }
            let _ = self.delete_profile(pid, false)?;
            return Ok(None);
        }
        if let Some(ref local) = existing_local {
            if payload.updated_at_ms > 0 && local.updated_at_ms > payload.updated_at_ms {
                // Keep newer local edits instead of regressing to an older cloud snapshot.
                return Ok(Some(local.clone()));
            }
        }
        if !is_valid_noise_seed_hex(&payload.spec.noise_seed_hex) {
            return Err(BotBrowserError::Crypto(
                "imported fingerprint profile has invalid 256-bit noise_seed_hex".to_owned(),
            ));
        }
        let runtime_major = self.runtime_chromium_major();
        let mut spec = payload.spec.clone();
        spec.profile_id = pid.to_owned();
        spec.sync_chromium_major(runtime_major);

        let clear_creds =
            payload.proxy_username.is_none() && payload.proxy_password.is_none();
        let prepared = self.prepare_and_validate_proxy(
            pid,
            spec.proxy.clone(),
            payload.proxy_username.as_deref(),
            payload.proxy_password.as_deref(),
            clear_creds,
        )?;
        spec.proxy = prepared.spec;
        if let Some(ref creds) = prepared.creds_to_store {
            self.store_proxy_creds_in_vault(pid, creds)?;
        } else if prepared.delete_existing_creds {
            let _ = self
                .vault
                .delete_profile_snapshot(&proxy_credential_ref_for_profile(pid));
        }

        let audit = audit_fingerprint_profile(&spec, runtime_major, None);
        let storage_dir = self.profile_storage_dir(pid);
        let _ = ensure_private_dir(&storage_dir);
        let record = FingerprintProfileRecord {
            spec,
            color_hue: payload.color_hue % 360,
            notes: payload.notes.clone(),
            bound_space_ids: sanitize_string_list(&payload.bound_space_ids),
            bound_bot_ids: sanitize_string_list(&payload.bound_bot_ids),
            last_exit_geo: None,
            last_proxy_latency_ms: None,
            last_audit_score: Some(audit.score),
            last_audit_grade: Some(audit.grade),
            storage_dir,
            e2ee_synced: true,
            created_at_ms: payload.created_at_ms,
            updated_at_ms: payload.updated_at_ms,
            last_used_at_ms: None,
        };
        self.upsert_record(&record)?;
        Ok(Some(record))
    }

    /// Encrypts a profile into an [`EncryptedVaultBlob`] using [`UserVaultCategory::FingerprintProfile`].
    pub fn seal_profile_for_e2ee(
        &self,
        profile_id: &str,
        user_id: u64,
        revision: i64,
        vault_key: &UnlockedUserVaultKey,
    ) -> Result<EncryptedVaultBlob, BotBrowserError> {
        let payload = self.export_e2ee_payload(profile_id)?;
        let plaintext = Zeroizing::new(serde_json::to_vec(&payload).map_err(|e| {
            BotBrowserError::Crypto(format!("serialize fingerprint profile e2ee payload: {e}"))
        })?);
        let blob = vault_key.seal_item(
            user_id,
            UserVaultCategory::FingerprintProfile,
            &payload.spec.profile_id,
            revision,
            &plaintext,
        )?;
        let _ = self.update_profile(
            profile_id,
            UpdateFingerprintProfilePatch {
                e2ee_synced: Some(true),
                ..Default::default()
            },
        );
        Ok(blob)
    }

    /// Decrypts and imports an [`EncryptedVaultBlob`] of category [`UserVaultCategory::FingerprintProfile`].
    pub fn import_profile_from_e2ee_blob(
        &self,
        user_id: u64,
        blob: &EncryptedVaultBlob,
        vault_key: &UnlockedUserVaultKey,
    ) -> Result<Option<FingerprintProfileRecord>, BotBrowserError> {
        if blob.category != UserVaultCategory::FingerprintProfile {
            return Err(BotBrowserError::Crypto(format!(
                "expected vault category fingerprint_profile, got {}",
                blob.category.as_str()
            )));
        }
        if blob.deleted {
            let _ = self.delete_profile(&blob.item_key, false)?;
            return Ok(None);
        }
        let plaintext = vault_key.open_item(user_id, blob)?;
        let payload: FingerprintProfileE2eePayload =
            serde_json::from_slice(&plaintext).map_err(|e| {
                BotBrowserError::Crypto(format!(
                    "failed to decode decrypted fingerprint profile e2ee payload: {e}"
                ))
            })?;
        self.import_e2ee_payload(&payload)
    }

    fn prepare_and_validate_proxy(
        &self,
        profile_id: &str,
        mut proxy: ProxyProfileSpec,
        username: Option<&str>,
        password: Option<&str>,
        clear_credentials: bool,
    ) -> Result<PreparedProxy, BotBrowserError> {
        let cred_ref = proxy_credential_ref_for_profile(profile_id);
        let user_opt = username.map(str::trim).filter(|s| !s.is_empty());
        let pass_opt = password.filter(|s| !s.is_empty());

        if !proxy.is_proxied() {
            proxy.host.clear();
            proxy.port = 0;
            proxy.credential_ref = None;
            proxy.has_credentials = false;
            validate_account_proxy_spec(&proxy).map_err(|e| {
                BotBrowserError::PermissionDenied(format!(
                    "proxy policy rejected ({}): {e}",
                    e.code()
                ))
            })?;
            return Ok(PreparedProxy {
                spec: proxy,
                creds_to_store: None,
                delete_existing_creds: true,
            });
        }

        proxy.host = proxy.host.trim().to_owned();
        if proxy.protocol != ProxyProtocol::LoopbackTunnel {
            // Preserve caller's flags so validate_account_proxy_spec rejects insecure overrides
            // explicitly rather than silently accepting malformed inputs.
        }

        let (creds_to_store, delete_existing_creds) = if let (Some(u), Some(p)) = (user_opt, pass_opt)
        {
            if u.chars().any(|c| c == ':' || c.is_control()) || p.chars().any(char::is_control) {
                return Err(BotBrowserError::PermissionDenied(
                    "proxy credentials contain illegal ':' in username or control characters"
                        .to_owned(),
                ));
            }
            proxy.credential_ref = Some(cred_ref);
            proxy.has_credentials = true;
            (
                Some(ProxyCredentials {
                    username: u.to_owned(),
                    password: p.to_owned(),
                }),
                false,
            )
        } else if user_opt.is_some() || pass_opt.is_some() {
            return Err(BotBrowserError::PermissionDenied(
                "both proxy_username and proxy_password must be provided together".to_owned(),
            ));
        } else if clear_credentials || !proxy.has_credentials {
            proxy.credential_ref = None;
            proxy.has_credentials = false;
            (None, true)
        } else {
            // Caller kept `has_credentials = true` without rotating creds: verify vault entry exists.
            let existing = self.resolve_proxy_credentials(profile_id)?;
            if existing.is_none() {
                return Err(BotBrowserError::CredentialNotFound(format!(
                    "no vaulted proxy credentials found for profile `{profile_id}`"
                )));
            }
            proxy.credential_ref = Some(cred_ref);
            proxy.has_credentials = true;
            (None, false)
        };

        validate_account_proxy_spec(&proxy).map_err(|e| {
            BotBrowserError::PermissionDenied(format!(
                "proxy policy rejected ({}): {e}",
                e.code()
            ))
        })?;

        Ok(PreparedProxy {
            spec: proxy,
            creds_to_store,
            delete_existing_creds,
        })
    }

    fn store_proxy_creds_in_vault(
        &self,
        profile_id: &str,
        creds: &ProxyCredentials,
    ) -> Result<(), BotBrowserError> {
        let cred_ref = proxy_credential_ref_for_profile(profile_id);
        let stored = StoredProxyCredentials {
            username: creds.username.clone(),
            password: creds.password.clone(),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&stored).map_err(|e| {
            BotBrowserError::Crypto(format!("serialize proxy credentials: {e}"))
        })?);
        self.vault.store_profile_snapshot(&cred_ref, None, &bytes)
    }

    fn upsert_record(&self, record: &FingerprintProfileRecord) -> Result<(), BotBrowserError> {
        validate_account_proxy_spec(&record.spec.proxy).map_err(|e| {
            BotBrowserError::PermissionDenied(format!("proxy policy rejected ({}): {e}", e.code()))
        })?;
        let spec_json = serde_json::to_string(&record.spec).map_err(|e| {
            BotBrowserError::Storage(format!("serialize fingerprint profile spec: {e}"))
        })?;
        let bound_spaces_json = serde_json::to_string(&record.bound_space_ids).map_err(|e| {
            BotBrowserError::Storage(format!("serialize bound_space_ids: {e}"))
        })?;
        let bound_bots_json = serde_json::to_string(&record.bound_bot_ids).map_err(|e| {
            BotBrowserError::Storage(format!("serialize bound_bot_ids: {e}"))
        })?;
        let last_exit_geo_json = record
            .last_exit_geo
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| BotBrowserError::Storage(format!("serialize last_exit_geo: {e}")))?;
        let last_audit_grade = record.last_audit_grade.map(audit_grade_to_str);

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO fingerprint_profiles (
                 profile_id, name, template_id, spec_json, proxy_cred_id,
                 color_hue, notes, bound_space_ids_json, bound_bot_ids_json,
                 last_exit_geo_json, last_exit_ip, last_exit_country, last_exit_timezone,
                 last_proxy_latency_ms, last_audit_score, last_audit_grade, e2ee_synced,
                 created_at_ms, updated_at_ms, last_used_at_ms
             ) VALUES (
                 ?1, ?2, ?3, ?4, ?5,
                 ?6, ?7, ?8, ?9,
                 ?10, ?11, ?12, ?13,
                 ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20
             )
             ON CONFLICT(profile_id) DO UPDATE SET
                 name = excluded.name,
                 template_id = excluded.template_id,
                 spec_json = excluded.spec_json,
                 proxy_cred_id = excluded.proxy_cred_id,
                 color_hue = excluded.color_hue,
                 notes = excluded.notes,
                 bound_space_ids_json = excluded.bound_space_ids_json,
                 bound_bot_ids_json = excluded.bound_bot_ids_json,
                 last_exit_geo_json = excluded.last_exit_geo_json,
                 last_exit_ip = excluded.last_exit_ip,
                 last_exit_country = excluded.last_exit_country,
                 last_exit_timezone = excluded.last_exit_timezone,
                 last_proxy_latency_ms = excluded.last_proxy_latency_ms,
                 last_audit_score = excluded.last_audit_score,
                 last_audit_grade = excluded.last_audit_grade,
                 e2ee_synced = excluded.e2ee_synced,
                 updated_at_ms = excluded.updated_at_ms,
                 last_used_at_ms = excluded.last_used_at_ms",
            params![
                record.spec.profile_id,
                record.spec.name,
                record.spec.template_id,
                spec_json,
                record.spec.proxy.credential_ref,
                i64::from(record.color_hue),
                record.notes,
                bound_spaces_json,
                bound_bots_json,
                last_exit_geo_json,
                record
                    .last_exit_geo
                    .as_ref()
                    .and_then(|g| g.exit_ip.as_deref()),
                record
                    .last_exit_geo
                    .as_ref()
                    .and_then(|g| g.country_code.as_deref()),
                record
                    .last_exit_geo
                    .as_ref()
                    .and_then(|g| g.timezone.as_deref()),
                record.last_proxy_latency_ms.map(|v| v as i64),
                record.last_audit_score.map(i64::from),
                last_audit_grade,
                if record.e2ee_synced { 1i64 } else { 0i64 },
                record.created_at_ms,
                record.updated_at_ms,
                record.last_used_at_ms,
            ],
        )
        .map_err(|e| BotBrowserError::Storage(format!("upsert fingerprint profile: {e}")))?;
        Ok(())
    }

    fn decode_row(
        &self,
        raw: RawProfileRow,
        runtime_major: u32,
    ) -> Result<FingerprintProfileRecord, BotBrowserError> {
        let mut spec: FingerprintProfileSpec = serde_json::from_str(&raw.spec_json).map_err(|e| {
            BotBrowserError::Storage(format!(
                "corrupt fingerprint profile spec for `{}`: {e}",
                raw.profile_id
            ))
        })?;
        if (90..=300).contains(&runtime_major) && spec.chromium_major != runtime_major {
            spec.sync_chromium_major(runtime_major);
        }
        let bound_space_ids: Vec<String> =
            serde_json::from_str(&raw.bound_space_ids_json).unwrap_or_default();
        let bound_bot_ids: Vec<String> =
            serde_json::from_str(&raw.bound_bot_ids_json).unwrap_or_default();
        let last_exit_geo: Option<ExitGeoHint> = raw
            .last_exit_geo_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let last_audit_grade = raw.last_audit_grade.as_deref().and_then(str_to_audit_grade);
        let storage_dir = self.profile_storage_dir(&raw.profile_id);
        Ok(FingerprintProfileRecord {
            spec,
            color_hue: (raw.color_hue.clamp(0, 359)) as u16,
            notes: raw.notes,
            bound_space_ids,
            bound_bot_ids,
            last_exit_geo,
            last_proxy_latency_ms: raw.last_proxy_latency_ms.and_then(|v| u64::try_from(v).ok()),
            last_audit_score: raw.last_audit_score.and_then(|v| u8::try_from(v).ok()),
            last_audit_grade,
            storage_dir,
            e2ee_synced: raw.e2ee_synced != 0,
            created_at_ms: raw.created_at_ms,
            updated_at_ms: raw.updated_at_ms,
            last_used_at_ms: raw.last_used_at_ms,
        })
    }
}

struct PreparedProxy {
    spec: ProxyProfileSpec,
    creds_to_store: Option<ProxyCredentials>,
    delete_existing_creds: bool,
}

struct RawProfileRow {
    profile_id: String,
    spec_json: String,
    color_hue: i64,
    notes: String,
    bound_space_ids_json: String,
    bound_bot_ids_json: String,
    last_exit_geo_json: Option<String>,
    last_proxy_latency_ms: Option<i64>,
    last_audit_score: Option<i64>,
    last_audit_grade: Option<String>,
    e2ee_synced: i64,
    created_at_ms: i64,
    updated_at_ms: i64,
    last_used_at_ms: Option<i64>,
}

fn load_raw_row(conn: &Connection, profile_id: &str) -> Result<RawProfileRow, BotBrowserError> {
    conn.query_row(
        "SELECT profile_id, spec_json, color_hue, notes, bound_space_ids_json,
                bound_bot_ids_json, last_exit_geo_json, last_proxy_latency_ms,
                last_audit_score, last_audit_grade, e2ee_synced,
                created_at_ms, updated_at_ms, last_used_at_ms
         FROM fingerprint_profiles
         WHERE profile_id = ?1",
        params![profile_id],
        |row| {
            Ok(RawProfileRow {
                profile_id: row.get(0)?,
                spec_json: row.get(1)?,
                color_hue: row.get(2)?,
                notes: row.get(3)?,
                bound_space_ids_json: row.get(4)?,
                bound_bot_ids_json: row.get(5)?,
                last_exit_geo_json: row.get(6)?,
                last_proxy_latency_ms: row.get(7)?,
                last_audit_score: row.get(8)?,
                last_audit_grade: row.get(9)?,
                e2ee_synced: row.get(10)?,
                created_at_ms: row.get(11)?,
                updated_at_ms: row.get(12)?,
                last_used_at_ms: row.get(13)?,
            })
        },
    )
    .optional()
    .map_err(|e| BotBrowserError::Storage(format!("query fingerprint profile `{profile_id}`: {e}")))?
    .ok_or_else(|| BotBrowserError::Storage(format!("fingerprint profile not found: {profile_id}")))
}

fn init_schema(conn: &Connection) -> Result<(), BotBrowserError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;
         CREATE TABLE IF NOT EXISTS fingerprint_profiles (
             profile_id TEXT PRIMARY KEY NOT NULL,
             name TEXT NOT NULL,
             template_id TEXT NOT NULL,
             spec_json TEXT NOT NULL,
             proxy_cred_id TEXT,
             color_hue INTEGER NOT NULL DEFAULT 210,
             notes TEXT NOT NULL DEFAULT '',
             bound_space_ids_json TEXT NOT NULL DEFAULT '[]',
             bound_bot_ids_json TEXT NOT NULL DEFAULT '[]',
             last_exit_geo_json TEXT,
             last_exit_ip TEXT,
             last_exit_country TEXT,
             last_exit_timezone TEXT,
             last_proxy_latency_ms INTEGER,
             last_audit_score INTEGER,
             last_audit_grade TEXT,
             e2ee_synced INTEGER NOT NULL DEFAULT 0,
             created_at_ms INTEGER NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             last_used_at_ms INTEGER
         );
         CREATE INDEX IF NOT EXISTS idx_fingerprint_profiles_updated
             ON fingerprint_profiles(updated_at_ms DESC, profile_id ASC);",
    )
    .map_err(|e| BotBrowserError::Storage(format!("init fingerprint_profiles schema: {e}")))?;

    let current_ver: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap_or(0);
    if current_ver < SCHEMA_USER_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_USER_VERSION)
            .map_err(|e| {
                BotBrowserError::Storage(format!("set fingerprint_profiles user_version: {e}"))
            })?;
    }
    Ok(())
}

fn validate_profile_id(profile_id: &str) -> Result<&str, BotBrowserError> {
    let trimmed = profile_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains('|')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(BotBrowserError::Storage(format!(
            "invalid fingerprint profile_id `{profile_id}`"
        )));
    }
    Ok(trimmed)
}

fn validate_binding_id<'a>(id: &'a str, label: &str) -> Result<&'a str, BotBrowserError> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 192 || trimmed.chars().any(char::is_control) {
        return Err(BotBrowserError::Storage(format!(
            "invalid {label} `{id}`"
        )));
    }
    Ok(trimmed)
}

fn sanitize_string_list(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty()
            && trimmed.len() <= 128
            && !trimmed.chars().any(char::is_control)
            && !out.iter().any(|existing: &String| existing == trimmed)
        {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn apply_locale_to_spec(
    locale_geo: &mut LocaleGeoSpec,
    raw_locale: &str,
    explicit_accept_lang: Option<&str>,
) {
    let trimmed = raw_locale.trim().replace('_', "-");
    if trimmed.is_empty() {
        return;
    }
    let primary_lang = trimmed.split('-').next().unwrap_or(&trimmed);
    let mut languages = vec![trimmed.clone()];
    if !primary_lang.eq_ignore_ascii_case(&trimmed) {
        languages.push(primary_lang.to_ascii_lowercase());
    }
    if !primary_lang.eq_ignore_ascii_case("en") {
        languages.push("en-US".to_owned());
        languages.push("en".to_owned());
    }
    let accept_language = explicit_accept_lang
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            if primary_lang.eq_ignore_ascii_case("en") {
                format!("{trimmed},en;q=0.9")
            } else {
                format!(
                    "{trimmed},{};q=0.9,en;q=0.8",
                    primary_lang.to_ascii_lowercase()
                )
            }
        });
    locale_geo.locale = trimmed;
    locale_geo.languages = languages;
    locale_geo.accept_language = accept_language;
}

fn align_locale_geo_from_exit_hint(locale_geo: &mut LocaleGeoSpec, geo: &ExitGeoHint) {
    if let Some(ref tz) = geo.timezone {
        let trimmed = tz.trim();
        if !trimmed.is_empty() {
            locale_geo.timezone = trimmed.to_owned();
        }
    }
    if let Some(ref loc) = geo.locale {
        apply_locale_to_spec(locale_geo, loc, None);
    } else if let Some(ref cc) = geo.country_code {
        if let Some(inferred) = default_locale_for_country(cc) {
            apply_locale_to_spec(locale_geo, inferred, None);
        }
    }
    if let (Some(lat), Some(lon)) = (geo.latitude, geo.longitude) {
        if lat.is_finite() && (-90.0..=90.0).contains(&lat)
            && lon.is_finite() && (-180.0..=180.0).contains(&lon)
        {
            locale_geo.latitude = Some(lat);
            locale_geo.longitude = Some(lon);
            if locale_geo.accuracy_meters.is_none() {
                locale_geo.accuracy_meters = Some(50.0);
            }
        }
    }
}

pub(crate) fn default_locale_for_country(country_code: &str) -> Option<&'static str> {
    match country_code.trim().to_ascii_uppercase().as_str() {
        "US" => Some("en-US"),
        "GB" | "UK" => Some("en-GB"),
        "CA" => Some("en-CA"),
        "AU" => Some("en-AU"),
        "SG" => Some("en-SG"),
        "IN" => Some("en-IN"),
        "JP" => Some("ja-JP"),
        "CN" => Some("zh-CN"),
        "HK" => Some("zh-HK"),
        "TW" => Some("zh-TW"),
        "KR" => Some("ko-KR"),
        "DE" => Some("de-DE"),
        "FR" => Some("fr-FR"),
        "NL" => Some("nl-NL"),
        "ES" => Some("es-ES"),
        "IT" => Some("it-IT"),
        "BR" => Some("pt-BR"),
        "MX" => Some("es-MX"),
        "SE" => Some("sv-SE"),
        "CH" => Some("de-CH"),
        _ => None,
    }
}

fn audit_grade_to_str(grade: AuditGrade) -> &'static str {
    match grade {
        AuditGrade::Excellent => "excellent",
        AuditGrade::Good => "good",
        AuditGrade::Warning => "warning",
        AuditGrade::Critical => "critical",
    }
}

fn str_to_audit_grade(raw: &str) -> Option<AuditGrade> {
    match raw.trim() {
        "excellent" => Some(AuditGrade::Excellent),
        "good" => Some(AuditGrade::Good),
        "warning" => Some(AuditGrade::Warning),
        "critical" => Some(AuditGrade::Critical),
        _ => None,
    }
}

fn ensure_private_dir(dir: &Path) -> Result<(), BotBrowserError> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn prepare_private_sqlite_file(db_path: &Path) -> Result<(), BotBrowserError> {
    if let Ok(meta) = fs::symlink_metadata(db_path) {
        if meta.file_type().is_symlink() {
            return Err(BotBrowserError::Storage(format!(
                "refusing symlink at fingerprint profile db {}",
                db_path.display()
            )));
        }
        if !meta.is_file() {
            return Err(BotBrowserError::Storage(format!(
                "fingerprint profile db path {} is not a regular file",
                db_path.display()
            )));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(db_path)?;
        if !file.metadata()?.is_file() {
            return Err(BotBrowserError::Storage(format!(
                "fingerprint profile db path {} is not a regular file",
                db_path.display()
            )));
        }
        drop(file);
        enforce_private_file_permissions(db_path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn enforce_private_file_permissions(path: &Path) -> Result<(), BotBrowserError> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(BotBrowserError::Storage(format!(
            "refusing symlink at sensitive path {}",
            path.display()
        )));
    }
    if meta.is_file() && (meta.permissions().mode() & 0o777) != 0o600 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod e2ee_lww_tests {
    use super::*;

    #[test]
    fn import_e2ee_payload_enforces_lww_and_applies_deletion_tombstones() {
        let dir_a = tempfile::tempdir().expect("dir_a");
        let dir_b = tempfile::tempdir().expect("dir_b");
        let mgr_a = FingerprintProfileManager::open_default(dir_a.path()).expect("mgr_a");
        let mgr_b = FingerprintProfileManager::open_default(dir_b.path()).expect("mgr_b");

        let created = mgr_a
            .create_profile(CreateFingerprintProfileInput {
                name: Some("Shop A".to_string()),
                os_family: Some(OsFamily::MacOs),
                ..Default::default()
            })
            .expect("create");
        let pid = created.spec.profile_id.clone();
        let mut payload = mgr_a.export_e2ee_payload(&pid).expect("export");
        payload.updated_at_ms = 200_000;

        // First import on B creates profile cleanly.
        let imported = mgr_b
            .import_e2ee_payload(&payload)
            .expect("import 1")
            .expect("record present");
        assert_eq!(imported.spec.name, "Shop A");
        assert!(imported.e2ee_synced);

        // Stale remote snapshot (older updated_at_ms) MUST NOT overwrite newer local rename.
        let mut local_newer = mgr_b.get_profile(&pid).expect("get B");
        local_newer.spec.name = "Shop A Renamed Locally".to_string();
        local_newer.updated_at_ms = 300_000;
        mgr_b.upsert_record(&local_newer).expect("upsert newer");

        let kept = mgr_b
            .import_e2ee_payload(&payload)
            .expect("import stale")
            .expect("still present");
        assert_eq!(kept.spec.name, "Shop A Renamed Locally");

        // Newer deletion tombstone removes profile from B.
        let tombstone =
            FingerprintProfileManager::build_deleted_e2ee_payload(&pid, 400_000).expect("tombstone");
        let deleted = mgr_b.import_e2ee_payload(&tombstone).expect("import tombstone");
        assert!(deleted.is_none());
        assert!(mgr_b.get_profile(&pid).is_err());
    }
}

