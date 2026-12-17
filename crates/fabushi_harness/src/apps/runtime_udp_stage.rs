//! Bounded per-app-isolated UDP payload staging store supporting both zero-copy in-memory
//! `Arc<[u8]>` buffers (<= 2 MiB) and auto-cleaned disk-backed streaming files (> 2 MiB up to
//! 100 MiB) for complete, zero-truncation `.fapp` UDP global broadcasts, Local Prayer Wheel
//! loopback, and Local Field Energy transmissions.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

/// Bounded per-dispatcher in-memory staged UDP payload LRU limits.
pub(super) const MAX_STAGED_UDP_PAYLOAD_ENTRIES: usize = 32;
pub(super) const MAX_STAGED_UDP_PAYLOAD_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Payloads larger than this threshold spill transparently to an auto-cleaned host temp file
/// so staging a 20–100 MiB file keeps host RAM overhead O(1).
pub(super) const STAGED_UDP_DISK_SPILL_THRESHOLD_BYTES: usize = 2 * 1024 * 1024;
/// Maximum size of a single chunk-staged whole file (100 MiB, matching broadcast ceiling).
pub(super) const MAX_STAGED_UDP_FILE_BYTES: usize = 100 * 1024 * 1024;
/// Bounded disk-backed staged file LRU limits.
pub(super) const MAX_STAGED_UDP_DISK_ENTRIES: usize = 8;
pub(super) const MAX_STAGED_UDP_DISK_TOTAL_BYTES: usize = 256 * 1024 * 1024;
/// Maximum concurrent in-progress chunked staging upload sessions.
pub(super) const MAX_ACTIVE_STAGE_SESSIONS: usize = 16;
/// Maximum lifetime of an uncommitted chunked staging session before automatic cleanup.
pub(super) const STAGE_SESSION_TTL: Duration = Duration::from_secs(120);

/// Metadata returned when staging an immutable payload via `net.udp.stagePayload` or
/// `net.udp.stageCommit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StagedUdpPayloadInfo {
    pub payload_ref: String,
    pub bytes: usize,
    pub sha256: String,
    pub storage_kind: &'static str,
}

/// Slice view resolved from a staged payload (zero-copy `Arc<[u8]>` slice or disk-read buffer).
pub(super) enum StagedUdpSlice {
    Borrowed {
        buf: Arc<[u8]>,
        start: usize,
        end: usize,
    },
    Owned(Vec<u8>),
}

impl StagedUdpSlice {
    pub(super) fn from_vec(bytes: Vec<u8>) -> Self {
        Self::Owned(bytes)
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed { buf, start, end } => &buf[*start..*end],
            Self::Owned(v) => v.as_slice(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.as_slice().len()
    }
}

/// Structured error returned by [`UdpPayloadStore::read_slice`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UdpStageReadError {
    NotFound(String),
    InvalidRange(String),
    Io(String),
}

struct StagedDiskFile {
    _temp: NamedTempFile,
    reader: Mutex<File>,
    len: usize,
}

impl StagedDiskFile {
    fn from_temp(temp: NamedTempFile, len: usize) -> Result<Self, String> {
        let reader = temp
            .reopen()
            .map_err(|e| format!("failed reopening staged UDP temp file: {e}"))?;
        Ok(Self {
            _temp: temp,
            reader: Mutex::new(reader),
            len,
        })
    }

    fn read_exact_at(&self, offset: usize, len: usize) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; len];
        let mut guard = self.reader.lock();
        guard
            .seek(SeekFrom::Start(offset as u64))
            .map_err(|e| format!("failed seeking staged UDP temp file: {e}"))?;
        guard
            .read_exact(&mut buf)
            .map_err(|e| format!("failed reading staged UDP temp file: {e}"))?;
        Ok(buf)
    }
}

#[derive(Clone)]
enum StagedUdpBacking {
    Memory(Arc<[u8]>),
    Disk(Arc<StagedDiskFile>),
}

impl StagedUdpBacking {
    fn byte_len(&self) -> usize {
        match self {
            Self::Memory(b) => b.len(),
            Self::Disk(f) => f.len,
        }
    }

    fn is_disk(&self) -> bool {
        matches!(self, Self::Disk(_))
    }

    fn storage_kind(&self) -> &'static str {
        if self.is_disk() { "disk" } else { "memory" }
    }
}

struct StagedUdpPayloadEntry {
    backing: StagedUdpBacking,
    sha256: String,
    last_access_tick: u64,
}

enum UploadBuffer {
    Memory(Vec<u8>),
    Disk { temp: NamedTempFile },
}

