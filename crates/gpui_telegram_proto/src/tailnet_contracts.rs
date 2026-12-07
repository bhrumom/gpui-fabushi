//! Tailscale-like zero-service userspace mesh contracts (control plane, DERP relay,
//! Disco NAT traversal, and E2E PeerAPI RPC).
//!
//! Shared across `gpui_telegram_proto`, `gpui_telegram_client`, `gpui_telegram_server`,
//! and `gpui_telegram_desktop`.

use crate::computer_contracts::{
    AuthorizedControllerEntry, ComputerRunPolicy, PendingComputerCommandDto,
    RemoteComputerCommandResult, RemoteComputerOp,
};
use serde::{Deserialize, Serialize};

/// Active transport mode for a Tailnet mesh node or peer link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TailnetRelayMode {
    DirectUdp,
    DerpRelay,
    #[default]
    HttpFallback,
    Offline,
}

impl TailnetRelayMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DirectUdp => "direct_udp",
            Self::DerpRelay => "derp_relay",
            Self::HttpFallback => "http_fallback",
            Self::Offline => "offline",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "direct_udp" | "direct" | "p2p" | "udp" => Self::DirectUdp,
            "derp_relay" | "derp" | "relay" => Self::DerpRelay,
            "http_fallback" | "http" | "keepalive" | "http_keepalive" => Self::HttpFallback,
            "offline" => Self::Offline,
            _ => Self::HttpFallback,
        }
    }

    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::DirectUdp => "P2P 直连",
            Self::DerpRelay => "DERP 加密中继",
            Self::HttpFallback => "HTTP 保活",
            Self::Offline => "离线",
        }
    }

    pub fn label_en(&self) -> &'static str {
        match self {
            Self::DirectUdp => "P2P Direct",
            Self::DerpRelay => "DERP Encrypted Relay",
            Self::HttpFallback => "HTTP Keepalive",
            Self::Offline => "Offline",
        }
    }
}

/// Classification of a peer's reachable UDP socket endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TailnetEndpointKind {
    #[default]
    Lan,
    StunReflexive,
    Loopback,
}

impl TailnetEndpointKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::StunReflexive => "stun_reflexive",
            Self::Loopback => "loopback",
        }
    }
}

/// Reachable `ip:port` candidate advertised by a Tailnet node.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TailnetEndpoint {
    pub addr: String,
    pub kind: TailnetEndpointKind,
}

/// Signed device registration / endpoint refresh payload sent to `POST /api/v1/tailnet/register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TailnetRegisterRequest {
    pub device_id: String,
    pub display_name: String,
    pub lan_ip: String,
    pub os_name: String,
    pub resolution: String,
    pub machine_public_key: String,
    pub node_public_key: String,
    pub disco_public_key: String,
    pub endpoints: Vec<TailnetEndpoint>,
    pub timestamp_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature_hex: Option<String>,
}

impl TailnetRegisterRequest {
    /// Returns the canonical payload signed by the node's Ed25519 MachineKey.
    pub fn canonical_signing_message(&self, owner_user_id: u64) -> String {
        format!(
            "gpui-tailnet-reg-v1|{owner_user_id}|{}|{}|{}|{}|{}",
            self.device_id.trim(),
            self.machine_public_key.trim(),
            self.node_public_key.trim(),
            self.disco_public_key.trim(),
            self.timestamp_ms
        )
    }
}

/// Control-plane descriptor for a node participating in a user's Tailnet mesh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TailnetPeerDescriptor {
    pub node_id: String,
    pub device_id: String,
    pub display_name: String,
    pub tailnet_ip: String,
    pub lan_ip: String,
    pub os_name: String,
    pub resolution: String,
    pub machine_public_key: String,
    pub node_public_key: String,
    pub disco_public_key: String,
    pub endpoints: Vec<TailnetEndpoint>,
    pub derp_region: String,
    pub derp_connected: bool,
    pub online: bool,
    pub relay_mode: TailnetRelayMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    pub run_policy: ComputerRunPolicy,
    pub authorized_controllers: Vec<AuthorizedControllerEntry>,
    pub last_seen_ms: i64,
}

