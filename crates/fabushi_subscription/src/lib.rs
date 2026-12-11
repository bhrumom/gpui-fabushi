#![forbid(unsafe_code)]

//! Pure-Rust subscription, billing, quota allowance, workspace budget, scoped API key,
//! multi-rail payment cryptography, signed `x-opencode-actor` JWT, and CSV export engine.

pub mod actor_jwt;
pub mod allowance;
pub mod api_keys;
pub mod budgets;
pub mod catalog;
pub mod csv_export;
pub mod error;
pub mod fx;
pub mod miniapp_auth;
pub mod miniapp_entitlement;
pub mod miniapp_payments;
pub mod moderation_models;
pub mod payments;
pub mod routing;
pub(crate) mod routing_presets;
pub(crate) mod std_codec;

pub use error::SubscriptionError;
