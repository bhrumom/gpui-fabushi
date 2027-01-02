#![forbid(unsafe_code)]

//! Residential Egress Guard & Fail-Closed Sole-Egress Residential Proxy Bridge.
//!
//! Enforces two strict security invariants for both `fabushi_client` and the built-in CEF browser:
//! 1. **Exit IP / ASN Verification (`EgressGuardRuntime`)**: Probes the live exit IP, ASN, ISP/Org,
//!    and hosting classification strictly through the active proxy chain on startup and before
//!    sensitive operations (login, registration, OAuth, phone/email verification, passkeys, card
//!    binding, subscription/fiat checkout, merchant payouts) — or on *all* external traffic in
//!    [`EgressGuardMode::ResidentialStrictAll`]. When the exit IP belongs to a datacenter/cloud/CDN
//!    ASN (e.g. `AS394192 Fastly, Inc.`, `AS13335 Cloudflare, Inc.`, AWS, GCP, Azure, Hetzner, OVH)
//!    or cannot be verified, requests fail closed with an actionable diagnostic naming the detected
//!    exit IP and ASN.
//! 2. **Sole-Egress External Residential Proxy (`ResidentialEgressBridge`)**: When the user configures
//!    an external residential proxy (`HTTP` or `SOCKS5` with optional credentials, optionally chained
//!    through a first-hop local transport proxy such as `127.0.0.1:18081` on firewall-isolated cloud
//!    VMs), all client HTTP/WS/DERP traffic and out-of-process CEF traffic (`browser-egress-proxy.json`)
//!    route exclusively through an authenticated loopback fail-closed bridge (`127.0.0.1:0`). If the
//!    external residential proxy fails validation, handshake, or connectivity, traffic **never**
//!    degrades or falls back to direct connection or datacenter proxies.

use std::fmt;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STD};
use parking_lot::{Mutex, RwLock};
use reqwest::{Client, Method};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::config::ClientConfig;
use crate::net::http_client::HttpClientError;
use crate::net::proxy::{
    ClientProxyConfig, ClientProxyType, handshake_http_connect_over_stream,
    handshake_socks5_over_stream, open_tunneled_tcp,
};

pub const EGRESS_GUARD_STATE_FILENAME: &str = "egress-guard-state.json";
pub const DEFAULT_EGRESS_PROBE_TTL_SECS: u64 = 120;
const MAX_BRIDGE_HEADER_BYTES: usize = 64 * 1024;
const BRIDGE_IO_TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_HTTP_TIMEOUT: Duration = Duration::from_secs(6);
static EGRESS_STATE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const DEFAULT_PROBE_ENDPOINTS: &[(&str, &str)] = &[
    ("ipinfo.io", "https://ipinfo.io/json"),
    ("ipwho.is", "https://ipwho.is/"),
    ("ipapi.co", "https://ipapi.co/json/"),
];

/// Enforcement policy for the client & browser Egress Guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EgressGuardMode {
    /// Disable ASN / residential exit verification (explicit opt-out only).
    Off,
    /// Probe exit ASN on startup and proxy changes; fail-closed block sensitive operations
    /// (login, registration, OAuth, card binding, checkout/payments) when exit IP is datacenter
    /// or unverified, while keeping existing authenticated control/MCP sync operational.
    #[default]
    #[serde(alias = "sensitive", alias = "default", alias = "residential_required")]
    ResidentialSensitive,
    /// Require verified residential broadband exit IP for *all* external HTTP, WebSocket, and
    /// browser traffic; fail-closed disconnect/refuse everything on datacenter or unverified exit.
    #[serde(alias = "strict_all", alias = "strict")]
    ResidentialStrictAll,
}

impl EgressGuardMode {
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "false" | "0" => Some(Self::Off),
            "residential_sensitive" | "sensitive" | "default" | "residential_required" | "on"
            | "true" | "1" => Some(Self::ResidentialSensitive),
            "residential_strict_all" | "strict_all" | "strict" | "all" => {
                Some(Self::ResidentialStrictAll)
            }
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::ResidentialSensitive => "residential_sensitive",
            Self::ResidentialStrictAll => "residential_strict_all",
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// External residential proxy configuration acting as the sole permitted external egress.
///
/// Accepts either a plain URL string (`"socks5://user:pass@res.example.com:1080"`) or a structured
/// JSON object `{ "proxy": ..., "via_transport_proxy": ... }` in `config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResidentialProxyConfig {
    /// Target external residential HTTP or SOCKS5 proxy (`fallback_to_direct` is forced `false`).
    pub proxy: ClientProxyConfig,
    /// Optional first-hop local transport proxy (e.g. `http://127.0.0.1:18081` on firewall-isolated
    /// cloud VMs) used *solely* to open a `CONNECT` tunnel to `proxy.host:proxy.port` — never to
    /// connect directly to destination sites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_transport_proxy: Option<ClientProxyConfig>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResidentialProxyWire {
    Url(String),
    DirectSpec(ClientProxyConfig),
    Structured {
        proxy: ClientProxyWireField,
        #[serde(default)]
        via_transport_proxy: Option<ClientProxyWireField>,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ClientProxyWireField {
    Url(String),
    Struct(ClientProxyConfig),
}

impl ClientProxyWireField {
    fn into_config(self) -> Result<ClientProxyConfig, String> {
        match self {
            Self::Url(u) => ClientProxyConfig::from_url(&u).map_err(|e| e.to_string()),
            Self::Struct(mut c) => {
                c.fallback_to_direct = false;
                Ok(c)
            }
        }
    }
}

impl<'de> Deserialize<'de> for ResidentialProxyConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ResidentialProxyWire::deserialize(deserializer)?;
        match wire {
            ResidentialProxyWire::Url(raw) => {
                Self::from_urls(&raw, None).map_err(serde::de::Error::custom)
            }
            ResidentialProxyWire::Structured {
                proxy,
                via_transport_proxy,
            } => {
                let mut primary = proxy.into_config().map_err(serde::de::Error::custom)?;
                primary.fallback_to_direct = false;
                let via = match via_transport_proxy {
                    Some(v) => {
                        let mut cfg = v.into_config().map_err(serde::de::Error::custom)?;
                        cfg.fallback_to_direct = false;
                        (!cfg.is_direct()).then_some(cfg)
                    }
                    None => None,
                };
                Ok(Self {
                    proxy: primary,
                    via_transport_proxy: via,
                })
            }
            ResidentialProxyWire::DirectSpec(mut cfg) => {
                cfg.fallback_to_direct = false;
                Ok(Self {
                    proxy: cfg,
                    via_transport_proxy: None,
                })
            }
        }
    }
}

