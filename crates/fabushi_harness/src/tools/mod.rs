//! Unified Fabushi tool discovery and progressive disclosure catalog.

mod bm25;
pub mod catalog;

pub use bm25::{MAX_COMPACT_TOOL_SUMMARY_CHARS, compact_tool_summary};
