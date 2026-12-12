//! Canonical pure-Rust UI/Avatar/Channel/Queue/Provider contracts owned by `fabushi_ui_specs`
//! (zero GPUI dependency, zero legacy `openbot_contracts` dependency).

pub mod activity;
pub mod agents;
pub mod automation_protocol;
pub mod avatar;
pub mod avatar_core;
pub mod avatar_mood;
pub mod avatar_palette;
pub mod channels;
pub mod channels_core;
pub mod channels_ext;
pub mod channels_reply;
pub mod conversation;
pub mod limits;
pub mod mentions;
pub mod providers;
pub mod queue;
pub mod routines;
pub mod tags;
pub mod voice;
pub mod workflow_ops;
pub mod workflow_runtime;
pub mod workflows;

pub use avatar::{BloubExpression, BloubParametricState, BloubShape, EngineShapeId};