impl ResidentialProxyConfig {
    pub fn new(
        mut proxy: ClientProxyConfig,
        via_transport_proxy: Option<ClientProxyConfig>,
    ) -> Self {
        proxy.fallback_to_direct = false;
        let via = via_transport_proxy.and_then(|mut v| {
            v.fallback_to_direct = false;
            (!v.is_direct()).then_some(v)
        });
        Self {
            proxy,
            via_transport_proxy: via,
        }
    }

    pub fn from_urls(
        residential_url: &str,
        via_url: Option<&str>,
    ) -> Result<Self, HttpClientError> {
        let trimmed = residential_url.trim();
        if trimmed.is_empty() {
            return Err(HttpClientError::Proxy(
                "Residential proxy URL cannot be empty".into(),
            ));
        }
        let mut proxy = ClientProxyConfig::from_url(trimmed)?;
        proxy.fallback_to_direct = false;
        if proxy.is_direct() {
            return Err(HttpClientError::Proxy(
                "Residential proxy cannot be 'direct'; specify an http:// or socks5:// residential endpoint".into(),
            ));
        }
        let via = match via_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(v) => {
                let mut cfg = ClientProxyConfig::from_url(v)?;
                cfg.fallback_to_direct = false;
                (!cfg.is_direct()).then_some(cfg)
            }
            None => None,
        };
        let out = Self {
            proxy,
            via_transport_proxy: via,
        };
        out.validate()?;
        Ok(out)
    }

    pub fn validate(&self) -> Result<(), HttpClientError> {
        if self.proxy.is_direct() {
            return Err(HttpClientError::Proxy(
                "Residential proxy must use HTTP or SOCKS5 (direct is forbidden)".into(),
            ));
        }
        self.proxy.validate()?;
        if let Some(ref via) = self.via_transport_proxy {
            if via.is_direct() {
                return Err(HttpClientError::Proxy(
                    "Residential via_transport_proxy cannot be direct".into(),
                ));
            }
            via.validate()?;
        }
        Ok(())
    }

    pub fn redacted_display(&self) -> String {
        match &self.via_transport_proxy {
            Some(via) => format!("{} (via {})", self.proxy.redacted_url(), via.redacted_url()),
            None => self.proxy.redacted_url(),
        }
    }
}

/// Configuration for the client & browser Egress Guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressGuardConfig {
    #[serde(default)]
    pub mode: EgressGuardMode,
    #[serde(default = "default_probe_ttl_secs")]
    pub probe_ttl_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_url_override: Option<String>,
    #[serde(default)]
    pub enforce_on_loopback_targets: bool,
}

fn default_probe_ttl_secs() -> u64 {
    DEFAULT_EGRESS_PROBE_TTL_SECS
}

impl Default for EgressGuardConfig {
    fn default() -> Self {
        Self {
            mode: EgressGuardMode::ResidentialSensitive,
            probe_ttl_secs: DEFAULT_EGRESS_PROBE_TTL_SECS,
            probe_url_override: None,
            enforce_on_loopback_targets: false,
        }
    }
}

/// Classification of the detected external network exit IP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressIpKind {
    /// Verified consumer / household broadband or mobile carrier ASN.
    Residential,
    /// Known cloud, hosting, VPS, CDN, or datacenter transit ASN (e.g. Fastly, Cloudflare, AWS).
    Datacenter,
    /// RFC1918, loopback, CGNAT, or link-local non-public address.
    LoopbackOrPrivate,
    /// Probe failed, timed out, or returned incomplete ASN/ISP metadata (treated as fail-closed).
    Unverified,
}

impl EgressIpKind {
    pub fn is_residential(&self) -> bool {
        matches!(self, Self::Residential)
    }

    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Residential => "家庭宽带住宅 IP",
            Self::Datacenter => "机房/云厂商 IP",
            Self::LoopbackOrPrivate => "本地/内网地址",
            Self::Unverified => "未验证/探测失败",
        }
    }

    pub fn label_en(&self) -> &'static str {
        match self {
            Self::Residential => "Residential Broadband",
            Self::Datacenter => "Datacenter / Cloud ASN",
            Self::LoopbackOrPrivate => "Loopback / Private IP",
            Self::Unverified => "Unverified / Probe Failed",
        }
    }
}

/// Immutable result of probing the active network exit IP and ASN/ISP metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressProbeSnapshot {
    pub kind: EgressIpKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_hosting_hint: Option<bool>,
    pub provider: String,
    pub via_proxy: String,
    pub probed_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl EgressProbeSnapshot {
    pub fn unverified_error(
        provider: impl Into<String>,
        via_proxy: impl Into<String>,
        err: impl Into<String>,
    ) -> Self {
        Self {
            kind: EgressIpKind::Unverified,
            ip: None,
            asn: None,
            org: None,
            isp: None,
            country: None,
            region: None,
            city: None,
            is_hosting_hint: None,
            provider: provider.into(),
            via_proxy: via_proxy.into(),
            probed_at_ms: chrono::Utc::now().timestamp_millis(),
            error: Some(err.into()),
        }
    }

    pub fn is_residential(&self) -> bool {
        self.kind.is_residential()
    }

    pub fn identity_display(&self) -> String {
        let ip_part = self.ip.as_deref().unwrap_or("unknown-ip");
        let asn_org = match (self.asn.as_deref(), self.org.as_deref().or(self.isp.as_deref())) {
            (Some(a), Some(o)) if o.contains(a) => o.to_string(),
            (Some(a), Some(o)) => format!("{a} {o}"),
            (Some(a), None) => a.to_string(),
            (None, Some(o)) => o.to_string(),
            (None, None) => self
                .error
                .as_deref()
                .unwrap_or("unknown ASN/ISP")
                .to_string(),
        };
        format!("{ip_part} ({asn_org})")
    }

    pub fn format_block_error(&self, operation: &str, mode: EgressGuardMode) -> String {
        let identity = self.identity_display();
        match self.kind {
            EgressIpKind::Datacenter => format!(
                "出口守卫已拦截操作 [{operation}]（Fail-Closed，模式={}）：当前出口 {identity} 属于机房/云厂商网络（via {}），非家庭宽带住宅 IP。请通过设置页、`config.json` 的 `residential_proxy`、`--residential-proxy-url` 或环境变量 `FABUSHI_RESIDENTIAL_PROXY_URL` 配置外部住宅代理（HTTP/SOCKS5）后重试。 / Egress Guard blocked [{operation}] (fail-closed): current exit {identity} is a datacenter ASN, not residential broadband.",
                mode.as_str(),
                self.via_proxy
            ),
            EgressIpKind::Unverified | EgressIpKind::LoopbackOrPrivate => format!(
                "出口守卫已拦截操作 [{operation}]（Fail-Closed，模式={}）：无法确认当前出口为家庭宽带住宅 IP（状态={}，详情={identity}，via {}），绝不降级直连或机房出口。请检查外部住宅代理（HTTP/SOCKS5）连通性后重试。 / Egress Guard blocked [{operation}] (fail-closed): residential broadband exit could not be verified ({identity}).",
                mode.as_str(),
                self.kind.label_zh(),
                self.via_proxy
            ),
            EgressIpKind::Residential => String::new(),
        }
    }
}