struct ActiveStageSession {
    app_id: String,
    declared_total_bytes: Option<usize>,
    expected_sha256: Option<String>,
    received_bytes: usize,
    hasher: Sha256,
    buffer: UploadBuffer,
    last_activity: Instant,
}

#[derive(Default)]
struct UdpPayloadStoreInner {
    /// Strict two-level map `app_id -> payload_ref -> entry` so cross-app reads are impossible.
    by_app: HashMap<String, HashMap<String, StagedUdpPayloadEntry>>,
    mem_entry_count: usize,
    mem_total_bytes: usize,
    disk_entry_count: usize,
    disk_total_bytes: usize,
    access_tick: u64,
    sessions: HashMap<String, ActiveStageSession>,
    session_seq: u64,
}

/// Bounded per-app-isolated LRU store for immutable staged UDP payloads (`memory` <= 2 MiB,
/// auto-cleaned `disk` temp file up to 100 MiB) plus streaming chunk upload sessions.
pub(super) struct UdpPayloadStore {
    max_mem_entries: usize,
    max_mem_bytes: usize,
    max_disk_entries: usize,
    max_disk_bytes: usize,
    disk_spill_threshold: usize,
    inner: Mutex<UdpPayloadStoreInner>,
}

impl Default for UdpPayloadStore {
    fn default() -> Self {
        Self::new()
    }
}

impl UdpPayloadStore {
    pub(super) fn new() -> Self {
        Self::with_limits(
            MAX_STAGED_UDP_PAYLOAD_ENTRIES,
            MAX_STAGED_UDP_PAYLOAD_TOTAL_BYTES,
        )
    }

