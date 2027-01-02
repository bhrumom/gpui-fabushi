use crate::db::{ServerDatabase, SqliteResultExt};
use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, AeadCore, KeyInit, OsRng},
};
use fabushi_core::error::{Result, TelegramError};
use fabushi_proto::computer_contracts::{
    AuthorizedControllerEntry, BotComputerProfileDto, CloudAuthMethod, ComputerNodeDto,
    ComputerNodeKind, ComputerRunPolicy, RegisterLocalComputerRequest, UpdateBotComputerRequest,
    UpdateComputerPolicyRequest, UpsertCloudComputerRequest,
};
use fabushi_proto::tailnet_contracts::{
    TailnetEndpoint, TailnetPeerDescriptor, TailnetRegisterRequest, TailnetRelayMode,
};
use hkdf::Hkdf;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use zeroize::Zeroizing;

pub const DEFAULT_SANDBOX_NODE_ID: &str = "sandbox:default";
pub const LOCAL_NODE_HEARTBEAT_TTL_MS: i64 = 60_000;
pub const MAX_THUMBNAIL_DATA_URL_BYTES: usize = 256 * 1024;
const FABUSHI_COMPUTER_SECRET_ENV: &str = "FABUSHI_COMPUTER_SECRET_KEY";
const LEGACY_COMPUTER_SECRET_ENV: &str = "GPUI_COMPUTER_SECRET_KEY";
const COMPUTER_MASTER_KEY_FILENAME: &str = "computer_master.key";
const COMPUTER_HKDF_INFO: &[u8] = b"gpui-telegram-computer-node-secret-v1";

pub const MIGRATION_V28_COMPUTER_CONTROL: &str = r#"
CREATE TABLE IF NOT EXISTS computer_nodes (
    node_id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    ip_address TEXT NOT NULL DEFAULT '',
    host TEXT,
    ssh_port INTEGER,
    ssh_username TEXT,
    auth_method TEXT,
    agent_endpoint_url TEXT,
    workdir TEXT,
    encrypted_secret BLOB,
    secret_nonce BLOB,
    os_name TEXT NOT NULL DEFAULT '',
    resolution TEXT NOT NULL DEFAULT '',
    device_id TEXT,
    run_policy TEXT NOT NULL DEFAULT 'ask_every_time',
    authorized_controllers_json TEXT NOT NULL DEFAULT '[]',
    last_seen_ms INTEGER NOT NULL DEFAULT 0,
    latest_frame_data_url TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_computer_nodes_owner_kind
    ON computer_nodes(owner_user_id, kind);

CREATE UNIQUE INDEX IF NOT EXISTS idx_computer_nodes_owner_device_id
    ON computer_nodes(owner_user_id, device_id)
    WHERE device_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS bot_computer_configs (
    owner_user_id INTEGER NOT NULL,
    bot_id INTEGER NOT NULL,
    bound_node_id TEXT,
    persona_prompt TEXT NOT NULL DEFAULT '',
    preferred_model TEXT NOT NULL DEFAULT '',
    approval_mode TEXT NOT NULL DEFAULT 'always_allow_authorized',
    allow_cross_device_control INTEGER NOT NULL DEFAULT 1,
    allow_cloud_self_config INTEGER NOT NULL DEFAULT 1,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (owner_user_id, bot_id)
) STRICT;

CREATE TABLE IF NOT EXISTS computer_command_audit (
    command_id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    node_id TEXT NOT NULL,
    caller_label TEXT NOT NULL,
    op_summary TEXT NOT NULL,
    ok INTEGER NOT NULL,
    exit_code INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_computer_command_audit_owner_time
    ON computer_command_audit(owner_user_id, created_at_ms DESC);
"#;

pub const MIGRATION_V30_TAILNET_MESH: &str = r#"
ALTER TABLE computer_nodes ADD COLUMN tailnet_ip TEXT;
ALTER TABLE computer_nodes ADD COLUMN machine_public_key TEXT;
ALTER TABLE computer_nodes ADD COLUMN node_public_key TEXT;
ALTER TABLE computer_nodes ADD COLUMN disco_public_key TEXT;
ALTER TABLE computer_nodes ADD COLUMN endpoints_json TEXT NOT NULL DEFAULT '[]';
"#;

pub const MIGRATION_V58_REMOTE_CONTROL_PRO: &str = r#"
ALTER TABLE computer_nodes ADD COLUMN hardware_fingerprint TEXT;
ALTER TABLE computer_nodes ADD COLUMN app_version TEXT NOT NULL DEFAULT '';
ALTER TABLE computer_nodes ADD COLUMN capabilities_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE computer_nodes ADD COLUMN tags_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE computer_nodes ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0;
ALTER TABLE computer_nodes ADD COLUMN wol_mac_address TEXT;
ALTER TABLE computer_nodes ADD COLUMN last_test_ok INTEGER;
ALTER TABLE computer_nodes ADD COLUMN last_test_at_ms INTEGER;
CREATE UNIQUE INDEX IF NOT EXISTS idx_computer_nodes_owner_tailnet_ip
    ON computer_nodes(owner_user_id, tailnet_ip)
    WHERE tailnet_ip IS NOT NULL AND tailnet_ip != '';
ALTER TABLE remote_assist_devices ADD COLUMN code_salt TEXT;
ALTER TABLE remote_sessions ADD COLUMN consent_status TEXT NOT NULL DEFAULT 'approved';
ALTER TABLE remote_sessions ADD COLUMN permissions_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE remote_sessions ADD COLUMN bitrate_kbps INTEGER;
ALTER TABLE remote_sessions ADD COLUMN packet_loss_pct REAL;
ALTER TABLE remote_sessions ADD COLUMN codec TEXT;
ALTER TABLE remote_sessions ADD COLUMN token_expires_at_ms INTEGER;
ALTER TABLE remote_sessions ADD COLUMN family_id TEXT;
"#;

/// Allocates a deterministic collision-free RFC 6598 CGNAT IPv4 address (`100.<64..=127>.<0..=255>.<1..=254>`).
pub fn allocate_tailnet_ipv4(
    owner_user_id: u64,
    key_seed: &str,
    existing_ips: &HashMap<String, String>,
) -> String {
    if let Some(existing) = existing_ips.get(key_seed) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let used_ips: HashSet<&str> = existing_ips
        .values()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let seed = key_seed.trim();
    for attempt in 0u64..4096 {
        let mut hasher = Sha256::new();
        hasher.update(b"gpui-tailnet-ipv4-v1|");
        hasher.update(owner_user_id.to_le_bytes());
        hasher.update(b"|");
        hasher.update(seed.as_bytes());
        hasher.update(b"|");
        hasher.update(attempt.to_le_bytes());
        let digest = hasher.finalize();
        let b1 = 64 + (digest[0] % 64);
        let b2 = digest[1];
        let b3 = 1 + (digest[2] % 254);
        let candidate = format!("100.{b1}.{b2}.{b3}");
        if !used_ips.contains(candidate.as_str()) {
            return candidate;
        }
    }
    for b1 in 64u8..=127 {
        for b2 in 0u8..=255 {
            for b3 in 1u8..=254 {
                let candidate = format!("100.{b1}.{b2}.{b3}");
                if !used_ips.contains(candidate.as_str()) {
                    return candidate;
                }
            }
        }
    }
    "100.64.0.1".to_string()
}

#[derive(Debug, Clone)]
pub struct ComputerNodeSecretRecord {
    pub dto: ComputerNodeDto,
    pub encrypted_secret: Option<Vec<u8>>,
    pub secret_nonce: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerAuditRecord {
    pub command_id: String,
    pub owner_user_id: u64,
    pub node_id: String,
    pub caller_label: String,
    pub op_summary: String,
    pub ok: bool,
    pub exit_code: i32,
    pub created_at_ms: i64,
}

fn default_master_key_dir() -> Option<std::path::PathBuf> {
    if let Ok(home) = std::env::var("FABUSHI_HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Some(std::path::PathBuf::from(trimmed));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Some(std::path::PathBuf::from(trimmed).join(".fabushi"));
        }
    }
    None
}

fn load_or_create_master_key_file(dir: &std::path::Path) -> Result<Zeroizing<Vec<u8>>> {
    use std::io::Write;
    std::fs::create_dir_all(dir).map_err(|e| {
        TelegramError::Internal(format!(
            "Failed to create master key directory `{}`: {e}",
            dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let key_path = dir.join(COMPUTER_MASTER_KEY_FILENAME);
    if key_path.exists() {
        let raw = std::fs::read(&key_path).map_err(|e| {
            TelegramError::Internal(format!(
                "Failed to read master key file `{}`: {e}",
                key_path.display()
            ))
        })?;
        let trimmed: Vec<u8> = raw
            .iter()
            .copied()
            .skip_while(|b| b.is_ascii_whitespace())
            .collect();
        if trimmed.len() >= 16 {
            return Ok(Zeroizing::new(trimmed));
        }
        return Err(TelegramError::Internal(format!(
            "Master key file `{}` is corrupted or too short (< 16 bytes)",
            key_path.display()
        )));
    }

    let mut fresh = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut *fresh).map_err(|e| {
        TelegramError::Internal(format!(
            "CSPRNG failed while generating computer master key: {e}"
        ))
    })?;
    let mut hex_key = Zeroizing::new(String::with_capacity(64));
    for b in fresh.iter() {
        hex_key.push_str(&format!("{b:02x}"));
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(&key_path) {
        Ok(mut f) => {
            f.write_all(hex_key.as_bytes()).map_err(|e| {
                TelegramError::Internal(format!(
                    "Failed to write master key file `{}`: {e}",
                    key_path.display()
                ))
            })?;
            let _ = f.sync_all();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
            }
            Ok(Zeroizing::new(hex_key.as_bytes().to_vec()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let raw = std::fs::read(&key_path).map_err(|read_err| {
                TelegramError::Internal(format!(
                    "Failed to read concurrently created master key `{}`: {read_err}",
                    key_path.display()
                ))
            })?;
            if raw.len() < 16 {
                return Err(TelegramError::Internal(
                    "Concurrently created master key file is too short".into(),
                ));
            }
            Ok(Zeroizing::new(raw))
        }
        Err(e) => Err(TelegramError::Internal(format!(
            "Failed to create 0600 master key file `{}`: {e}",
            key_path.display()
        ))),
    }
}

/// Fail-closed master key resolution:
/// 1. `FABUSHI_COMPUTER_SECRET_KEY` (canonical)
/// 2. `GPUI_COMPUTER_SECRET_KEY` (read-only legacy fallback)
/// 3. Auto-load / persist a `0600` random key file in `data_dir` (or `$FABUSHI_HOME` / `~/.fabushi`).
/// Never falls back to a public hardcoded constant in production.
pub fn resolve_computer_master_key_strict(
    data_dir: Option<&std::path::Path>,
) -> Result<Zeroizing<Vec<u8>>> {
    if let Ok(raw) = std::env::var(FABUSHI_COMPUTER_SECRET_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(Zeroizing::new(trimmed.as_bytes().to_vec()));
        }
    }
    if let Ok(raw) = std::env::var(LEGACY_COMPUTER_SECRET_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(Zeroizing::new(trimmed.as_bytes().to_vec()));
        }
    }
    if let Some(dir) = data_dir {
        return load_or_create_master_key_file(dir);
    }
    if let Some(dir) = default_master_key_dir() {
        return load_or_create_master_key_file(&dir);
    }
    #[cfg(test)]
    {
        return Ok(Zeroizing::new(
            b"fabushi-unit-test-only-computer-master-key-v1".to_vec(),
        ));
    }
    #[cfg(not(test))]
    Err(TelegramError::Internal(
        "Missing FABUSHI_COMPUTER_SECRET_KEY and no writable data directory for 0600 master key file"
            .to_string(),
    ))
}

pub fn resolve_computer_master_key() -> Zeroizing<Vec<u8>> {
    resolve_computer_master_key_strict(None).expect(
        "Failed to resolve computer master encryption key (set FABUSHI_COMPUTER_SECRET_KEY or ensure writable FABUSHI_HOME)",
    )
}

fn derive_owner_key(master_secret: &[u8], owner_user_id: u64) -> Result<Zeroizing<[u8; 32]>> {
    let salt = owner_user_id.to_le_bytes();
    let hk = Hkdf::<Sha256>::new(Some(&salt), master_secret);
    let mut key = Zeroizing::new([0u8; 32]);
    hk.expand(COMPUTER_HKDF_INFO, &mut *key)
        .map_err(|e| TelegramError::Internal(format!("HKDF key derivation failed: {e}")))?;
    Ok(key)
}

pub fn encrypt_computer_secret(
    master_secret: &[u8],
    owner_user_id: u64,
    plaintext: &str,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let key = derive_owner_key(master_secret, owner_user_id)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&*key)
        .map_err(|e| TelegramError::Internal(format!("Cipher init failed: {e}")))?;
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let secret_buf = Zeroizing::new(plaintext.as_bytes().to_vec());
    let ciphertext = cipher
        .encrypt(&nonce, secret_buf.as_slice())
        .map_err(|e| TelegramError::Internal(format!("Secret encryption failed: {e}")))?;
    Ok((ciphertext, nonce.to_vec()))
}

pub fn decrypt_computer_secret(
    master_secret: &[u8],
    owner_user_id: u64,
    ciphertext: &[u8],
    nonce_bytes: &[u8],
) -> Result<Zeroizing<String>> {
    if nonce_bytes.len() != 12 {
        return Err(TelegramError::Internal(format!(
            "Invalid secret nonce length: {}",
            nonce_bytes.len()
        )));
    }
    let key = derive_owner_key(master_secret, owner_user_id)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&*key)
        .map_err(|e| TelegramError::Internal(format!("Cipher init failed: {e}")))?;
    let nonce = Nonce::from_slice(nonce_bytes);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| TelegramError::Internal(format!("Secret decryption failed: {e}")))?,
    );
    let s = String::from_utf8(plaintext.to_vec())
        .map_err(|e| TelegramError::Internal(format!("Decrypted secret is not UTF-8: {e}")))?;
    Ok(Zeroizing::new(s))
}

pub fn parse_node_kind(raw: &str) -> ComputerNodeKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "local_device" => ComputerNodeKind::LocalDevice,
        "cloud_server" => ComputerNodeKind::CloudServer,
        "cloud_sandbox" => ComputerNodeKind::CloudSandbox,
        "local_vm" => ComputerNodeKind::LocalVm,
        _ => ComputerNodeKind::CloudServer,
    }
}