/// Cross-process state file (`<app_dir>/egress-guard-state.json`) consumed by `bot-browser` and
/// Desktop Settings UI so CEF pre-navigation checks share the exact live probe & policy state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedEgressGuardState {
    pub schema: u32,
    pub mode: EgressGuardMode,
    pub has_residential_proxy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub residential_proxy_display: Option<String>,
    pub effective_proxy_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_probe: Option<EgressProbeSnapshot>,
    pub updated_at_ms: i64,
}

pub fn write_persisted_egress_state_in_dir(
    dir: &Path,
    state: &PersistedEgressGuardState,
) -> Result<(), std::io::Error> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let target = dir.join(EGRESS_GUARD_STATE_FILENAME);
    let seq = EGRESS_STATE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".egress-guard-state.tmp.{}.{}",
        std::process::id(),
        seq
    ));
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let res = (|| -> Result<(), std::io::Error> {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

pub fn read_persisted_egress_state_in_dir(dir: &Path) -> Option<PersistedEgressGuardState> {
    let raw = fs::read_to_string(dir.join(EGRESS_GUARD_STATE_FILENAME)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Known datacenter, cloud, CDN, VPS, and hosting ASNs (numeric ASN without `AS` prefix).
const KNOWN_DATACENTER_ASNS: &[u32] = &[
    174,    // Cogent Communications
    1299,   // Arelion / Telia Carrier
    2914,   // NTT America Global IP Network
    3257,   // GTT Communications
    3356,   // Level 3 / Lumen Transit
    6939,   // Hurricane Electric
    7203,   // Leaseweb USA
    8068,   // Microsoft Corp
    8075,   // Microsoft Azure
    8100,   // QuadraNet
    9009,   // M247 Europe
    12876,  // Scaleway / Online S.A.S.
    13238,  // Yandex Cloud
    13335,  // Cloudflare, Inc.
    14061,  // DigitalOcean, LLC
    14618,  // Amazon.com / AWS
    15169,  // Google LLC / GCP
    16265,  // Leaseweb Network
    16276,  // OVH SAS
    16509,  // Amazon.com, Inc. (AWS)
    16625,  // Akamai Technologies
    19527,  // Google LLC
    20473,  // The Constant Company / Vultr / Choopa
    20940,  // Akamai International
    21859,  // Zenlayer Inc
    24940,  // Hetzner Online GmbH
    28753,  // Leaseweb Deutschland
    31898,  // Oracle Corporation (OCI)
    36352,  // ColoCrossing
    37963,  // Alibaba (China) Technology
    40021,  // Contabo Inc.
    40509,  // Fly.io
    40676,  // Psychz Networks
    45090,  // Tencent Cloud Computing
    45102,  // Alibaba US Technology (Aliyun)
    46844,  // Sharktech
    47583,  // Hostinger International
    51167,  // Contabo GmbH
    54113,  // Fastly, Inc.
    54825,  // Packet Host / Equinix Metal
    55990,  // Huawei Cloud Service
    60068,  // Datacamp Limited / CDN77
    60781,  // Leaseweb Netherlands
    62567,  // DigitalOcean, LLC
    63949,  // Akamai Connected Cloud / Linode
    132203, // Tencent Building / Tencent Cloud
    132892, // Cloudflare
    136907, // Huawei Cloud
    209242, // Cloudflare London
    213230, // Hetzner Cloud
    394192, // Fastly, Inc. (Muse cloud VM egress)
    396982, // Google Cloud
];

const DATACENTER_ORG_KEYWORDS: &[&str] = &[
    "fastly",
    "cloudflare",
    "amazon",
    "aws",
    "google cloud",
    "google llc",
    "microsoft",
    "azure",
    "digitalocean",
    "hetzner",
    "linode",
    "akamai",
    "ovh",
    "vultr",
    "choopa",
    "the constant company",
    "oracle",
    "alibaba",
    "aliyun",
    "tencent",
    "huawei cloud",
    "datacamp",
    "cdn77",
    "m247",
    "contabo",
    "scaleway",
    "leaseweb",
    "quadranet",
    "colocrossing",
    "psychz",
    "zenlayer",
    "sharktech",
    "hostinger",
    "equinix",
    "fly.io",
    "hurricane electric",
    "datacenter",
    "data center",
    "hosting",
    "cloud computing",
    "vps",
    "serverius",
    "multacom",
    "racknerd",
    "dedipath",
    "kamatera",
    "upcloud",
    "ionos",
];

fn extract_asn_number(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let token = trimmed.split_whitespace().next().unwrap_or(trimmed);
    let digits = token
        .strip_prefix("AS")
        .or_else(|| token.strip_prefix("as"))
        .or_else(|| token.strip_prefix("As"))
        .unwrap_or(token);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn is_public_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || (o[0] == 100 && (o[1] & 0b1100_0000) == 0b0100_0000) // RFC 6598 CGNAT 100.64/10
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))) // RFC 2544 benchmark 198.18/15 (Muse host0!)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_global_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (seg0 & 0xffc0) == 0xfe80) // fe80::/10 link-local
        }
    }
}

