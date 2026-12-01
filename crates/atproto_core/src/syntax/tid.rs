//! ATProto Timestamp Identifier (`Tid`) and thread-safe monotonic `TidGenerator`.

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};

/// Canonical zero TID (`u64::MIN` -> `"2222222222222"`).
pub const TID_ZERO: &str = "2222222222222";

/// ATProto `base32-sortable` alphabet (strictly ASCII-ordered).
pub const BASE32_SORTABLE: &[u8; 32] = b"234567abcdefghijklmnopqrstuvwxyz";

const TS_MASK: u64 = 0x001F_FFFF_FFFF_FFFF; // 53-bit microsecond timestamp
const CLOCK_ID_MASK: u64 = 0x3FF; // 10-bit clock identifier

/// Validated 13-character `base32-sortable` ATProto Timestamp Identifier.
///
/// Lexicographical UTF-8/ASCII order matches chronological `u64` order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tid(String);

impl Tid {
    /// Fixed byte length of a TID.
    pub const LEN: usize = 13;

    /// Parses and validates a 13-character ATProto TID.
    ///
    /// Top bit (bit 63) must be `0`, so the leading character must be in `[234567abcdefghij]`.
    pub fn parse(input: &str) -> Result<Self> {
        let bytes = input.as_bytes();
        if bytes.len() != Self::LEN {
            return Err(AtprotoError::syntax(
                "tid",
                format!("TID must be exactly {} chars, got {}", Self::LEN, bytes.len()),
            ));
        }

        let first = decode_b32_char(bytes[0])
            .ok_or_else(|| AtprotoError::syntax("tid", "invalid base32-sortable char in TID"))?;
        if first >= 16 {
            return Err(AtprotoError::syntax(
                "tid",
                "TID top bit must be 0 (first char must be in [234567abcdefghij])",
            ));
        }

        for &b in &bytes[1..] {
            if decode_b32_char(b).is_none() {
                return Err(AtprotoError::syntax(
                    "tid",
                    "invalid base32-sortable char in TID",
                ));
            }
        }

        Ok(Self(input.to_owned()))
    }

    /// Encodes a 64-bit integer into a TID, masking bit 63 to `0`.
    pub fn from_u64(value: u64) -> Self {
        let masked = value & 0x7FFF_FFFF_FFFF_FFFF;
        let mut out = [0u8; Self::LEN];
        for (i, slot) in out.iter_mut().enumerate() {
            let shift = 60 - (i * 5);
            let idx = ((masked >> shift) & 0x1F) as usize;
            *slot = BASE32_SORTABLE[idx];
        }
        let s = std::str::from_utf8(&out)
            .expect("BASE32_SORTABLE is ASCII")
            .to_owned();
        Self(s)
    }

    /// Constructs a TID from a 53-bit UNIX microsecond timestamp and 10-bit clock ID.
    pub fn from_timestamp_micros(ts_micros: u64, clock_id: u16) -> Self {
        let packed = ((ts_micros & TS_MASK) << 10) | ((clock_id as u64) & CLOCK_ID_MASK);
        Self::from_u64(packed)
    }

    /// Returns the zero TID (`"2222222222222"`).
    pub fn zero() -> Self {
        Self(TID_ZERO.to_owned())
    }

    /// Decodes this TID to its underlying 63-bit integer (`bit 63 == 0`).
    pub fn to_u64(&self) -> u64 {
        let mut acc = 0u64;
        for &b in self.0.as_bytes() {
            let v = decode_b32_char(b).expect("validated TID char") as u64;
            acc = (acc << 5) | v;
        }
        acc
    }

    /// Extracts the 53-bit UNIX microsecond timestamp component.
    pub fn timestamp_micros(&self) -> u64 {
        (self.to_u64() >> 10) & TS_MASK
    }

    /// Extracts the 10-bit clock identifier component (`0..=1023`).
    pub fn clock_id(&self) -> u16 {
        (self.to_u64() & CLOCK_ID_MASK) as u16
    }

    /// Returns the 13-character TID string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[inline]
fn decode_b32_char(b: u8) -> Option<u8> {
    match b {
        b'2'..=b'7' => Some(b - b'2'),
        b'a'..=b'z' => Some(6 + (b - b'a')),
        _ => None,
    }
}

/// Lock-free, thread-safe, strictly monotonic ATProto TID generator.
///
/// Guarantees every generated TID is strictly greater than all previous TIDs
/// from the same generator, even under high multi-threaded contention or backwards clock jumps.
#[derive(Debug)]
pub struct TidGenerator {
    clock_id: u16,
    last_us: AtomicU64,
}

impl TidGenerator {
    /// Creates a new generator with a cryptographically random 10-bit `clock_id`.
    pub fn new() -> Self {
        let mut buf = [0u8; 2];
        let clock_id = if getrandom::getrandom(&mut buf).is_ok() {
            u16::from_be_bytes(buf) & (CLOCK_ID_MASK as u16)
        } else {
            let fallback = current_unix_micros() as u16;
            fallback & (CLOCK_ID_MASK as u16)
        };
        Self::with_clock_id(clock_id)
    }

    /// Creates a new generator with a specific 10-bit `clock_id` (masked to `0..=1023`).
    pub fn with_clock_id(clock_id: u16) -> Self {
        Self {
            clock_id: clock_id & (CLOCK_ID_MASK as u16),
            last_us: AtomicU64::new(0),
        }
    }

    /// Creates a generator seeded so every subsequent TID is strictly greater than `last`.
    pub fn from_last_tid(last: &Tid) -> Self {
        let gen_new = Self::new();
        gen_new
            .last_us
            .store(last.timestamp_micros(), Ordering::Release);
        gen_new
    }

    /// Returns the 10-bit clock identifier bound to this generator.
    pub fn clock_id(&self) -> u16 {
        self.clock_id
    }

    /// Generates the next strictly monotonic TID using the current system clock.
    pub fn next_tid(&self) -> Tid {
        self.next_tid_at(current_unix_micros())
    }

    /// Generates the next strictly monotonic TID given an explicit `now_us` timestamp reading.
    pub fn next_tid_at(&self, now_us: u64) -> Tid {
        let candidate = now_us & TS_MASK;
        let mut prev = self.last_us.load(Ordering::Acquire);
        loop {
            let next = if candidate > prev {
                candidate
            } else {
                prev.saturating_add(1) & TS_MASK
            };
            match self.last_us.compare_exchange_weak(
                prev,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Tid::from_timestamp_micros(next, self.clock_id),
                Err(actual) => prev = actual,
            }
        }
    }
}

impl Default for TidGenerator {
    fn default() -> Self {
        Self::new()
    }
}

fn current_unix_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
        & TS_MASK
}

impl fmt::Display for Tid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Tid {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for Tid {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Tid {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for Tid {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<Tid> for String {
    fn from(value: Tid) -> Self {
        value.0
    }
}

impl Serialize for Tid {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Tid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