pub fn parse_run_policy(raw: &str, default_kind: ComputerNodeKind) -> ComputerRunPolicy {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ask_every_time" => ComputerRunPolicy::AskEveryTime,
        "allow_read_only" => ComputerRunPolicy::AllowReadOnly,
        "always_allow_authorized" => ComputerRunPolicy::AlwaysAllowAuthorized,
        "disabled" => ComputerRunPolicy::Disabled,
        _ => ComputerRunPolicy::default_for_kind(default_kind),
    }
}

pub fn parse_cloud_auth_method(raw: &str) -> Option<CloudAuthMethod> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ssh_password" | "password" => Some(CloudAuthMethod::SshPassword),
        "ssh_private_key" | "private_key" | "key" => Some(CloudAuthMethod::SshPrivateKey),
        "agent_http_token" | "http_token" | "agent_token" | "token" => {
            Some(CloudAuthMethod::AgentHttpToken)
        }
        _ => None,
    }
}

fn sandbox_storage_id(owner_user_id: u64) -> String {
    format!("sandbox:{owner_user_id}")
}

fn to_storage_node_id(owner_user_id: u64, external_node_id: &str) -> String {
    let trimmed = external_node_id.trim();
    if trimmed == DEFAULT_SANDBOX_NODE_ID {
        sandbox_storage_id(owner_user_id)
    } else {
        trimmed.to_string()
    }
}

fn to_external_node_id(owner_user_id: u64, storage_node_id: &str) -> String {
    if storage_node_id == sandbox_storage_id(owner_user_id)
        || storage_node_id == DEFAULT_SANDBOX_NODE_ID
    {
        DEFAULT_SANDBOX_NODE_ID.to_string()
    } else {
        storage_node_id.to_string()
    }
}

fn normalize_bound_node_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("sandbox:") {
        if rest == "default" || rest.chars().all(|c| c.is_ascii_digit()) {
            return DEFAULT_SANDBOX_NODE_ID.to_string();
        }
    }
    trimmed.to_string()
}

pub fn default_virtual_sandbox_dto(
    owner_user_id: u64,
    bound_bot_ids: Vec<u64>,
    now_ms: i64,
) -> ComputerNodeDto {
    ComputerNodeDto {
        node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
        owner_user_id,
        kind: ComputerNodeKind::CloudSandbox,
        display_name: "Fabushi Cloud Sandbox".to_string(),
        ip_address: "127.0.0.1".to_string(),
        host: Some("sandbox.local".to_string()),
        ssh_port: None,
        ssh_username: None,
        auth_method: None,
        agent_endpoint_url: None,
        workdir: Some(
            std::env::temp_dir()
                .join(format!("gpui_sandbox_{owner_user_id}"))
                .to_string_lossy()
                .to_string(),
        ),
        has_saved_credential: true,
        os_name: format!("Sandbox ({})", std::env::consts::OS),
        resolution: "headless".to_string(),
        online: true,
        is_current_device: false,
        device_id: None,
        tier_badge: ComputerNodeKind::CloudSandbox
            .default_tier_badge()
            .to_string(),
        run_policy: ComputerRunPolicy::default_for_kind(ComputerNodeKind::CloudSandbox),
        authorized_controllers: Vec::new(),
        bound_bot_ids,
        last_seen_ms: now_ms,
        latest_frame_data_url: None,
        tailnet_ip: None,
        derp_connected: false,
        relay_mode: Some("local_sandbox".to_string()),
        latency_ms: Some(0),
        app_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        capabilities: vec!["files".to_string()],
        active_session_count: 0,
        hardware_fingerprint: None,
        is_favorite: false,
        tags: vec!["sandbox".to_string()],
        wol_mac_address: None,
    }
}

