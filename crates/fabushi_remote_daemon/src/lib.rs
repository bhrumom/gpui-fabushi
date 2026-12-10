//! Fabushi Remote & Guest Daemon (`fabushi-remote-daemon` / `fabushi-guestd`).
//!
//! Pure MIT/Apache-2.0 cross-platform remote control and sandbox guest daemon supporting:
//! - Local Unix Domain Socket / Named Pipe IPC (`ipc_daemon`)
//! - Fail-closed Bearer authentication & non-loopback bind guards (`auth`)
//! - Short-lived opaque random/HMAC media stream tickets (`tickets`)
//! - Ticketed WebSocket `/media` live single-window & desktop streaming (`media_ws`)
//! - Complete loopback/authenticated guest control HTTP surface (`guest_http`)
//! - Confined bounded file transfer (`guest_files`)
//! - Consented Session Teleport inspection, SHA-256 verification & safe extraction (`teleport`, `teleport_archive`)

#![forbid(unsafe_code)]

pub mod auth;
pub mod cli;
pub mod guest_files;
pub mod guest_http;
pub mod ipc_daemon;
pub mod media_ws;
pub mod teleport;
pub mod teleport_archive;
pub mod tickets;
