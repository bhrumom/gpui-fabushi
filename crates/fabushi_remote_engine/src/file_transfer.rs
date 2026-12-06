use crate::error::{EngineResult, RemoteEngineError};
use base64::Engine as _;
use gpui_telegram_proto::remote_control_contracts::{
    FileConflictPolicy, FileTransferDirection, FileTransferStatus, FileTransferTaskDto,
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

pub const DEFAULT_CHUNK_SIZE: usize = 256 * 1024;
/// Maximum permitted file transfer size (64 GiB) to prevent untrusted-metadata OOM DoS.
pub const MAX_TRANSFER_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Maximum permitted chunk count (262,144 chunks -> at most 32 KiB compact bitset).
pub const MAX_TRANSFER_CHUNKS: usize = 262_144;
/// Default number of chunks written before issuing a `dest_file.sync_data()` + WAL `SYNC` barrier (128 MiB at 256 KiB/chunk).
pub const DEFAULT_SYNC_INTERVAL_CHUNKS: usize = 512;

const SNAPSHOT_VERSION_V2: u32 = 2;
const WAL_RECORD_SIZE: usize = 44;
const WAL_TAG_CHUNK: [u8; 4] = *b"CHNK";
const WAL_TAG_SYNC: [u8; 4] = *b"SYNC";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChunkFrame {
    pub transfer_id: String,
    pub offset: u64,
    pub data: Vec<u8>,
    pub sha256_hex: String,
    pub is_last: bool,
}

/// Compact fixed-size bitset supporting O(1) bit flips, O(1) completion checks,
/// O(1) completed-byte calculation, and amortized O(1) next-missing lookup.
#[derive(Debug, Clone)]
struct ChunkBitset {
    total_chunks: usize,
    words: Vec<u64>,
    completed_chunks: usize,
    first_missing_word: usize,
}

impl ChunkBitset {
    fn new(total_chunks: usize, all_done: bool) -> Self {
        let word_count = total_chunks.div_ceil(64);
        let mut words = vec![0u64; word_count];
        if all_done && total_chunks > 0 {
            for w in &mut words {
                *w = u64::MAX;
            }
            let rem = total_chunks % 64;
            if rem != 0 {
                if let Some(last) = words.last_mut() {
                    *last = (1u64 << rem) - 1;
                }
            }
        }
        Self {
            total_chunks,
            words,
            completed_chunks: if all_done { total_chunks } else { 0 },
            first_missing_word: if all_done { word_count } else { 0 },
        }
    }

    fn from_legacy_bools(bitmap: &[bool]) -> Self {
        let mut bs = Self::new(bitmap.len(), false);
        for (idx, &done) in bitmap.iter().enumerate() {
            if done {
                bs.set(idx);
            }
        }
        bs
    }

    #[inline]
    fn len(&self) -> usize {
        self.total_chunks
    }

    #[inline]
    fn is_set(&self, idx: usize) -> bool {
        if idx >= self.total_chunks {
            return false;
        }
        (self.words[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    /// Sets bit `idx` in O(1); returns `true` iff the bit transitioned from `0 -> 1`.
    #[inline]
    fn set(&mut self, idx: usize) -> bool {
        if idx >= self.total_chunks {
            return false;
        }
        let word_idx = idx >> 6;
        let mask = 1u64 << (idx & 63);
        let word = &mut self.words[word_idx];
        if (*word & mask) == 0 {
            *word |= mask;
            self.completed_chunks += 1;
            true
        } else {
            false
        }
    }

    #[inline]
    fn is_complete(&self) -> bool {
        self.completed_chunks == self.total_chunks
    }

    /// Returns the lowest unset chunk index in amortized O(1) using word-level skipping.
    fn first_missing(&mut self) -> Option<usize> {
        while self.first_missing_word < self.words.len() {
            let w = self.words[self.first_missing_word];
            if w != u64::MAX {
                let bit = (!w).trailing_zeros() as usize;
                let idx = (self.first_missing_word << 6) + bit;
                return if idx < self.total_chunks {
                    Some(idx)
                } else {
                    None
                };
            }
            self.first_missing_word += 1;
        }
        None
    }

    fn missing_offsets(&self, chunk_size: u64) -> Vec<u64> {
        let missing_count = self.total_chunks.saturating_sub(self.completed_chunks);
        let mut out = Vec::with_capacity(missing_count);
        for (word_idx, &word) in self.words.iter().enumerate() {
            let mut inverted = !word;
            let base = word_idx << 6;
            while inverted != 0 {
                let bit = inverted.trailing_zeros() as usize;
                let idx = base + bit;
                if idx >= self.total_chunks {
                    break;
                }
                out.push((idx as u64) * chunk_size);
                inverted &= inverted - 1;
            }
        }
        out
    }

    /// Exact completed bytes in O(1) — every chunk except the last has size `chunk_size`.
    #[inline]
    fn completed_bytes(&self, total_bytes: u64, chunk_size: u64) -> u64 {
        if total_bytes == 0 || self.total_chunks == 0 || self.completed_chunks == 0 {
            return 0;
        }
        let last_idx = self.total_chunks - 1;
        let last_done = usize::from(self.is_set(last_idx));
        let full_chunks_done = self.completed_chunks.saturating_sub(last_done) as u64;
        let last_offset = (last_idx as u64) * chunk_size;
        let last_len = expected_chunk_len(total_bytes, chunk_size, last_offset) as u64;
        full_chunks_done
            .saturating_mul(chunk_size)
            .saturating_add((last_done as u64).saturating_mul(last_len))
    }

    fn to_base64(&self) -> String {
        let mut raw = Vec::with_capacity(self.words.len() * 8);
        for &w in &self.words {
            raw.extend_from_slice(&w.to_le_bytes());
        }
        base64::engine::general_purpose::STANDARD.encode(raw)
    }

    fn from_base64(b64: &str, total_chunks: usize) -> EngineResult<Self> {
        let expected_words = total_chunks.div_ceil(64);
        let expected_bytes = expected_words * 8;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|e| {
                RemoteEngineError::InvalidArgument(format!("invalid persisted bitset base64: {e}"))
            })?;
        if raw.len() != expected_bytes {
            return Err(RemoteEngineError::InvalidArgument(format!(
                "persisted bitset byte length {} does not match expected {} for {} chunks",
                raw.len(),
                expected_bytes,
                total_chunks
            )));
        }
        let mut words = Vec::with_capacity(expected_words);
        for chunk in raw.chunks_exact(8) {
            words.push(u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        let rem = total_chunks % 64;
        if rem != 0 {
            if let Some(last) = words.last_mut() {
                *last &= (1u64 << rem) - 1;
            }
        }
        let completed_chunks: usize = words.iter().map(|w| w.count_ones() as usize).sum();
        Ok(Self {
            total_chunks,
            words,
            completed_chunks,
            first_missing_word: 0,
        })
    }
}

fn default_snapshot_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedTransferSnapshot {
    #[serde(default = "default_snapshot_version")]
    version: u32,
    dto: FileTransferTaskDto,
    source_size: u64,
    source_mtime_ms: i64,
    #[serde(default)]
    total_chunks: Option<usize>,
    #[serde(default)]
    bitset_b64: Option<String>,
    /// Legacy v1 fallback accepted on read; never written by v2 compact snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chunk_bitmap: Option<Vec<bool>>,
    resolved_dest_path: Option<String>,
}

struct TransferTaskState {
    dto: FileTransferTaskDto,
    source_size: u64,
    source_mtime_ms: i64,
    bitset: ChunkBitset,
    resolved_dest_path: Option<String>,
}

impl TransferTaskState {
    fn to_snapshot(&self) -> PersistedTransferSnapshot {
        PersistedTransferSnapshot {
            version: SNAPSHOT_VERSION_V2,
            dto: self.dto.clone(),
            source_size: self.source_size,
            source_mtime_ms: self.source_mtime_ms,
            total_chunks: Some(self.bitset.len()),
            bitset_b64: Some(self.bitset.to_base64()),
            chunk_bitmap: None,
            resolved_dest_path: self.resolved_dest_path.clone(),
        }
    }

    fn dest_path(&self) -> PathBuf {
        PathBuf::from(
            self.resolved_dest_path
                .as_deref()
                .unwrap_or(&self.dto.local_path),
        )
    }
}

#[derive(Default)]
struct TaskIoHandles {
    dest_file: Option<File>,
    dest_initialized: bool,
    src_file: Option<File>,
    wal_file: Option<File>,
    chunks_since_sync: usize,
    sync_seq: u32,
}

impl TaskIoHandles {
    fn close_all(&mut self) {
        self.dest_file = None;
        self.src_file = None;
        self.wal_file = None;
        self.chunks_since_sync = 0;
    }
}

struct TransferTaskEntry {
    io_lock: Mutex<TaskIoHandles>,
    state: RwLock<TransferTaskState>,
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn hex_encode_32(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for &b in digest {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub fn sha256_file_hex(path: &Path) -> EngineResult<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(hex_encode_32(&digest))
}

fn file_mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn validate_transfer_id(transfer_id: &str) -> EngineResult<()> {
    if transfer_id.is_empty()
        || transfer_id.len() > 128
        || !transfer_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "invalid transfer_id '{transfer_id}': must be 1..=128 ASCII alphanumeric/dash/underscore characters"
        )));
    }
    Ok(())
}

fn validated_chunk_count(total_bytes: u64, chunk_size: usize) -> EngineResult<usize> {
    if chunk_size == 0 {
        return Err(RemoteEngineError::InvalidArgument(
            "chunk_size must be greater than 0".to_string(),
        ));
    }
    if total_bytes > MAX_TRANSFER_BYTES {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "transfer total_bytes ({total_bytes}) exceeds maximum allowed ({MAX_TRANSFER_BYTES} bytes)"
        )));
    }
    let chunks_u64 = if total_bytes == 0 {
        1
    } else {
        total_bytes.div_ceil(chunk_size as u64)
    };
    if chunks_u64 > MAX_TRANSFER_CHUNKS as u64 {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "transfer chunk count ({chunks_u64}) exceeds maximum allowed ({MAX_TRANSFER_CHUNKS}) for total_bytes={total_bytes}, chunk_size={chunk_size}"
        )));
    }
    usize::try_from(chunks_u64).map_err(|_| {
        RemoteEngineError::InvalidArgument(format!(
            "transfer chunk count ({chunks_u64}) overflows platform usize"
        ))
    })
}