#[derive(Debug)]
struct RawComputerNodeRow {
    node_id: String,
    owner_user_id: i64,
    kind: String,
    display_name: String,
    ip_address: String,
    host: Option<String>,
    ssh_port: Option<i64>,
    ssh_username: Option<String>,
    auth_method: Option<String>,
    agent_endpoint_url: Option<String>,
    workdir: Option<String>,
    encrypted_secret: Option<Vec<u8>>,
    secret_nonce: Option<Vec<u8>>,
    os_name: String,
    resolution: String,
    device_id: Option<String>,
    run_policy: String,
    authorized_controllers_json: String,
    last_seen_ms: i64,
    latest_frame_data_url: Option<String>,
    created_at_ms: i64,
    tailnet_ip: Option<String>,
    machine_public_key: Option<String>,
    node_public_key: Option<String>,
    disco_public_key: Option<String>,
    endpoints_json: String,
    hardware_fingerprint: Option<String>,
    app_version: String,
    capabilities_json: String,
    tags_json: String,
    is_favorite: bool,
    wol_mac_address: Option<String>,
    last_test_ok: Option<bool>,
    last_test_at_ms: Option<i64>,
}

impl RawComputerNodeRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            node_id: row.get(0)?,
            owner_user_id: row.get(1)?,
            kind: row.get(2)?,
            display_name: row.get(3)?,
            ip_address: row.get(4)?,
            host: row.get(5)?,
            ssh_port: row.get(6)?,
            ssh_username: row.get(7)?,
            auth_method: row.get(8)?,
            agent_endpoint_url: row.get(9)?,
            workdir: row.get(10)?,
            encrypted_secret: row.get(11)?,
            secret_nonce: row.get(12)?,
            os_name: row.get(13)?,
            resolution: row.get(14)?,
            device_id: row.get(15)?,
            run_policy: row.get(16)?,
            authorized_controllers_json: row.get(17)?,
            last_seen_ms: row.get(18)?,
            latest_frame_data_url: row.get(19)?,
            created_at_ms: row.get(20)?,
            tailnet_ip: row.get(21)?,
            machine_public_key: row.get(22)?,
            node_public_key: row.get(23)?,
            disco_public_key: row.get(24)?,
            endpoints_json: row
                .get::<_, Option<String>>(25)?
                .unwrap_or_else(|| "[]".to_string()),
            hardware_fingerprint: row.get(26)?,
            app_version: row.get::<_, Option<String>>(27)?.unwrap_or_default(),
            capabilities_json: row
                .get::<_, Option<String>>(28)?
                .unwrap_or_else(|| "[]".to_string()),
            tags_json: row
                .get::<_, Option<String>>(29)?
                .unwrap_or_else(|| "[]".to_string()),
            is_favorite: row.get::<_, Option<i64>>(30)?.unwrap_or(0) != 0,
            wol_mac_address: row.get(31)?,
            last_test_ok: row.get::<_, Option<i64>>(32)?.map(|v| v != 0),
            last_test_at_ms: row.get(33)?,
        })
    }

    fn into_secret_record(
        self,
        owner_user_id: u64,
        current_device_id: Option<&str>,
        bound_bot_ids_map: &HashMap<String, Vec<u64>>,
        now_ms: i64,
    ) -> ComputerNodeSecretRecord {
        let kind = parse_node_kind(&self.kind);
        let run_policy = parse_run_policy(&self.run_policy, kind);
        let auth_method = self
            .auth_method
            .as_deref()
            .and_then(parse_cloud_auth_method);
        let authorized_controllers: Vec<AuthorizedControllerEntry> =
            serde_json::from_str(&self.authorized_controllers_json).unwrap_or_default();
        let external_node_id = to_external_node_id(owner_user_id, &self.node_id);
        let has_saved_credential = self
            .encrypted_secret
            .as_ref()
            .is_some_and(|b| !b.is_empty())
            && self.secret_nonce.as_ref().is_some_and(|n| n.len() == 12);
        let is_current_device = kind == ComputerNodeKind::LocalDevice
            && current_device_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|cur| self.device_id.as_deref() == Some(cur));
        let online = match kind {
            ComputerNodeKind::LocalDevice => {
                self.last_seen_ms > 0
                    && now_ms.saturating_sub(self.last_seen_ms) < LOCAL_NODE_HEARTBEAT_TTL_MS
            }
            ComputerNodeKind::LocalVm => {
                if self.last_test_ok == Some(false) {
                    false
                } else if self.last_seen_ms > 0 {
                    now_ms.saturating_sub(self.last_seen_ms) < LOCAL_NODE_HEARTBEAT_TTL_MS
                } else {
                    self.last_test_ok == Some(true)
                }
            }
            ComputerNodeKind::CloudSandbox => true,
            // CloudServer online state reflects actual verified reachability (`last_test_ok`),
            // never merely having a saved credential.
            ComputerNodeKind::CloudServer => self.last_test_ok == Some(true),
        };
        let bound_bot_ids = bound_bot_ids_map
            .get(&external_node_id)
            .cloned()
            .unwrap_or_default();
        let last_seen_ms = if kind == ComputerNodeKind::CloudSandbox && self.last_seen_ms == 0 {
            now_ms.max(self.created_at_ms)
        } else {
            self.last_seen_ms
        };
        let workdir = if kind == ComputerNodeKind::CloudSandbox {
            self.workdir.or_else(|| {
                Some(
                    std::env::temp_dir()
                        .join(format!("gpui_sandbox_{owner_user_id}"))
                        .to_string_lossy()
                        .to_string(),
                )
            })
        } else {
            self.workdir
        };
        let tailnet_ip = self
            .tailnet_ip
            .clone()
            .map(|ip| ip.trim().to_string())
            .filter(|ip| !ip.is_empty());
        let host = if kind == ComputerNodeKind::LocalDevice {
            self.host
                .filter(|h| !h.trim().is_empty())
                .or_else(|| tailnet_ip.clone())
        } else {
            self.host
        };
        let latest_frame_data_url = self
            .latest_frame_data_url
            .filter(|f| f.len() <= MAX_THUMBNAIL_DATA_URL_BYTES);
        let capabilities: Vec<String> =
            serde_json::from_str(&self.capabilities_json).unwrap_or_default();
        let tags: Vec<String> = serde_json::from_str(&self.tags_json).unwrap_or_default();
        let app_version = {
            let trimmed = self.app_version.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let relay_mode = match kind {
            ComputerNodeKind::LocalDevice => {
                if online {
                    Some(TailnetRelayMode::HttpFallback.as_str().to_string())
                } else {
                    Some(TailnetRelayMode::Offline.as_str().to_string())
                }
            }
            ComputerNodeKind::LocalVm => {
                if online {
                    Some("local_vm".to_string())
                } else {
                    Some(TailnetRelayMode::Offline.as_str().to_string())
                }
            }
            ComputerNodeKind::CloudSandbox => Some("local_sandbox".to_string()),
            ComputerNodeKind::CloudServer => {
                if online {
                    Some(
                        auth_method
                            .map(|m| m.as_str())
                            .unwrap_or("cloud")
                            .to_string(),
                    )
                } else {
                    Some(TailnetRelayMode::Offline.as_str().to_string())
                }
            }
        };
        let _ = self.last_test_at_ms;

        ComputerNodeSecretRecord {
            dto: ComputerNodeDto {
                node_id: external_node_id,
                owner_user_id: self.owner_user_id.max(0) as u64,
                kind,
                display_name: self.display_name,
                ip_address: self.ip_address,
                host,
                ssh_port: self.ssh_port.and_then(|p| u16::try_from(p).ok()),
                ssh_username: self.ssh_username,
                auth_method,
                agent_endpoint_url: self.agent_endpoint_url,
                workdir,
                has_saved_credential,
                os_name: self.os_name,
                resolution: self.resolution,
                online,
                is_current_device,
                device_id: self.device_id,
                tier_badge: kind.default_tier_badge().to_string(),
                run_policy,
                authorized_controllers,
                bound_bot_ids,
                last_seen_ms,
                latest_frame_data_url,
                tailnet_ip,
                derp_connected: false,
                relay_mode,
                latency_ms: None,
                app_version,
                capabilities,
                active_session_count: 0,
                hardware_fingerprint: self.hardware_fingerprint,
                is_favorite: self.is_favorite,
                tags,
                wol_mac_address: self.wol_mac_address,
            },
            encrypted_secret: self.encrypted_secret,
            secret_nonce: self.secret_nonce,
        }
    }

    fn into_tailnet_peer(
        self,
        owner_user_id: u64,
        now_ms: i64,
        connected_device_ids: &HashSet<String>,
    ) -> TailnetPeerDescriptor {
        let external_node_id = to_external_node_id(owner_user_id, &self.node_id);
        let dev_id = self.device_id.unwrap_or_default();
        let derp_connected = !dev_id.is_empty() && connected_device_ids.contains(&dev_id);
        let online = derp_connected
            || (self.last_seen_ms > 0
                && now_ms.saturating_sub(self.last_seen_ms) < LOCAL_NODE_HEARTBEAT_TTL_MS);
        let relay_mode = if derp_connected {
            TailnetRelayMode::DerpRelay
        } else if online {
            TailnetRelayMode::HttpFallback
        } else {
            TailnetRelayMode::Offline
        };
        let tailnet_ip = self
            .tailnet_ip
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.host.filter(|s| !s.trim().is_empty()))
            .unwrap_or_default();
        let endpoints: Vec<TailnetEndpoint> =
            serde_json::from_str(&self.endpoints_json).unwrap_or_default();
        let authorized_controllers: Vec<AuthorizedControllerEntry> =
            serde_json::from_str(&self.authorized_controllers_json).unwrap_or_default();
        let run_policy = parse_run_policy(&self.run_policy, ComputerNodeKind::LocalDevice);

        TailnetPeerDescriptor {
            node_id: external_node_id,
            device_id: dev_id,
            display_name: self.display_name,
            tailnet_ip,
            lan_ip: self.ip_address,
            os_name: self.os_name,
            resolution: self.resolution,
            machine_public_key: self.machine_public_key.unwrap_or_default(),
            node_public_key: self.node_public_key.unwrap_or_default(),
            disco_public_key: self.disco_public_key.unwrap_or_default(),
            endpoints,
            derp_region: "primary".to_string(),
            derp_connected,
            online,
            relay_mode,
            latency_ms: None,
            run_policy,
            authorized_controllers,
            last_seen_ms: self.last_seen_ms,
        }
    }
}

