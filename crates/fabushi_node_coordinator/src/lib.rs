//! Fabushi node coordinator boundary (minimal retained core).
//!
//! Retains only the protocol types, VNC proxy descriptor, routed MCP bridge,
//! and TDRP coordinator state actively imported by `fabushi_agent` and
//! `fabushi_proto`.

pub mod gateway;
pub mod protocol;
pub mod routed_mcp_bridge;
pub mod tdrp;

pub use protocol::{
    CoordinatorFrame, Failure, LifecyclePhase, ReplyOutcome, ShutdownReason,
    COORDINATOR_CANCELLED, COORDINATOR_PROTOCOL_VERSION,
};
pub use tdrp::*;
