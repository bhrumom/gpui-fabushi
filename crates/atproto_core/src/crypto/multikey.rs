//! Multikey (`zQ3sh...`/`zDn...`), `did:key:z...`, and legacy `VerificationKey2019` codecs.

use crate::crypto::{KeyCurve, SigningKey, VerifyingKey};
use crate::encoding::{base58btc_decode, base58btc_encode};
use crate::error::{AtprotoError, Result};
use crate::syntax::did_doc::VerificationMethod;
use zeroize::Zeroize;

/// Maximum permitted multibase-encoded key length (DoS guard matching upstream `@atproto/crypto`).
pub const MAX_MULTIBASE_KEY_LEN: usize = 128;

/// Multicodec varint prefix for secp256k1 compressed public key (`0xE7`, varint `[0xE7, 0x01]`).
pub const K256_PUB_MULTICODEC: [u8; 2] = [0xE7, 0x01];

/// Multicodec varint prefix for P-256 compressed public key (`0x1200`, varint `[0x80, 0x24]`).
pub const P256_PUB_MULTICODEC: [u8; 2] = [0x80, 0x24];

/// Multicodec varint prefix for secp256k1 private key (`0x1301`, varint `[0x81, 0x26]`).
pub const K256_PRIV_MULTICODEC: [u8; 2] = [0x81, 0x26];

/// Multicodec varint prefix for P-256 private key (`0x1306`, varint `[0x86, 0x26]`).
pub const P256_PRIV_MULTICODEC: [u8; 2] = [0x86, 0x26];

impl VerifyingKey {
    /// Encodes this public key as a compressed ATProto `Multikey` (`zQ3sh...` or `zDn...`).
    pub fn to_multikey(&self) -> String {
        let mut buf = [0u8; 35];
        buf[0..2].copy_from_slice(&self.curve().pub_multicodec_prefix());
        buf[2..35].copy_from_slice(&self.to_compressed_bytes());
        let encoded = base58btc_encode(&buf);
        format!("z{encoded}")
    }

    /// Parses a compressed ATProto `Multikey` (`z` + base58btc(2B multicodec + 33B compressed SEC1)).
    pub fn from_multikey(input: &str) -> Result<Self> {
        let bytes = decode_multibase_z(input)?;
        if bytes.len() != 35 {
            return Err(AtprotoError::Crypto(format!(
                "Multikey must decode to 35 bytes (2B prefix + 33B compressed key), got {}",
                bytes.len()
            )));
        }
        let prefix = [bytes[0], bytes[1]];
        let key_bytes = &bytes[2..35];
        if key_bytes[0] != 0x02 && key_bytes[0] != 0x03 {
            return Err(AtprotoError::Crypto(
                "Multikey must encode a compressed SEC1 point (0x02 or 0x03)".to_owned(),
            ));
        }
        match prefix {
            K256_PUB_MULTICODEC => Self::from_sec1_bytes(KeyCurve::K256, key_bytes),
            P256_PUB_MULTICODEC => Self::from_sec1_bytes(KeyCurve::P256, key_bytes),
            _ => Err(AtprotoError::Crypto(format!(
                "unsupported Multikey multicodec prefix [0x{:02x}, 0x{:02x}]",
                prefix[0], prefix[1]
            ))),
        }
    }

    /// Encodes this public key as a `did:key:z...` string.
    pub fn to_did_key(&self) -> String {
        format!("did:key:{}", self.to_multikey())
    }

    /// Parses a `did:key:z...` string into a `VerifyingKey`.
    pub fn from_did_key(input: &str) -> Result<Self> {
        let multikey = input.strip_prefix("did:key:").ok_or_else(|| {
            AtprotoError::Crypto("did:key must start with 'did:key:'".to_owned())
        })?;
        Self::from_multikey(multikey)
    }

