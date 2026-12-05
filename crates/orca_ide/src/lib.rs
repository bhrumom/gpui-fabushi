//! Retired legacy IDE workspace anchor.
//!
//! All production workspace, worktree, vault, orchestration, and RPC capabilities have been
//! consolidated into `crates/fabushi_harness`. This zero-dependency crate preserves the H3/H4
//! security guardrail anchor modules (`facade.rs` and `system_services.rs`) required by
//! `scripts/check_fabushi_harness_guardrails.py`.

pub mod facade;
pub mod system_services;

/// Marker confirming legacy `orca_ide` runtime has been unified into `fabushi_harness`.
pub const RETIRED_TO_FABUSHI_HARNESS: bool = true;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_anchor_is_fail_closed() {
        assert!(RETIRED_TO_FABUSHI_HARNESS);
        assert!(facade::open_legacy_keyring_unavailable().is_err());
        assert!(system_services::query_ax_nodes_unavailable().is_err());
    }
}
