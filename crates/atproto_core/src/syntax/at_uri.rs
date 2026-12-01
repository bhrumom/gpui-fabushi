//! Custom strict ATProto AT-URI (`AtUri`) parser (zero `url::Url` dependency).

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};
use crate::syntax::at_identifier::AtIdentifier;
use crate::syntax::nsid::Nsid;
use crate::syntax::record_key::RecordKey;

/// Validated strict Lexicon AT-URI: `at://<authority>[/<collection>[/<rkey>]]`.
#[derive(Debug, Clone)]
pub struct AtUri {
    raw: String,
    authority: AtIdentifier,
    collection: Option<Nsid>,
    rkey: Option<RecordKey>,
}

impl AtUri {
    /// Maximum allowed AT-URI length in ASCII bytes.
    pub const MAX_LEN: usize = 8192;

    /// Parses and validates a strict Lexicon AT-URI without using `url::Url`.
    ///
    /// Forbids queries (`?`), fragments (`#`), `@` userinfo, trailing slashes, empty segments,
    /// more than 2 path segments, `%`-encoded record keys, and `.`/`..` segments.
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() {
            return Err(AtprotoError::syntax("at_uri", "AT-URI must not be empty"));
        }
        if input.len() > Self::MAX_LEN {
            return Err(AtprotoError::syntax(
                "at_uri",
                format!(
                    "AT-URI length {} exceeds maximum {}",
                    input.len(),
                    Self::MAX_LEN
                ),
            ));
        }
        if !input.is_ascii() || input.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(AtprotoError::syntax(
                "at_uri",
                "AT-URI must be ASCII without whitespace",
            ));
        }

        let rest = input
            .strip_prefix("at://")
            .ok_or_else(|| AtprotoError::syntax("at_uri", "AT-URI must start with 'at://'"))?;

        if rest.is_empty() {
            return Err(AtprotoError::syntax("at_uri", "AT-URI missing authority"));
        }
        if rest.contains('?') {
            return Err(AtprotoError::syntax(
                "at_uri",
                "query strings ('?') are forbidden in AT-URIs",
            ));
        }
        if rest.contains('#') {
            return Err(AtprotoError::syntax(
                "at_uri",
                "fragments ('#') are forbidden in strict AT-URIs",
            ));
        }
        if rest.contains('@') {
            return Err(AtprotoError::syntax(
                "at_uri",
                "userinfo ('@') is forbidden in AT-URIs",
            ));
        }

        let mut parts = rest.split('/');
        let auth_part = parts
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AtprotoError::syntax("at_uri", "AT-URI missing authority"))?;
        let authority = AtIdentifier::parse(auth_part)?;

        let collection = match parts.next() {
            None => None,
            Some("") => {
                return Err(AtprotoError::syntax(
                    "at_uri",
                    "AT-URI must not have trailing slash or empty collection segment",
                ));
            }
            Some(col) => Some(Nsid::parse(col)?),
        };

        let rkey = match parts.next() {
            None => None,
            Some("") => {
                return Err(AtprotoError::syntax(
                    "at_uri",
                    "AT-URI must not have trailing slash or empty record key segment",
                ));
            }
            Some(rk) => Some(RecordKey::parse(rk)?),
        };

        if parts.next().is_some() {
            return Err(AtprotoError::syntax(
                "at_uri",
                "AT-URI must not have trailing slash or more than two path segments",
            ));
        }

        Ok(Self {
            raw: input.to_owned(),
            authority,
            collection,
            rkey,
        })
    }

    /// Constructs an `AtUri` from validated components.
    pub fn new(
        authority: AtIdentifier,
        collection: Option<Nsid>,
        rkey: Option<RecordKey>,
    ) -> Result<Self> {
        if collection.is_none() && rkey.is_some() {
            return Err(AtprotoError::syntax(
                "at_uri",
                "AT-URI cannot specify an rkey without a collection",
            ));
        }
        let mut raw = format!("at://{}", authority.as_str());
        if let Some(col) = &collection {
            raw.push('/');
            raw.push_str(col.as_str());
        }
        if let Some(rk) = &rkey {
            raw.push('/');
            raw.push_str(rk.as_str());
        }
        if raw.len() > Self::MAX_LEN {
            return Err(AtprotoError::syntax(
                "at_uri",
                format!(
                    "AT-URI length {} exceeds maximum {}",
                    raw.len(),
                    Self::MAX_LEN
                ),
            ));
        }
        Ok(Self {
            raw,
            authority,
            collection,
            rkey,
        })
    }

    /// Returns the raw lossless AT-URI string slice.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the parsed authority (`Did` or `Handle`).
    pub fn authority(&self) -> &AtIdentifier {
        &self.authority
    }

    /// Returns the optional collection NSID.
    pub fn collection(&self) -> Option<&Nsid> {
        self.collection.as_ref()
    }

    /// Returns the optional record key.
    pub fn rkey(&self) -> Option<&RecordKey> {
        self.rkey.as_ref()
    }

    /// Returns `<collection>` or `<collection>/<rkey>` without leading slash, if present.
    pub fn path(&self) -> Option<&str> {
        let rest = &self.raw[5..];
        let slash = rest.find('/')?;
        Some(&rest[slash + 1..])
    }

    /// Returns a normalized copy (lowercasing handle authority and NSID authority, preserving DID and rkey).
    pub fn normalize(&self) -> Self {
        let authority = self.authority.normalize();
        let collection = self.collection.as_ref().map(Nsid::normalize);
        let rkey = self.rkey.clone();
        Self::new(authority, collection, rkey).expect("normalized AT-URI stays valid")
    }
}

impl PartialEq for AtUri {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for AtUri {}

impl PartialOrd for AtUri {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AtUri {
    fn cmp(&self, other: &Self) -> Ordering {
        self.raw.cmp(&other.raw)
    }
}

impl Hash for AtUri {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl fmt::Display for AtUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl AsRef<str> for AtUri {
    fn as_ref(&self) -> &str {
        &self.raw
    }
}

impl FromStr for AtUri {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for AtUri {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for AtUri {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<AtUri> for String {
    fn from(value: AtUri) -> Self {
        value.raw
    }
}

impl Serialize for AtUri {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de> Deserialize<'de> for AtUri {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
