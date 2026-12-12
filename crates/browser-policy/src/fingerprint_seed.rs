//! Cross-platform deterministic seed derivation and pure-Rust FIPS 180-4 SHA-256.
//!
//! Zero external crypto dependencies and `#![deny(unsafe_code)]` compliant.

/// Validates that `seed_hex` is exactly 64 ASCII hex characters (256 bits) and not all zeros.
pub fn is_valid_noise_seed_hex(seed_hex: &str) -> bool {
    let bytes = seed_hex.as_bytes();
    bytes.len() == 64
        && bytes.iter().all(u8::is_ascii_hexdigit)
        && bytes.iter().any(|&b| b != b'0')
}

/// Derives a cross-platform identical 64-bit domain-scoped deterministic seed from
/// `(master_seed_hex, domain)` using domain-separated SHA-256.
///
/// Using a one-way cryptographic hash ensures that observing outputs from one fingerprinting
/// surface (e.g. `canvas`) cannot reveal `master_seed_hex` or correlate with another surface
/// (e.g. `audio`, `webgl`, `client_rects`, `media_devices`).
pub fn derive_domain_seed(master_seed_hex: &str, domain: &str) -> u64 {
    let digest = sha256_domain_tagged(
        b"fabushi.fp.domain.v1",
        &[
            master_seed_hex.trim().to_ascii_lowercase().as_bytes(),
            domain.trim().as_bytes(),
        ],
    );
    u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

/// Derives a full 256-bit (64 lowercase hex characters) domain-scoped deterministic sub-seed.
pub fn derive_sub_seed_hex(master_seed_hex: &str, domain: &str) -> String {
    let digest = sha256_domain_tagged(
        b"fabushi.fp.subseed.v1",
        &[
            master_seed_hex.trim().to_ascii_lowercase().as_bytes(),
            domain.trim().as_bytes(),
        ],
    );
    encode_hex_lower(&digest)
}

/// Derives a stable 64-hex Chromium-format `MediaDeviceInfo.deviceId` (or `groupId`) for a
/// profile, device `kind` (e.g. `"audioinput"`, `"audiooutput"`, `"videoinput"`, `"group"`),
/// and zero-based `index`.
pub fn derive_stable_media_device_id(master_seed_hex: &str, kind: &str, index: u32) -> String {
    let idx_bytes = index.to_be_bytes();
    let digest = sha256_domain_tagged(
        b"fabushi.fp.media_device.v1",
        &[
            master_seed_hex.trim().to_ascii_lowercase().as_bytes(),
            kind.trim().to_ascii_lowercase().as_bytes(),
            &idx_bytes,
        ],
    );
    encode_hex_lower(&digest)
}

/// Deterministically derives a valid non-zero 64-hex master seed from arbitrary caller-provided
/// entropy bytes or label text (suitable for reproducible fixtures or hashing raw CSPRNG output).
pub fn derive_seed_hex_from_bytes(entropy: &[u8]) -> String {
    let digest = sha256_domain_tagged(b"fabushi.fp.master_seed.v1", &[entropy]);
    encode_hex_lower(&digest)
}

/// Produces a deterministic uniform `f64` in `[0.0, 1.0)` from `(seed, index)` via SplitMix64.
pub fn deterministic_unit_f64(seed: u64, index: u64) -> f64 {
    let mixed = splitmix64(seed.wrapping_add(index.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
    // Use the upper 53 bits for exact IEEE-754 f64 significand uniformity.
    ((mixed >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

/// Produces a deterministic signed perturbation in `[-amplitude, +amplitude]` from `(seed, index)`.
pub fn deterministic_signed_noise(seed: u64, index: u64, amplitude: f64) -> f64 {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        return 0.0;
    }
    (deterministic_unit_f64(seed, index) * 2.0 - 1.0) * amplitude
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn sha256_domain_tagged(tag: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(&(tag.len() as u32).to_be_bytes());
    hasher.update(tag);
    for part in parts {
        hasher.update(&(part.len() as u32).to_be_bytes());
        hasher.update(part);
    }
    hasher.finalize()
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Minimal pure-Rust FIPS 180-4 SHA-256 (zero external dependencies, `#![deny(unsafe_code)]`).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const INIT: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
        0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
    ];

    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5,
        0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
        0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3,
        0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
        0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc,
        0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
        0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
        0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
        0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13,
        0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
        0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3,
        0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
        0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5,
        0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208,
        0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: Self::INIT,
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = data.len().min(need);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&k, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod sha256_tests {
    use super::*;

    #[test]
    fn matches_nist_fips_180_4_vectors() {
        let mut h_empty = Sha256::new();
        h_empty.update(b"");
        assert_eq!(
            encode_hex_lower(&h_empty.finalize()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut h_abc = Sha256::new();
        h_abc.update(b"abc");
        assert_eq!(
            encode_hex_lower(&h_abc.finalize()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut h_long = Sha256::new();
        h_long.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(
            encode_hex_lower(&h_long.finalize()),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
}