    pub(super) fn with_limits(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            max_mem_entries: max_entries.max(1),
            max_mem_bytes: max_total_bytes.max(1),
            max_disk_entries: MAX_STAGED_UDP_DISK_ENTRIES,
            max_disk_bytes: MAX_STAGED_UDP_DISK_TOTAL_BYTES,
            disk_spill_threshold: STAGED_UDP_DISK_SPILL_THRESHOLD_BYTES,
            inner: Mutex::new(UdpPayloadStoreInner::default()),
        }
    }

    #[cfg(test)]
    pub(super) fn with_test_disk_threshold(disk_spill_threshold: usize) -> Self {
        let mut store = Self::new();
        store.disk_spill_threshold = disk_spill_threshold;
        store
    }

    /// Stages an in-memory buffer under `app_id` and returns its deterministic content handle.
    pub(super) fn stage(&self, app_id: &str, bytes: Vec<u8>) -> StagedUdpPayloadInfo {
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let payload_ref = format!("udp_{}", &sha256[..24]);
        let byte_len = bytes.len();
        let backing = StagedUdpBacking::Memory(Arc::from(bytes));
        self.insert_backing(app_id, payload_ref, sha256, backing, byte_len)
    }

    fn insert_backing(
        &self,
        app_id: &str,
        payload_ref: String,
        sha256: String,
        backing: StagedUdpBacking,
        byte_len: usize,
    ) -> StagedUdpPayloadInfo {
        let is_disk = backing.is_disk();
        let storage_kind = backing.storage_kind();

        let mut guard = self.inner.lock();
        let state = &mut *guard;
        let next_tick = state.access_tick.wrapping_add(1);
        state.access_tick = next_tick;

        if let Some(app_entries) = state.by_app.get_mut(app_id)
            && let Some(existing) = app_entries.get_mut(&payload_ref)
            && existing.sha256 == sha256
            && existing.backing.byte_len() == byte_len
        {
            existing.last_access_tick = next_tick;
            return StagedUdpPayloadInfo {
                payload_ref,
                bytes: byte_len,
                sha256,
                storage_kind: existing.backing.storage_kind(),
            };
        }

        if let Some(app_entries) = state.by_app.get_mut(app_id)
            && let Some(replaced) = app_entries.remove(&payload_ref)
        {
            decrement_tier_counters(state, &replaced.backing);
        }

        if is_disk {
            while state.disk_entry_count > 0
                && (state.disk_entry_count >= self.max_disk_entries
                    || state.disk_total_bytes.saturating_add(byte_len) > self.max_disk_bytes)
            {
                if !evict_oldest_in_tier(state, true) {
                    break;
                }
            }
        } else {
            while state.mem_entry_count > 0
                && (state.mem_entry_count >= self.max_mem_entries
                    || state.mem_total_bytes.saturating_add(byte_len) > self.max_mem_bytes)
            {
                if !evict_oldest_in_tier(state, false) {
                    break;
                }
            }
        }

        let bucket = state.by_app.entry(app_id.to_string()).or_default();
        bucket.insert(
            payload_ref.clone(),
            StagedUdpPayloadEntry {
                backing,
                sha256: sha256.clone(),
                last_access_tick: next_tick,
            },
        );
        if is_disk {
            state.disk_entry_count = state.disk_entry_count.saturating_add(1);
            state.disk_total_bytes = state.disk_total_bytes.saturating_add(byte_len);
        } else {
            state.mem_entry_count = state.mem_entry_count.saturating_add(1);
            state.mem_total_bytes = state.mem_total_bytes.saturating_add(byte_len);
        }

        StagedUdpPayloadInfo {
            payload_ref,
            bytes: byte_len,
            sha256,
            storage_kind,
        }
    }

    /// Zero-allocation lookup of a memory-backed staged payload strictly scoped to `app_id`.
    #[cfg(test)]
    pub(super) fn get(&self, app_id: &str, payload_ref: &str) -> Option<Arc<[u8]>> {
        let mut guard = self.inner.lock();
        let state = &mut *guard;
        let next_tick = state.access_tick.wrapping_add(1);
        let entry = state.by_app.get_mut(app_id)?.get_mut(payload_ref)?;
        entry.last_access_tick = next_tick;
        state.access_tick = next_tick;
        match &entry.backing {
            StagedUdpBacking::Memory(arc) => Some(Arc::clone(arc)),
            StagedUdpBacking::Disk(_) => None,
        }
    }

    /// Resolves a bounded byte slice `[offset, offset + length)` from a staged payload scoped to
    /// `app_id`, supporting both zero-copy in-memory buffers and disk-backed files up to 100 MiB.
    pub(super) fn read_slice(
        &self,
        app_id: &str,
        payload_ref: &str,
        offset: usize,
        length: Option<usize>,
        max_slice_bytes: usize,
    ) -> Result<StagedUdpSlice, UdpStageReadError> {
        let backing = {
            let mut guard = self.inner.lock();
            let state = &mut *guard;
            let next_tick = state.access_tick.wrapping_add(1);
            let Some(entry) = state
                .by_app
                .get_mut(app_id)
                .and_then(|bucket| bucket.get_mut(payload_ref))
            else {
                return Err(UdpStageReadError::NotFound(format!(
                    "PAYLOAD_NOT_FOUND: staged UDP payload `{payload_ref}` not found for app `{app_id}`"
                )));
            };
            entry.last_access_tick = next_tick;
            state.access_tick = next_tick;
            entry.backing.clone()
        };

        let total_len = backing.byte_len();
        if offset >= total_len {
            return Err(UdpStageReadError::InvalidRange(format!(
                "`offset` ({offset}) out of bounds for staged payload of {total_len} bytes"
            )));
        }
        let remaining = total_len - offset;
        let slice_len = match length {
            Some(0) => {
                return Err(UdpStageReadError::InvalidRange(
                    "`length` must be at least 1 byte".to_string(),
                ));
            }
            Some(req_len) if req_len > remaining => {
                return Err(UdpStageReadError::InvalidRange(format!(
                    "requested slice [{offset}..{}) exceeds staged payload size {total_len}",
                    offset.saturating_add(req_len)
                )));
            }
            Some(req_len) => req_len,
            None => remaining,
        };
        if slice_len > max_slice_bytes {
            return Err(UdpStageReadError::InvalidRange(format!(
                "UDP payload slice size {slice_len} exceeds maximum {max_slice_bytes} bytes per call"
            )));
        }

        match backing {
            StagedUdpBacking::Memory(buf) => Ok(StagedUdpSlice::Borrowed {
                buf,
                start: offset,
                end: offset + slice_len,
            }),
            StagedUdpBacking::Disk(disk) => disk
                .read_exact_at(offset, slice_len)
                .map(StagedUdpSlice::Owned)
                .map_err(UdpStageReadError::Io),
        }
    }

    /// Starts a bounded streaming chunked upload session for staging large files (up to 100 MiB).
    pub(super) fn begin_session(
        &self,
        app_id: &str,
        declared_total_bytes: Option<usize>,
        expected_sha256: Option<String>,
    ) -> Result<String, String> {
        if let Some(total) = declared_total_bytes
            && (total == 0 || total > MAX_STAGED_UDP_FILE_BYTES)
        {
            return Err(format!(
                "`totalBytes` ({total}) must be between 1 and {MAX_STAGED_UDP_FILE_BYTES} bytes"
            ));
        }
        if let Some(ref sha) = expected_sha256
            && (sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("`expectedSha256` must be a 64-character hex string".to_string());
        }

        let now = Instant::now();
        let mut guard = self.inner.lock();
        sweep_expired_sessions(&mut guard, now);
        while guard.sessions.len() >= MAX_ACTIVE_STAGE_SESSIONS {
            if !evict_oldest_session(&mut guard) {
                break;
            }
        }
        guard.session_seq = guard.session_seq.wrapping_add(1);
        let mut rand_bytes = [0u8; 8];
        let _ = getrandom::getrandom(&mut rand_bytes);
        let upload_id = format!("udpu_{:x}_{}", guard.session_seq, hex::encode(rand_bytes));
        let prealloc = declared_total_bytes
            .unwrap_or(0)
            .min(self.disk_spill_threshold)
            .min(256 * 1024);
        guard.sessions.insert(
            upload_id.clone(),
            ActiveStageSession {
                app_id: app_id.to_string(),
                declared_total_bytes,
                expected_sha256: expected_sha256.map(|s| s.to_ascii_lowercase()),
                received_bytes: 0,
                hasher: Sha256::new(),
                buffer: UploadBuffer::Memory(Vec::with_capacity(prealloc)),
                last_activity: now,
            },
        );
        Ok(upload_id)
    }

    /// Appends a strictly contiguous chunk to an active staging session scoped to `app_id`.
    pub(super) fn append_chunk(
        &self,
        app_id: &str,
        upload_id: &str,
        offset: usize,
        chunk: &[u8],
    ) -> Result<usize, String> {
        if chunk.is_empty() {
            return Err("staged UDP chunk must not be empty".to_string());
        }
        let now = Instant::now();
        let mut guard = self.inner.lock();
        sweep_expired_sessions(&mut guard, now);
        let Some(sess) = guard.sessions.get_mut(upload_id) else {
            return Err(format!("STAGE_SESSION_NOT_FOUND: upload `{upload_id}` not found"));
        };
        if sess.app_id != app_id {
            return Err(format!(
                "STAGE_SESSION_NOT_FOUND: upload `{upload_id}` not found for app `{app_id}`"
            ));
        }
        if offset != sess.received_bytes {
            return Err(format!(
                "non-contiguous chunk offset {offset} (expected {})",
                sess.received_bytes
            ));
        }
        let next_total = sess.received_bytes.saturating_add(chunk.len());
        if next_total > MAX_STAGED_UDP_FILE_BYTES {
            return Err(format!(
                "staged UDP file size {next_total} exceeds maximum {MAX_STAGED_UDP_FILE_BYTES} bytes"
            ));
        }
        if let Some(declared) = sess.declared_total_bytes
            && next_total > declared
        {
            return Err(format!(
                "staged UDP upload exceeded declared totalBytes ({next_total} > {declared})"
            ));
        }

        if matches!(sess.buffer, UploadBuffer::Memory(_))
            && next_total > self.disk_spill_threshold
        {
            let mut temp = NamedTempFile::new()
                .map_err(|e| format!("failed creating staged UDP temp file: {e}"))?;
            if let UploadBuffer::Memory(ref existing) = sess.buffer
                && !existing.is_empty()
            {
                temp.write_all(existing)
                    .map_err(|e| format!("failed spilling staged UDP buffer to disk: {e}"))?;
            }
            sess.buffer = UploadBuffer::Disk { temp };
        }

        match &mut sess.buffer {
            UploadBuffer::Memory(buf) => buf.extend_from_slice(chunk),
            UploadBuffer::Disk { temp } => {
                temp.write_all(chunk)
                    .map_err(|e| format!("failed writing staged UDP chunk to disk: {e}"))?;
            }
        }
        sess.hasher.update(chunk);
        sess.received_bytes = next_total;
        sess.last_activity = now;
        Ok(next_total)
    }

    /// Verifies and finalizes a streaming staging session into an immutable `payloadRef`.
    pub(super) fn commit_session(
        &self,
        app_id: &str,
        upload_id: &str,
        expected_sha256: Option<&str>,
    ) -> Result<StagedUdpPayloadInfo, String> {
        let now = Instant::now();
        let sess = {
            let mut guard = self.inner.lock();
            sweep_expired_sessions(&mut guard, now);
            let belongs = guard
                .sessions
                .get(upload_id)
                .is_some_and(|s| s.app_id == app_id);
            if !belongs {
                return Err(format!(
                    "STAGE_SESSION_NOT_FOUND: upload `{upload_id}` not found for app `{app_id}`"
                ));
            }
            guard.sessions.remove(upload_id).expect("verified session")
        };

        if sess.received_bytes == 0 {
            return Err("cannot commit empty staged UDP upload (0 bytes)".to_string());
        }
        if let Some(declared) = sess.declared_total_bytes
            && sess.received_bytes != declared
        {
            return Err(format!(
                "staged UDP upload incomplete: received {} of {} declared bytes",
                sess.received_bytes, declared
            ));
        }

        let computed_sha = hex::encode(sess.hasher.finalize());
        let expected_clean = expected_sha256
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .or(sess.expected_sha256);
        if let Some(expected) = expected_clean
            && expected != computed_sha
        {
            return Err(format!(
                "staged UDP SHA-256 mismatch: expected `{expected}`, computed `{computed_sha}`"
            ));
        }

        let payload_ref = format!("udp_{}", &computed_sha[..24]);
        let byte_len = sess.received_bytes;
        let backing = match sess.buffer {
            UploadBuffer::Memory(buf) => StagedUdpBacking::Memory(Arc::from(buf)),
            UploadBuffer::Disk { mut temp } => {
                temp.flush()
                    .map_err(|e| format!("failed flushing staged UDP temp file: {e}"))?;
                let disk = StagedDiskFile::from_temp(temp, byte_len)?;
                StagedUdpBacking::Disk(Arc::new(disk))
            }
        };
        Ok(self.insert_backing(app_id, payload_ref, computed_sha, backing, byte_len))
    }

    /// Cancels and deletes an in-progress staging session scoped to `app_id`.
    pub(super) fn abort_session(&self, app_id: &str, upload_id: &str) -> bool {
        let mut guard = self.inner.lock();
        if guard
            .sessions
            .get(upload_id)
            .is_some_and(|s| s.app_id == app_id)
        {
            guard.sessions.remove(upload_id);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> (usize, usize) {
        let guard = self.inner.lock();
        (guard.mem_entry_count, guard.mem_total_bytes)
    }

    #[cfg(test)]
    pub(super) fn disk_stats(&self) -> (usize, usize) {
        let guard = self.inner.lock();
        (guard.disk_entry_count, guard.disk_total_bytes)
    }
}

fn decrement_tier_counters(state: &mut UdpPayloadStoreInner, backing: &StagedUdpBacking) {
    let len = backing.byte_len();
    if backing.is_disk() {
        state.disk_entry_count = state.disk_entry_count.saturating_sub(1);
        state.disk_total_bytes = state.disk_total_bytes.saturating_sub(len);
    } else {
        state.mem_entry_count = state.mem_entry_count.saturating_sub(1);
        state.mem_total_bytes = state.mem_total_bytes.saturating_sub(len);
    }
}

fn evict_oldest_in_tier(state: &mut UdpPayloadStoreInner, disk_tier: bool) -> bool {
    let mut oldest: Option<(String, String, u64)> = None;
    for (app_id, bucket) in &state.by_app {
        for (payload_ref, entry) in bucket {
            if entry.backing.is_disk() != disk_tier {
                continue;
            }
            match &oldest {
                None => oldest = Some((app_id.clone(), payload_ref.clone(), entry.last_access_tick)),
                Some((_, _, tick)) if entry.last_access_tick < *tick => {
                    oldest = Some((app_id.clone(), payload_ref.clone(), entry.last_access_tick));
                }
                _ => {}
            }
        }
    }
    let Some((evict_app, evict_ref, _)) = oldest else {
        return false;
    };
    let mut remove_bucket = false;
    let evicted = if let Some(bucket) = state.by_app.get_mut(&evict_app) {
        let out = bucket.remove(&evict_ref);
        remove_bucket = bucket.is_empty();
        out
    } else {
        None
    };
    if let Some(entry) = evicted {
        decrement_tier_counters(state, &entry.backing);
    }
    if remove_bucket {
        state.by_app.remove(&evict_app);
    }
    true
}

fn sweep_expired_sessions(state: &mut UdpPayloadStoreInner, now: Instant) {
    state
        .sessions
        .retain(|_, s| now.saturating_duration_since(s.last_activity) < STAGE_SESSION_TTL);
}

fn evict_oldest_session(state: &mut UdpPayloadStoreInner) -> bool {
    let oldest_id = state
        .sessions
        .iter()
        .min_by_key(|(_, s)| s.last_activity)
        .map(|(id, _)| id.clone());
    if let Some(id) = oldest_id {
        state.sessions.remove(&id);
        true
    } else {
        false
    }
}
