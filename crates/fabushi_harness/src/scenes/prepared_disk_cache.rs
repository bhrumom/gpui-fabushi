//! Direct-addressed, bounded, atomic-write L2 prepared-HTML & rewritten-JS disk cache
//! under `~/.fabushi/cache/scenes_prepared/`, plus shared `ring::digest::SHA256` helpers.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::atomic_io::write_file_atomic;

use super::runtime_html::{is_patchable_session_token, patch_token_offsets_in_place};

const FPREP_MAGIC: &[u8; 8] = b"FPREP01\0";
const MAX_PREPARED_DISK_HEADER_BYTES: usize = 64 * 1024;
const MAX_PREPARED_DISK_ENTRY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct PreparedDiskHeader {
    epoch: String,
    kind: String,
    source_sha256: String,
    etag: String,
    csp: String,
    token_offsets: Vec<u32>,
    body_len: u32,
    body_sha256: String,
}

#[derive(Debug, Clone, Copy)]
struct DiskEntryTrack {
    size_bytes: u64,
    last_touch: u64,
}

pub(super) fn ring_sha256_hex(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

pub(super) fn verify_ring_sha256_ct(bytes: &[u8], expected_hex: &str) -> bool {
    let actual = ring_sha256_hex(bytes);
    let expected = expected_hex.trim().to_ascii_lowercase();
    let (a, b) = (actual.as_bytes(), expected.as_bytes());
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// Direct-addressed, bounded, atomic-write L2 disk cache under `~/.fabushi/cache/scenes_prepared/`.
pub(super) struct PreparedDiskCache {
    root_dir: PathBuf,
    max_bytes: u64,
    max_entries: usize,
    write_lock: Mutex<()>,
    entries_mem: Mutex<Option<HashMap<String, DiskEntryTrack>>>,
    touch_clock: AtomicU64,
}

impl PreparedDiskCache {
    pub(super) fn new(root_dir: PathBuf, max_bytes: u64, max_entries: usize) -> Self {
        Self {
            root_dir,
            max_bytes: max_bytes.max(1024),
            max_entries: max_entries.max(1),
            write_lock: Mutex::new(()),
            entries_mem: Mutex::new(None),
            touch_clock: AtomicU64::new(1),
        }
    }

    fn entry_path(&self, key_hash: &str) -> PathBuf {
        self.root_dir.join(format!("{key_hash}.fprep"))
    }

    fn next_touch(&self) -> u64 {
        self.touch_clock.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn read_entry_sync(
        &self,
        key_hash: &str,
        expected_epoch: &str,
        expected_kind: &str,
        expected_source_sha256: &str,
        session_token: &str,
    ) -> Option<(Bytes, String, String)> {
        if !is_patchable_session_token(session_token) {
            return None;
        }
        let path = self.entry_path(key_hash);
        let meta = fs::symlink_metadata(&path).ok()?;
        let max_file = (MAX_PREPARED_DISK_ENTRY_BYTES + MAX_PREPARED_DISK_HEADER_BYTES + 12) as u64;
        let corrupt = || -> Option<(Bytes, String, String)> {
            let _ = fs::remove_file(&path);
            None
        };
        if !meta.file_type().is_file() || meta.len() < 12 || meta.len() > max_file {
            return corrupt();
        }
        let mut file = File::open(&path).ok()?;
        let mut prefix = [0u8; 12];
        if file.read_exact(&mut prefix).is_err() || &prefix[..8] != FPREP_MAGIC {
            return corrupt();
        }
        let header_len = u32::from_le_bytes([prefix[8], prefix[9], prefix[10], prefix[11]]) as usize;
        if header_len == 0 || header_len > MAX_PREPARED_DISK_HEADER_BYTES {
            return corrupt();
        }
        let mut hdr_buf = vec![0u8; header_len];
        if file.read_exact(&mut hdr_buf).is_err() {
            return corrupt();
        }
        let Ok(hdr) = serde_json::from_slice::<PreparedDiskHeader>(&hdr_buf) else {
            return corrupt();
        };
        if hdr.epoch != expected_epoch
            || hdr.kind != expected_kind
            || hdr.source_sha256 != expected_source_sha256
            || hdr.body_len as usize > MAX_PREPARED_DISK_ENTRY_BYTES
        {
            return None;
        }
        if meta.len() != 12u64 + header_len as u64 + hdr.body_len as u64 {
            return corrupt();
        }
        let mut body = vec![0u8; hdr.body_len as usize];
        if file.read_exact(&mut body).is_err()
            || !verify_ring_sha256_ct(&body, &hdr.body_sha256)
            || !patch_token_offsets_in_place(&mut body, &hdr.token_offsets, session_token)
        {
            return corrupt();
        }
        if let Some(ref mut map) = *self.entries_mem.lock()
            && let Some(e) = map.get_mut(key_hash)
        {
            e.last_touch = self.next_touch();
        }
        Some((Bytes::from(body), hdr.etag, hdr.csp))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_entry_sync(
        &self,
        key_hash: &str,
        epoch: &str,
        kind: &str,
        source_sha256: &str,
        etag: &str,
        csp: &str,
        template_body: &[u8],
        token_offsets: &[u32],
    ) {
        if template_body.is_empty() || template_body.len() > MAX_PREPARED_DISK_ENTRY_BYTES {
            return;
        }
        let Ok(body_len) = u32::try_from(template_body.len()) else {
            return;
        };
        let hdr = PreparedDiskHeader {
            epoch: epoch.to_string(),
            kind: kind.to_string(),
            source_sha256: source_sha256.to_string(),
            etag: etag.to_string(),
            csp: csp.to_string(),
            token_offsets: token_offsets.to_vec(),
            body_len,
            body_sha256: ring_sha256_hex(template_body),
        };
        let Ok(hdr_bytes) = serde_json::to_vec(&hdr) else {
            return;
        };
        if hdr_bytes.len() > MAX_PREPARED_DISK_HEADER_BYTES {
            return;
        }
        let total_len = 12 + hdr_bytes.len() + template_body.len();
        if total_len as u64 > self.max_bytes {
            return;
        }
        let mut blob = Vec::with_capacity(total_len);
        blob.extend_from_slice(FPREP_MAGIC);
        blob.extend_from_slice(&(hdr_bytes.len() as u32).to_le_bytes());
        blob.extend_from_slice(&hdr_bytes);
        blob.extend_from_slice(template_body);

        let _write_guard = self.write_lock.lock();
        if write_file_atomic(&self.entry_path(key_hash), &blob, false).is_err() {
            return;
        }
        let mut mem_opt = self.entries_mem.lock();
        let map = mem_opt.get_or_insert_with(|| self.scan_existing_entries());
        map.insert(
            key_hash.to_string(),
            DiskEntryTrack {
                size_bytes: blob.len() as u64,
                last_touch: self.next_touch(),
            },
        );
        let mut total_bytes: u64 = map.values().map(|e| e.size_bytes).sum();
        while map.len() > self.max_entries || total_bytes > self.max_bytes {
            let Some(victim) = map
                .iter()
                .filter(|(k, _)| k.as_str() != key_hash)
                .min_by(|(ka, ea), (kb, eb)| {
                    ea.last_touch
                        .cmp(&eb.last_touch)
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = map.remove(&victim) {
                total_bytes = total_bytes.saturating_sub(removed.size_bytes);
                let _ = fs::remove_file(self.entry_path(&victim));
            }
        }
    }

    fn scan_existing_entries(&self) -> HashMap<String, DiskEntryTrack> {
        let mut entries = HashMap::new();
        let Ok(read_dir) = fs::read_dir(&self.root_dir) else {
            return entries;
        };
        let mut found: Vec<(String, u64, SystemTime)> = read_dir
            .flatten()
            .filter_map(|item| {
                let p = item.path();
                if p.extension().and_then(|e| e.to_str()) != Some("fprep") {
                    return None;
                }
                let stem = p.file_stem()?.to_str()?.to_string();
                let meta = item.metadata().ok()?;
                meta.is_file()
                    .then(|| (stem, meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)))
            })
            .collect();
        found.sort_by_key(|(_, _, m)| *m);
        for (stem, size_bytes, _) in found {
            entries.insert(
                stem,
                DiskEntryTrack {
                    size_bytes,
                    last_touch: self.next_touch(),
                },
            );
        }
        entries
    }
}
