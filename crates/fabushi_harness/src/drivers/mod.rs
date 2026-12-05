//! Unified local coding CLI drivers (`ClaudeCode`, `Codex`, `ACP`) and non-invasive CLI probing.
//!
//! Absorbs the core CLI driver & probe stack formerly housed in `gpui_telegram_coding` directly
//! into `fabushi_harness`, eliminating duplicate storage, git worktree, and checkpoint engines.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod probe;
pub mod process;
pub mod types;

pub use acp::AcpDriver;
pub use claude::ClaudeDriver;
pub use codex::CodexDriver;
pub use probe::{
    PROBE_TIMEOUT, candidate_binaries, check_driver_login_status, default_search_dirs,
    find_driver_binary, find_driver_binary_in_dirs, login_hint_for, probe_drivers_in_dirs,
    probe_local_drivers, probe_local_drivers_sync, resolve_binary_in_dirs,
};
pub use process::{
    CodingDriver, GRACEFUL_CANCEL_TIMEOUT, MAX_NDJSON_LINE_BYTES, build_driver_command,
    execute_driver_turn, read_ndjson_line_bounded, resolve_driver_program,
    spawn_bounded_stderr_drain, terminate_child_gracefully, write_json_line,
};
pub use types::{
    CodingDriverKind, DEFAULT_APPROVAL_TIMEOUT, DEFAULT_RPC_HANDSHAKE_TIMEOUT,
    DEFAULT_TURN_IDLE_TIMEOUT, DEFAULT_TURN_TOTAL_TIMEOUT, DetectedDriver, DriverApprovalDecision,
    DriverContext, DriverEvent, DriverPermissionMode, DriverTimeouts, DriverTokenUsage,
    DriverTurnOutput, DriverTurnRequest,
};
