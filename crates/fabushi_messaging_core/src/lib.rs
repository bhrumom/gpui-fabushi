//! Fabushi self-hosted messaging domain (minimal retained core).
//!
//! Retains the domain types actively consumed by `fabushi_agent`,
//! `fabushi_proto`, and `mahayana-host-runtime`.

pub mod actor;
pub mod bot;
pub mod community;
pub mod conversation;
pub mod message;
pub mod miniapp;
pub mod miniapp_service_call;
pub mod realtime;
pub mod secret_chat;

pub use actor::*;
pub use bot::*;
pub use community::*;
pub use conversation::*;
pub use message::*;
pub use miniapp::*;
pub use miniapp_service_call::*;
pub use realtime::*;
pub use secret_chat::*;
