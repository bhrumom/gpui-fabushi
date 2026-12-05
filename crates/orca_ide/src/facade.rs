//! H3 Fail-Closed Keyring Anchor (`crates/orca_ide/src/facade.rs`).
//!
//! Production secret storage lives exclusively in `fabushi_harness::vault` (OS Keyring or
//! explicit owner-only `0600` key file). Ephemeral in-memory key generation is strictly
//! forbidden in production paths (fail-closed).

/// Always fails closed: callers must use `fabushi_harness::vault` for persistent OS keyring storage.
pub fn open_legacy_keyring_unavailable() -> Result<(), &'static str> {
    Err("legacy orca_ide facade retired; use fabushi_harness::vault with native OS keyring")
}
