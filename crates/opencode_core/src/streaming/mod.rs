//! Streaming reveal smoothness, Code Mode script flattening, and accurate
//! turn tokens-per-second calculation (`OC-F06`).

pub mod code_mode;
pub mod line_reveal;
pub mod tps;

pub use code_mode::{
    CodeModeFlattener, CollapsedToolRow, ExecuteScriptPart, FLATTEN_THRESHOLD, FlattenedExecute,
    InnerToolCall, InnerToolStatus,
};
pub use line_reveal::{
    DEFAULT_END_DRAIN_MS, LineReveal, LineRevealConfig, MAX_REFRESH_HZ, MIN_REFRESH_HZ,
    snap_stream_slice,
};
pub use tps::{StepTiming, TurnTpsCalculator};