    /// Read-only parser for legacy `EcdsaSecp256k1VerificationKey2019` / `EcdsaSecp256r1VerificationKey2019`
    /// `publicKeyMultibase` values (NO multicodec prefix; accepts BOTH 33-byte compressed and 65-byte uncompressed SEC1 points).
    pub fn from_legacy_multibase(curve: KeyCurve, input: &str) -> Result<Self> {
        let bytes = decode_multibase_z(input)?;
        if bytes.len() != 33 && bytes.len() != 65 {
            return Err(AtprotoError::Crypto(format!(
                "legacy verification key must decode to 33 (compressed) or 65 (uncompressed) SEC1 bytes, got {}",
                bytes.len()
            )));
        }
        Self::from_sec1_bytes(curve, &bytes)
    }

    /// Parses a `VerifyingKey` from a DID Document `VerificationMethod`
    /// (`Multikey`, `EcdsaSecp256k1VerificationKey2019`, or `EcdsaSecp256r1VerificationKey2019`).
    pub fn from_verification_method(vm: &VerificationMethod) -> Result<Self> {
        let mb = vm.public_key_multibase.as_deref().ok_or_else(|| {
            AtprotoError::Crypto("verification method missing publicKeyMultibase".to_owned())
        })?;
        match vm.key_type.as_str() {
            "Multikey" => Self::from_multikey(mb),
            "EcdsaSecp256k1VerificationKey2019" => Self::from_legacy_multibase(KeyCurve::K256, mb),
            "EcdsaSecp256r1VerificationKey2019" => Self::from_legacy_multibase(KeyCurve::P256, mb),
            other => Err(AtprotoError::Crypto(format!(
                "unsupported verification method type '{other}'"
            ))),
        }
    }
}

impl SigningKey {
    /// Encodes this private key as multibase `z` (`[0x81, 0x26]` or `[0x86, 0x26]` + 32B scalar).
    pub fn to_multibase(&self) -> String {
        let mut buf = [0u8; 34];
        buf[0..2].copy_from_slice(&self.curve().priv_multicodec_prefix());
        let mut raw = self.to_bytes();
        buf[2..34].copy_from_slice(&raw);
        let encoded = base58btc_encode(&buf);
        raw.zeroize();
        buf.zeroize();
        format!("z{encoded}")
    }

    /// Parses a multibase `z` private key (`[0x81, 0x26]` K-256 or `[0x86, 0x26]` P-256 + 32B scalar).
    pub fn from_multibase(input: &str) -> Result<Self> {
        let mut bytes = decode_multibase_z(input)?;
        if bytes.len() != 34 {
            bytes.zeroize();
            return Err(AtprotoError::Crypto(format!(
                "multibase private key must decode to 34 bytes, got {}",
                bytes.len()
            )));
        }
        let prefix = [bytes[0], bytes[1]];
        let curve = match prefix {
            K256_PRIV_MULTICODEC => KeyCurve::K256,
            P256_PRIV_MULTICODEC => KeyCurve::P256,
            _ => {
                bytes.zeroize();
                return Err(AtprotoError::Crypto(format!(
                    "unsupported private key multicodec prefix [0x{:02x}, 0x{:02x}]",
                    prefix[0], prefix[1]
                )));
            }
        };
        let res = Self::from_bytes(curve, &bytes[2..34]);
        bytes.zeroize();
        res
    }
}

fn decode_multibase_z(input: &str) -> Result<Vec<u8>> {
    if input.len() > MAX_MULTIBASE_KEY_LEN {
        return Err(AtprotoError::Crypto(format!(
            "multibase key length {} exceeds maximum {MAX_MULTIBASE_KEY_LEN}",
            input.len()
        )));
    }
    let body = input.strip_prefix('z').ok_or_else(|| {
        AtprotoError::Crypto("multibase key must start with 'z' (base58btc)".to_owned())
    })?;
    if body.is_empty() {
        return Err(AtprotoError::Crypto("empty base58btc multibase key".to_owned()));
    }
    base58btc_decode(body)
        .map_err(|e| AtprotoError::Crypto(format!("invalid base58btc multibase key: {e}")))
}