#[inline]
fn expected_chunk_len(total_bytes: u64, chunk_size: u64, offset: u64) -> usize {
    if total_bytes == 0 {
        return 0;
    }
    total_bytes.saturating_sub(offset).min(chunk_size) as usize
}

fn sync_barrier_digest(seq: u32) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"FABUSHI_WAL_SYNC_V1");
    h.update(seq.to_le_bytes());
    h.finalize().into()
}

fn encode_wal_chunk_record(chunk_idx: u32, chunk_len: u32, sha256: &[u8; 32]) -> [u8; WAL_RECORD_SIZE] {
    let mut rec = [0u8; WAL_RECORD_SIZE];
    rec[0..4].copy_from_slice(&WAL_TAG_CHUNK);
    rec[4..8].copy_from_slice(&chunk_idx.to_le_bytes());
    rec[8..12].copy_from_slice(&chunk_len.to_le_bytes());
    rec[12..44].copy_from_slice(sha256);
    rec
}

fn encode_wal_sync_record(seq: u32) -> [u8; WAL_RECORD_SIZE] {
    let mut rec = [0u8; WAL_RECORD_SIZE];
    rec[0..4].copy_from_slice(&WAL_TAG_SYNC);
    rec[4..8].copy_from_slice(&seq.to_le_bytes());
    rec[8..12].copy_from_slice(&0u32.to_le_bytes());
    rec[12..44].copy_from_slice(&sync_barrier_digest(seq));
    rec
}