/// Pure deterministic classifier mapping `(ip, asn, org, isp, is_hosting_hint)` to [`EgressIpKind`].
pub fn classify_egress_identity(
    ip_raw: Option<&str>,
    asn_raw: Option<&str>,
    org_raw: Option<&str>,
    isp_raw: Option<&str>,
    is_hosting_hint: Option<bool>,
) -> EgressIpKind {
    let Some(ip_str) = ip_raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return EgressIpKind::Unverified;
    };
    let Ok(parsed_ip) = ip_str.parse::<IpAddr>() else {
        return EgressIpKind::Unverified;
    };
    if !is_public_global_ip(parsed_ip) {
        return EgressIpKind::LoopbackOrPrivate;
    }
    if is_hosting_hint == Some(true) {
        return EgressIpKind::Datacenter;
    }

    let asn_num = asn_raw
        .and_then(extract_asn_number)
        .or_else(|| org_raw.and_then(extract_asn_number));

    if let Some(num) = asn_num
        && KNOWN_DATACENTER_ASNS.contains(&num)
    {
        return EgressIpKind::Datacenter;
    }

    let combined = format!(
        "{} {} {}",
        asn_raw.unwrap_or(""),
        org_raw.unwrap_or(""),
        isp_raw.unwrap_or("")
    )
    .to_ascii_lowercase();

    if combined.trim().is_empty() {
        // Fail-closed when provider returns an IP without any ASN or ISP attribution.
        return EgressIpKind::Unverified;
    }

    if DATACENTER_ORG_KEYWORDS
        .iter()
        .any(|kw| combined.contains(kw))
    {
        return EgressIpKind::Datacenter;
    }

    EgressIpKind::Residential
}

