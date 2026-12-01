//! Strict ATProto RFC 3339 / ISO-8601 `Datetime` syntax parser and validator.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};

/// Validated lossless ATProto RFC 3339 timestamp string.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Datetime {
    raw: String,
    utc: DateTime<Utc>,
}

impl Datetime {
    /// Maximum allowed length of an ATProto datetime string.
    pub const MAX_LEN: usize = 64;

    /// Parses and validates an ATProto RFC 3339 datetime string.
    ///
    /// - Requires uppercase `T` separator and `Z` or `[+-]HH:MM` timezone.
    /// - Rejects `-00:00`, lowercase `t`/`z`, missing timezone, and non-zero-padded components.
    /// - Accepts arbitrary fractional digits (including 13+ digits up to `MAX_LEN`).
    /// - Enforces UTC year in `0000..=9999` after timezone conversion.
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() || input.len() > Self::MAX_LEN || !input.is_ascii() {
            return Err(AtprotoError::syntax(
                "datetime",
                "datetime must be non-empty ASCII within 64 bytes",
            ));
        }
        if input.ends_with("-00:00") {
            return Err(AtprotoError::syntax(
                "datetime",
                "negative zero offset '-00:00' is forbidden in ATProto datetime",
            ));
        }

        let b = input.as_bytes();
        // Minimum format: YYYY-MM-DDTHH:MM:SSZ (20 bytes)
        if b.len() < 20 {
            return Err(AtprotoError::syntax("datetime", "datetime is too short"));
        }
        if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
            return Err(AtprotoError::syntax(
                "datetime",
                "invalid date/time delimiters (requires YYYY-MM-DDTHH:MM:SS)",
            ));
        }

        let year = parse_u32_digits(&b[0..4])?;
        let month = parse_u32_digits(&b[5..7])?;
        let day = parse_u32_digits(&b[8..10])?;
        let hour = parse_u32_digits(&b[11..13])?;
        let minute = parse_u32_digits(&b[14..16])?;
        let second = parse_u32_digits(&b[17..19])?;

        let mut pos = 19;
        let mut nanos: u32 = 0;
        if b[pos] == b'.' {
            pos += 1;
            let frac_start = pos;
            while pos < b.len() && b[pos].is_ascii_digit() {
                pos += 1;
            }
            let frac_len = pos - frac_start;
            if frac_len == 0 {
                return Err(AtprotoError::syntax(
                    "datetime",
                    "decimal point must be followed by at least one fractional digit",
                ));
            }
            let mut factor = 100_000_000u32;
            for &digit_byte in &b[frac_start..frac_start + frac_len.min(9)] {
                nanos += u32::from(digit_byte - b'0') * factor;
                factor /= 10;
            }
        }

        let tz_slice = &b[pos..];
        let offset = if tz_slice == b"Z" {
            FixedOffset::east_opt(0).expect("zero offset valid")
        } else if tz_slice.len() == 6
            && (tz_slice[0] == b'+' || tz_slice[0] == b'-')
            && tz_slice[3] == b':'
        {
            let tz_h = parse_u32_digits(&tz_slice[1..3])?;
            let tz_m = parse_u32_digits(&tz_slice[4..6])?;
            if tz_h > 23 || tz_m > 59 {
                return Err(AtprotoError::syntax(
                    "datetime",
                    "timezone offset out of range",
                ));
            }
            let total_secs = (tz_h * 3600 + tz_m * 60) as i32;
            if tz_slice[0] == b'+' {
                FixedOffset::east_opt(total_secs)
            } else {
                FixedOffset::west_opt(total_secs)
            }
            .ok_or_else(|| AtprotoError::syntax("datetime", "invalid timezone offset"))?
        } else {
            return Err(AtprotoError::syntax(
                "datetime",
                "datetime must end with 'Z' or '[+-]HH:MM'",
            ));
        };

        if hour > 23 || minute > 59 || second > 60 {
            return Err(AtprotoError::syntax("datetime", "time component out of range"));
        }

        let naive_date = NaiveDate::from_ymd_opt(year as i32, month, day)
            .ok_or_else(|| AtprotoError::syntax("datetime", "invalid calendar date"))?;

        let naive_time = if second == 60 {
            NaiveTime::from_hms_nano_opt(hour, minute, 59, 1_000_000_000 + nanos)
        } else {
            NaiveTime::from_hms_nano_opt(hour, minute, second, nanos)
        }
        .ok_or_else(|| AtprotoError::syntax("datetime", "invalid wall-clock time"))?;

        let naive_dt = NaiveDateTime::new(naive_date, naive_time);
        let zoned = offset
            .from_local_datetime(&naive_dt)
            .single()
            .ok_or_else(|| AtprotoError::syntax("datetime", "failed to apply timezone offset"))?;
        let utc = zoned.with_timezone(&Utc);

        if utc.year() < 0 || utc.year() > 9999 {
            return Err(AtprotoError::syntax(
                "datetime",
                format!("UTC year {} outside valid 0000..=9999 range", utc.year()),
            ));
        }

        Ok(Self {
            raw: input.to_owned(),
            utc,
        })
    }

    /// Returns the current UTC timestamp formatted in canonical ATProto millisecond precision.
    pub fn now() -> Self {
        Self::from_utc(Utc::now())
    }

    /// Constructs a canonical UTC `Datetime` from a `chrono::DateTime<Utc>`.
    pub fn from_utc(utc: DateTime<Utc>) -> Self {
        let millis = utc.timestamp_subsec_millis().min(999);
        let raw = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            utc.year(),
            utc.month(),
            utc.day(),
            utc.hour(),
            utc.minute(),
            utc.second(),
            millis
        );
        Self { raw, utc }
    }

    /// Returns the lossless raw datetime string.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the parsed UTC `chrono::DateTime<Utc>`.
    pub fn to_utc_chrono(&self) -> DateTime<Utc> {
        self.utc
    }

    /// Normalizes the timestamp to canonical UTC millisecond RFC 3339 (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
    pub fn normalize(&self) -> Self {
        Self::from_utc(self.utc)
    }
}

fn parse_u32_digits(bytes: &[u8]) -> Result<u32> {
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(AtprotoError::syntax("datetime", "expected ASCII digit"));
        }
        val = val * 10 + u32::from(b - b'0');
    }
    Ok(val)
}

impl fmt::Display for Datetime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl AsRef<str> for Datetime {
    fn as_ref(&self) -> &str {
        &self.raw
    }
}

impl FromStr for Datetime {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Datetime {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for Datetime {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<Datetime> for String {
    fn from(value: Datetime) -> Self {
        value.raw
    }
}

impl Serialize for Datetime {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de> Deserialize<'de> for Datetime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