enum WalRecord {
    Chunk {
        chunk_idx: usize,
        chunk_len: usize,
        sha256: [u8; 32],
    },
    Sync {
        seq: u32,
    },
}

fn decode_wal_record(bytes: &[u8]) -> Option<WalRecord> {
    if bytes.len() != WAL_RECORD_SIZE {
        return None;
    }
    let tag = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let a = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let b = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&bytes[12..44]);
    if tag == WAL_TAG_CHUNK {
        Some(WalRecord::Chunk {
            chunk_idx: a as usize,
            chunk_len: b as usize,
            sha256: hash,
        })
    } else if tag == WAL_TAG_SYNC && b == 0 && hash == sync_barrier_digest(a) {
        Some(WalRecord::Sync { seq: a })
    } else {
        None
    }
}

/// Recursively collects `(relative_path, full_path, size)` for all regular files in a directory.
pub fn enumerate_directory_files(root: &Path) -> EngineResult<Vec<(String, PathBuf, u64)>> {
    let mut out = Vec::new();
    collect_dir_recursive(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn collect_dir_recursive(
    base: &Path,
    current: &Path,
    out: &mut Vec<(String, PathBuf, u64)>,
) -> EngineResult<()> {
    for entry in std::fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_dir_recursive(base, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let size = entry.metadata()?.len();
            out.push((rel, path, size));
        }
    }
    Ok(())
}

pub struct FileTransferManager {
    state_dir: PathBuf,
    sync_interval_chunks: usize,
    tasks: RwLock<HashMap<String, Arc<TransferTaskEntry>>>,
    quarantined_files: RwLock<Vec<PathBuf>>,
}

impl FileTransferManager {
    pub fn new(state_dir: PathBuf) -> EngineResult<Self> {
        Self::with_sync_interval(state_dir, DEFAULT_SYNC_INTERVAL_CHUNKS)
    }

    pub fn with_sync_interval(
        state_dir: PathBuf,
        sync_interval_chunks: usize,
    ) -> EngineResult<Self> {
        if sync_interval_chunks == 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "sync_interval_chunks must be >= 1".to_string(),
            ));
        }
        std::fs::create_dir_all(&state_dir)?;
        let mut loaded: HashMap<String, Arc<TransferTaskEntry>> = HashMap::new();
        let mut quarantined = Vec::new();

        for entry_res in std::fs::read_dir(&state_dir)? {
            let entry = entry_res?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            match Self::load_persisted_entry(&state_dir, &path) {
                Ok((task_state, recovered_sync_seq)) => {
                    let tid = task_state.dto.transfer_id.clone();
                    let io = TaskIoHandles {
                        sync_seq: recovered_sync_seq,
                        ..Default::default()
                    };
                    loaded.insert(
                        tid,
                        Arc::new(TransferTaskEntry {
                            io_lock: Mutex::new(io),
                            state: RwLock::new(task_state),
                        }),
                    );
                }
                Err(err) => {
                    let ts = chrono::Utc::now().timestamp_millis();
                    let quarantine_path = Self::quarantine_corrupt_file(&path, ts);
                    tracing::error!(
                        state_file = %path.display(),
                        quarantine_path = %quarantine_path.display(),
                        error = %err,
                        "quarantined corrupted file transfer state file during recovery"
                    );
                    quarantined.push(quarantine_path);
                }
            }
        }

        Ok(Self {
            state_dir,
            sync_interval_chunks,
            tasks: RwLock::new(loaded),
            quarantined_files: RwLock::new(quarantined),
        })
    }

    fn quarantine_corrupt_file(path: &Path, ts_ms: i64) -> PathBuf {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("transfer.json");
        let target = path.with_file_name(format!("{name}.corrupt.{ts_ms}"));
        if let Err(err) = std::fs::rename(path, &target) {
            tracing::error!(
                from = %path.display(),
                to = %target.display(),
                error = %err,
                "failed to rename corrupt transfer state file into quarantine"
            );
            return path.to_path_buf();
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            let wal = path.with_file_name(format!("{stem}.wal"));
            if wal.exists() {
                let wal_q = path.with_file_name(format!("{stem}.wal.corrupt.{ts_ms}"));
                let _ = std::fs::rename(&wal, &wal_q);
            }
        }
        target
    }

    fn load_persisted_entry(
        state_dir: &Path,
        json_path: &Path,
    ) -> EngineResult<(TransferTaskState, u32)> {
        let raw = std::fs::read(json_path)?;
        let snap: PersistedTransferSnapshot = serde_json::from_slice(&raw).map_err(|e| {
            RemoteEngineError::InvalidArgument(format!(
                "corrupt transfer snapshot JSON '{}': {e}",
                json_path.display()
            ))
        })?;
        validate_transfer_id(&snap.dto.transfer_id)?;
        let chunk_size = snap.dto.chunk_size as usize;
        let expected_chunks = validated_chunk_count(snap.dto.total_bytes, chunk_size)?;

        let mut bitset = if let Some(ref b64) = snap.bitset_b64 {
            let declared = snap.total_chunks.unwrap_or(expected_chunks);
            if declared != expected_chunks {
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "snapshot total_chunks ({declared}) mismatches total_bytes/chunk_size ({expected_chunks})"
                )));
            }
            ChunkBitset::from_base64(b64, expected_chunks)?
        } else if let Some(ref legacy) = snap.chunk_bitmap {
            if legacy.len() != expected_chunks {
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "legacy chunk_bitmap length ({}) mismatches expected ({expected_chunks})",
                    legacy.len()
                )));
            }
            ChunkBitset::from_legacy_bools(legacy)
        } else {
            return Err(RemoteEngineError::InvalidArgument(
                "transfer snapshot missing both bitset_b64 and chunk_bitmap".to_string(),
            ));
        };

        let mut dto = snap.dto;
        let dest_path = PathBuf::from(
            snap.resolved_dest_path
                .as_deref()
                .unwrap_or(&dto.local_path),
        );

        let wal_path = state_dir.join(format!("{}.wal", dto.transfer_id));
        let mut max_sync_seq: u32 = 0;
        if wal_path.exists() {
            let wal_raw = std::fs::read(&wal_path)?;
            if wal_raw.len() % WAL_RECORD_SIZE != 0 {
                tracing::warn!(
                    transfer_id = %dto.transfer_id,
                    wal_bytes = wal_raw.len(),
                    "ignoring incomplete trailing bytes in transfer WAL after crash"
                );
            }
            let mut records = Vec::with_capacity(wal_raw.len() / WAL_RECORD_SIZE);
            let mut last_sync_pos: Option<usize> = None;
            for chunk in wal_raw.chunks_exact(WAL_RECORD_SIZE) {
                if let Some(rec) = decode_wal_record(chunk) {
                    if let WalRecord::Sync { seq } = rec {
                        last_sync_pos = Some(records.len());
                        max_sync_seq = max_sync_seq.max(seq);
                    }
                    records.push(rec);
                } else {
                    tracing::warn!(
                        transfer_id = %dto.transfer_id,
                        record_index = records.len(),
                        "stopping WAL replay at corrupted/torn WAL record"
                    );
                    break;
                }
            }

            let mut dest_verify_file: Option<File> = None;
            let mut verify_buf: Vec<u8> = Vec::new();
            let chunk_size_u64 = chunk_size as u64;

            for (idx, rec) in records.into_iter().enumerate() {
                let WalRecord::Chunk {
                    chunk_idx,
                    chunk_len,
                    sha256,
                } = rec
                else {
                    continue;
                };
                if chunk_idx >= bitset.len() {
                    continue;
                }
                let offset = (chunk_idx as u64) * chunk_size_u64;
                let expected_len = expected_chunk_len(dto.total_bytes, chunk_size_u64, offset);
                if chunk_len != expected_len {
                    continue;
                }
                let before_sync_barrier = last_sync_pos.is_some_and(|sync_idx| idx < sync_idx);
                if before_sync_barrier || dto.direction == FileTransferDirection::Upload {
                    bitset.set(chunk_idx);
                } else {
                    // Un-barriered download tail chunk: verify bytes on disk match recorded SHA-256
                    // so power-loss zeroed blocks are NEVER trusted and get cleanly re-transferred.
                    if dest_verify_file.is_none() {
                        dest_verify_file = File::open(&dest_path).ok();
                    }
                    let Some(ref mut f) = dest_verify_file else {
                        continue;
                    };
                    if f.seek(SeekFrom::Start(offset)).is_err() {
                        continue;
                    }
                    verify_buf.resize(chunk_len, 0);
                    if f.read_exact(&mut verify_buf).is_ok() && sha256_bytes(&verify_buf) == sha256 {
                        bitset.set(chunk_idx);
                    } else {
                        tracing::warn!(
                            transfer_id = %dto.transfer_id,
                            chunk_idx,
                            offset,
                            "un-synced WAL chunk failed on-disk SHA-256 verification during recovery; marking missing for re-transfer"
                        );
                    }
                }
            }
        }

        dto.transferred_bytes = bitset.completed_bytes(dto.total_bytes, chunk_size as u64);
        if dto.status == FileTransferStatus::Queued && bitset.completed_chunks > 0 {
            dto.status = if bitset.is_complete() {
                FileTransferStatus::Completed
            } else {
                FileTransferStatus::Running
            };
        }

        Ok((
            TransferTaskState {
                dto,
                source_size: snap.source_size,
                source_mtime_ms: snap.source_mtime_ms,
                bitset,
                resolved_dest_path: snap.resolved_dest_path,
            },
            max_sync_seq,
        ))
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn sync_interval_chunks(&self) -> usize {
        self.sync_interval_chunks
    }

    pub fn quarantined_state_files(&self) -> Vec<PathBuf> {
        self.quarantined_files.read().clone()
    }

    fn wal_path_for(&self, transfer_id: &str) -> PathBuf {
        self.state_dir.join(format!("{transfer_id}.wal"))
    }

    fn persist_snapshot(&self, snap: &PersistedTransferSnapshot) -> EngineResult<()> {
        let final_path = self.state_dir.join(format!("{}.json", snap.dto.transfer_id));
        let tmp_path = self.state_dir.join(format!(
            ".{}.{}.tmp",
            snap.dto.transfer_id,
            uuid::Uuid::new_v4()
        ));
        let bytes = serde_json::to_vec(snap).map_err(|e| {
            RemoteEngineError::Other(format!("failed to serialize transfer snapshot: {e}"))
        })?;
        let write_res = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp_path)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    fn remove_wal_if_exists(&self, transfer_id: &str) {
        let wal = self.wal_path_for(transfer_id);
        if wal.exists() {
            if let Err(err) = std::fs::remove_file(&wal) {
                tracing::warn!(
                    transfer_id,
                    wal_path = %wal.display(),
                    error = %err,
                    "failed to remove compacted transfer WAL"
                );
            }
        }
    }

    fn get_entry(&self, transfer_id: &str) -> EngineResult<Arc<TransferTaskEntry>> {
        self.tasks.read().get(transfer_id).cloned().ok_or_else(|| {
            RemoteEngineError::NotFound(format!("transfer '{transfer_id}' not found"))
        })
    }

    fn open_or_get_wal<'a>(&self, io: &'a mut TaskIoHandles, transfer_id: &str) -> EngineResult<&'a mut File> {
        if io.wal_file.is_none() {
            let wal_path = self.wal_path_for(transfer_id);
            let f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&wal_path)?;
            io.wal_file = Some(f);
        }
        io.wal_file
            .as_mut()
            .ok_or_else(|| RemoteEngineError::Other("transfer WAL handle unavailable".into()))
    }

    pub fn create_upload(
        &self,
        local_path: &Path,
        remote_path: &str,
        policy: FileConflictPolicy,
    ) -> EngineResult<FileTransferTaskDto> {
        self.create_upload_with_chunk_size(local_path, remote_path, DEFAULT_CHUNK_SIZE, policy)
    }

    pub fn create_upload_with_chunk_size(
        &self,
        local_path: &Path,
        remote_path: &str,
        chunk_size: usize,
        policy: FileConflictPolicy,
    ) -> EngineResult<FileTransferTaskDto> {
        let chunk_size_u32 = u32::try_from(chunk_size).map_err(|_| {
            RemoteEngineError::InvalidArgument(format!("chunk_size ({chunk_size}) exceeds u32::MAX"))
        })?;
        let meta = std::fs::metadata(local_path)?;
        let total_bytes = meta.len();
        let chunks = validated_chunk_count(total_bytes, chunk_size)?;
        let mtime_ms = file_mtime_ms(&meta);
        let file_sha = sha256_file_hex(local_path)?;
        let now = chrono::Utc::now().timestamp_millis();
        let dto = FileTransferTaskDto {
            transfer_id: uuid::Uuid::new_v4().to_string(),
            direction: FileTransferDirection::Upload,
            local_path: local_path.to_string_lossy().to_string(),
            remote_path: remote_path.to_string(),
            total_bytes,
            transferred_bytes: 0,
            chunk_size: chunk_size_u32,
            sha256: Some(file_sha),
            status: FileTransferStatus::Queued,
            conflict_policy: policy,
            error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let state = TransferTaskState {
            dto: dto.clone(),
            source_size: total_bytes,
            source_mtime_ms: mtime_ms,
            bitset: ChunkBitset::new(chunks, false),
            resolved_dest_path: None,
        };
        self.persist_snapshot(&state.to_snapshot())?;
        self.tasks.write().insert(
            dto.transfer_id.clone(),
            Arc::new(TransferTaskEntry {
                io_lock: Mutex::new(TaskIoHandles::default()),
                state: RwLock::new(state),
            }),
        );
        Ok(dto)
    }

    pub fn create_download(
        &self,
        remote_path: &str,
        local_path: &Path,
        total_bytes: u64,
        expected_sha256: Option<String>,
        policy: FileConflictPolicy,
    ) -> EngineResult<FileTransferTaskDto> {
        self.create_download_with_chunk_size(
            remote_path,
            local_path,
            total_bytes,
            DEFAULT_CHUNK_SIZE,
            expected_sha256,
            policy,
        )
    }

    pub fn create_download_with_chunk_size(
        &self,
        remote_path: &str,
        local_path: &Path,
        total_bytes: u64,
        chunk_size: usize,
        expected_sha256: Option<String>,
        policy: FileConflictPolicy,
    ) -> EngineResult<FileTransferTaskDto> {
        let chunk_size_u32 = u32::try_from(chunk_size).map_err(|_| {
            RemoteEngineError::InvalidArgument(format!("chunk_size ({chunk_size}) exceeds u32::MAX"))
        })?;
        let chunks = validated_chunk_count(total_bytes, chunk_size)?;
        let resolved_dest = Self::resolve_conflict_path(local_path, policy)?;
        let now = chrono::Utc::now().timestamp_millis();
        let status = if resolved_dest.is_none() {
            FileTransferStatus::Completed
        } else {
            FileTransferStatus::Queued
        };
        let dto = FileTransferTaskDto {
            transfer_id: uuid::Uuid::new_v4().to_string(),
            direction: FileTransferDirection::Download,
            local_path: resolved_dest
                .as_ref()
                .unwrap_or(&local_path.to_path_buf())
                .to_string_lossy()
                .to_string(),
            remote_path: remote_path.to_string(),
            total_bytes,
            transferred_bytes: if status == FileTransferStatus::Completed {
                total_bytes
            } else {
                0
            },
            chunk_size: chunk_size_u32,
            sha256: expected_sha256,
            status,
            conflict_policy: policy,
            error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let state = TransferTaskState {
            dto: dto.clone(),
            source_size: total_bytes,
            source_mtime_ms: 0,
            bitset: ChunkBitset::new(chunks, status == FileTransferStatus::Completed),
            resolved_dest_path: resolved_dest.map(|p| p.to_string_lossy().to_string()),
        };
        self.persist_snapshot(&state.to_snapshot())?;
        self.tasks.write().insert(
            dto.transfer_id.clone(),
            Arc::new(TransferTaskEntry {
                io_lock: Mutex::new(TaskIoHandles::default()),
                state: RwLock::new(state),
            }),
        );
        Ok(dto)
    }

    pub fn check_source_unchanged(&self, transfer_id: &str) -> EngineResult<bool> {
        let entry = self.get_entry(transfer_id)?;
        let (direction, local_path, source_size, source_mtime_ms) = {
            let st = entry.state.read();
            (
                st.dto.direction,
                PathBuf::from(&st.dto.local_path),
                st.source_size,
                st.source_mtime_ms,
            )
        };
        if direction != FileTransferDirection::Upload {
            return Ok(true);
        }
        let meta = std::fs::metadata(&local_path)?;
        Ok(meta.len() == source_size && file_mtime_ms(&meta) == source_mtime_ms)
    }

    pub fn read_chunk_at(&self, transfer_id: &str, chunk_index: usize) -> EngineResult<FileChunkFrame> {
        let entry = self.get_entry(transfer_id)?;
        if !self.check_source_unchanged(transfer_id)? {
            let _io = entry.io_lock.lock();
            let snap = {
                let mut st = entry.state.write();
                st.dto.status = FileTransferStatus::Failed;
                st.dto.error =
                    Some("source file modified during transfer; resume invalidated".into());
                st.dto.updated_at_ms = chrono::Utc::now().timestamp_millis();
                st.to_snapshot()
            };
            let _ = self.persist_snapshot(&snap);
            return Err(RemoteEngineError::InvalidArgument(
                "source file changed since transfer started".into(),
            ));
        }

        let (local_path, total_bytes, chunk_size, total_chunks) = {
            let st = entry.state.read();
            (
                PathBuf::from(&st.dto.local_path),
                st.dto.total_bytes,
                st.dto.chunk_size as usize,
                st.bitset.len(),
            )
        };
        if chunk_size == 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "transfer chunk_size is 0".to_string(),
            ));
        }
        if chunk_index >= total_chunks {
            return Err(RemoteEngineError::InvalidArgument(format!(
                "chunk index {chunk_index} out of bounds ({total_chunks})"
            )));
        }
        let offset = (chunk_index as u64) * (chunk_size as u64);
        let to_read = expected_chunk_len(total_bytes, chunk_size as u64, offset);

        let mut io = entry.io_lock.lock();
        if io.src_file.is_none() {
            io.src_file = Some(File::open(&local_path)?);
        }
        let src_file = io
            .src_file
            .as_mut()
            .ok_or_else(|| RemoteEngineError::Other("source file handle missing".into()))?;
        src_file.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; to_read];
        src_file.read_exact(&mut buf)?;

        let digest = sha256_bytes(&buf);
        let sha_hex = hex_encode_32(&digest);

        let (completed_now, snapshot_opt) = {
            let mut st = entry.state.write();
            st.bitset.set(chunk_index);
            st.dto.transferred_bytes = st.bitset.completed_bytes(total_bytes, chunk_size as u64);
            let done = st.bitset.is_complete();
            st.dto.status = if done {
                FileTransferStatus::Completed
            } else {
                FileTransferStatus::Running
            };
            st.dto.updated_at_ms = chrono::Utc::now().timestamp_millis();
            (done, if done { Some(st.to_snapshot()) } else { None })
        };

        if completed_now {
            io.close_all();
            if let Some(snap) = snapshot_opt {
                self.persist_snapshot(&snap)?;
            }
            self.remove_wal_if_exists(transfer_id);
        } else {
            let wal_rec = encode_wal_chunk_record(chunk_index as u32, to_read as u32, &digest);
            let wal = self.open_or_get_wal(&mut io, transfer_id)?;
            wal.write_all(&wal_rec)?;
        }

        Ok(FileChunkFrame {
            transfer_id: transfer_id.to_string(),
            offset,
            data: buf,
            sha256_hex: sha_hex,
            is_last: chunk_index + 1 == total_chunks,
        })
    }

    pub fn read_next_chunk(&self, transfer_id: &str) -> EngineResult<Option<FileChunkFrame>> {
        let entry = self.get_entry(transfer_id)?;
        let next_idx = {
            let mut st = entry.state.write();
            if matches!(
                st.dto.status,
                FileTransferStatus::Paused | FileTransferStatus::Cancelled
            ) {
                return Ok(None);
            }
            st.bitset.first_missing()
        };
        match next_idx {
            Some(idx) => self.read_chunk_at(transfer_id, idx).map(Some),
            None => Ok(None),
        }
    }

    pub fn write_chunk(&self, chunk: &FileChunkFrame) -> EngineResult<FileTransferTaskDto> {
        let actual_digest = sha256_bytes(&chunk.data);
        let actual_sha = hex_encode_32(&actual_digest);
        if !actual_sha.eq_ignore_ascii_case(&chunk.sha256_hex) {
            return Err(RemoteEngineError::ChecksumMismatch {
                expected: chunk.sha256_hex.clone(),
                actual: actual_sha,
            });
        }

        // Look up task without holding the global tasks RwLock across disk I/O or final SHA-256.
        let entry = self.get_entry(&chunk.transfer_id)?;

        // Fast-path status and bounds validation under brief read lock.
        let (dest_path, total_bytes, chunk_size, total_chunks, expected_full_sha) = {
            let st = entry.state.read();
            match st.dto.status {
                FileTransferStatus::Completed => return Ok(st.dto.clone()),
                FileTransferStatus::Cancelled => {
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "transfer '{}' was cancelled",
                        chunk.transfer_id
                    )));
                }
                FileTransferStatus::Failed => {
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "transfer '{}' is in terminal failed state ({})",
                        chunk.transfer_id,
                        st.dto.error.as_deref().unwrap_or("transfer failed")
                    )));
                }
                FileTransferStatus::Queued
                | FileTransferStatus::Running
                | FileTransferStatus::Paused => {}
            }
            if st.dto.direction == FileTransferDirection::Download
                && st.resolved_dest_path.is_none()
            {
                return Ok(st.dto.clone());
            }
            let chunk_size = st.dto.chunk_size as u64;
            if chunk_size == 0 || chunk.offset % chunk_size != 0 {
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "unaligned chunk offset {} for chunk_size {chunk_size}",
                    chunk.offset
                )));
            }
            let chunk_idx_u64 = chunk.offset / chunk_size;
            let total_chunks = st.bitset.len();
            if chunk_idx_u64 >= total_chunks as u64 {
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "chunk index {chunk_idx_u64} exceeds transfer chunk count {total_chunks}"
                )));
            }
            let expected_len = expected_chunk_len(st.dto.total_bytes, chunk_size, chunk.offset);
            if chunk.data.len() != expected_len {
                tracing::warn!(
                    transfer_id = %chunk.transfer_id,
                    offset = chunk.offset,
                    expected_len,
                    actual_len = chunk.data.len(),
                    total_bytes = st.dto.total_bytes,
                    chunk_size,
                    "rejected malformed file transfer chunk with invalid byte length"
                );
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "chunk length mismatch for transfer '{}' at offset {}: expected {expected_len} bytes, got {} bytes (total_bytes={}, chunk_size={chunk_size})",
                    chunk.transfer_id,
                    chunk.offset,
                    chunk.data.len(),
                    st.dto.total_bytes
                )));
            }
            (
                st.dest_path(),
                st.dto.total_bytes,
                chunk_size,
                total_chunks,
                st.dto.sha256.clone(),
            )
        };
        let chunk_idx = (chunk.offset / chunk_size) as usize;

        // Acquire per-task I/O lock; other transfers and list_tasks()/get_task() remain unblocked.
        let mut io = entry.io_lock.lock();
        {
            let st = entry.state.read();
            match st.dto.status {
                FileTransferStatus::Completed => return Ok(st.dto.clone()),
                FileTransferStatus::Cancelled => {
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "transfer '{}' was cancelled",
                        chunk.transfer_id
                    )));
                }
                FileTransferStatus::Failed => {
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "transfer '{}' is in terminal failed state ({})",
                        chunk.transfer_id,
                        st.dto.error.as_deref().unwrap_or("transfer failed")
                    )));
                }
                FileTransferStatus::Queued
                | FileTransferStatus::Running
                | FileTransferStatus::Paused => {}
            }
            if st.dto.direction == FileTransferDirection::Download
                && st.resolved_dest_path.is_none()
            {
                return Ok(st.dto.clone());
            }
        }

        if !io.dest_initialized || io.dest_file.is_none() {
            if let Some(parent) = dest_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let file = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&dest_path)?;
            if !io.dest_initialized {
                let current_len = file.metadata()?.len();
                if current_len != total_bytes {
                    file.set_len(total_bytes)?;
                }
                io.dest_initialized = true;
            }
            io.dest_file = Some(file);
        }

        {
            let dest_file = io
                .dest_file
                .as_mut()
                .ok_or_else(|| RemoteEngineError::Other("destination file handle missing".into()))?;
            dest_file.seek(SeekFrom::Start(chunk.offset))?;
            dest_file.write_all(&chunk.data)?;
        }

        let will_complete = {
            let st = entry.state.read();
            let already_done = st.bitset.is_set(chunk_idx);
            let next_completed = st.bitset.completed_chunks + usize::from(!already_done);
            next_completed == total_chunks
        };

        if will_complete {
            // Real durability barrier: sync destination data to storage BEFORE final verification & bitmap snapshot!
            if let Some(ref mut dest_file) = io.dest_file {
                dest_file.sync_data()?;
            }
            io.close_all();

            if let Some(expected_full) = expected_full_sha.as_deref() {
                let actual_full = sha256_file_hex(&dest_path)?;
                if !actual_full.eq_ignore_ascii_case(expected_full) {
                    let snap = {
                        let mut st = entry.state.write();
                        st.dto.status = FileTransferStatus::Failed;
                        st.dto.error = Some(format!(
                            "final file sha256 mismatch: expected {expected_full}, got {actual_full}"
                        ));
                        st.dto.updated_at_ms = chrono::Utc::now().timestamp_millis();
                        st.to_snapshot()
                    };
                    self.persist_snapshot(&snap)?;
                    self.remove_wal_if_exists(&chunk.transfer_id);
                    tracing::error!(
                        transfer_id = %chunk.transfer_id,
                        expected_sha256 = expected_full,
                        actual_sha256 = %actual_full,
                        "file transfer failed final full-file SHA-256 verification"
                    );
                    return Err(RemoteEngineError::ChecksumMismatch {
                        expected: expected_full.to_string(),
                        actual: actual_full,
                    });
                }
            }

            let (dto, snap) = {
                let mut st = entry.state.write();
                st.bitset.set(chunk_idx);
                st.dto.transferred_bytes = st.bitset.completed_bytes(total_bytes, chunk_size);
                st.dto.status = FileTransferStatus::Completed;
                st.dto.updated_at_ms = chrono::Utc::now().timestamp_millis();
                (st.dto.clone(), st.to_snapshot())
            };
            self.persist_snapshot(&snap)?;
            self.remove_wal_if_exists(&chunk.transfer_id);
            return Ok(dto);
        }

        let wal_chunk =
            encode_wal_chunk_record(chunk_idx as u32, chunk.data.len() as u32, &actual_digest);
        let hit_sync_barrier = io.chunks_since_sync + 1 >= self.sync_interval_chunks;
        if hit_sync_barrier {
            // Ensure destination file bytes are durable BEFORE writing WAL SYNC barrier.
            // If power fails before the WAL page hits disk, recovery verifies un-barriered
            // tail chunks against dest_path via SHA-256, so a second WAL fsync is unnecessary.
            if let Some(ref mut dest_file) = io.dest_file {
                dest_file.sync_data()?;
            }
            let next_seq = io.sync_seq.wrapping_add(1);
            let wal_sync = encode_wal_sync_record(next_seq);
            let mut batch = [0u8; WAL_RECORD_SIZE * 2];
            batch[..WAL_RECORD_SIZE].copy_from_slice(&wal_chunk);
            batch[WAL_RECORD_SIZE..].copy_from_slice(&wal_sync);
            let wal = self.open_or_get_wal(&mut io, &chunk.transfer_id)?;
            wal.write_all(&batch)?;
            io.sync_seq = next_seq;
            io.chunks_since_sync = 0;
        } else {
            let wal = self.open_or_get_wal(&mut io, &chunk.transfer_id)?;
            wal.write_all(&wal_chunk)?;
            io.chunks_since_sync += 1;
        }

        let dto = {
            let mut st = entry.state.write();
            st.bitset.set(chunk_idx);
            st.dto.transferred_bytes = st.bitset.completed_bytes(total_bytes, chunk_size);
            st.dto.status = FileTransferStatus::Running;
            st.dto.updated_at_ms = chrono::Utc::now().timestamp_millis();
            st.dto.clone()
        };
        Ok(dto)
    }

    pub fn missing_offsets(&self, transfer_id: &str) -> EngineResult<Vec<u64>> {
        let entry = self.get_entry(transfer_id)?;
        let st = entry.state.read();
        Ok(st.bitset.missing_offsets(st.dto.chunk_size as u64))
    }

    fn flush_and_transition(
        &self,
        transfer_id: &str,
        next_status: impl FnOnce(FileTransferStatus) -> FileTransferStatus,
    ) -> EngineResult<FileTransferTaskDto> {
        let entry = self.get_entry(transfer_id)?;
        let mut io = entry.io_lock.lock();
        if io.chunks_since_sync > 0 {
            if let Some(ref mut dest_file) = io.dest_file {
                dest_file.sync_data()?;
            }
        }
        io.close_all();
        let (dto, snap) = {
            let mut st = entry.state.write();
            st.dto.status = next_status(st.dto.status);
            st.dto.updated_at_ms = chrono::Utc::now().timestamp_millis();
            (st.dto.clone(), st.to_snapshot())
        };
        self.persist_snapshot(&snap)?;
        self.remove_wal_if_exists(transfer_id);
        Ok(dto)
    }

    pub fn pause_task(&self, transfer_id: &str) -> EngineResult<FileTransferTaskDto> {
        self.flush_and_transition(transfer_id, |_| FileTransferStatus::Paused)
    }

    pub fn resume_task(&self, transfer_id: &str) -> EngineResult<FileTransferTaskDto> {
        self.flush_and_transition(transfer_id, |cur| {
            if cur == FileTransferStatus::Completed {
                FileTransferStatus::Completed
            } else {
                FileTransferStatus::Running
            }
        })
    }

    pub fn cancel_task(&self, transfer_id: &str) -> EngineResult<FileTransferTaskDto> {
        self.flush_and_transition(transfer_id, |_| FileTransferStatus::Cancelled)
    }

    pub fn resolve_conflict_path(
        dest: &Path,
        policy: FileConflictPolicy,
    ) -> EngineResult<Option<PathBuf>> {
        if !dest.exists() {
            return Ok(Some(dest.to_path_buf()));
        }
        match policy {
            FileConflictPolicy::Overwrite | FileConflictPolicy::ApplyAll => {
                Ok(Some(dest.to_path_buf()))
            }
            FileConflictPolicy::Skip => Ok(None),
            FileConflictPolicy::Rename => {
                let stem = dest.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
                let ext = dest.extension().and_then(|e| e.to_str());
                let parent = dest.parent().unwrap_or_else(|| Path::new("."));
                for idx in 1..10_000 {
                    let candidate_name = match ext {
                        Some(e) => format!("{stem} ({idx}).{e}"),
                        None => format!("{stem} ({idx})"),
                    };
                    let candidate = parent.join(candidate_name);
                    if !candidate.exists() {
                        return Ok(Some(candidate));
                    }
                }
                Err(RemoteEngineError::Other("exhausted rename suffixes".into()))
            }
        }
    }

    pub fn list_tasks(&self) -> Vec<FileTransferTaskDto> {
        let entries: Vec<Arc<TransferTaskEntry>> = self.tasks.read().values().cloned().collect();
        let mut items: Vec<_> = entries
            .into_iter()
            .map(|e| e.state.read().dto.clone())
            .collect();
        items.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.transfer_id.cmp(&b.transfer_id))
        });
        items
    }

    pub fn get_task(&self, transfer_id: &str) -> Option<FileTransferTaskDto> {
        let entry = self.tasks.read().get(transfer_id).cloned()?;
        Some(entry.state.read().dto.clone())
    }
}
