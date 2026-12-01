//! Strict BCP-47 / RFC 5646 ATProto `Language` tag parser and validator.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};

/// RFC 5646 irregular and regular grandfathered language tags.
const GRANDFATHERED_TAGS: &[&str] = &[
    "en-GB-oed",
    "i-ami",
    "i-bnn",
    "i-default",
    "i-enochian",
    "i-hak",
    "i-klingon",
    "i-lux",
    "i-mingo",
    "i-navajo",
    "i-pwn",
    "i-tao",
    "i-tay",
    "i-tsu",
    "sgn-BE-FR",
    "sgn-BE-NL",
    "sgn-CH-DE",
    "art-lojban",
    "cel-gaulish",
    "no-bok",
    "no-nyn",
    "zh-guoyu",
    "zh-hakka",
    "zh-min",
    "zh-min-nan",
    "zh-xiang",
];

/// Validated BCP-47 language tag (preserving original casing).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Language(String);

impl Language {
    /// Maximum allowed length of a BCP-47 language tag.
    pub const MAX_LEN: usize = 128;

    /// Parses and validates a BCP-47 language tag per RFC 5646 and ATProto interop rules.
    ///
    /// Rejects duplicate variants and duplicate extension singletons (case-insensitively).
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() || input.len() > Self::MAX_LEN || !input.is_ascii() {
            return Err(AtprotoError::syntax(
                "language",
                "language tag must be non-empty ASCII within 128 bytes",
            ));
        }

        let subtags: Vec<&str> = input.split('-').collect();
        if subtags.iter().any(|s| s.is_empty()) {
            return Err(AtprotoError::syntax(
                "language",
                "language tag must not contain empty subtags",
            ));
        }

        // 1. Grandfathered tags
        if GRANDFATHERED_TAGS.contains(&input) {
            return Ok(Self(input.to_owned()));
        }

        // 2. Private-use tag starting with 'x' / 'X'
        if subtags[0].eq_ignore_ascii_case("x") {
            if subtags.len() < 2 {
                return Err(AtprotoError::syntax(
                    "language",
                    "private-use language tag requires at least one subtag after 'x'",
                ));
            }
            if subtags[1..]
                .iter()
                .all(|s| (1..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            {
                return Ok(Self(input.to_owned()));
            }
            return Err(AtprotoError::syntax(
                "language",
                "invalid subtag in private-use language tag",
            ));
        }

        // 3. Standard langtag: primary language MUST be 2..=3 lowercase ASCII letters
        let primary = subtags[0];
        if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(AtprotoError::syntax(
                "language",
                "primary language subtag must be 2 or 3 lowercase ASCII letters",
            ));
        }

        let mut idx = 1usize;

        // 3a. Optional extlang: up to 3 subtags of 3 ASCII letters
        let mut extlang_count = 0usize;
        while idx < subtags.len() && extlang_count < 3 && is_ascii_alpha_len(subtags[idx], 3) {
            idx += 1;
            extlang_count += 1;
        }

        // 3b. Optional script: 4 ASCII letters
        if idx < subtags.len() && is_ascii_alpha_len(subtags[idx], 4) {
            idx += 1;
        }

        // 3c. Optional region: 2 ASCII letters OR 3 ASCII digits
        if idx < subtags.len()
            && (is_ascii_alpha_len(subtags[idx], 2) || is_ascii_digit_len(subtags[idx], 3))
        {
            idx += 1;
        }

        // 3d. Zero or more variants (reject duplicates case-insensitively)
        let mut seen_variants: HashSet<String> = HashSet::new();
        while idx < subtags.len() && is_variant_subtag(subtags[idx]) {
            let key = subtags[idx].to_ascii_lowercase();
            if !seen_variants.insert(key) {
                return Err(AtprotoError::syntax(
                    "language",
                    format!("duplicate variant subtag '{}'", subtags[idx]),
                ));
            }
            idx += 1;
        }

        // 3e. Zero or more extensions (singleton != 'x'/'X', reject duplicate singletons)
        let mut seen_singletons: HashSet<u8> = HashSet::new();
        while idx < subtags.len()
            && subtags[idx].len() == 1
            && subtags[idx].as_bytes()[0].is_ascii_alphanumeric()
            && !subtags[idx].eq_ignore_ascii_case("x")
        {
            let singleton = subtags[idx].as_bytes()[0].to_ascii_lowercase();
            if !seen_singletons.insert(singleton) {
                return Err(AtprotoError::syntax(
                    "language",
                    format!("duplicate extension singleton '{}'", singleton as char),
                ));
            }
            idx += 1;
            let ext_start = idx;
            while idx < subtags.len()
                && (2..=8).contains(&subtags[idx].len())
                && subtags[idx].bytes().all(|b| b.is_ascii_alphanumeric())
            {
                idx += 1;
            }
            if idx == ext_start {
                return Err(AtprotoError::syntax(
                    "language",
                    "extension singleton must be followed by at least one 2..=8 char subtag",
                ));
            }
        }

        // 3f. Optional trailing private-use sequence
        if idx < subtags.len() && subtags[idx].eq_ignore_ascii_case("x") {
            idx += 1;
            let priv_start = idx;
            while idx < subtags.len()
                && (1..=8).contains(&subtags[idx].len())
                && subtags[idx].bytes().all(|b| b.is_ascii_alphanumeric())
            {
                idx += 1;
            }
            if idx == priv_start {
                return Err(AtprotoError::syntax(
                    "language",
                    "private-use 'x' must be followed by at least one subtag",
                ));
            }
        }

        if idx != subtags.len() {
            return Err(AtprotoError::syntax(
                "language",
                format!("unexpected language subtag '{}'", subtags[idx]),
            ));
        }

        Ok(Self(input.to_owned()))
    }

    /// Returns the raw validated language tag slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the primary (first) subtag slice.
    pub fn primary_subtag(&self) -> &str {
        self.0.split('-').next().unwrap_or(&self.0)
    }
}

fn is_ascii_alpha_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_alphabetic())
}

fn is_ascii_digit_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_variant_subtag(s: &str) -> bool {
    let b = s.as_bytes();
    if (5..=8).contains(&b.len()) {
        b.iter().all(|c| c.is_ascii_alphanumeric())
    } else if b.len() == 4 {
        b[0].is_ascii_digit() && b[1..].iter().all(|c| c.is_ascii_alphanumeric())
    } else {
        false
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Language {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for Language {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Language {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for Language {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<Language> for String {
    fn from(value: Language) -> Self {
        value.0
    }
}

impl Serialize for Language {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
