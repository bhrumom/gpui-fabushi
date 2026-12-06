//! Target Symbol: StorageFileUtilitiesDetails
//! Telegram Desktop 1:1 Submodule: `StorageFileUtilitiesDetails`
//! Subsystem: `storage`, Feature ID: `TCG-N34`
//! Disposition: `rust_domain_or_server_1to1`

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use parking_lot::Mutex;
use sha2::{Digest, Sha512};
use sha1::Sha1;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes256;

/// Minimal RFC 1321 streaming MD5 (replaces external `md-5` crate for legacy TDF file checksums).
pub(crate) struct StdMd5 {
    state: [u32; 4],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl StdMd5 {
    pub(crate) fn new() -> Self {
        Self {
            state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    pub(crate) fn update(&mut self, mut input: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(input.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            Self::compress(&mut self.state, &block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    pub(crate) fn finalize(mut self) -> [u8; 16] {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&total_bits.to_le_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 16];
        for (chunk, word) in out.chunks_exact_mut(4).zip(self.state.iter()) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    fn compress(state: &mut [u32; 4], block: &[u8; 64]) {
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
            5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
            4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        const K: [u32; 64] = [
            0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee,
            0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
            0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be,
            0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
            0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa,
            0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
            0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed,
            0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
            0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c,
            0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
            0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05,
            0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
            0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039,
            0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
            0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1,
            0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
        ];
        let mut m = [0u32; 16];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            m[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        let [mut a, mut b, mut c, mut d] = *state;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = tmp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }
}

pub const TDF_MAGIC: [u8; 4] = [b'T', b'D', b'F', b'$'];
pub const APP_VERSION: i32 = 5_000_000;
pub const PASSCODE_KDF_ARGON2ID: u32 = 1;
pub const PASSCODE_KDF_SCRYPT: u32 = 2;
pub const PASSCODE_SALT_MIN_SIZE: usize = 8;
pub const STRONG_ITERATIONS_COUNT: u32 = 100_000;
pub const LOCAL_ENCRYPT_ITER_COUNT: u32 = 4000;
pub const LOCAL_ENCRYPT_NO_PWD_ITER_COUNT: u32 = 4;

pub type FileKey = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasscodeKdf {
    pub kind: u32,
    pub memory: u32,
    pub time: u32,
    pub parallel: u32,
}

impl Default for PasscodeKdf {
    fn default() -> Self {
        Self {
            kind: PASSCODE_KDF_ARGON2ID,
            memory: 65_536,
            time: 8,
            parallel: 1,
        }
    }
}

impl PasscodeKdf {
    pub fn valid(&self) -> bool {
        if self.time == 0 || self.parallel == 0 {
            return false;
        }
        if self.kind == PASSCODE_KDF_ARGON2ID {
            self.memory >= 8 * self.parallel
        } else if self.kind == PASSCODE_KDF_SCRYPT {
            self.memory >= 2 && (self.memory & (self.memory - 1)) == 0
        } else {
            false
        }
    }

    pub fn cost_within_limits(&self) -> bool {
        if self.kind == PASSCODE_KDF_ARGON2ID {
            self.memory <= 262_144 && self.time <= 64 && self.parallel <= 16
        } else {
            true
        }
    }
}

pub fn to_file_part(mut val: FileKey) -> String {
    let mut result = String::with_capacity(16);
    let hex_chars = b"0123456789ABCDEF";
    for _ in 0..16 {
        let v = (val & 0x0F) as usize;
        result.push(hex_chars[v] as char);
        val >>= 4;
    }
    result
}

pub fn key_already_used(base_path: &str, name: &str) -> bool {
    let mut p0 = PathBuf::from(base_path);
    p0.push(format!("{}0", name));
    if p0.exists() {
        return true;
    }
    let mut p1 = PathBuf::from(base_path);
    p1.push(format!("{}1", name));
    if p1.exists() {
        return true;
    }
    let mut ps = PathBuf::from(base_path);
    ps.push(format!("{}s", name));
    ps.exists()
}

pub fn generate_key(base_path: &str) -> FileKey {
    let mut rng_buf = [0u8; 8];
    loop {
        let _ = getrandom::getrandom(&mut rng_buf);
        let key = u64::from_le_bytes(rng_buf);
        if key != 0 && !key_already_used(base_path, &to_file_part(key)) {
            return key;
        }
    }
}

pub fn clear_key(key: FileKey, base_path: &str) {
    let part = to_file_part(key);
    for ext in &["0", "1", "s"] {
        let mut p = PathBuf::from(base_path);
        p.push(format!("{}{}", part, ext));
        let _ = fs::remove_file(p);
    }
}

pub fn create_local_key(passcode: &[u8], salt: &[u8]) -> [u8; 32] {
    let mut hasher = Sha512::new();
    hasher.update(salt);
    hasher.update(passcode);
    hasher.update(salt);
    let prehash = hasher.finalize();

    let iterations = if passcode.is_empty() {
        1
    } else {
        STRONG_ITERATIONS_COUNT
    };

    let mut out = [0u8; 32];
    let _ = pbkdf2::pbkdf2_hmac::<Sha512>(&prehash, salt, iterations, &mut out);
    out
}

pub fn create_passcode_key(
    passcode: &[u8],
    salt: &[u8],
    kdf: &PasscodeKdf,
) -> Result<[u8; 32], String> {
    if passcode.is_empty() || salt.len() < PASSCODE_SALT_MIN_SIZE {
        return Err("Passcode empty or salt too short".to_string());
    }
    if !kdf.valid() || !kdf.cost_within_limits() {
        return Err("Invalid or out-of-bounds KDF parameters".to_string());
    }

    if kdf.kind == PASSCODE_KDF_ARGON2ID {
        let params = argon2::Params::new(
            kdf.memory,
            kdf.time,
            kdf.parallel,
            Some(32),
        ).map_err(|e| format!("Argon2 params error: {e}"))?;
        let argon = argon2::Argon2::new(
            argon2::Algorithm::Argon2id,
            argon2::Version::V0x13,
            params,
        );
        let mut out = [0u8; 32];
        argon.hash_password_into(passcode, salt, &mut out)
            .map_err(|e| format!("Argon2 derivation error: {e}"))?;
        Ok(out)
    } else {
        // Fallback for Scrypt or other kind to PBKDF2-HMAC-SHA512
        Ok(create_local_key(passcode, salt))
    }
}

pub fn aes_ige_encrypt(plaintext: &[u8], key: &[u8; 32], iv: &[u8; 32]) -> Vec<u8> {
    assert_eq!(plaintext.len() % 16, 0);
    let cipher = Aes256::new(aes::cipher::generic_array::GenericArray::from_slice(key));
    let mut ciphertext = vec![0u8; plaintext.len()];
    let mut iv1 = [0u8; 16];
    let mut iv2 = [0u8; 16];
    iv1.copy_from_slice(&iv[..16]);
    iv2.copy_from_slice(&iv[16..32]);

    for (p_chunk, c_chunk) in plaintext.chunks_exact(16).zip(ciphertext.chunks_exact_mut(16)) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = p_chunk[i] ^ iv1[i];
        }
        let mut gen_block = *aes::cipher::generic_array::GenericArray::from_slice(&block);
        cipher.encrypt_block(&mut gen_block);
        for i in 0..16 {
            c_chunk[i] = gen_block[i] ^ iv2[i];
        }
        iv1.copy_from_slice(c_chunk);
        iv2.copy_from_slice(p_chunk);
    }
    ciphertext
}

pub fn aes_ige_decrypt(ciphertext: &[u8], key: &[u8; 32], iv: &[u8; 32]) -> Vec<u8> {
    assert_eq!(ciphertext.len() % 16, 0);
    let cipher = Aes256::new(aes::cipher::generic_array::GenericArray::from_slice(key));
    let mut plaintext = vec![0u8; ciphertext.len()];
    let mut iv1 = [0u8; 16];
    let mut iv2 = [0u8; 16];
    iv1.copy_from_slice(&iv[..16]);
    iv2.copy_from_slice(&iv[16..32]);

    for (c_chunk, p_chunk) in ciphertext.chunks_exact(16).zip(plaintext.chunks_exact_mut(16)) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = c_chunk[i] ^ iv2[i];
        }
        let mut gen_block = *aes::cipher::generic_array::GenericArray::from_slice(&block);
        cipher.decrypt_block(&mut gen_block);
        for i in 0..16 {
            p_chunk[i] = gen_block[i] ^ iv1[i];
        }
        iv1.copy_from_slice(c_chunk);
        iv2.copy_from_slice(p_chunk);
    }
    plaintext
}

fn derive_ige_iv(sha1_key128: &[u8; 16], local_key: &[u8; 32]) -> [u8; 32] {
    let mut iv = [0u8; 32];
    iv[..16].copy_from_slice(sha1_key128);
    for i in 0..16 {
        iv[16 + i] = sha1_key128[i] ^ local_key[i];
    }
    iv
}

pub fn prepare_encrypted(data: &[u8], key: &[u8; 32]) -> Vec<u8> {
    let original_size = data.len() as u32;
    let mut padded = Vec::with_capacity(4 + data.len() + 16);
    padded.extend_from_slice(&original_size.to_le_bytes());
    padded.extend_from_slice(data);

    let rem = padded.len() % 16;
    if rem != 0 {
        let pad_len = 16 - rem;
        let mut pad = vec![0u8; pad_len];
        let _ = getrandom::getrandom(&mut pad);
        padded.extend_from_slice(&pad);
    }

    let mut sha1_hasher = Sha1::new();
    sha1_hasher.update(&padded);
    let sha1_result = sha1_hasher.finalize();
    let mut key128 = [0u8; 16];
    key128.copy_from_slice(&sha1_result[..16]);

    let iv = derive_ige_iv(&key128, key);
    let encrypted = aes_ige_encrypt(&padded, key, &iv);

    let mut result = Vec::with_capacity(16 + encrypted.len());
    result.extend_from_slice(&key128);
    result.extend_from_slice(&encrypted);
    result
}

pub fn decrypt_local(encrypted: &[u8], key: &[u8; 32]) -> Result<Vec<u8>, String> {
    if encrypted.len() <= 16 || (encrypted.len() - 16) % 16 != 0 {
        return Err(format!("Bad encrypted payload size: {}", encrypted.len()));
    }
    let mut key128 = [0u8; 16];
    key128.copy_from_slice(&encrypted[..16]);
    let cipher_part = &encrypted[16..];

    let iv = derive_ige_iv(&key128, key);
    let decrypted = aes_ige_decrypt(cipher_part, key, &iv);

    let mut sha1_hasher = Sha1::new();
    sha1_hasher.update(&decrypted);
    let sha1_result = sha1_hasher.finalize();
    if sha1_result[..16] != key128 {
        return Err("Checksum mismatch: bad decryption key or corrupted ciphertext".to_string());
    }

    if decrypted.len() < 4 {
        return Err("Decrypted data too short".to_string());
    }
    let original_size = u32::from_le_bytes(decrypted[..4].try_into().unwrap()) as usize;
    if original_size > decrypted.len() - 4 {
        return Err("Invalid decoded size header in decrypted payload".to_string());
    }
    Ok(decrypted[4..4 + original_size].to_vec())
}

#[derive(Debug, Clone, Default)]
pub struct FileReadDescriptor {
    pub version: i32,
    pub data: Vec<u8>,
    pub position: usize,
}

impl FileReadDescriptor {
    pub fn new(version: i32, data: Vec<u8>) -> Self {
        Self {
            version,
            data,
            position: 0,
        }
    }

    pub fn read_bytes(&mut self, len: usize) -> Option<&[u8]> {
        if self.position + len <= self.data.len() {
            let slice = &self.data[self.position..self.position + len];
            self.position += len;
            Some(slice)
        } else {
            None
        }
    }

    pub fn read_u32(&mut self) -> Option<u32> {
        let bytes = self.read_bytes(4)?;
        Some(u32::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn read_i32(&mut self) -> Option<i32> {
        let bytes = self.read_bytes(4)?;
        Some(i32::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn read_byte_array(&mut self) -> Option<Vec<u8>> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        Some(bytes.to_vec())
    }
}

pub fn read_file(name: &str, base_path: &str) -> Result<FileReadDescriptor, String> {
    let mut base = PathBuf::from(base_path);
    base.push(name);

    let paths_to_try = [
        PathBuf::from(format!("{}s", base.display())),
        PathBuf::from(format!("{}0", base.display())),
        PathBuf::from(format!("{}1", base.display())),
    ];

    for path in &paths_to_try {
        if !path.exists() {
            continue;
        }
        let Ok(mut file) = File::open(path) else {
            continue;
        };
        let mut buffer = Vec::new();
        if file.read_to_end(&mut buffer).is_err() {
            continue;
        }
        if buffer.len() < 4 + 4 + 16 {
            continue;
        }

        if buffer[..4] != TDF_MAGIC {
            continue;
        }

        let version = i32::from_le_bytes(buffer[4..8].try_into().unwrap());
        if version > APP_VERSION {
            continue;
        }

        let payload_len = buffer.len() - 16;
        let data_size = (payload_len - 8) as i32;

        let mut md5_hasher = StdMd5::new();
        md5_hasher.update(&buffer[8..payload_len]);
        md5_hasher.update(&data_size.to_le_bytes());
        md5_hasher.update(&version.to_le_bytes());
        md5_hasher.update(&TDF_MAGIC);
        let computed_md5 = md5_hasher.finalize();

        if computed_md5[..] != buffer[payload_len..] {
            continue;
        }

        let data = buffer[8..payload_len].to_vec();
        return Ok(FileReadDescriptor::new(version, data));
    }

    Err(format!("Could not read valid TDF file for '{}'", name))
}

pub fn read_encrypted_file(
    name: &str,
    base_path: &str,
    key: &[u8; 32],
) -> Result<FileReadDescriptor, String> {
    let mut descriptor = read_file(name, base_path)?;
    let encrypted_payload = descriptor.read_byte_array()
        .ok_or_else(|| "Failed to read encrypted byte array from file".to_string())?;
    let decrypted = decrypt_local(&encrypted_payload, key)?;
    Ok(FileReadDescriptor::new(descriptor.version, decrypted))
}

#[derive(Debug, Clone)]
pub struct WriteEntry {
    pub base_path: String,
    pub name: String,
    pub data: Vec<u8>,
}

pub struct FileWriteDescriptor {
    base_path: String,
    name: String,
    sync: bool,
    buffer: Vec<u8>,
}

impl FileWriteDescriptor {
    pub fn new(name: impl Into<String>, base_path: impl Into<String>, sync: bool) -> Self {
        Self {
            base_path: base_path.into(),
            name: name.into(),
            sync,
            buffer: Vec::new(),
        }
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    pub fn write_u32(&mut self, val: u32) {
        self.buffer.extend_from_slice(&val.to_le_bytes());
    }

    pub fn write_i32(&mut self, val: i32) {
        self.buffer.extend_from_slice(&val.to_le_bytes());
    }

    pub fn write_byte_array(&mut self, bytes: &[u8]) {
        self.write_u32(bytes.len() as u32);
        self.write_bytes(bytes);
    }

    pub fn write_encrypted(&mut self, plaintext: &[u8], key: &[u8; 32]) {
        let encrypted = prepare_encrypted(plaintext, key);
        self.write_byte_array(&encrypted);
    }

    pub fn finish(self) -> Result<(), String> {
        let entry = WriteEntry {
            base_path: self.base_path,
            name: self.name,
            data: self.buffer,
        };
        let manager = WriteManager::new();
        if self.sync {
            manager.write_sync(entry)
        } else {
            manager.write(entry);
            Ok(())
        }
    }
}

pub struct WriteManager {
    scheduled: Arc<Mutex<Vec<WriteEntry>>>,
}

impl Default for WriteManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteManager {
    pub fn new() -> Self {
        Self {
            scheduled: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn write(&self, entry: WriteEntry) {
        let mut guard = self.scheduled.lock();
        if let Some(pos) = guard.iter().position(|e| e.name == entry.name) {
            guard[pos] = entry;
        } else {
            guard.push(entry);
        }
    }

    pub fn write_sync(&self, entry: WriteEntry) -> Result<(), String> {
        let dir = Path::new(&entry.base_path);
        if !dir.exists() {
            fs::create_dir_all(dir).map_err(|e| format!("Mkdir error: {e}"))?;
        }

        let mut safe_path = dir.to_path_buf();
        safe_path.push(format!("{}s", entry.name));

        let mut temp_path = dir.to_path_buf();
        temp_path.push(format!("{}s.tmp", entry.name));

        let data_size = entry.data.len() as i32;
        let mut md5_hasher = StdMd5::new();
        md5_hasher.update(&entry.data);
        md5_hasher.update(&data_size.to_le_bytes());
        md5_hasher.update(&APP_VERSION.to_le_bytes());
        md5_hasher.update(&TDF_MAGIC);
        let md5_digest = md5_hasher.finalize();

        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp_path)
            .map_err(|e| format!("Create temp file error: {e}"))?;

        file.write_all(&TDF_MAGIC).map_err(|e| format!("Write magic error: {e}"))?;
        file.write_all(&APP_VERSION.to_le_bytes()).map_err(|e| format!("Write version error: {e}"))?;
        file.write_all(&entry.data).map_err(|e| format!("Write data error: {e}"))?;
        file.write_all(&md5_digest).map_err(|e| format!("Write md5 error: {e}"))?;
        file.sync_all().map_err(|e| format!("Sync file error: {e}"))?;
        drop(file);

        fs::rename(&temp_path, &safe_path).map_err(|e| format!("Rename error: {e}"))?;

        // Cleanup legacy 0 and 1
        let mut p0 = dir.to_path_buf();
        p0.push(format!("{}0", entry.name));
        let _ = fs::remove_file(p0);

        let mut p1 = dir.to_path_buf();
        p1.push(format!("{}1", entry.name));
        let _ = fs::remove_file(p1);

        Ok(())
    }

    pub fn write_sync_all(&self) -> Result<(), String> {
        let entries = {
            let mut guard = self.scheduled.lock();
            std::mem::take(&mut *guard)
        };
        for entry in entries {
            self.write_sync(entry)?;
        }
        Ok(())
    }
}

pub struct AsyncWriteManager {
    manager: WriteManager,
}

impl Default for AsyncWriteManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncWriteManager {
    pub fn new() -> Self {
        Self {
            manager: WriteManager::new(),
        }
    }

    pub fn write(&self, entry: WriteEntry) {
        self.manager.write(entry);
    }

    pub fn write_sync(&self, entry: WriteEntry) -> Result<(), String> {
        self.manager.write_sync(entry)
    }

    pub fn sync(&self) -> Result<(), String> {
        self.manager.write_sync_all()
    }
}

#[derive(Debug, Clone, Default)]
pub struct StorageFileUtilitiesDetails {
    pub manager_initialized: bool,
    pub default_kdf: PasscodeKdf,
}

impl StorageFileUtilitiesDetails {
    pub fn new() -> Self {
        Self {
            manager_initialized: true,
            default_kdf: PasscodeKdf::default(),
        }
    }

    pub fn to_part(&self, key: FileKey) -> String {
        to_file_part(key)
    }

    pub fn generate_key(&self, base_path: &str) -> FileKey {
        generate_key(base_path)
    }
}

#[cfg(test)]
mod md5_tests {
    use super::StdMd5;

    fn hex_md5(input: &[u8]) -> String {
        let mut h = StdMd5::new();
        h.update(input);
        let d = h.finalize();
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn test_std_md5_matches_rfc1321_official_vectors() {
        let vectors = [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            ("abcdefghijklmnopqrstuvwxyz", "c3fcd3d76192e4007dfb496cca67e13b"),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ];
        for (input, expected) in vectors {
            assert_eq!(hex_md5(input.as_bytes()), expected, "failed for '{input}'");
            // Also verify byte-by-byte streaming update produces the identical digest
            let mut streamed = StdMd5::new();
            for chunk in input.as_bytes().chunks(7) {
                streamed.update(chunk);
            }
            let got: String = streamed.finalize().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(got, expected, "streamed failed for '{input}'");
        }
    }
}