/// Parses a JSON payload from `ipinfo.io/json`, `ipwho.is`, or `ipapi.co/json/` into an
/// [`EgressProbeSnapshot`].
pub fn parse_egress_probe_json(
    provider: &str,
    via_proxy: &str,
    raw_json: &str,
) -> Result<EgressProbeSnapshot, String> {
    let val: Value =
        serde_json::from_str(raw_json.trim()).map_err(|e| format!("Invalid probe JSON: {e}"))?;

    if val.get("success").and_then(Value::as_bool) == Some(false) {
        let msg = val
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("probe provider reported success=false");
        return Err(msg.to_string());
    }
    if val.get("error").and_then(Value::as_bool) == Some(true) {
        let msg = val
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("probe provider reported error=true");
        return Err(msg.to_string());
    }

    let ip = val
        .get("ip")
        .or_else(|| val.get("query"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let conn_obj = val.get("connection");
    let asn_obj = val.get("asn");

    let mut org = val
        .get("org")
        .and_then(Value::as_str)
        .or_else(|| conn_obj.and_then(|c| c.get("org")).and_then(Value::as_str))
        .or_else(|| asn_obj.and_then(|a| a.get("name")).and_then(Value::as_str))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let isp = val
        .get("isp")
        .and_then(Value::as_str)
        .or_else(|| conn_obj.and_then(|c| c.get("isp")).and_then(Value::as_str))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut asn = val
        .get("asn")
        .and_then(|v| {
            v.as_str()
                .map(|s| s.trim().to_string())
                .or_else(|| v.as_u64().map(|n| format!("AS{n}")))
                .or_else(|| {
                    v.get("asn")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                })
        })
        .or_else(|| {
            conn_obj
                .and_then(|c| c.get("asn"))
                .and_then(|v| {
                    v.as_u64()
                        .map(|n| format!("AS{n}"))
                        .or_else(|| v.as_str().map(|s| s.trim().to_string()))
                })
        })
        .filter(|s| !s.is_empty());

    // `ipinfo.io/json` encodes `"org": "AS394192 Fastly, Inc."` — split ASN prefix cleanly.
    if asn.is_none()
        && let Some(ref o) = org
        && let Some(num) = extract_asn_number(o)
    {
        let code = format!("AS{num}");
        if let Some(rest) = o.strip_prefix(&code).map(str::trim).filter(|s| !s.is_empty()) {
            org = Some(rest.to_string());
        }
        asn = Some(code);
    }

    let is_hosting_hint = val
        .get("hosting")
        .and_then(Value::as_bool)
        .or_else(|| {
            val.get("privacy")
                .and_then(|p| p.get("hosting"))
                .and_then(Value::as_bool)
        })
        .or_else(|| {
            val.get("security")
                .and_then(|s| s.get("hosting"))
                .and_then(Value::as_bool)
        })
        .or_else(|| {
            asn_obj
                .and_then(|a| a.get("type"))
                .and_then(Value::as_str)
                .map(|t| t.eq_ignore_ascii_case("hosting"))
        });

    let country = val
        .get("country")
        .or_else(|| val.get("country_code"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let region = val
        .get("region")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let city = val
        .get("city")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let kind = classify_egress_identity(
        ip.as_deref(),
        asn.as_deref(),
        org.as_deref(),
        isp.as_deref(),
        is_hosting_hint,
    );

    Ok(EgressProbeSnapshot {
        kind,
        ip,
        asn,
        org,
        isp,
        country,
        region,
        city,
        is_hosting_hint,
        provider: provider.to_string(),
        via_proxy: via_proxy.to_string(),
        probed_at_ms: chrono::Utc::now().timestamp_millis(),
        error: None,
    })
}

/// Identifies sensitive client API paths (login, registration, OAuth, passkey, 2FA, card binding,
/// checkout/payments, merchant binding/payouts) that MUST be blocked fail-closed on non-residential IPs.
pub fn classify_sensitive_api_path(method: &Method, raw_path: &str) -> Option<&'static str> {
    let path_only = raw_path
        .split('?')
        .next()
        .unwrap_or(raw_path)
        .trim()
        .to_ascii_lowercase();
    let p = if let Some(idx) = path_only.find("/api/") {
        &path_only[idx..]
    } else {
        path_only.as_str()
    };

    if p == "/api/v1/auth/login" || p == "/api/auth/login" {
        return Some("auth.login");
    }
    if p == "/api/v1/auth/register" || p == "/api/auth/register" {
        return Some("auth.register");
    }
    if p.starts_with("/api/v1/auth/alipay/start")
        || p.starts_with("/api/auth/alipay/login-url")
        || p.starts_with("/api/auth/oauth/start")
    {
        return Some("auth.oauth_start");
    }
    if p.starts_with("/api/v1/auth/phone/") {
        return Some("auth.phone");
    }
    if p.starts_with("/api/v1/auth/email/") {
        return Some("auth.email");
    }
    if p.starts_with("/api/v1/auth/passkey/")
        || (p == "/api/v1/auth/passkeys" && *method == Method::POST)
    {
        return Some("auth.passkey");
    }
    if p.starts_with("/api/v1/auth/pair/init")
        || p.starts_with("/api/v1/auth/pair/accept")
        || p.starts_with("/api/v1/auth/pair/verify")
    {
        return Some("auth.qr_pair");
    }
    if p.starts_with("/api/v1/auth/2fa/verify") || p.starts_with("/api/v1/auth/2fa/set") {
        return Some("auth.2fa");
    }
    if p == "/api/v1/auth/upgrade-split-key" || p == "/api/v1/auth/change-password" {
        return Some("auth.credentials_update");
    }
    if p.starts_with("/api/v1/billing/checkout/") {
        return Some("billing.checkout");
    }
    if p == "/api/v1/billing/portal" {
        return Some("billing.card_portal");
    }
    if p == "/api/v1/billing/auto-recharge" && matches!(*method, Method::POST | Method::PUT) {
        return Some("billing.auto_recharge");
    }
    if p.contains("/alipay/create") || p.contains("/payment/create") {
        return Some("payment.create_order");
    }
    if p.starts_with("/api/v1/fabushi/apps/payments/orders/") && p.ends_with("/pay") {
        return Some("payment.miniapp_pay");
    }
    if p == "/api/v1/fabushi/merchants/register"
        || (p == "/api/v1/fabushi/merchants/payouts" && *method == Method::POST)
    {
        return Some("payment.merchant_binding");
    }
    if p.starts_with("/api/v1/integrations/")
        && *method == Method::POST
        && (p.ends_with("/oauth/start")
            || p.ends_with("/oauth/complete")
            || p.ends_with("/connect/key")
            || p.ends_with("/connect/external"))
    {
        return Some("integrations.account_bind");
    }
    None
}

pub fn is_loopback_base_url(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    let Some(host) = parsed
        .host_str()
        .map(|h| h.trim_matches(|c| c == '[' || c == ']'))
    else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn generate_ephemeral_token_hex() -> Result<Zeroizing<String>, HttpClientError> {
    let mut raw = Zeroizing::new([0u8; 16]);
    getrandom::getrandom(&mut *raw)
        .map_err(|e| HttpClientError::Proxy(format!("CSPRNG failure for egress bridge: {e}")))?;
    let mut out = String::with_capacity(32);
    for b in raw.iter() {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(Zeroizing::new(out))
}

/// Authenticated `127.0.0.1:0` loopback HTTP/CONNECT proxy bridge forwarding strictly through an
/// external [`ResidentialProxyConfig`] (`HTTP` or `SOCKS5` + optional first-hop transport proxy).
///
/// Never degrades to direct connection or first-hop transport proxy if the residential proxy fails.
pub struct ResidentialEgressBridge {
    spec: ResidentialProxyConfig,
    local_addr: SocketAddr,
    local_user: Zeroizing<String>,
    local_pass: Zeroizing<String>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
    stopped: Arc<AtomicBool>,
}

impl fmt::Debug for ResidentialEgressBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResidentialEgressBridge")
            .field("upstream", &self.spec.redacted_display())
            .field("local_addr", &self.local_addr)
            .field("stopped", &self.is_stopped())
            .finish()
    }
}

impl Drop for ResidentialEgressBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl ResidentialEgressBridge {
    pub fn start_on_handle(
        handle: &Handle,
        spec: ResidentialProxyConfig,
    ) -> Result<Self, HttpClientError> {
        spec.validate()?;
        let _enter = handle.enter();
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| {
            HttpClientError::Proxy(format!(
                "Failed to bind local residential egress bridge: {e}"
            ))
        })?;
        std_listener.set_nonblocking(true).map_err(|e| {
            HttpClientError::Proxy(format!(
                "Failed to set nonblocking on residential egress bridge: {e}"
            ))
        })?;
        let local_addr = std_listener.local_addr().map_err(|e| {
            HttpClientError::Proxy(format!("Failed to read residential bridge addr: {e}"))
        })?;
        let listener = TcpListener::from_std(std_listener).map_err(|e| {
            HttpClientError::Proxy(format!("Failed to wrap tokio residential bridge: {e}"))
        })?;

        let local_user = generate_ephemeral_token_hex()?;
        let local_pass = generate_ephemeral_token_hex()?;
        let expected_basic = Arc::new(Zeroizing::new(format!(
            "{}:{}",
            local_user.as_str(),
            local_pass.as_str()
        )));
        let shared_spec = Arc::new(spec.clone());
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_loop = Arc::clone(&stopped);

        let accept_task = handle.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    acc = listener.accept() => {
                        match acc {
                            Ok((stream, _peer)) => {
                                if stopped_loop.load(Ordering::Acquire) {
                                    break;
                                }
                                let _ = stream.set_nodelay(true);
                                let auth = Arc::clone(&expected_basic);
                                let upstream = Arc::clone(&shared_spec);
                                let mut conn_stop = shutdown_rx.clone();
                                tokio::spawn(async move {
                                    tokio::select! {
                                        _ = handle_bridge_client(stream, &auth, &upstream) => {}
                                        _ = conn_stop.changed() => {}
                                    }
                                });
                            }
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        }
                    }
                }
            }
            stopped_loop.store(true, Ordering::Release);
        });

        Ok(Self {
            spec,
            local_addr,
            local_user,
            local_pass,
            shutdown_tx,
            accept_task: Mutex::new(Some(accept_task)),
            stopped,
        })
    }

    pub fn local_proxy_config(&self) -> ClientProxyConfig {
        ClientProxyConfig {
            proxy_type: ClientProxyType::Http,
            host: "127.0.0.1".to_string(),
            port: self.local_addr.port(),
            username: Some((*self.local_user).clone()),
            password: Some((*self.local_pass).clone()),
            fallback_to_direct: false,
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.accept_task.lock().take() {
            task.abort();
        }
    }
}