/// Network map distributed by the coordination server to a Tailnet node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TailnetNetMap {
    pub owner_user_id: u64,
    pub seq: u64,
    pub generated_at_ms: i64,
    pub derp_region: String,
    pub derp_ws_path: String,
    pub stun_http_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_peer: Option<TailnetPeerDescriptor>,
    pub peers: Vec<TailnetPeerDescriptor>,
}

/// HTTP STUN reflection response from `GET /api/v1/tailnet/stun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TailnetStunResponse {
    pub observed_ip: String,
    pub observed_port: u16,
    pub server_time_ms: i64,
}

/// Canonical challenge-response message signed by a node's Ed25519 MachineKey on DERP `Hello`.
pub fn canonical_derp_hello_message(
    device_id: &str,
    node_public_key: &str,
    nonce_hex: &str,
) -> String {
    format!(
        "fabushi-derp-hello-v1|{}|{}|{}",
        device_id.trim(),
        node_public_key.trim(),
        nonce_hex.trim()
    )
}

/// Client-to-server WebSocket frames sent over `/api/v1/tailnet/derp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DerpClientFrame {
    Hello {
        device_id: String,
        node_public_key: String,
        disco_public_key: String,
        #[serde(default)]
        endpoints: Vec<TailnetEndpoint>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature_hex: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        challenge_nonce_hex: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token: Option<String>,
    },
    SendPacket {
        dst_node_key: String,
        packet_b64: String,
    },
    KeepAlive {
        client_time_ms: i64,
        #[serde(default)]
        endpoints: Vec<TailnetEndpoint>,
    },
    CommandResult {
        command_id: String,
        result: RemoteComputerCommandResult,
    },
}

/// Server-to-client WebSocket frames delivered over `/api/v1/tailnet/derp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DerpServerFrame {
    Challenge {
        nonce_hex: String,
    },
    Welcome {
        derp_region: String,
        server_time_ms: i64,
        netmap: TailnetNetMap,
    },
    RecvPacket {
        src_node_key: String,
        packet_b64: String,
    },
    NetMapUpdate {
        netmap: TailnetNetMap,
    },
    KeepAliveAck {
        client_time_ms: i64,
        server_time_ms: i64,
    },
    ServerCommandDispatch {
        command: PendingComputerCommandDto,
    },
    Error {
        code: String,
        message: String,
    },
}

/// End-to-end encrypted NAT discovery and path-probing frames (`TSDC`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "disco", rename_all = "snake_case")]
pub enum DiscoPayload {
    Ping {
        tx_id: String,
        sent_at_ms: i64,
        src_node_key: String,
    },
    Pong {
        tx_id: String,
        sent_at_ms: i64,
        observed_addr: String,
        src_node_key: String,
    },
    CallMeMaybe {
        src_node_key: String,
        #[serde(default)]
        my_endpoints: Vec<TailnetEndpoint>,
    },
}

/// End-to-end encrypted PeerAPI RPC frames carried inside `TSWG` packets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rpc", rename_all = "snake_case")]
pub enum PeerApiFrame {
    ExecRequest {
        request_id: String,
        caller_device_id: String,
        caller_node_key: String,
        caller_label: String,
        operation: RemoteComputerOp,
    },
    ExecResponse {
        request_id: String,
        result: RemoteComputerCommandResult,
    },
    ApprovalPending {
        request_id: String,
        command_id: String,
        message: String,
    },
}

/// Live link-level telemetry for a single remote peer in the local Tailnet engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TailnetPeerLiveState {
    pub node_id: String,
    pub device_id: String,
    pub tailnet_ip: String,
    pub lan_ip: String,
    pub relay_mode: TailnetRelayMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
    pub online: bool,
}

/// Snapshot of the local node's Tailnet mesh engine state for UI and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TailnetNodeStatus {
    pub running: bool,
    pub device_id: String,
    pub tailnet_ip: String,
    pub lan_ip: String,
    pub machine_public_key: String,
    pub node_public_key: String,
    pub local_udp_port: u16,
    pub derp_connected: bool,
    pub relay_mode: TailnetRelayMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub derp_rtt_ms: Option<u32>,
    pub netmap_seq: u64,
    pub peers: Vec<TailnetPeerLiveState>,
}
