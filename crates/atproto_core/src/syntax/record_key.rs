//! ATProto Record Key (`RecordKey`) syntax validation.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};

/// Validated ATProto Record Key (`1..=512` chars in `[A-Za-z0-9._:~-]`, excluding `.` and `..`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordKey(String);

impl RecordKey {
    /// Maximum allowed byte length of a RecordKey.
    pub const MAX_LEN: usize = 512;

    /// Parses and validates an ATProto RecordKey.
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() {
            return Err(AtprotoError::syntax(
                "record_key",
                "record key must not be empty",
            ));
        }
        if input.len() > Self::MAX_LEN {
            return Err(AtprotoError::syntax(
                "record_key",
                format!(
                    "record key length {} exceeds maximum {}",
                    input.len(),
                    Self::MAX_LEN
                ),
            ));
        }
        if input == "." || input == ".." {
            return Err(AtprotoError::syntax(
                "record_key",
                "record key must not be '.' or '..'",
            ));
        }
        if !input.bytes().all(is_valid_rkey_byte) {
            return Err(AtprotoError::syntax(
                "record_key",
                "record key contains disallowed character",
            ));
        }
        Ok(Self(input.to_owned()))
    }

    /// Returns the raw validated record key slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[inline]
pub(crate) fn is_valid_rkey_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'~' | b'-')
}

impl fmt::Display for RecordKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for RecordKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for RecordKey {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for RecordKey {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for RecordKey {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<RecordKey> for String {
    fn from(value: RecordKey) -> Self {
        value.0
    }
}

impl Serialize for RecordKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RecordKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