async fn open_chained_residential_stream(
    target_host: &str,
    target_port: u16,
    spec: &ResidentialProxyConfig,
) -> Result<TcpStream, HttpClientError> {
    let mut stream = match &spec.via_transport_proxy {
        Some(via) => {
            tokio::time::timeout(
                BRIDGE_IO_TIMEOUT,
                open_tunneled_tcp(&spec.proxy.host, spec.proxy.port, via),
            )
            .await
            .map_err(|_| {
                HttpClientError::Proxy(format!(
                    "First-hop transport proxy {} timed out reaching residential proxy {}",
                    via.redacted_url(),
                    spec.proxy.redacted_url()
                ))
            })??
        }
        None => tokio::time::timeout(
            BRIDGE_IO_TIMEOUT,
            TcpStream::connect((spec.proxy.host.as_str(), spec.proxy.port)),
        )
        .await
        .map_err(|_| {
            HttpClientError::Proxy(format!(
                "Timed out connecting to residential proxy {}",
                spec.proxy.redacted_url()
            ))
        })?
        .map_err(|e| {
            HttpClientError::Proxy(format!(
                "Failed to connect to residential proxy {}: {e}",
                spec.proxy.redacted_url()
            ))
        })?,
    };

    match spec.proxy.proxy_type {
        ClientProxyType::Http => {
            tokio::time::timeout(
                BRIDGE_IO_TIMEOUT,
                handshake_http_connect_over_stream(
                    &mut stream,
                    target_host,
                    target_port,
                    &spec.proxy,
                ),
            )
            .await
            .map_err(|_| {
                HttpClientError::Proxy("Residential HTTP proxy CONNECT timed out".into())
            })??;
        }
        ClientProxyType::Socks5 => {
            tokio::time::timeout(
                BRIDGE_IO_TIMEOUT,
                handshake_socks5_over_stream(&mut stream, target_host, target_port, &spec.proxy),
            )
            .await
            .map_err(|_| {
                HttpClientError::Proxy("Residential SOCKS5 proxy handshake timed out".into())
            })??;
        }
        ClientProxyType::Direct => {
            return Err(HttpClientError::Proxy(
                "Residential proxy cannot use Direct protocol".into(),
            ));
        }
    }

    Ok(stream)
}

fn verify_local_proxy_auth(headers_raw: &str, expected_basic: &str) -> bool {
    for line in headers_raw.lines().skip(1) {
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("proxy-authorization") {
            let trimmed = val.trim();
            let Some(b64) = trimmed
                .strip_prefix("Basic ")
                .or_else(|| trimmed.strip_prefix("basic "))
            else {
                continue;
            };
            if let Ok(decoded) = BASE64_STD.decode(b64.trim())
                && decoded == expected_basic.as_bytes()
            {
                return true;
            }
        }
    }
    false
}

fn parse_connect_authority(target: &str) -> Option<(String, u16)> {
    let trimmed = target.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, port_part) = rest.split_once("]:")?;
        let port = port_part.parse::<u16>().ok().filter(|&p| p > 0)?;
        return Some((host.to_string(), port));
    }
    let (host, port_part) = trimmed.rsplit_once(':')?;
    if host.is_empty() || host.contains(':') {
        return None;
    }
    let port = port_part.parse::<u16>().ok().filter(|&p| p > 0)?;
    Some((host.to_string(), port))
}

async fn handle_bridge_client(
    mut client: TcpStream,
    expected_basic: &str,
    spec: &ResidentialProxyConfig,
) {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if buf.len() >= MAX_BRIDGE_HEADER_BYTES {
            let _ = client
                .write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nConnection: close\r\n\r\n")
                .await;
            return;
        }
        let read_res = tokio::time::timeout(BRIDGE_IO_TIMEOUT, client.read(&mut tmp)).await;
        let Ok(Ok(n)) = read_res else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let Ok(header_str) = std::str::from_utf8(&buf[..header_end]) else {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };

    if !verify_local_proxy_auth(header_str, expected_basic) {
        let _ = client
            .write_all(
                b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"Fabushi Residential Egress\"\r\nConnection: close\r\n\r\n",
            )
            .await;
        return;
    }

    let mut lines = header_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        return;
    };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_connect_authority(target) else {
            let _ = client
                .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
                .await;
            return;
        };
        match open_chained_residential_stream(&host, port, spec).await {
            Ok(mut upstream) => {
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                if header_end < buf.len() && upstream.write_all(&buf[header_end..]).await.is_err() {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            }
            Err(err) => {
                let body = format!("Residential proxy fail-closed: {err}\n");
                let resp = format!(
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = client.write_all(resp.as_bytes()).await;
            }
        }
        return;
    }

    // Forward plain HTTP request (`GET http://host:port/path HTTP/1.1`) through the residential tunnel.
    let Ok(parsed_url) = reqwest::Url::parse(target) else {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };
    if !parsed_url.scheme().eq_ignore_ascii_case("http") {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
            .await;
        return;
    }
    let Some(host) = parsed_url
        .host_str()
        .map(|h| h.trim_matches(|c| c == '[' || c == ']').to_string())
    else {
        return;
    };
    let port = parsed_url.port_or_known_default().unwrap_or(80);
    let mut origin_path = parsed_url.path().to_string();
    if origin_path.is_empty() {
        origin_path.push('/');
    }
    if let Some(q) = parsed_url.query() {
        origin_path.push('?');
        origin_path.push_str(q);
    }

    match open_chained_residential_stream(&host, port, spec).await {
        Ok(mut upstream) => {
            let mut rebuilt = format!("{method} {origin_path} {version}\r\n");
            for line in lines {
                if line.is_empty() {
                    continue;
                }
                if let Some((hname, _)) = line.split_once(':')
                    && (hname.trim().eq_ignore_ascii_case("proxy-authorization")
                        || hname.trim().eq_ignore_ascii_case("proxy-connection")
                        || hname.trim().eq_ignore_ascii_case("connection"))
                {
                    continue;
                }
                rebuilt.push_str(line);
                rebuilt.push_str("\r\n");
            }
            rebuilt.push_str("Connection: close\r\n\r\n");
            if upstream.write_all(rebuilt.as_bytes()).await.is_err() {
                return;
            }
            if header_end < buf.len() && upstream.write_all(&buf[header_end..]).await.is_err() {
                return;
            }
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        }
        Err(err) => {
            let body = format!("Residential proxy fail-closed: {err}\n");
            let resp = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = client.write_all(resp.as_bytes()).await;
        }
    }
}

