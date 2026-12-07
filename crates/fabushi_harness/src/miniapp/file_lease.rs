//! Zero-TOCTOU staged host file handles and process-local single-use lease registry
//! for streaming arbitrary-size verified files into headless `.fapp` WASM instances.
//!
//! Security invariants:
//! - Open `std::fs::File` handles are held strictly in process memory — never serialized
//!   to JSON, never sent to the LLM, and never transmitted to WebViews or remote servers.
//! - Lease IDs are 128-bit CSPRNG opaque tokens (`fh_<32-hex>`), single-use (`take_leases`),
//!   short-TTL (60s), and bounded (256 max active leases).
//! - Reads are strictly clamped to the verified `attachment.size_bytes` measured when the
//!   SHA-256 digest was computed.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};

use super::file_attachment::WebMcpFileAttachment;

/// Internal bridge argument key carrying process-local opaque streaming file lease IDs.
///
/// Any LLM-supplied value under this key is unconditionally stripped before resolution.
pub const WEBMCP_HOST_FILE_LEASES_ARG_KEY: &str = "_fabushi_host_file_leases";

/// Default streaming file size cap for local headless `.fapp` WASM invocations (100 MiB).
pub const DEFAULT_HEADLESS_MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;

/// Default lease TTL before automatic sweep & descriptor closure (60 seconds).
pub const HOST_FILE_LEASE_TTL_SECS: u64 = 60;

/// Maximum number of concurrently leased files in a [`HostFileLeaseRegistry`].
pub const MAX_ACTIVE_HOST_FILE_LEASES: usize = 256;

#[derive(Debug)]
enum StagedFileSource {
    OpenedFile(File),
    InlineBytes(Vec<u8>),
}

/// Verified, already-opened host file or inline byte buffer staged for zero-copy WASM streaming.
///
/// Intentionally does not implement `Serialize` or `Deserialize` and never stores host paths.
#[derive(Debug)]
pub struct StagedHostFile {
    pub attachment: WebMcpFileAttachment,
    source: StagedFileSource,
}

impl StagedHostFile {
    /// Creates a staged file handle backed by an already-verified, opened regular [`File`].
    pub(crate) fn from_opened_file(attachment: WebMcpFileAttachment, file: File) -> Self {
        Self {
            attachment,
            source: StagedFileSource::OpenedFile(file),
        }
    }

    /// Creates a staged file handle backed by verified inline bytes (e.g. `file_text`/`file_base64`).
    pub fn from_inline(attachment: WebMcpFileAttachment, bytes: Vec<u8>) -> Self {
        Self {
            attachment,
            source: StagedFileSource::InlineBytes(bytes),
        }
    }

    /// Returns the sanitized, wire-safe attachment metadata (no host paths).
    pub fn attachment(&self) -> &WebMcpFileAttachment {
        &self.attachment
    }

    /// Returns the verified byte length matching `self.attachment.sha256`.
    pub fn size_bytes(&self) -> u64 {
        self.attachment.size_bytes
    }

    /// Reads bytes starting at `offset` directly into `buf`, clamped to `self.size_bytes()`.
    ///
    /// Returns `Ok(0)` at or past EOF without re-opening any path on disk (zero TOCTOU).
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || offset >= self.attachment.size_bytes {
            return Ok(0);
        }
        let remaining = self.attachment.size_bytes.saturating_sub(offset);
        let to_read = (buf.len() as u64).min(remaining) as usize;
        if to_read == 0 {
            return Ok(0);
        }
        match &mut self.source {
            StagedFileSource::OpenedFile(file) => {
                file.seek(SeekFrom::Start(offset))?;
                file.read(&mut buf[..to_read])
            }
            StagedFileSource::InlineBytes(bytes) => {
                let Ok(start) = usize::try_from(offset) else {
                    return Ok(0);
                };
                if start >= bytes.len() {
                    return Ok(0);
                }
                let avail = bytes.len().saturating_sub(start).min(to_read);
                buf[..avail].copy_from_slice(&bytes[start..start + avail]);
                Ok(avail)
            }
        }
    }

    /// Renders sanitized guest-facing metadata JSON for `fabushi_host::file_meta` (never paths).
    pub fn to_wasm_handle_meta_json(&self, handle_id: u32) -> Value {
        json!({
            "handle_id": handle_id,
            "file_name": self.attachment.file_name,
            "mime_type": self.attachment.mime_type,
            "size_bytes": self.attachment.size_bytes,
            "sha256": self.attachment.sha256,
            "text_preview": self.attachment.text_preview,
        })
    }
}

/// Output of [`super::file_attachment::resolve_webmcp_file_arguments_staged`].
#[derive(Debug)]
pub struct StagedWebMcpFileArgs {
    pub sanitized_args: Value,
    pub attachments: Vec<WebMcpFileAttachment>,
    pub had_host_file_path: bool,
    pub staged_files: Vec<StagedHostFile>,
}

struct LeaseEntry {
    file: StagedHostFile,
    expires_at: Instant,
}

