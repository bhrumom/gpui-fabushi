//! Unified Fabushi security primitives: approval ledger, capability attenuation,
//! SSRF-hardened HTTP policy, untrusted data fencing, and OS sandbox supervision.

pub mod approval;
pub mod bot_policy;
pub mod capability;
pub mod http_client;
pub mod policy;
pub mod sandbox;

pub use bot_policy::{
    BOT_POLICY_KV_PREFIX, BotAccessLevel, BotPolicyStore, BotRuntimePolicy,
    MAX_BOT_BACKUP_MODELS, MAX_BOT_FOLDER_RULES,
};
pub use http_client::{
    SafeHttpClient, SafePublicDnsResolver, is_desktop_tun_fake_ip_allowed,
    is_safe_resolved_ip_for_host, is_tun_fake_ip_v4, read_body_bounded,
    set_desktop_tun_fake_ip_allowed,
};