struct CachedProbeEntry {
    snapshot: EgressProbeSnapshot,
    instant: Instant,
    generation: u64,
}

/// Shared runtime state attached to [`crate::net::http_client::HttpClient`].
pub struct EgressGuardRuntime {
    config: RwLock<EgressGuardConfig>,
    residential_proxy: RwLock<Option<ResidentialProxyConfig>>,
    active_bridge: Mutex<Option<Arc<ResidentialEgressBridge>>>,
    cached_probe: RwLock<Option<CachedProbeEntry>>,
    probe_mutex: tokio::sync::Mutex<()>,
    generation: AtomicU64,
}

impl EgressGuardRuntime {
    pub fn new(
        config: EgressGuardConfig,
        residential_proxy: Option<ResidentialProxyConfig>,
    ) -> Self {
        Self {
            config: RwLock::new(config),
            residential_proxy: RwLock::new(residential_proxy),
            active_bridge: Mutex::new(None),
            cached_probe: RwLock::new(None),
            probe_mutex: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(1),
        }
    }

    pub fn config(&self) -> EgressGuardConfig {
        self.config.read().clone()
    }

    pub fn set_config(&self, next: EgressGuardConfig) {
        *self.config.write() = next;
    }

    pub fn residential_proxy(&self) -> Option<ResidentialProxyConfig> {
        self.residential_proxy.read().clone()
    }

    pub fn invalidate_probe_cache(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        *self.cached_probe.write() = None;
    }

    pub fn latest_probe(&self) -> Option<EgressProbeSnapshot> {
        self.cached_probe.read().as_ref().map(|e| e.snapshot.clone())
    }

    pub fn fresh_cached_probe(&self) -> Option<EgressProbeSnapshot> {
        let ttl = Duration::from_secs(self.config.read().probe_ttl_secs.max(5));
        let cur_gen = self.generation.load(Ordering::SeqCst);
        let guard = self.cached_probe.read();
        let entry = guard.as_ref()?;
        if entry.generation == cur_gen && entry.instant.elapsed() <= ttl {
            Some(entry.snapshot.clone())
        } else {
            None
        }
    }

    /// Starts or rotates the fail-closed loopback bridge for `residential_proxy`, returning the
    /// effective `ClientProxyConfig` that `HttpClient`, `WsTransport`, and `browser-egress-proxy.json`
    /// MUST use. Never falls back to `base_proxy` or direct when `residential_proxy` is configured!
    pub fn rebuild_bridge(
        &self,
        handle: &Handle,
        residential_proxy: Option<ResidentialProxyConfig>,
        base_proxy: Option<&ClientProxyConfig>,
    ) -> Result<Option<ClientProxyConfig>, HttpClientError> {
        self.invalidate_probe_cache();
        let prev = self.active_bridge.lock().take();
        if let Some(old) = prev {
            old.shutdown();
        }
        *self.residential_proxy.write() = residential_proxy.clone();

        match residential_proxy {
            Some(res_cfg) => {
                let bridge = Arc::new(ResidentialEgressBridge::start_on_handle(handle, res_cfg)?);
                let local_cfg = bridge.local_proxy_config();
                *self.active_bridge.lock() = Some(bridge);
                Ok(Some(local_cfg))
            }
            None => Ok(base_proxy.cloned()),
        }
    }

    pub fn effective_proxy_display(&self, base_proxy: Option<&ClientProxyConfig>) -> String {
        if let Some(res) = self.residential_proxy.read().as_ref() {
            return res.redacted_display();
        }
        match base_proxy {
            Some(cfg) => cfg.redacted_url(),
            None => ClientProxyConfig::from_standard_env_with(|k| std::env::var(k).ok())
                .map(|c| format!("env:{}", c.redacted_url()))
                .unwrap_or_else(|| "direct".to_string()),
        }
    }

    pub fn persist_state_best_effort(
        &self,
        base_proxy: Option<&ClientProxyConfig>,
        proxy_error: Option<String>,
    ) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let dir = ClientConfig::get_app_dir();
        let res_disp = self
            .residential_proxy
            .read()
            .as_ref()
            .map(|r| r.redacted_display());
        let state = PersistedEgressGuardState {
            schema: 1,
            mode: self.config.read().mode,
            has_residential_proxy: res_disp.is_some(),
            residential_proxy_display: res_disp,
            effective_proxy_display: self.effective_proxy_display(base_proxy),
            proxy_error,
            latest_probe: self.latest_probe(),
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        let _ = write_persisted_egress_state_in_dir(&dir, &state);
    }

