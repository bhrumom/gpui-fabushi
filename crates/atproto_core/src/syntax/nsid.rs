//! ATProto Namespaced Identifier (`Nsid`) and Jetstream prefix glob (`NsidPattern`).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};

/// Validated ATProto Namespaced Identifier (reverse-domain authority + camelCase name).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nsid(String);

impl Nsid {
    /// Maximum total ASCII byte length of an NSID.
    pub const MAX_LEN: usize = 317;

    /// Parses and validates an ATProto NSID (total `<= 317`, `>= 3` segments, each `1..=63`).
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() {
            return Err(AtprotoError::syntax("nsid", "NSID must not be empty"));
        }
        if input.len() > Self::MAX_LEN {
            return Err(AtprotoError::syntax(
                "nsid",
                format!(
                    "NSID length {} exceeds maximum {}",
                    input.len(),
                    Self::MAX_LEN
                ),
            ));
        }
        if !input.is_ascii() {
            return Err(AtprotoError::syntax("nsid", "NSID must be ASCII"));
        }

        let segments: Vec<&str> = input.split('.').collect();
        if segments.len() < 3 {
            return Err(AtprotoError::syntax(
                "nsid",
                "NSID must contain at least 3 dot-separated segments",
            ));
        }

        let last_idx = segments.len() - 1;
        for (idx, seg) in segments.iter().enumerate() {
            if idx == last_idx {
                validate_name_segment(seg)?;
            } else {
                validate_authority_segment(seg, idx == 0)?;
            }
        }

        Ok(Self(input.to_owned()))
    }

    /// Constructs an NSID from a regular DNS authority domain (e.g. `"example.com"`) and name.
    pub fn from_authority_and_name(authority_domain: &str, name: &str) -> Result<Self> {
        let reversed: Vec<String> = authority_domain
            .split('.')
            .rev()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let candidate = format!("{}.{name}", reversed.join("."));
        Self::parse(&candidate)
    }

    /// Returns the raw validated NSID string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the authority domain in regular DNS order (lowercased),
    /// e.g. `"com.example.fooBar"` -> `"example.com"`.
    pub fn authority(&self) -> String {
        let dot = self.0.rfind('.').expect("validated NSID has '.'");
        self.0[..dot]
            .split('.')
            .rev()
            .map(|s| s.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Returns the final camelCase name segment preserving original case.
    pub fn name(&self) -> &str {
        let dot = self.0.rfind('.').expect("validated NSID has '.'");
        &self.0[dot + 1..]
    }

    /// Lowercases all authority segments while preserving the final name segment case.
    pub fn normalize(&self) -> Self {
        let dot = self.0.rfind('.').expect("validated NSID has '.'");
        let auth_lower = self.0[..dot].to_ascii_lowercase();
        let name = &self.0[dot + 1..];
        Self(format!("{auth_lower}.{name}"))
    }
}

fn validate_authority_segment(seg: &str, is_first: bool) -> Result<()> {
    if seg.is_empty() || seg.len() > 63 {
        return Err(AtprotoError::syntax(
            "nsid",
            "NSID segment length must be 1..=63",
        ));
    }
    let bytes = seg.as_bytes();
    if is_first && !bytes[0].is_ascii_alphabetic() {
        return Err(AtprotoError::syntax(
            "nsid",
            "first NSID segment must start with an ASCII letter",
        ));
    }
    if !is_first && !bytes[0].is_ascii_alphanumeric() {
        return Err(AtprotoError::syntax(
            "nsid",
            "NSID authority segment must start with ASCII letter or digit",
        ));
    }
    if !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return Err(AtprotoError::syntax(
            "nsid",
            "NSID authority segment must not end with '-'",
        ));
    }
    if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
        return Err(AtprotoError::syntax(
            "nsid",
            "NSID authority segment may only contain ASCII letters, digits, and '-'",
        ));
    }
    Ok(())
}

fn validate_name_segment(seg: &str) -> Result<()> {
    if seg.is_empty() || seg.len() > 63 {
        return Err(AtprotoError::syntax(
            "nsid",
            "NSID name segment length must be 1..=63",
        ));
    }
    let bytes = seg.as_bytes();
    if !bytes[0].is_ascii_alphabetic() {
        return Err(AtprotoError::syntax(
            "nsid",
            "NSID name segment must start with an ASCII letter",
        ));
    }
    if !bytes.iter().all(|b| b.is_ascii_alphanumeric()) {
        return Err(AtprotoError::syntax(
            "nsid",
            "NSID name segment may only contain ASCII letters and digits",
        ));
    }
    Ok(())
}

/// Collection pattern for Jetstream `wantedCollections` filtering:
/// either an exact `Nsid` or a dot-delimited trailing `.*` prefix glob.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NsidPattern {
    Exact(Nsid),
    Prefix { prefix_with_dot: String },
}

impl NsidPattern {
    /// Parses an exact NSID or a valid trailing `.*` prefix glob (e.g. `"app.bsky.feed.*"`).
    ///
    /// Rejects partial-segment globs such as `"app.bsky.graph.fo*"`, `"*"`, or `".*"`.
    pub fn parse(input: &str) -> Result<Self> {
        if let Some(prefix) = input.strip_suffix(".*") {
            if prefix.is_empty() || input.len() > Nsid::MAX_LEN || !prefix.is_ascii() {
                return Err(AtprotoError::syntax(
                    "nsid_pattern",
                    "invalid NSID prefix glob",
                ));
            }
            let segments: Vec<&str> = prefix.split('.').collect();
            for (idx, seg) in segments.iter().enumerate() {
                validate_authority_segment(seg, idx == 0)?;
            }
            let normalized = format!("{}.", prefix.to_ascii_lowercase());
            Ok(Self::Prefix {
                prefix_with_dot: normalized,
            })
        } else {
            Ok(Self::Exact(Nsid::parse(input)?))
        }
    }

    /// Returns `true` if `nsid` matches this pattern (case-insensitive on authority segments).
    pub fn matches(&self, nsid: &Nsid) -> bool {
        let norm = nsid.normalize();
        match self {
            Self::Exact(target) => norm == target.normalize(),
            Self::Prefix { prefix_with_dot } => norm.as_str().starts_with(prefix_with_dot),
        }
    }
}

impl fmt::Display for NsidPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact(nsid) => f.write_str(nsid.as_str()),
            Self::Prefix { prefix_with_dot } => write!(f, "{prefix_with_dot}*"),
        }
    }
}

impl FromStr for NsidPattern {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl Serialize for NsidPattern {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for NsidPattern {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for Nsid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Nsid {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for Nsid {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Nsid {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for Nsid {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<Nsid> for String {
    fn from(value: Nsid) -> Self {
        value.0
    }
}

impl Serialize for Nsid {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Nsid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