#[derive(Default)]
struct LeaseStore {
    entries: BTreeMap<String, LeaseEntry>,
    order: VecDeque<String>,
}

/// Process-local, bounded, single-use, short-TTL registry for streaming host file leases.
pub struct HostFileLeaseRegistry {
    ttl: Duration,
    max_entries: usize,
    store: Mutex<LeaseStore>,
}

impl Default for HostFileLeaseRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl HostFileLeaseRegistry {
    pub fn new() -> Self {
        Self::with_ttl(
            Duration::from_secs(HOST_FILE_LEASE_TTL_SECS),
            MAX_ACTIVE_HOST_FILE_LEASES,
        )
    }

    pub fn with_ttl(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            store: Mutex::new(LeaseStore::default()),
        }
    }

    /// Mints opaque single-use 128-bit CSPRNG lease IDs (`fh_<32-hex>`) for `files`.
    pub fn mint_leases(&self, files: Vec<StagedHostFile>) -> Vec<String> {
        if files.is_empty() {
            return Vec::new();
        }
        let now = Instant::now();
        let expires_at = now + self.ttl;
        let mut guard = self.store.lock();
        sweep_expired(&mut guard, now);

        let mut ids = Vec::with_capacity(files.len());
        for file in files {
            while guard.entries.len() >= self.max_entries {
                if let Some(oldest) = guard.order.pop_front() {
                    guard.entries.remove(&oldest);
                } else {
                    break;
                }
            }
            let lease_id = generate_lease_id(&guard.entries);
            guard.order.push_back(lease_id.clone());
            guard.entries.insert(lease_id.clone(), LeaseEntry { file, expires_at });
            ids.push(lease_id);
        }
        ids
    }

    /// Atomically removes and returns all valid, non-expired staged files matching `lease_ids`.
    ///
    /// Unknown, expired, or already-consumed lease IDs are silently ignored (fail-closed).
    pub fn take_leases(&self, lease_ids: &[String]) -> Vec<StagedHostFile> {
        if lease_ids.is_empty() {
            return Vec::new();
        }
        let now = Instant::now();
        let mut guard = self.store.lock();
        sweep_expired(&mut guard, now);

        let inner = &mut *guard;
        let mut out = Vec::with_capacity(lease_ids.len());
        for id in lease_ids {
            if let Some(entry) = inner.entries.remove(id) {
                if entry.expires_at > now {
                    out.push(entry.file);
                }
            }
        }
        inner.order.retain(|k| inner.entries.contains_key(k));
        out
    }

    /// Explicitly revokes and drops any unconsumed leases immediately, closing file descriptors.
    pub fn revoke_leases(&self, lease_ids: &[String]) {
        if lease_ids.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut guard = self.store.lock();
        sweep_expired(&mut guard, now);
        let inner = &mut *guard;
        for id in lease_ids {
            inner.entries.remove(id);
        }
        inner.order.retain(|k| inner.entries.contains_key(k));
    }

    /// Removes [`WEBMCP_HOST_FILE_LEASES_ARG_KEY`] from `args` (if present) and returns any
    /// non-empty lease ID strings found inside it.
    pub fn extract_and_strip_lease_ids(args: &mut Value) -> Vec<String> {
        let Some(map) = args.as_object_mut() else {
            return Vec::new();
        };
        let Some(raw) = map.remove(WEBMCP_HOST_FILE_LEASES_ARG_KEY) else {
            return Vec::new();
        };
        match raw {
            Value::Array(arr) => arr
                .into_iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect(),
            Value::String(s) => {
                let trimmed = s.trim().to_string();
                if trimmed.is_empty() {
                    Vec::new()
                } else {
                    vec![trimmed]
                }
            }
            _ => Vec::new(),
        }
    }

    /// Sweeps expired entries and returns the count of active leased files.
    pub fn active_len(&self) -> usize {
        let now = Instant::now();
        let mut guard = self.store.lock();
        sweep_expired(&mut guard, now);
        guard.entries.len()
    }
}

/// Process-wide singleton lease registry bridging Agent approval to Desktop Headless WASM.
pub fn global_host_file_lease_registry() -> &'static HostFileLeaseRegistry {
    static REGISTRY: OnceLock<HostFileLeaseRegistry> = OnceLock::new();
    REGISTRY.get_or_init(HostFileLeaseRegistry::new)
}

fn sweep_expired(store: &mut LeaseStore, now: Instant) {
    store.entries.retain(|_, entry| entry.expires_at > now);
    store.order.retain(|k| store.entries.contains_key(k));
}

fn generate_lease_id(existing: &BTreeMap<String, LeaseEntry>) -> String {
    for _ in 0..8 {
        let mut buf = [0u8; 16];
        if getrandom::getrandom(&mut buf).is_ok() {
            let candidate = format!("fh_{}", hex::encode(buf));
            if !existing.contains_key(&candidate) {
                return candidate;
            }
        }
    }
    format!("fh_{}", uuid::Uuid::new_v4().simple())
}