    /// Probes the active exit IP & ASN strictly through `http_client` (never bypassing its proxy).
    pub async fn probe_now(
        &self,
        client: &Client,
        base_proxy: Option<&ClientProxyConfig>,
    ) -> EgressProbeSnapshot {
        let _guard = self.probe_mutex.lock().await;
        if let Some(fresh) = self.fresh_cached_probe() {
            return fresh;
        }

        let start_gen = self.generation.load(Ordering::SeqCst);
        let via_display = self.effective_proxy_display(base_proxy);
        let override_url = self
            .config
            .read()
            .probe_url_override
            .clone()
            .or_else(|| {
                std::env::var("FABUSHI_EGRESS_PROBE_URL")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });

        let endpoints: Vec<(String, String)> = match override_url {
            Some(u) => vec![("custom".to_string(), u)],
            None => DEFAULT_PROBE_ENDPOINTS
                .iter()
                .map(|(p, u)| ((*p).to_string(), (*u).to_string()))
                .collect(),
        };

        let mut last_err = String::from("no probe endpoints configured");
        let mut final_snap: Option<EgressProbeSnapshot> = None;

        for (provider, url) in endpoints {
            let req = client
                .get(&url)
                .timeout(PROBE_HTTP_TIMEOUT)
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::USER_AGENT, "curl/8.7.1");
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    match resp.text().await {
                        Ok(body) if status.is_success() => {
                            match parse_egress_probe_json(&provider, &via_display, &body) {
                                Ok(snap) => {
                                    final_snap = Some(snap);
                                    break;
                                }
                                Err(parse_err) => {
                                    last_err = format!("{provider} parse error: {parse_err}");
                                }
                            }
                        }
                        Ok(body) => {
                            let snippet: String = body.chars().take(120).collect();
                            last_err = format!("{provider} HTTP {}: {snippet}", status.as_u16());
                        }
                        Err(e) => {
                            last_err = format!("{provider} body read error: {e}");
                        }
                    }
                }
                Err(e) => {
                    last_err = format!("{provider} request failed: {e}");
                }
            }
        }

        let snapshot = final_snap.unwrap_or_else(|| {
            EgressProbeSnapshot::unverified_error("egress_probe", &via_display, last_err)
        });

        if self.generation.load(Ordering::SeqCst) == start_gen {
            *self.cached_probe.write() = Some(CachedProbeEntry {
                snapshot: snapshot.clone(),
                instant: Instant::now(),
                generation: start_gen,
            });
            self.persist_state_best_effort(base_proxy, None);
        }

        snapshot
    }

    /// Evaluates whether `(method, path)` against `base_url` is permitted under the active Egress Guard.
    pub async fn ensure_request_allowed(
        &self,
        base_url: &str,
        method: &Method,
        path: &str,
        client: &Client,
        base_proxy: Option<&ClientProxyConfig>,
    ) -> Result<(), HttpClientError> {
        let cfg = self.config();
        if !cfg.mode.is_enabled() {
            return Ok(());
        }
        let has_res_proxy = self.residential_proxy.read().is_some();
        if is_loopback_base_url(base_url) && !cfg.enforce_on_loopback_targets && !has_res_proxy {
            return Ok(());
        }

        let required_op = match cfg.mode {
            EgressGuardMode::Off => return Ok(()),
            EgressGuardMode::ResidentialStrictAll => {
                classify_sensitive_api_path(method, path).unwrap_or("strict_all_traffic")
            }
            EgressGuardMode::ResidentialSensitive => {
                match classify_sensitive_api_path(method, path) {
                    Some(op) => op,
                    None => return Ok(()),
                }
            }
        };

        let snapshot = match self.fresh_cached_probe() {
            Some(s) => s,
            None => self.probe_now(client, base_proxy).await,
        };

        if snapshot.is_residential() {
            Ok(())
        } else {
            Err(HttpClientError::Proxy(
                snapshot.format_block_error(required_op, cfg.mode),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_fastly_cloudflare_aws_as_datacenter_and_spectrum_comcast_as_residential() {
        let fastly_json = r#"{
            "ip": "87.81.226.74",
            "city": "New York City",
            "region": "New York",
            "country": "US",
            "org": "AS394192 Fastly, Inc."
        }"#;
        let snap = parse_egress_probe_json("ipinfo.io", "http://127.0.0.1:18081", fastly_json)
            .expect("parse fastly");
        assert_eq!(snap.kind, EgressIpKind::Datacenter);
        assert_eq!(snap.asn.as_deref(), Some("AS394192"));
        assert_eq!(snap.org.as_deref(), Some("Fastly, Inc."));

        let cf_json = r#"{"ip": "104.28.14.12", "org": "AS13335 Cloudflare, Inc.", "country": "US"}"#;
        let cf_snap = parse_egress_probe_json("ipinfo.io", "direct", cf_json).expect("parse cf");
        assert_eq!(cf_snap.kind, EgressIpKind::Datacenter);

        let spectrum_json = r#"{
            "ip": "71.83.142.19",
            "city": "Los Angeles",
            "region": "California",
            "country": "US",
            "org": "AS20115 Charter Communications Inc"
        }"#;
        let res_snap =
            parse_egress_probe_json("ipinfo.io", "socks5://***@res.example:1080", spectrum_json)
                .expect("parse spectrum");
        assert_eq!(res_snap.kind, EgressIpKind::Residential);
        assert!(res_snap.is_residential());

        let no_org_json = r#"{"ip": "71.83.142.19"}"#;
        let unverified =
            parse_egress_probe_json("ipinfo.io", "direct", no_org_json).expect("parse bare ip");
        assert_eq!(unverified.kind, EgressIpKind::Unverified);

        let loopback_json = r#"{"ip": "127.0.0.1", "org": "AS20115 Charter"}"#;
        let loop_snap =
            parse_egress_probe_json("ipinfo.io", "direct", loopback_json).expect("parse loopback");
        assert_eq!(loop_snap.kind, EgressIpKind::LoopbackOrPrivate);
    }

    #[test]
    fn classifies_sensitive_api_paths_accurately() {
        assert_eq!(
            classify_sensitive_api_path(&Method::POST, "/api/v1/auth/login"),
            Some("auth.login")
        );
        assert_eq!(
            classify_sensitive_api_path(&Method::POST, "/api/v1/auth/register"),
            Some("auth.register")
        );
        assert_eq!(
            classify_sensitive_api_path(&Method::POST, "/api/v1/billing/checkout/subscription"),
            Some("billing.checkout")
        );
        assert_eq!(
            classify_sensitive_api_path(&Method::POST, "/api/v1/billing/portal"),
            Some("billing.card_portal")
        );
        assert_eq!(
            classify_sensitive_api_path(
                &Method::POST,
                "/api/v1/fabushi/apps/payments/orders/ord_mapp_123/pay"
            ),
            Some("payment.miniapp_pay")
        );
        assert_eq!(
            classify_sensitive_api_path(&Method::GET, "/health"),
            None
        );
        assert_eq!(
            classify_sensitive_api_path(&Method::GET, "/api/v1/users/me"),
            None
        );
    }

    #[test]
    fn residential_proxy_config_rejects_direct_and_forces_no_fallback() {
        assert!(ResidentialProxyConfig::from_urls("direct", None).is_err());
        let cfg = ResidentialProxyConfig::from_urls(
            "socks5://alice:secret@res.example.com:1080",
            Some("http://127.0.0.1:18081"),
        )
        .expect("valid chained residential proxy");
        assert!(!cfg.proxy.fallback_to_direct);
        assert!(!cfg.via_transport_proxy.as_ref().unwrap().fallback_to_direct);
        let disp = cfg.redacted_display();
        assert!(disp.contains("socks5://***@res.example.com:1080"));
        assert!(disp.contains("via http://127.0.0.1:18081"));
        assert!(!disp.contains("secret"));
    }
}