const SELECT_NODE_COLS: &str = r#"
    node_id, owner_user_id, kind, display_name, ip_address, host, ssh_port,
    ssh_username, auth_method, agent_endpoint_url, workdir, encrypted_secret,
    secret_nonce, os_name, resolution, device_id, run_policy,
    authorized_controllers_json, last_seen_ms, latest_frame_data_url, created_at_ms,
    tailnet_ip, machine_public_key, node_public_key, disco_public_key, endpoints_json,
    hardware_fingerprint, app_version, capabilities_json, tags_json, is_favorite,
    wol_mac_address, last_test_ok, last_test_at_ms
"#;

fn load_existing_tailnet_ips_in_tx(
    conn: &rusqlite::Connection,
    owner_user_id: u64,
) -> Result<HashMap<String, String>> {
    let mut stmt = conn
        .prepare_cached(
            r#"
            SELECT node_id, device_id, machine_public_key, tailnet_ip
            FROM computer_nodes
            WHERE owner_user_id = ?1
              AND tailnet_ip IS NOT NULL
              AND tailnet_ip != ''
            "#,
        )
        .map_db()?;
    let mut rows = stmt.query(params![owner_user_id as i64]).map_db()?;
    let mut map = HashMap::new();
    while let Some(row) = rows.next().map_db()? {
        let nid: String = row.get(0).map_db()?;
        let dev_id: Option<String> = row.get(1).map_db()?;
        let mkey: Option<String> = row.get(2).map_db()?;
        let tip: String = row.get(3).map_db()?;
        if !tip.trim().is_empty() {
            map.insert(nid, tip.clone());
            if let Some(d) = dev_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                map.insert(d, tip.clone());
            }
            if let Some(k) = mkey.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                map.insert(k, tip);
            }
        }
    }
    Ok(map)
}

