//! ATProto Decentralized Identifier (`Did`) syntax and blessed method validators.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};
use crate::syntax::handle::Handle;

/// Validated ATProto Decentralized Identifier (case-sensitive lossless string).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Did(String);

impl Did {
    /// Maximum allowed byte length for an ATProto DID.
    pub const MAX_LEN: usize = 2048;

    /// Parses and validates generic ATProto DID syntax:
    /// `^did:[a-z]+:[a-zA-Z0-9._:%-]*[a-zA-Z0-9._-]$` with length `<= 2048`.
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() {
            return Err(AtprotoError::syntax("did", "DID must not be empty"));
        }
        if input.len() > Self::MAX_LEN {
            return Err(AtprotoError::syntax(
                "did",
                format!("DID length {} exceeds maximum {}", input.len(), Self::MAX_LEN),
            ));
        }
        if !input.is_ascii() {
            return Err(AtprotoError::syntax("did", "DID must be ASCII"));
        }
        let rest = input
            .strip_prefix("did:")
            .ok_or_else(|| AtprotoError::syntax("did", "DID must start with lowercase 'did:'"))?;

        let colon_pos = rest
            .find(':')
            .ok_or_else(|| AtprotoError::syntax("did", "DID missing method delimiter ':'"))?;

        let method = &rest[..colon_pos];
        if method.is_empty() || !method.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(AtprotoError::syntax(
                "did",
                "DID method must be non-empty lowercase ASCII letters",
            ));
        }

        let msid = &rest[colon_pos + 1..];
        if msid.is_empty() {
            return Err(AtprotoError::syntax(
                "did",
                "DID method-specific identifier must not be empty",
            ));
        }

        let bytes = msid.as_bytes();
        for &b in bytes {
            let ok = b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b':' | b'%' | b'-');
            if !ok {
                return Err(AtprotoError::syntax(
                    "did",
                    format!("invalid character {:?} in DID", b as char),
                ));
            }
        }

        let last = *bytes.last().expect("msid checked non-empty");
        if last == b':' || last == b'%' {
            return Err(AtprotoError::syntax(
                "did",
                "DID must not end with ':' or '%'",
            ));
        }

        Ok(Self(input.to_owned()))
    }

    /// Returns the raw validated DID string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the lowercase DID method segment (e.g. `"plc"`, `"web"`, `"key"`).
    pub fn method(&self) -> &str {
        let rest = &self.0[4..];
        let colon = rest.find(':').expect("validated DID has second ':'");
        &rest[..colon]
    }

    /// Returns the method-specific identifier after `did:<method>:`.
    pub fn method_specific_id(&self) -> &str {
        let rest = &self.0[4..];
        let colon = rest.find(':').expect("validated DID has second ':'");
        &rest[colon + 1..]
    }

    /// Returns `true` if the DID method is `plc`.
    pub fn is_plc(&self) -> bool {
        self.method() == "plc"
    }

    /// Returns `true` if this is a strictly valid `did:plc` (24-char lowercase base32 `[a-z2-7]`).
    pub fn is_valid_plc(&self) -> bool {
        self.0.len() == 32
            && self.0.starts_with("did:plc:")
            && self
                .method_specific_id()
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
    }

    /// Returns `true` if the DID method is `web`.
    pub fn is_web(&self) -> bool {
        self.method() == "web"
    }

    /// Returns `true` if this is a valid ATProto `did:web` (hostname-only, optional dev localhost port).
    pub fn is_valid_web(&self, allow_localhost_port: bool) -> bool {
        self.web_resolution_url(allow_localhost_port).is_ok()
    }

    /// Returns `true` if the DID method is `key`.
    pub fn is_key(&self) -> bool {
        self.method() == "key"
    }

    /// Returns `true` if the DID uses an ATProto blessed account DID method (`plc` or `web`).
    pub fn is_blessed_method(&self) -> bool {
        self.is_plc() || self.is_web()
    }

    /// Validates ATProto `did:web` constraints and computes its `/.well-known/did.json` URL.
    pub fn web_resolution_url(&self, allow_localhost_port: bool) -> Result<String> {
        if !self.is_web() {
            return Err(AtprotoError::syntax(
                "did:web",
                "DID method is not 'web'",
            ));
        }
        let id = self.method_specific_id();
        if id.contains(':') {
            return Err(AtprotoError::syntax(
                "did:web",
                "ATProto did:web forbids path components (':')",
            ));
        }

        if allow_localhost_port {
            if id.eq_ignore_ascii_case("localhost") {
                return Ok("http://localhost/.well-known/did.json".to_owned());
            }
            if let Some(port_str) = id
                .strip_prefix("localhost%3A")
                .or_else(|| id.strip_prefix("localhost%3a"))
            {
                if !port_str.is_empty()
                    && !port_str.starts_with('0')
                    && port_str.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(port) = port_str.parse::<u16>()
                    && port >= 1
                {
                    return Ok(format!("http://localhost:{port}/.well-known/did.json"));
                }
                return Err(AtprotoError::syntax(
                    "did:web",
                    "invalid localhost port in did:web",
                ));
            }
        }

        if id.contains('%') {
            return Err(AtprotoError::syntax(
                "did:web",
                "percent-encoding is not allowed in production did:web hostnames",
            ));
        }

        let handle = Handle::parse(id)?;
        if !handle.is_resolvable(allow_localhost_port) {
            return Err(AtprotoError::syntax(
                "did:web",
                format!("did:web hostname uses disallowed TLD: {}", handle.tld()),
            ));
        }

        Ok(format!(
            "https://{}/.well-known/did.json",
            handle.normalized_str()
        ))
    }

    /// Validates that this DID conforms to one of the blessed ATProto DID methods (`did:plc` or `did:web`).
    pub fn validate_blessed(&self, allow_localhost_port: bool) -> Result<()> {
        if self.is_plc() {
            if self.is_valid_plc() {
                Ok(())
            } else {
                Err(AtprotoError::syntax(
                    "did:plc",
                    "did:plc identifier must be 24 lowercase base32 chars [a-z2-7]",
                ))
            }
        } else if self.is_web() {
            let _ = self.web_resolution_url(allow_localhost_port)?;
            Ok(())
        } else {
            Err(AtprotoError::syntax(
                "did",
                format!("unsupported ATProto DID method '{}'", self.method()),
            ))
        }
    }
}

impl fmt::Display for Did {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Did {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for Did {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl TryFrom<String> for Did {
    type Error = AtprotoError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl TryFrom<&str> for Did {
    type Error = AtprotoError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl From<Did> for String {
    fn from(value: Did) -> Self {
        value.0
    }
}

impl Serialize for Did {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Did {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
