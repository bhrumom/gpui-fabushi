//! Unified Fabushi security primitives: approval ledger, capability attenuation,
//! SSRF-hardened HTTP policy, untrusted data fencing, and OS sandbox supervision.

pub mod approval;
pub mod bot_policy;
pub mod capability;
pub mod http_client;
pub mod http_download;
pub mod landlock_guard;
pub mod policy;
pub mod sandbox;
pub mod supply_chain;
pub mod udp_egress;

pub use bot_policy::{
    BOT_POLICY_KV_PREFIX, BotAccessLevel, BotPolicyStore, BotRuntimePolicy,
    MAX_BOT_BACKUP_MODELS, MAX_BOT_FOLDER_RULES,
};
pub use http_client::{
    SafeHttpClient, SafePublicDnsResolver, is_desktop_tun_fake_ip_allowed,
    is_safe_resolved_ip_for_host, is_tun_fake_ip_v4, read_body_bounded,
    set_desktop_tun_fake_ip_allowed,
};
pub use http_download::{
    DEFAULT_DOWNLOAD_HTTP_TIMEOUT_SECS, SafeDownloadFileResult, stream_response_to_writer_bounded,
};
pub use landlock_guard::{
    LINUX_RAMFS_MAGIC, LINUX_TMPFS_MAGIC, LandlockError, LandlockProbeStatus,
    MIN_LANDLOCK_ABI_VERSION, MemoryFsStatus, enforce_landlock_write_guard_current_process,
    parse_proc_children_pids, probe_landlock_abi, probe_subreaper_diagnostics,
    verify_tmpfs_or_ramfs,
};
pub use supply_chain::{
    MAX_SIGNED_MANIFEST_BYTES, OperationJournal, OperationJournalRecord, SIGNED_MANIFEST_JWS_TYP,
    SignedArtifactSpec, SignedManifestHeader, SignedPackageJwsEnvelope,
    SignedPackageManifestPayload, SignedPackageVerifier, SshHostKeyStore, SshHostVerifyOutcome,
    SupplyChainError, ed25519_key_id, should_strip_auth_on_redirect,
};
pub use udp_egress::{
    BoundUdpSocket, PhysicalEgressInterface, UDP_BYPASS_TUN_ENV_VAR, UdpEgressSocketPool,
    is_udp_tun_bypass_enabled, is_virtual_or_tunnel_interface,
    is_virtual_or_tunnel_windows_adapter, parse_linux_proc_net_ipv6_route_default_physical_iface,
    parse_linux_proc_net_route_default_physical_iface, parse_macos_netstat_default_physical_iface,
    parse_udp_tun_bypass_env, parse_windows_egress_adapter_output,
};
