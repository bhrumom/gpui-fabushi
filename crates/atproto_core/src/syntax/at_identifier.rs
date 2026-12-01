//! ATProto `AtIdentifier` union (`Did` or `Handle`).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{AtprotoError, Result};
use crate::syntax::did::Did;
use crate::syntax::handle::Handle;

/// Either a validated ATProto `Did` or a validated `Handle`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AtIdentifier {
    Did(Did),
    Handle(Handle),
}

impl AtIdentifier {
    /// Parses an ATProto identifier (`did:...` -> `Did`, otherwise `Handle`).
    pub fn parse(input: &str) -> Result<Self> {
        if input.is_empty() {
            return Err(AtprotoError::syntax(
                "at_identifier",
                "identifier must not be empty",
            ));
        }
        if input.starts_with("did:") {
            Ok(Self::Did(Did::parse(input)?))
        } else {
            Ok(Self::Handle(Handle::parse(input)?))
        }
    }

    /// Normalizes handles to ASCII lowercase while preserving DIDs verbatim.
    pub fn normalize(&self) -> Self {
        match self {
            Self::Did(did) => Self::Did(did.clone()),
            Self::Handle(handle) => Self::Handle(handle.normalize()),
        }
    }

    /// Returns the raw validated identifier string slice.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Did(did) => did.as_str(),
            Self::Handle(handle) => handle.as_str(),
        }
    }

    /// Returns `Some(&Did)` if this identifier is a DID.
    pub fn as_did(&self) -> Option<&Did> {
        match self {
            Self::Did(did) => Some(did),
            Self::Handle(_) => None,
        }
    }

    /// Returns `Some(&Handle)` if this identifier is a Handle.
    pub fn as_handle(&self) -> Option<&Handle> {
        match self {
            Self::Did(_) => None,
            Self::Handle(handle) => Some(handle),
        }
    }
}

impl fmt::Display for AtIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for AtIdentifier {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl FromStr for AtIdentifier {
    type Err = AtprotoError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl From<Did> for AtIdentifier {
    fn from(value: Did) -> Self {
        Self::Did(value)
    }
}

impl From<Handle> for AtIdentifier {
    fn from(value: Handle) -> Self {
        Self::Handle(value)
    }
}

impl Serialize for AtIdentifier {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AtIdentifier {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}
