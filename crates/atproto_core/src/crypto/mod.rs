//! ATProto Cryptography: secp256k1 (`K256`) & NIST P-256 (`P256`) ECDSA (`BSKY-F03`).
//!
//! Enforces mandatory low-S normalization on signing for BOTH curves, strict low-S rejection
//! on `verify()` for CBOR commits & labels, and malleable-S acceptance on `verify_allow_malleable()`
//! for JWT verification (`ES256K` / `ES256`).

pub mod multikey;

use std::fmt;

use k256::ecdsa::signature::{Signer, Verifier};
use zeroize::Zeroize;

use crate::crypto::multikey::{
    K256_PRIV_MULTICODEC, K256_PUB_MULTICODEC, P256_PRIV_MULTICODEC, P256_PUB_MULTICODEC,
};
use crate::error::{AtprotoError, Result};

/// Blessed ATProto elliptic curves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyCurve {
    /// secp256k1 (`ES256K`), default curve for newly generated ATProto keys.
    K256,
    /// NIST P-256 / secp256r1 (`ES256`).
    P256,
}

impl KeyCurve {
    /// Returns the JWA / JWT algorithm name for this curve (`"ES256K"` or `"ES256"`).
    pub fn jwt_alg(&self) -> &'static str {
        match self {
            Self::K256 => "ES256K",
            Self::P256 => "ES256",
        }
    }

    /// Returns the 2-byte Multikey compressed public key multicodec varint prefix.
    pub fn pub_multicodec_prefix(&self) -> [u8; 2] {
        match self {
            Self::K256 => K256_PUB_MULTICODEC,
            Self::P256 => P256_PUB_MULTICODEC,
        }
    }

    /// Returns the 2-byte multibase private key multicodec varint prefix.
    pub fn priv_multicodec_prefix(&self) -> [u8; 2] {
        match self {
            Self::K256 => K256_PRIV_MULTICODEC,
            Self::P256 => P256_PRIV_MULTICODEC,
        }
    }
}

/// Private ECDSA signing key (`K256` or `P256`), zeroized on drop by inner RustCrypto scalars.
#[derive(Clone)]
pub enum SigningKey {
    K256(k256::ecdsa::SigningKey),
    P256(p256::ecdsa::SigningKey),
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SigningKey({:?}, <redacted>)", self.curve())
    }
}

impl SigningKey {
    /// Generates a fresh cryptographic signing key using the OS CSPRNG (`getrandom`).
    pub fn generate(curve: KeyCurve) -> Result<Self> {
        let mut raw = [0u8; 32];
        for _ in 0..16 {
            getrandom::getrandom(&mut raw).map_err(|e| {
                AtprotoError::Crypto(format!("OS CSPRNG failure generating key: {e}"))
            })?;
            let maybe_key = Self::from_bytes(curve, &raw);
            raw.zeroize();
            if let Ok(key) = maybe_key {
                return Ok(key);
            }
        }
        Err(AtprotoError::Crypto(
            "failed to generate valid non-zero scalar within retry limit".to_owned(),
        ))
    }

    /// Generates a new signing key on the default ATProto curve (`KeyCurve::K256`).
    pub fn generate_default() -> Result<Self> {
        Self::generate(KeyCurve::K256)
    }

    /// Parses a raw 32-byte big-endian private scalar for `curve`.
    pub fn from_bytes(curve: KeyCurve, raw_32b: &[u8]) -> Result<Self> {
        if raw_32b.len() != 32 {
            return Err(AtprotoError::Crypto(format!(
                "private key must be 32 bytes, got {}",
                raw_32b.len()
            )));
        }
        match curve {
            KeyCurve::K256 => k256::ecdsa::SigningKey::from_slice(raw_32b)
                .map(Self::K256)
                .map_err(|e| AtprotoError::Crypto(format!("invalid K256 private scalar: {e}"))),
            KeyCurve::P256 => p256::ecdsa::SigningKey::from_slice(raw_32b)
                .map(Self::P256)
                .map_err(|e| AtprotoError::Crypto(format!("invalid P256 private scalar: {e}"))),
        }
    }

    /// Exports the raw 32-byte big-endian private scalar.
    pub fn to_bytes(&self) -> [u8; 32] {
        match self {
            Self::K256(sk) => sk.to_bytes().into(),
            Self::P256(sk) => sk.to_bytes().into(),
        }
    }

    /// Returns the elliptic curve of this signing key.
    pub fn curve(&self) -> KeyCurve {
        match self {
            Self::K256(_) => KeyCurve::K256,
            Self::P256(_) => KeyCurve::P256,
        }
    }

    /// Derives the corresponding public `VerifyingKey`.
    pub fn verifying_key(&self) -> VerifyingKey {
        match self {
            Self::K256(sk) => VerifyingKey::K256(*sk.verifying_key()),
            Self::P256(sk) => VerifyingKey::P256(*sk.verifying_key()),
        }
    }

    /// Signs `msg` with ECDSA over SHA-256 and returns a compact 64-byte `r || s` signature.
    ///
    /// **Always normalizes `s` to low-S on BOTH `K256` and `P256`** per ATProto cryptography spec.
    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        match self {
            Self::K256(sk) => {
                let sig: k256::ecdsa::Signature = sk.sign(msg);
                let low = sig.normalize_s().unwrap_or(sig);
                low.to_bytes().into()
            }
            Self::P256(sk) => {
                let sig: p256::ecdsa::Signature = sk.sign(msg);
                let low = sig.normalize_s().unwrap_or(sig);
                low.to_bytes().into()
            }
        }
    }
}