impl ServerDatabase {
    fn load_bound_bot_ids_map(&self, owner_user_id: u64) -> Result<HashMap<String, Vec<u64>>> {
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    r#"
                    SELECT bot_id, bound_node_id
                    FROM bot_computer_configs
                    WHERE owner_user_id = ?1 AND bound_node_id IS NOT NULL
                    ORDER BY bot_id ASC
                    "#,
                )
                .map_db()?;
            let mut rows = stmt.query(params![owner_user_id as i64]).map_db()?;
            let mut map: HashMap<String, Vec<u64>> = HashMap::new();
            while let Some(row) = rows.next().map_db()? {
                let bot_id: i64 = row.get(0).map_db()?;
                let bound_node_id: String = row.get(1).map_db()?;
                let normalized = normalize_bound_node_id(&bound_node_id);
                if !normalized.is_empty() && bot_id > 0 {
                    map.entry(normalized).or_default().push(bot_id as u64);
                }
            }
            Ok(map)
        })
    }

    pub fn list_computer_nodes(
        &self,
        owner_user_id: u64,
        current_device_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<ComputerNodeDto>> {
        let bound_map = self.load_bound_bot_ids_map(owner_user_id)?;
        let rows = self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_NODE_COLS} FROM computer_nodes WHERE owner_user_id = ?1 ORDER BY created_at_ms ASC, node_id ASC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let mapped = stmt.query_map(params![owner_user_id as i64], RawComputerNodeRow::from_row).map_db()?;
            let mut out = Vec::new();
            for item in mapped { out.push(item.map_db()?); }
            Ok(out)
        })?;

        let mut local_nodes = Vec::new();
        let mut cloud_nodes = Vec::new();
        let mut sandbox_node: Option<ComputerNodeDto> = None;

        for raw in rows {
            let dto = raw
                .into_secret_record(owner_user_id, current_device_id, &bound_map, now_ms)
                .dto;
            match dto.kind {
                ComputerNodeKind::LocalDevice | ComputerNodeKind::LocalVm => local_nodes.push(dto),
                ComputerNodeKind::CloudServer => cloud_nodes.push(dto),
                ComputerNodeKind::CloudSandbox => {
                    if dto.node_id == DEFAULT_SANDBOX_NODE_ID {
                        sandbox_node = Some(dto);
                    } else {
                        cloud_nodes.push(dto);
                    }
                }
            }
        }

        let mut combined = Vec::with_capacity(local_nodes.len() + cloud_nodes.len() + 1);
        combined.extend(local_nodes);
        combined.extend(cloud_nodes);
        combined.push(sandbox_node.unwrap_or_else(|| {
            default_virtual_sandbox_dto(
                owner_user_id,
                bound_map
                    .get(DEFAULT_SANDBOX_NODE_ID)
                    .cloned()
                    .unwrap_or_default(),
                now_ms,
            )
        }));
        Ok(combined)
    }

    pub fn get_computer_node_with_secret(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        current_device_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<ComputerNodeSecretRecord>> {
        let bound_map = self.load_bound_bot_ids_map(owner_user_id)?;
        let storage_id = to_storage_node_id(owner_user_id, external_node_id);

        let raw = self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_NODE_COLS} FROM computer_nodes WHERE owner_user_id = ?1 AND node_id = ?2 LIMIT 1"
            );
            conn.query_row(&sql, params![owner_user_id as i64, &storage_id], RawComputerNodeRow::from_row).optional()
            .map_db()
        })?;

        if let Some(raw) = raw {
            return Ok(Some(raw.into_secret_record(
                owner_user_id,
                current_device_id,
                &bound_map,
                now_ms,
            )));
        }

        if external_node_id.trim() == DEFAULT_SANDBOX_NODE_ID {
            return Ok(Some(ComputerNodeSecretRecord {
                dto: default_virtual_sandbox_dto(
                    owner_user_id,
                    bound_map
                        .get(DEFAULT_SANDBOX_NODE_ID)
                        .cloned()
                        .unwrap_or_default(),
                    now_ms,
                ),
                encrypted_secret: None,
                secret_nonce: None,
            }));
        }

        Ok(None)
    }

    pub fn get_computer_node(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        current_device_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<ComputerNodeDto>> {
        Ok(self
            .get_computer_node_with_secret(
                owner_user_id,
                external_node_id,
                current_device_id,
                now_ms,
            )?
            .map(|rec| rec.dto))
    }

    pub fn get_computer_node_by_device_id(
        &self,
        owner_user_id: u64,
        device_id: &str,
        current_device_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<ComputerNodeDto>> {
        let dev = device_id.trim();
        if dev.is_empty() {
            return Ok(None);
        }
        let bound_map = self.load_bound_bot_ids_map(owner_user_id)?;
        let raw = self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_NODE_COLS} FROM computer_nodes WHERE owner_user_id = ?1 AND device_id = ?2 LIMIT 1"
            );
            conn.query_row(&sql, params![owner_user_id as i64, dev], RawComputerNodeRow::from_row)
                .optional()
                .map_db()
        })?;
        Ok(raw.map(|r| {
            r.into_secret_record(owner_user_id, current_device_id, &bound_map, now_ms)
                .dto
        }))
    }

    /// Returns the pinned `machine_public_key` for `(owner_user_id, device_id)` if already set.
    pub fn get_pinned_machine_public_key(
        &self,
        owner_user_id: u64,
        device_id: &str,
    ) -> Result<Option<String>> {
        let dev = device_id.trim();
        if dev.is_empty() {
            return Ok(None);
        }
        self.pool.with_reader(|conn| {
            let key: Option<Option<String>> = conn
                .query_row(
                    "SELECT machine_public_key FROM computer_nodes WHERE owner_user_id = ?1 AND device_id = ?2 LIMIT 1",
                    params![owner_user_id as i64, dev],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            Ok(key
                .flatten()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()))
        })
    }

    pub fn upsert_local_computer_node(
        &self,
        owner_user_id: u64,
        req: &RegisterLocalComputerRequest,
        now_ms: i64,
    ) -> Result<ComputerNodeDto> {
        let device_id = req.device_id.trim();
        if device_id.is_empty() {
            return Err(TelegramError::Validation(
                "device_id must not be empty".to_string(),
            ));
        }

        let display_name = if req.display_name.trim().is_empty() {
            format!("Device {device_id}")
        } else {
            req.display_name.trim().to_string()
        };
        let ip_address = req.ip_address.trim().to_string();
        let os_name = req.os_name.trim().to_string();
        let resolution = req.resolution.trim().to_string();

        let node_id = self.pool.with_transaction(|tx| {
            let existing_row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT node_id, tailnet_ip FROM computer_nodes WHERE owner_user_id = ?1 AND device_id = ?2 LIMIT 1",
                    params![owner_user_id as i64, device_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_db()?;

            let (node_id, existing_tailnet_ip) = match existing_row {
                Some((nid, tip)) => (nid, tip.filter(|s| !s.trim().is_empty())),
                None => (format!("local:{owner_user_id}:{device_id}"), None),
            };
            let tailnet_ip = match existing_tailnet_ip {
                Some(ip) => ip,
                None => {
                    let existing_ips = load_existing_tailnet_ips_in_tx(tx, owner_user_id)?;
                    allocate_tailnet_ipv4(owner_user_id, device_id, &existing_ips)
                }
            };

            tx.execute(
                r#"
                INSERT INTO computer_nodes (
                    node_id, owner_user_id, kind, display_name, ip_address, host,
                    os_name, resolution, device_id, run_policy,
                    authorized_controllers_json, last_seen_ms, created_at_ms, updated_at_ms,
                    tailnet_ip
                ) VALUES (?1, ?2, 'local_device', ?3, ?4, ?5, ?6, ?7, ?8, 'ask_every_time', '[]', ?9, ?9, ?9, ?5)
                ON CONFLICT(node_id) DO UPDATE SET
                    display_name = excluded.display_name,
                    ip_address = excluded.ip_address,
                    host = COALESCE(NULLIF(computer_nodes.tailnet_ip, ''), excluded.tailnet_ip),
                    tailnet_ip = COALESCE(NULLIF(computer_nodes.tailnet_ip, ''), excluded.tailnet_ip),
                    os_name = excluded.os_name,
                    resolution = excluded.resolution,
                    device_id = excluded.device_id,
                    last_seen_ms = excluded.last_seen_ms,
                    updated_at_ms = excluded.updated_at_ms
                "#,
                params![
                    &node_id,
                    owner_user_id as i64,
                    &display_name,
                    &ip_address,
                    &tailnet_ip,
                    &os_name,
                    &resolution,
                    device_id,
                    now_ms,
                ],
            )
            .map_db()?;
            Ok(node_id)
        })?;

        self.get_computer_node(owner_user_id, &node_id, Some(device_id), now_ms)?
            .ok_or_else(|| TelegramError::Internal("Failed to reload upserted local node".into()))
    }

    pub fn upsert_tailnet_computer_node(
        &self,
        owner_user_id: u64,
        req: &TailnetRegisterRequest,
        now_ms: i64,
    ) -> Result<TailnetPeerDescriptor> {
        self.upsert_tailnet_computer_node_with_fingerprint(owner_user_id, req, None, now_ms)
    }

    pub fn upsert_tailnet_computer_node_with_fingerprint(
        &self,
        owner_user_id: u64,
        req: &TailnetRegisterRequest,
        hardware_fingerprint: Option<&str>,
        now_ms: i64,
    ) -> Result<TailnetPeerDescriptor> {
        let device_id = req.device_id.trim();
        if device_id.is_empty() {
            return Err(TelegramError::Validation(
                "device_id must not be empty".to_string(),
            ));
        }

        let display_name = if req.display_name.trim().is_empty() {
            format!("Device {device_id}")
        } else {
            req.display_name.trim().to_string()
        };
        let lan_ip = req.lan_ip.trim().to_string();
        let os_name = req.os_name.trim().to_string();
        let resolution = req.resolution.trim().to_string();
        let machine_key = req.machine_public_key.trim().to_string();
        let node_key = req.node_public_key.trim().to_string();
        let disco_key = req.disco_public_key.trim().to_string();
        let endpoints_json = serde_json::to_string(&req.endpoints)?;
        let hw_fp = hardware_fingerprint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let node_id = self.pool.with_transaction(|tx| {
            // Step 1: Primary lookup by exact verified `(owner_user_id, device_id)`.
            let existing_by_dev: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT node_id, tailnet_ip FROM computer_nodes WHERE owner_user_id = ?1 AND device_id = ?2 LIMIT 1",
                    params![owner_user_id as i64, device_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_db()?;

            // Step 2: Safe verified-identity dedup ONLY by matching `machine_public_key` or
            // `hardware_fingerprint` (NEVER by `os_name`, `display_name`, or `ip_address`!).
            let matched_dup: Option<(String, Option<String>, String, String, String, i64, Option<String>)> =
                if existing_by_dev.is_none() {
                    if !machine_key.is_empty() {
                        tx.query_row(
                            r#"
                            SELECT node_id, tailnet_ip, run_policy, authorized_controllers_json,
                                   tags_json, is_favorite, wol_mac_address
                            FROM computer_nodes
                            WHERE owner_user_id = ?1
                              AND kind = 'local_device'
                              AND machine_public_key = ?2
                            LIMIT 1
                            "#,
                            params![owner_user_id as i64, &machine_key],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                        )
                        .optional()
                        .map_db()?
                    } else if let Some(ref fp) = hw_fp {
                        tx.query_row(
                            r#"
                            SELECT node_id, tailnet_ip, run_policy, authorized_controllers_json,
                                   tags_json, is_favorite, wol_mac_address
                            FROM computer_nodes
                            WHERE owner_user_id = ?1
                              AND kind = 'local_device'
                              AND hardware_fingerprint = ?2
                              AND (machine_public_key IS NULL OR machine_public_key = '')
                            LIMIT 1
                            "#,
                            params![owner_user_id as i64, fp],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                        )
                        .optional()
                        .map_db()?
                    } else {
                        None
                    }
                } else {
                    None
                };

            let canonical_node_id = match existing_by_dev {
                Some((ref nid, _)) => nid.clone(),
                None => format!("local:{owner_user_id}:{device_id}"),
            };

            let mut preserved_policy = "ask_every_time".to_string();
            let mut preserved_controllers = "[]".to_string();
            let mut preserved_tags = "[]".to_string();
            let mut preserved_fav = 0i64;
            let mut preserved_wol: Option<String> = None;

            let existing_tailnet_ip = if let Some((_, tip)) = existing_by_dev {
                tip.filter(|s| !s.trim().is_empty())
            } else if let Some((
                old_nid,
                old_tip,
                old_policy,
                old_ctrl,
                old_tags,
                old_fav,
                old_wol,
            )) = matched_dup
            {
                preserved_policy = old_policy;
                preserved_controllers = old_ctrl;
                preserved_tags = old_tags;
                preserved_fav = old_fav;
                preserved_wol = old_wol;
                if old_nid != canonical_node_id {
                    // Migrate bot binding and remove superseded duplicate row before inserting
                    // so the unique tailnet_ip index stays satisfied cleanly.
                    tx.execute(
                        "UPDATE bot_computer_configs SET bound_node_id = ?1, updated_at_ms = ?2 WHERE owner_user_id = ?3 AND bound_node_id = ?4",
                        params![&canonical_node_id, now_ms, owner_user_id as i64, &old_nid],
                    )
                    .map_db()?;
                    tx.execute(
                        "DELETE FROM computer_nodes WHERE owner_user_id = ?1 AND node_id = ?2",
                        params![owner_user_id as i64, &old_nid],
                    )
                    .map_db()?;
                }
                old_tip.filter(|s| !s.trim().is_empty())
            } else {
                None
            };

            let tailnet_ip = match existing_tailnet_ip {
                Some(ip) => ip,
                None => {
                    let existing_ips = load_existing_tailnet_ips_in_tx(tx, owner_user_id)?;
                    let seed = if !machine_key.is_empty() {
                        machine_key.as_str()
                    } else {
                        device_id
                    };
                    allocate_tailnet_ipv4(owner_user_id, seed, &existing_ips)
                }
            };

            tx.execute(
                r#"
                INSERT INTO computer_nodes (
                    node_id, owner_user_id, kind, display_name, ip_address, host,
                    os_name, resolution, device_id, run_policy,
                    authorized_controllers_json, last_seen_ms, created_at_ms, updated_at_ms,
                    tailnet_ip, machine_public_key, node_public_key, disco_public_key, endpoints_json,
                    hardware_fingerprint, tags_json, is_favorite, wol_mac_address
                ) VALUES (
                    ?1, ?2, 'local_device', ?3, ?4, ?5,
                    ?6, ?7, ?8, ?14,
                    ?15, ?9, ?9, ?9,
                    ?5, ?10, ?11, ?12, ?13,
                    ?16, ?17, ?18, ?19
                )
                ON CONFLICT(node_id) DO UPDATE SET
                    display_name = excluded.display_name,
                    ip_address = excluded.ip_address,
                    host = excluded.host,
                    os_name = excluded.os_name,
                    resolution = excluded.resolution,
                    device_id = excluded.device_id,
                    last_seen_ms = excluded.last_seen_ms,
                    updated_at_ms = excluded.updated_at_ms,
                    tailnet_ip = excluded.tailnet_ip,
                    machine_public_key = COALESCE(NULLIF(excluded.machine_public_key, ''), computer_nodes.machine_public_key),
                    node_public_key = COALESCE(NULLIF(excluded.node_public_key, ''), computer_nodes.node_public_key),
                    disco_public_key = COALESCE(NULLIF(excluded.disco_public_key, ''), computer_nodes.disco_public_key),
                    endpoints_json = excluded.endpoints_json,
                    hardware_fingerprint = COALESCE(NULLIF(excluded.hardware_fingerprint, ''), computer_nodes.hardware_fingerprint)
                "#,
                params![
                    &canonical_node_id,
                    owner_user_id as i64,
                    &display_name,
                    &lan_ip,
                    &tailnet_ip,
                    &os_name,
                    &resolution,
                    device_id,
                    now_ms,
                    &machine_key,
                    &node_key,
                    &disco_key,
                    &endpoints_json,
                    &preserved_policy,
                    &preserved_controllers,
                    hw_fp.as_deref(),
                    &preserved_tags,
                    preserved_fav,
                    preserved_wol.as_deref(),
                ],
            )
            .map_db()?;

            // Also clean up any other stale duplicate rows sharing the EXACT SAME non-empty
            // verified `machine_public_key` for this user.
            if !machine_key.is_empty() {
                tx.execute(
                    r#"
                    UPDATE bot_computer_configs
                    SET bound_node_id = ?2, updated_at_ms = ?3
                    WHERE owner_user_id = ?1
                      AND bound_node_id IN (
                          SELECT node_id FROM computer_nodes
                          WHERE owner_user_id = ?1
                            AND kind = 'local_device'
                            AND node_id != ?2
                            AND machine_public_key = ?4
                      )
                    "#,
                    params![owner_user_id as i64, &canonical_node_id, now_ms, &machine_key],
                )
                .map_db()?;
                tx.execute(
                    r#"
                    DELETE FROM computer_nodes
                    WHERE owner_user_id = ?1
                      AND kind = 'local_device'
                      AND node_id != ?2
                      AND machine_public_key = ?3
                    "#,
                    params![owner_user_id as i64, &canonical_node_id, &machine_key],
                )
                .map_db()?;
            }

            Ok(canonical_node_id)
        })?;

        let raw = self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_NODE_COLS} FROM computer_nodes WHERE owner_user_id = ?1 AND node_id = ?2 LIMIT 1"
            );
            conn.query_row(&sql, params![owner_user_id as i64, &node_id], RawComputerNodeRow::from_row).optional()
            .map_db()
        })?.ok_or_else(|| TelegramError::Internal("Failed to reload upserted tailnet node".into()))?;

        let empty_connected = HashSet::new();
        Ok(raw.into_tailnet_peer(owner_user_id, now_ms, &empty_connected))
    }

    pub fn touch_local_device_heartbeat_by_device_id(
        &self,
        owner_user_id: u64,
        device_id: &str,
        now_ms: i64,
    ) -> Result<()> {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE computer_nodes
                SET last_seen_ms = ?1,
                    updated_at_ms = ?1
                WHERE owner_user_id = ?2 AND device_id = ?3
                "#,
                params![now_ms, owner_user_id as i64, trimmed],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn touch_tailnet_hello_or_keepalive(
        &self,
        owner_user_id: u64,
        device_id: &str,
        node_public_key: Option<&str>,
        disco_public_key: Option<&str>,
        endpoints: &[TailnetEndpoint],
        now_ms: i64,
    ) -> Result<()> {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let endpoints_json = if endpoints.is_empty() {
            None
        } else {
            Some(serde_json::to_string(endpoints)?)
        };
        let node_key = node_public_key.map(str::trim).filter(|s| !s.is_empty());
        let disco_key = disco_public_key.map(str::trim).filter(|s| !s.is_empty());
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE computer_nodes
                SET last_seen_ms = ?1,
                    updated_at_ms = ?1,
                    endpoints_json = COALESCE(?2, endpoints_json),
                    node_public_key = COALESCE(NULLIF(node_public_key, ''), ?3),
                    disco_public_key = COALESCE(NULLIF(disco_public_key, ''), ?4)
                WHERE owner_user_id = ?5 AND device_id = ?6
                "#,
                params![
                    now_ms,
                    endpoints_json.as_deref(),
                    node_key,
                    disco_key,
                    owner_user_id as i64,
                    trimmed
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn list_tailnet_peers(
        &self,
        owner_user_id: u64,
        now_ms: i64,
        connected_device_ids: &HashSet<String>,
    ) -> Result<Vec<TailnetPeerDescriptor>> {
        let rows = self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {SELECT_NODE_COLS} FROM computer_nodes WHERE owner_user_id = ?1 AND kind = 'local_device' ORDER BY created_at_ms ASC, node_id ASC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let mapped = stmt.query_map(params![owner_user_id as i64], RawComputerNodeRow::from_row).map_db()?;
            let mut out = Vec::new();
            for item in mapped { out.push(item.map_db()?); }
            Ok(out)
        })?;

        Ok(rows
            .into_iter()
            .map(|raw| raw.into_tailnet_peer(owner_user_id, now_ms, connected_device_ids))
            .collect())
    }

    pub fn upsert_cloud_computer_node(
        &self,
        owner_user_id: u64,
        req: &UpsertCloudComputerRequest,
        master_secret: &[u8],
        current_device_id: Option<&str>,
        now_ms: i64,
    ) -> Result<ComputerNodeDto> {
        let host_trimmed = req.host.trim();
        let agent_url_trimmed = req
            .agent_endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if host_trimmed.is_empty() && agent_url_trimmed.is_none() {
            return Err(TelegramError::Validation(
                "Cloud host or agent_endpoint_url is required".to_string(),
            ));
        }

        let requested_id = req
            .node_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let node_id = match requested_id {
            Some(id) => {
                if id == DEFAULT_SANDBOX_NODE_ID || id.starts_with("sandbox:") {
                    return Err(TelegramError::Validation(
                        "Cannot overwrite built-in cloud sandbox with cloud server config"
                            .to_string(),
                    ));
                }
                if let Some(existing_kind) = self.pool.with_reader(|conn| {
                    conn.query_row(
                        "SELECT kind, owner_user_id FROM computer_nodes WHERE node_id = ?1",
                        params![id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                    )
                    .optional()
                    .map_db()
                })? {
                    if existing_kind.1 != owner_user_id as i64 {
                        return Err(TelegramError::PermissionDenied(
                            "Computer node belongs to another user".to_string(),
                        ));
                    }
                    if existing_kind.0 != ComputerNodeKind::CloudServer.as_str() {
                        return Err(TelegramError::Validation(
                            "Target node_id is not a cloud server".to_string(),
                        ));
                    }
                }
                id.to_string()
            }
            None => format!("cloud:{}", uuid::Uuid::new_v4()),
        };

        let existing_creds: Option<(Option<Vec<u8>>, Option<Vec<u8>>)> =
            self.pool.with_reader(|conn| {
                conn.query_row(
                    "SELECT encrypted_secret, secret_nonce FROM computer_nodes WHERE owner_user_id = ?1 AND node_id = ?2",
                    params![owner_user_id as i64, &node_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_db()
            })?;

        let (encrypted_secret, secret_nonce) = match req.secret.as_deref() {
            Some(secret) if !secret.is_empty() => {
                let (ct, nonce) = encrypt_computer_secret(master_secret, owner_user_id, secret)?;
                (Some(ct), Some(nonce))
            }
            _ => existing_creds.unwrap_or((None, None)),
        };

        let display_name = if req.display_name.trim().is_empty() {
            if !host_trimmed.is_empty() {
                host_trimmed.to_string()
            } else {
                agent_url_trimmed.unwrap_or("Cloud Server").to_string()
            }
        } else {
            req.display_name.trim().to_string()
        };
        let effective_host = if host_trimmed.is_empty() {
            agent_url_trimmed.unwrap_or("localhost").to_string()
        } else {
            host_trimmed.to_string()
        };
        let effective_port = if req.port == 0 { 22 } else { req.port };
        let effective_username = if req.username.trim().is_empty() {
            "root".to_string()
        } else {
            req.username.trim().to_string()
        };
        let workdir = req
            .workdir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let default_policy = ComputerRunPolicy::default_for_kind(ComputerNodeKind::CloudServer);

        let verified_ok: Option<i64> = if req.verify_connection { Some(1) } else { None };
        let verified_at: Option<i64> = if req.verify_connection {
            Some(now_ms)
        } else {
            None
        };

        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO computer_nodes (
                    node_id, owner_user_id, kind, display_name, ip_address, host,
                    ssh_port, ssh_username, auth_method, agent_endpoint_url, workdir,
                    encrypted_secret, secret_nonce, os_name, resolution,
                    run_policy, authorized_controllers_json, last_seen_ms,
                    created_at_ms, updated_at_ms, last_test_ok, last_test_at_ms
                ) VALUES (
                    ?1, ?2, 'cloud_server', ?3, ?4, ?4,
                    ?5, ?6, ?7, ?8, ?9,
                    ?10, ?11, 'Linux Cloud', 'headless',
                    ?12, '[]', ?13,
                    ?13, ?13, ?14, ?15
                )
                ON CONFLICT(node_id) DO UPDATE SET
                    display_name = excluded.display_name,
                    ip_address = excluded.ip_address,
                    host = excluded.host,
                    ssh_port = excluded.ssh_port,
                    ssh_username = excluded.ssh_username,
                    auth_method = excluded.auth_method,
                    agent_endpoint_url = excluded.agent_endpoint_url,
                    workdir = excluded.workdir,
                    encrypted_secret = excluded.encrypted_secret,
                    secret_nonce = excluded.secret_nonce,
                    last_seen_ms = excluded.last_seen_ms,
                    updated_at_ms = excluded.updated_at_ms,
                    last_test_ok = COALESCE(excluded.last_test_ok, computer_nodes.last_test_ok),
                    last_test_at_ms = COALESCE(excluded.last_test_at_ms, computer_nodes.last_test_at_ms)
                "#,
                params![
                    &node_id,
                    owner_user_id as i64,
                    &display_name,
                    &effective_host,
                    effective_port as i64,
                    &effective_username,
                    req.auth_method.as_str(),
                    agent_url_trimmed,
                    workdir.as_deref(),
                    encrypted_secret.as_deref(),
                    secret_nonce.as_deref(),
                    default_policy.as_str(),
                    now_ms,
                    verified_ok,
                    verified_at,
                ],
            )
            .map_db()?;
            Ok(())
        })?;

        if let Some(bot_id) = req.bind_bot_id.filter(|b| *b > 0) {
            let bind_req = UpdateBotComputerRequest {
                bound_node_id: Some(node_id.clone()),
                ..Default::default()
            };
            self.upsert_bot_computer_profile(owner_user_id, bot_id, &bind_req, now_ms)?;
        }

        self.get_computer_node(owner_user_id, &node_id, current_device_id, now_ms)?
            .ok_or_else(|| TelegramError::Internal("Failed to reload upserted cloud node".into()))
    }

    pub fn update_computer_node_policy(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        req: &UpdateComputerPolicyRequest,
        current_device_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<ComputerNodeDto>> {
        let storage_id = to_storage_node_id(owner_user_id, external_node_id);

        if external_node_id.trim() == DEFAULT_SANDBOX_NODE_ID {
            let virtual_default = default_virtual_sandbox_dto(owner_user_id, Vec::new(), now_ms);
            self.pool.with_conn(|conn| {
                conn.execute(
                    r#"
                    INSERT OR IGNORE INTO computer_nodes (
                        node_id, owner_user_id, kind, display_name, ip_address, host,
                        workdir, os_name, resolution, run_policy,
                        authorized_controllers_json, last_seen_ms, created_at_ms, updated_at_ms
                    ) VALUES (
                        ?1, ?2, 'cloud_sandbox', ?3, ?4, ?5,
                        ?6, ?7, ?8, ?9,
                        '[]', ?10, ?10, ?10
                    )
                    "#,
                    params![
                        &storage_id,
                        owner_user_id as i64,
                        &virtual_default.display_name,
                        &virtual_default.ip_address,
                        virtual_default.host.as_deref(),
                        virtual_default.workdir.as_deref(),
                        &virtual_default.os_name,
                        &virtual_default.resolution,
                        virtual_default.run_policy.as_str(),
                        now_ms,
                    ],
                )
                .map_db()?;
                Ok(())
            })?;
        }

        let current: Option<(String, String, String, String)> = self.pool.with_reader(|conn| {
            conn.query_row(
                r#"
                SELECT kind, display_name, run_policy, authorized_controllers_json
                FROM computer_nodes
                WHERE owner_user_id = ?1 AND node_id = ?2
                LIMIT 1
                "#,
                params![owner_user_id as i64, &storage_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_db()
        })?;

        let Some((kind_str, mut display_name, mut policy_str, controllers_json)) = current else {
            return Ok(None);
        };

        let _kind = parse_node_kind(&kind_str);
        if let Some(ref p) = req.run_policy {
            policy_str = p.as_str().to_string();
        }
        if let Some(ref name) = req.display_name {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                display_name = trimmed.to_string();
            }
        }

        let mut controllers: Vec<AuthorizedControllerEntry> =
            serde_json::from_str(&controllers_json).unwrap_or_default();

        if let Some(ref remove_id) = req.remove_controller_id {
            let trimmed = remove_id.trim();
            controllers.retain(|entry| entry.controller_id != trimmed);
        }
        if let Some(ref add) = req.add_controller {
            let mut normalized = add.clone();
            normalized.controller_id = normalized.controller_id.trim().to_string();
            if normalized.added_at_ms == 0 {
                normalized.added_at_ms = now_ms;
            }
            if !normalized.controller_id.is_empty() {
                if let Some(existing) = controllers
                    .iter_mut()
                    .find(|e| e.controller_id == normalized.controller_id)
                {
                    *existing = normalized;
                } else {
                    controllers.push(normalized);
                }
            }
        }

        let updated_json = serde_json::to_string(&controllers)?;

        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE computer_nodes
                SET display_name = ?1,
                    run_policy = ?2,
                    authorized_controllers_json = ?3,
                    updated_at_ms = ?4
                WHERE owner_user_id = ?5 AND node_id = ?6
                "#,
                params![
                    &display_name,
                    &policy_str,
                    &updated_json,
                    now_ms,
                    owner_user_id as i64,
                    &storage_id
                ],
            )
            .map_db()?;
            Ok(())
        })?;

        self.get_computer_node(owner_user_id, external_node_id, current_device_id, now_ms)
    }

    pub fn delete_computer_node(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        now_ms: i64,
    ) -> Result<bool> {
        let trimmed = external_node_id.trim();
        if trimmed == DEFAULT_SANDBOX_NODE_ID || trimmed == sandbox_storage_id(owner_user_id) {
            return Err(TelegramError::Validation(
                "Built-in cloud sandbox cannot be deleted".to_string(),
            ));
        }

        let deleted = self.pool.with_conn(|conn| {
            let changed = conn
                .execute(
                    "DELETE FROM computer_nodes WHERE owner_user_id = ?1 AND node_id = ?2",
                    params![owner_user_id as i64, trimmed],
                )
                .map_db()?;
            if changed > 0 {
                conn.execute(
                    r#"
                    UPDATE bot_computer_configs
                    SET bound_node_id = NULL, updated_at_ms = ?1
                    WHERE owner_user_id = ?2 AND bound_node_id = ?3
                    "#,
                    params![now_ms, owner_user_id as i64, trimmed],
                )
                .map_db()?;
            }
            Ok(changed > 0)
        })?;
        Ok(deleted)
    }

    pub fn mark_local_device_offline(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        now_ms: i64,
    ) -> Result<Option<String>> {
        let trimmed = external_node_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.pool.with_conn(|conn| {
            let dev_id: Option<Option<String>> = conn
                .query_row(
                    "SELECT device_id FROM computer_nodes WHERE owner_user_id = ?1 AND (node_id = ?2 OR device_id = ?2) AND kind = 'local_device' LIMIT 1",
                    params![owner_user_id as i64, trimmed],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?;
            let Some(found_dev) = dev_id else {
                return Ok(None);
            };
            conn.execute(
                r#"
                UPDATE computer_nodes
                SET last_seen_ms = 0,
                    updated_at_ms = ?1
                WHERE owner_user_id = ?2 AND (node_id = ?3 OR device_id = ?3) AND kind = 'local_device'
                "#,
                params![now_ms, owner_user_id as i64, trimmed],
            )
            .map_db()?;
            Ok(Some(found_dev.unwrap_or_else(|| trimmed.to_string())))
        })
    }

    pub fn record_cloud_reachability(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        reachable: bool,
        now_ms: i64,
    ) -> Result<()> {
        let storage_id = to_storage_node_id(owner_user_id, external_node_id);
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE computer_nodes
                SET last_test_ok = ?1,
                    last_test_at_ms = ?2,
                    updated_at_ms = ?2
                WHERE owner_user_id = ?3 AND node_id = ?4 AND kind = 'cloud_server'
                "#,
                params![
                    if reachable { 1i64 } else { 0i64 },
                    now_ms,
                    owner_user_id as i64,
                    &storage_id
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_computer_node_thumbnail(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
    ) -> Result<Option<(Option<String>, i64)>> {
        let storage_id = to_storage_node_id(owner_user_id, external_node_id);
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT latest_frame_data_url, updated_at_ms FROM computer_nodes WHERE owner_user_id = ?1 AND node_id = ?2 LIMIT 1",
                params![owner_user_id as i64, &storage_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_db()
        })
    }

    pub fn touch_computer_node_heartbeat_and_frame(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        frame_data_url: Option<&str>,
        now_ms: i64,
    ) -> Result<()> {
        let storage_id = to_storage_node_id(owner_user_id, external_node_id);
        // Strictly cap stored preview thumbnails to <= 256 KiB so SQLite and list endpoints
        // never bloat with multi-megabyte full-resolution PNGs.
        let frame = frame_data_url
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= MAX_THUMBNAIL_DATA_URL_BYTES);
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE computer_nodes
                SET last_seen_ms = ?1,
                    updated_at_ms = ?1,
                    latest_frame_data_url = COALESCE(?2, latest_frame_data_url)
                WHERE owner_user_id = ?3 AND node_id = ?4
                "#,
                params![now_ms, frame, owner_user_id as i64, &storage_id],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_bot_computer_profile(
        &self,
        owner_user_id: u64,
        bot_id: u64,
    ) -> Result<Option<BotComputerProfileDto>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                r#"
                SELECT bot_id, bound_node_id, persona_prompt, preferred_model,
                       approval_mode, allow_cross_device_control, allow_cloud_self_config,
                       updated_at_ms
                FROM bot_computer_configs
                WHERE owner_user_id = ?1 AND bot_id = ?2
                LIMIT 1
                "#,
                params![owner_user_id as i64, bot_id as i64],
                |row| {
                    let bot_id_raw: i64 = row.get(0)?;
                    let bound_raw: Option<String> = row.get(1)?;
                    let approval_raw: String = row.get(4)?;
                    let cross: i64 = row.get(5)?;
                    let self_cfg: i64 = row.get(6)?;
                    Ok(BotComputerProfileDto {
                        bot_id: bot_id_raw.max(0) as u64,
                        bound_node_id: bound_raw.map(|s| normalize_bound_node_id(&s)),
                        persona_prompt: row.get(2)?,
                        preferred_model: row.get(3)?,
                        approval_mode: parse_run_policy(
                            &approval_raw,
                            ComputerNodeKind::CloudServer,
                        ),
                        allow_cross_device_control: cross != 0,
                        allow_cloud_self_config: self_cfg != 0,
                        updated_at_ms: row.get(7)?,
                    })
                },
            )
            .optional()
            .map_db()
        })
    }

    pub fn get_bot_computer_profile_or_default(
        &self,
        owner_user_id: u64,
        bot_id: u64,
    ) -> Result<BotComputerProfileDto> {
        if let Some(existing) = self.get_bot_computer_profile(owner_user_id, bot_id)? {
            return Ok(existing);
        }
        Ok(BotComputerProfileDto {
            bot_id,
            bound_node_id: None,
            persona_prompt: String::new(),
            preferred_model: String::new(),
            approval_mode: ComputerRunPolicy::AlwaysAllowAuthorized,
            allow_cross_device_control: true,
            allow_cloud_self_config: true,
            updated_at_ms: 0,
        })
    }

    pub fn upsert_bot_computer_profile(
        &self,
        owner_user_id: u64,
        bot_id: u64,
        req: &UpdateBotComputerRequest,
        now_ms: i64,
    ) -> Result<BotComputerProfileDto> {
        let mut current = self.get_bot_computer_profile_or_default(owner_user_id, bot_id)?;

        if req.clear_bound_node {
            current.bound_node_id = None;
        } else if let Some(ref node_id) = req.bound_node_id {
            let normalized = normalize_bound_node_id(node_id);
            if normalized.is_empty() {
                current.bound_node_id = None;
            } else {
                let exists = self
                    .get_computer_node(owner_user_id, &normalized, None, now_ms)?
                    .is_some();
                if !exists {
                    return Err(TelegramError::NotFound(format!(
                        "Computer node `{normalized}` not found for this user"
                    )));
                }
                current.bound_node_id = Some(normalized);
            }
        }

        if let Some(ref persona) = req.persona_prompt {
            current.persona_prompt = persona.clone();
        }
        if let Some(ref model) = req.preferred_model {
            current.preferred_model = model.trim().to_string();
        }
        if let Some(mode) = req.approval_mode {
            current.approval_mode = mode;
        }
        if let Some(cross) = req.allow_cross_device_control {
            current.allow_cross_device_control = cross;
        }
        if let Some(self_cfg) = req.allow_cloud_self_config {
            current.allow_cloud_self_config = self_cfg;
        }
        current.updated_at_ms = now_ms;

        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO bot_computer_configs (
                    owner_user_id, bot_id, bound_node_id, persona_prompt, preferred_model,
                    approval_mode, allow_cross_device_control, allow_cloud_self_config, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(owner_user_id, bot_id) DO UPDATE SET
                    bound_node_id = excluded.bound_node_id,
                    persona_prompt = excluded.persona_prompt,
                    preferred_model = excluded.preferred_model,
                    approval_mode = excluded.approval_mode,
                    allow_cross_device_control = excluded.allow_cross_device_control,
                    allow_cloud_self_config = excluded.allow_cloud_self_config,
                    updated_at_ms = excluded.updated_at_ms
                "#,
                params![
                    owner_user_id as i64,
                    bot_id as i64,
                    current.bound_node_id.as_deref(),
                    &current.persona_prompt,
                    &current.preferred_model,
                    current.approval_mode.as_str(),
                    if current.allow_cross_device_control { 1i64 } else { 0i64 },
                    if current.allow_cloud_self_config { 1i64 } else { 0i64 },
                    current.updated_at_ms,
                ],
            ).map_db()?;
            Ok(())
        })?;

        Ok(current)
    }

    pub fn sync_bot_ai_persona(
        &self,
        bot_id: u64,
        persona_prompt: &str,
        now_ms: i64,
    ) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE bots_registry SET ai_persona = ?1, updated_at = ?2 WHERE bot_user_id = ?3",
                params![persona_prompt, now_ms, bot_id as i64],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn record_computer_audit(
        &self,
        command_id: &str,
        owner_user_id: u64,
        external_node_id: &str,
        caller_label: &str,
        op_summary: &str,
        ok: bool,
        exit_code: i32,
        created_at_ms: i64,
    ) -> Result<()> {
        let normalized_node_id = normalize_bound_node_id(external_node_id);
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO computer_command_audit (
                    command_id, owner_user_id, node_id, caller_label, op_summary, ok, exit_code, created_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                ON CONFLICT(command_id) DO UPDATE SET
                    ok = excluded.ok,
                    exit_code = excluded.exit_code,
                    created_at_ms = excluded.created_at_ms
                "#,
                params![
                    command_id,
                    owner_user_id as i64,
                    &normalized_node_id,
                    caller_label,
                    op_summary,
                    if ok { 1i64 } else { 0i64 },
                    exit_code as i64,
                    created_at_ms,
                ],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn list_computer_audit(
        &self,
        owner_user_id: u64,
        node_id_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ComputerAuditRecord>> {
        let cap = limit.clamp(1, 500) as i64;
        let normalized_filter = node_id_filter
            .map(normalize_bound_node_id)
            .filter(|s| !s.is_empty());
        self.pool.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(ref nid) = normalized_filter {
                let mut stmt = conn
                    .prepare_cached(
                        r#"
                        SELECT command_id, owner_user_id, node_id, caller_label, op_summary, ok, exit_code, created_at_ms
                        FROM computer_command_audit
                        WHERE owner_user_id = ?1 AND node_id = ?2
                        ORDER BY created_at_ms DESC
                        LIMIT ?3
                        "#,
                    )
                    .map_db()?;
                let rows = stmt
                    .query_map(params![owner_user_id as i64, nid, cap], |row| {
                        Ok(ComputerAuditRecord {
                            command_id: row.get(0)?,
                            owner_user_id: row.get::<_, i64>(1)?.max(0) as u64,
                            node_id: row.get(2)?,
                            caller_label: row.get(3)?,
                            op_summary: row.get(4)?,
                            ok: row.get::<_, i64>(5)? != 0,
                            exit_code: row.get::<_, i64>(6)? as i32,
                            created_at_ms: row.get(7)?,
                        })
                    })
                    .map_db()?;
                for item in rows {
                    out.push(item.map_db()?);
                }
            } else {
                let mut stmt = conn
                    .prepare_cached(
                        r#"
                        SELECT command_id, owner_user_id, node_id, caller_label, op_summary, ok, exit_code, created_at_ms
                        FROM computer_command_audit
                        WHERE owner_user_id = ?1
                        ORDER BY created_at_ms DESC
                        LIMIT ?2
                        "#,
                    )
                    .map_db()?;
                let rows = stmt
                    .query_map(params![owner_user_id as i64, cap], |row| {
                        Ok(ComputerAuditRecord {
                            command_id: row.get(0)?,
                            owner_user_id: row.get::<_, i64>(1)?.max(0) as u64,
                            node_id: row.get(2)?,
                            caller_label: row.get(3)?,
                            op_summary: row.get(4)?,
                            ok: row.get::<_, i64>(5)? != 0,
                            exit_code: row.get::<_, i64>(6)? as i32,
                            created_at_ms: row.get(7)?,
                        })
                    })
                    .map_db()?;
                for item in rows {
                    out.push(item.map_db()?);
                }
            }
            Ok(out)
        })
    }

    pub fn update_computer_node_metadata(
        &self,
        owner_user_id: u64,
        external_node_id: &str,
        hardware_fingerprint: Option<&str>,
        app_version: Option<&str>,
        capabilities: Option<&[String]>,
        tags: Option<&[String]>,
        is_favorite: Option<bool>,
        wol_mac_address: Option<&str>,
        now_ms: i64,
    ) -> Result<()> {
        let storage_id = to_storage_node_id(owner_user_id, external_node_id);
        let cap_json = capabilities.map(serde_json::to_string).transpose()?;
        let tags_json = tags.map(serde_json::to_string).transpose()?;
        let fav_int = is_favorite.map(|b| if b { 1i64 } else { 0i64 });
        let hw = hardware_fingerprint.map(str::trim).filter(|s| !s.is_empty());
        let ver = app_version.map(str::trim).filter(|s| !s.is_empty());
        let wol = wol_mac_address.map(str::trim);
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE computer_nodes
                SET hardware_fingerprint = COALESCE(?1, hardware_fingerprint),
                    app_version = COALESCE(?2, app_version),
                    capabilities_json = COALESCE(?3, capabilities_json),
                    tags_json = COALESCE(?4, tags_json),
                    is_favorite = COALESCE(?5, is_favorite),
                    wol_mac_address = COALESCE(?6, wol_mac_address),
                    updated_at_ms = ?7
                WHERE owner_user_id = ?8 AND node_id = ?9
                "#,
                params![
                    hw,
                    ver,
                    cap_json.as_deref(),
                    tags_json.as_deref(),
                    fav_int,
                    wol,
                    now_ms,
                    owner_user_id as i64,
                    &storage_id,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }
}
