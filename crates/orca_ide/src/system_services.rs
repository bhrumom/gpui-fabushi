//! H4 Honest Accessibility Anchor (`crates/orca_ide/src/system_services.rs`).
//!
//! Native desktop accessibility queries must never fabricate synthetic AX trees; when no native
//! platform bridge is attached, callers receive an explicit structured `Err` (fail-closed).

/// Always fails honestly when no native platform accessibility bridge is attached.
pub fn query_ax_nodes_unavailable() -> Result<Vec<String>, &'static str> {
    Err("legacy orca_ide AX bridge retired; use native platform accessibility integration")
}