/// Public ECDSA verifying key (`K256` or `P256`).
#[derive(Clone, Copy)]
pub enum VerifyingKey {
    K256(k256::ecdsa::VerifyingKey),
    P256(p256::ecdsa::VerifyingKey),
}

impl VerifyingKey {
    /// Parses a 33-byte compressed or 65-byte uncompressed SEC1 public key point for `curve`.
    pub fn from_sec1_bytes(curve: KeyCurve, bytes: &[u8]) -> Result<Self> {
        match curve {
            KeyCurve::K256 => k256::ecdsa::VerifyingKey::from_sec1_bytes(bytes)
                .map(Self::K256)
                .map_err(|e| AtprotoError::Crypto(format!("invalid K256 SEC1 public key: {e}"))),
            KeyCurve::P256 => p256::ecdsa::VerifyingKey::from_sec1_bytes(bytes)
                .map(Self::P256)
                .map_err(|e| AtprotoError::Crypto(format!("invalid P256 SEC1 public key: {e}"))),
        }
    }

    /// Returns the elliptic curve of this verifying key.
    pub fn curve(&self) -> KeyCurve {
        match self {
            Self::K256(_) => KeyCurve::K256,
            Self::P256(_) => KeyCurve::P256,
        }
    }

    /// Exports the 33-byte compressed SEC1 point (`0x02`/`0x03 || x`).
    pub fn to_compressed_bytes(&self) -> [u8; 33] {
        let mut out = [0u8; 33];
        match self {
            Self::K256(vk) => out.copy_from_slice(vk.to_encoded_point(true).as_bytes()),
            Self::P256(vk) => out.copy_from_slice(vk.to_encoded_point(true).as_bytes()),
        }
        out
    }

    /// Exports the 65-byte uncompressed SEC1 point (`0x04 || x || y`).
    pub fn to_uncompressed_bytes(&self) -> [u8; 65] {
        let mut out = [0u8; 65];
        match self {
            Self::K256(vk) => out.copy_from_slice(vk.to_encoded_point(false).as_bytes()),
            Self::P256(vk) => out.copy_from_slice(vk.to_encoded_point(false).as_bytes()),
        }
        out
    }

    /// Strictly verifies a compact 64-byte `r || s` ECDSA signature over SHA-256(msg).
    ///
    /// Rejects non-64-byte signatures (e.g. ASN.1 DER) AND rejects high-S malleable signatures
    /// on BOTH `K256` and `P256` (required for ATProto commits and signed labels).
    pub fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<()> {
        if sig.len() != 64 {
            return Err(AtprotoError::InvalidSignature);
        }
        match self {
            Self::K256(vk) => {
                let parsed = k256::ecdsa::Signature::from_slice(sig)
                    .map_err(|_| AtprotoError::InvalidSignature)?;
                if parsed.normalize_s().is_some() {
                    return Err(AtprotoError::NonLowSSignature);
                }
                vk.verify(msg, &parsed)
                    .map_err(|_| AtprotoError::InvalidSignature)
            }
            Self::P256(vk) => {
                let parsed = p256::ecdsa::Signature::from_slice(sig)
                    .map_err(|_| AtprotoError::InvalidSignature)?;
                if parsed.normalize_s().is_some() {
                    return Err(AtprotoError::NonLowSSignature);
                }
                vk.verify(msg, &parsed)
                    .map_err(|_| AtprotoError::InvalidSignature)
            }
        }
    }

    /// Verifies a compact 64-byte `r || s` ECDSA signature while permitting high-S malleable
    /// signatures on BOTH `K256` and `P256` (used for JWT `ES256K`/`ES256` verification).
    ///
    /// Still rejects ASN.1 DER and any non-64-byte signature encoding.
    pub fn verify_allow_malleable(&self, msg: &[u8], sig: &[u8]) -> Result<()> {
        if sig.len() != 64 {
            return Err(AtprotoError::InvalidSignature);
        }
        match self {
            Self::K256(vk) => {
                let parsed = k256::ecdsa::Signature::from_slice(sig)
                    .map_err(|_| AtprotoError::InvalidSignature)?;
                let norm = parsed.normalize_s().unwrap_or(parsed);
                vk.verify(msg, &norm)
                    .map_err(|_| AtprotoError::InvalidSignature)
            }
            Self::P256(vk) => {
                let parsed = p256::ecdsa::Signature::from_slice(sig)
                    .map_err(|_| AtprotoError::InvalidSignature)?;
                let norm = parsed.normalize_s().unwrap_or(parsed);
                vk.verify(msg, &norm)
                    .map_err(|_| AtprotoError::InvalidSignature)
            }
        }
    }
}

impl PartialEq for VerifyingKey {
    fn eq(&self, other: &Self) -> bool {
        self.curve() == other.curve() && self.to_compressed_bytes() == other.to_compressed_bytes()
    }
}

impl Eq for VerifyingKey {}

impl fmt::Debug for VerifyingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VerifyingKey({:?}, {})", self.curve(), self.to_multikey())
    }
}
