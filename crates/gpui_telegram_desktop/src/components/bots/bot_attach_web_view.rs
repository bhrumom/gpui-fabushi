//! BotAttachWebView: Telegram Mini Apps interactive native GPUI runtime, sheet & AI Co-Pilot.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bot_browser::{BrowserHostFacts, HostFactsCollector};
use fabushi_harness::apps::{
    HostBridgeResponse, HostShellAction, HostedWebBridgeMode, HostedWebOwnershipMode,
    InstallerError, RPC_ERR_APPROVAL_REQUIRED, RPC_ERR_INVALID_REQUEST, RPC_ERR_OFFLINE_UNAVAILABLE,
};
use gpui::{AsyncApp, Bounds, Context, Pixels, RenderImage, WeakEntity, Window};
use gpui_telegram_proto::miniapp_contracts::{
    CloudStorageItem, FAMAP_MANIFEST_SCHEMA_VERSION, MiniAppActionButton, MiniAppActionRequest,
    MiniAppActionResponse, MiniAppCapabilitiesSyncPayload, MiniAppControlMode,
    MiniAppLaunchContext, MiniAppLaunchMode, MiniAppResourceSpec, MiniAppUiSchema,
    MiniAppWebMcpCommand, MiniAppWebMcpResponse, WebMcpToolDescriptor,
};

use super::fapp_host::{
    DesktopFappHost, DesktopFappLaunchSpec, DesktopHostedLaunchPlan, FappRpcDispatchOutcome,
    extract_order_id_from_pay_token, is_fabushi_app_uri, parse_desktop_fapp_uri,
    parse_invoice_url_or_token, set_active_desktop_fapp_host,
};
#[cfg(target_os = "macos")]
use super::macos_wkwebview::{MacOsWkWebView, WkWebViewConfig, WkWebViewEvent};
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::webview_occlusion::NativeWebViewOcclusionDecision;

/// Navigation policy decision for origin-isolated standalone `hostedUrl` MiniApp WebViews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedNavDecision {
    /// Target stays within the MiniApp's `allowed_nav_origins` (or `about:blank`).
    AllowInWebView,
    /// Target is a public HTTP(S) URL outside `allowed_nav_origins` -> open in the system browser.
    OpenExternally(String),
    /// Target uses a non-public, loopback, IMDS, file, javascript, or disallowed internal scheme -> cancel.
    BlockUnsafe,
}

/// Evaluates whether a navigation inside a `hostedUrl` MiniApp pane stays inside
/// `allowed_nav_origins`, opens externally in the system browser, or is blocked outright.
pub fn evaluate_hosted_navigation_policy(
    target_url: &str,
    is_main_frame: bool,
    allowed_nav_origins: &[String],
) -> HostedNavDecision {
    if allowed_nav_origins.is_empty() {
        return HostedNavDecision::AllowInWebView;
    }
    let trimmed = target_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return HostedNavDecision::AllowInWebView;
    }
    // Fail closed for non-public, private-LAN, loopback, IMDS, file:, javascript:, data:, or fabushi-app: URLs.
    if !browser_policy::is_public_http_url(trimmed) {
        return HostedNavDecision::BlockUnsafe;
    }
    if !is_main_frame {
        return HostedNavDecision::AllowInWebView;
    }
    let Some(target_origin) = browser_policy::destination_origin(trimmed) else {
        return HostedNavDecision::BlockUnsafe;
    };
    let in_allowlist = allowed_nav_origins.iter().any(|allowed| {
        browser_policy::destination_origin(allowed.trim())
            .is_some_and(|norm| norm.eq_ignore_ascii_case(&target_origin))
    });
    if in_allowlist {
        HostedNavDecision::AllowInWebView
    } else {
        HostedNavDecision::OpenExternally(trimmed.to_string())
    }
}

/// Returns `true` when `next_url` points to the same base document as `current_url` and only
/// differs in its `#fragment` (e.g. `#tgWebAppData=` refreshing after `/launch`). WebKit treats
/// same-document fragment navigations as in-page hash jumps without reloading the page unless
/// explicitly forced.
pub fn is_same_document_fragment_change(current_url: &str, next_url: &str) -> bool {
    let cur = current_url.trim();
    let next = next_url.trim();
    if cur.is_empty() || next.is_empty() || cur == next {
        return false;
    }
    let cur_base = cur.split('#').next().unwrap_or(cur);
    let next_base = next.split('#').next().unwrap_or(next);
    cur_base == next_base && (cur.contains('#') || next.contains('#'))
}

/// Extracts the Mini App `short_name` from a projected tool name (`miniapp__<short>__<tool>`).
pub fn extract_projected_miniapp_short_name(raw_tool: &str) -> Option<&str> {
    let rest = raw_tool
        .trim()
        .strip_prefix(fabushi_harness::miniapp::PROJECTED_TOOL_PREFIX)?;
    let (short_name, inner) = rest.split_once("__")?;
    let clean_short = short_name.trim();
    if clean_short.is_empty() || inner.trim().is_empty() {
        None
    } else {
        Some(clean_short)
    }
}

/// Formats a raw or projected Mini-App tool identifier (`miniapp__<short>__<tool>`) into a clean
/// human-readable label (e.g. `全球法布施 · fabushi_send_dharma`) for step badges & PiP telemetry.
pub fn format_miniapp_tool_display_label(raw_tool: &str, app_title: Option<&str>) -> String {
    let trimmed = raw_tool.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(rest) = trimmed.strip_prefix(fabushi_harness::miniapp::PROJECTED_TOOL_PREFIX) {
        let (short_name, inner_tool) = match rest.split_once("__") {
            Some((s, t)) if !s.trim().is_empty() && !t.trim().is_empty() => (s.trim(), t.trim()),
            _ => ("", rest.trim()),
        };
        let app_prefix = app_title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(short_name);
        if !app_prefix.is_empty() && !inner_tool.is_empty() {
            return format!("{app_prefix} · {inner_tool}");
        }
        if !inner_tool.is_empty() {
            return inner_tool.to_string();
        }
    }
    trimmed.to_string()
}

/// Builds the JS evaluation snippet invoking `window.__GPUI_WEBMCP__.invoke(...)` for any
/// WebMCP command (`discover`, `call_tool`, `get_state`, `read_resource`, `request_takeover`).
pub fn build_webmcp_invoke_js(cmd: &MiniAppWebMcpCommand) -> String {
    let req_lit = serde_json::to_string(&cmd.request_id).unwrap_or_else(|_| "\"\"".to_string());
    let op_lit = serde_json::to_string(&cmd.operation).unwrap_or_else(|_| "\"\"".to_string());
    let effective_tool = cmd.tool_name.as_deref().or_else(|| {
        (cmd.operation == "read_resource")
            .then(|| cmd.resource_uri.as_deref())
            .flatten()
    });
    let tool_lit = effective_tool
        .and_then(|t| serde_json::to_string(t).ok())
        .unwrap_or_else(|| "null".to_string());
    let mut effective_args = match &cmd.arguments {
        serde_json::Value::Object(map) => serde_json::Value::Object(map.clone()),
        _ => serde_json::json!({}),
    };
    if let Some(uri) = cmd
        .resource_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(obj) = effective_args.as_object_mut() {
            obj.entry("resource_uri".to_string())
                .or_insert_with(|| serde_json::Value::String(uri.to_string()));
        }
    }
    let args_lit = serde_json::to_string(&effective_args).unwrap_or_else(|_| "{}".to_string());
    format!(
        "(function(){{function _post(p){{var s=JSON.stringify(p);try{{if(window.TelegramWebviewProxy&&typeof window.TelegramWebviewProxy.postEvent==='function'){{window.TelegramWebviewProxy.postEvent('webmcp_response',s);return;}}}}catch(_){{}}try{{if(window.webkit&&window.webkit.messageHandlers&&window.webkit.messageHandlers.telegramWebviewProxy&&typeof window.webkit.messageHandlers.telegramWebviewProxy.postMessage==='function'){{window.webkit.messageHandlers.telegramWebviewProxy.postMessage({{eventType:'webmcp_response',eventData:s}});}}}}catch(_){{}}}}try{{if(window.__GPUI_WEBMCP__&&typeof window.__GPUI_WEBMCP__.invoke==='function'){{window.__GPUI_WEBMCP__.invoke({req_lit},{op_lit},{tool_lit},{args_lit});}}else{{_post({{request_id:{req_lit},ok:false,result:{{}},error:'WebMCP runtime not ready on page',tools:[],resources:[],control_mode:'ai_controlling'}});}}}}catch(e){{_post({{request_id:{req_lit},ok:false,result:{{}},error:String(e),tools:[],resources:[],control_mode:'ai_controlling'}});}}}})();"
    )
}

/// Process-local, single-use, short-TTL registry binding a `MiniAppWebMcpCommand.request_id` to
/// host-verified canonical local file paths for zero-copy native `WKWebView` file chooser injection.
/// Host paths are strictly kept in Rust process memory and never serialized to JS or remote wires.
static PENDING_WEBMCP_NATIVE_UPLOAD_PATHS: std::sync::OnceLock<
    parking_lot::Mutex<std::collections::HashMap<String, (Vec<std::path::PathBuf>, std::time::Instant)>>,
> = std::sync::OnceLock::new();

const PENDING_NATIVE_UPLOAD_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const MAX_PENDING_NATIVE_UPLOADS: usize = 64;

fn pending_native_upload_registry() -> &'static parking_lot::Mutex<
    std::collections::HashMap<String, (Vec<std::path::PathBuf>, std::time::Instant)>,
> {
    PENDING_WEBMCP_NATIVE_UPLOAD_PATHS.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

pub(crate) fn register_pending_webmcp_native_upload_paths(
    request_id: &str,
    paths: Vec<std::path::PathBuf>,
) {
    if request_id.trim().is_empty() || paths.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    let mut guard = pending_native_upload_registry().lock();
    guard.retain(|_, (_, exp)| *exp > now);
    if guard.len() >= MAX_PENDING_NATIVE_UPLOADS {
        if let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, (_, exp))| *exp)
            .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
    }
    guard.insert(request_id.to_string(), (paths, now + PENDING_NATIVE_UPLOAD_TTL));
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn take_pending_webmcp_native_upload_paths(
    request_id: &str,
) -> Option<Vec<std::path::PathBuf>> {
    let now = std::time::Instant::now();
    let mut guard = pending_native_upload_registry().lock();
    guard.retain(|_, (_, exp)| *exp > now);
    guard.remove(request_id).map(|(paths, _)| paths)
}

pub(crate) fn clear_pending_webmcp_native_upload_paths(request_id: &str) {
    if request_id.trim().is_empty() {
        return;
    }
    pending_native_upload_registry().lock().remove(request_id);
}

/// Timeout before prolonging active bot webview session (60 seconds).
pub const K_PROLONG_TIMEOUT_SECS: u64 = 60;
/// Timeout before refreshing attach bots list (3600 seconds).
pub const K_REFRESH_BOTS_TIMEOUT_SECS: u64 = 3600;
/// Limit for popular app bots in catalog searches.
pub const K_POPULAR_APP_BOTS_LIMIT: usize = 100;

/// Bitmask for allowed peer types where an attach menu bot can be launched.
pub mod peer_types {
    pub const SAME_BOT: u8 = 0x01;
    pub const BOT: u8 = 0x02;
    pub const USER: u8 = 0x04;
    pub const GROUP: u8 = 0x08;
    pub const BROADCAST: u8 = 0x10;
}

pub fn peer_matches_types(peer_type: u8, allowed_types: u8) -> bool {
    (peer_type & allowed_types) != 0
}

pub fn peer_types_mask_from_strings(peer_types_vec: &[String]) -> u8 {
    if peer_types_vec.is_empty() {
        return peer_types::SAME_BOT
            | peer_types::BOT
            | peer_types::USER
            | peer_types::GROUP
            | peer_types::BROADCAST;
    }
    let mut mask = 0u8;
    for raw in peer_types_vec {
        match raw.trim().to_ascii_lowercase().as_str() {
            "same_bot" | "samebot" => mask |= peer_types::SAME_BOT,
            "bot" | "bots" => mask |= peer_types::BOT,
            "user" | "users" | "private" => mask |= peer_types::USER,
            "group" | "groups" | "chat" | "supergroup" => mask |= peer_types::GROUP,
            "broadcast" | "channel" | "channels" => mask |= peer_types::BROADCAST,
            _ => {}
        }
    }
    if mask == 0 {
        peer_types::SAME_BOT | peer_types::BOT | peer_types::USER | peer_types::GROUP
    } else {
        mask
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachBotEntry {
    pub bot_id: u64,
    pub name: String,
    pub short_name: String,
    pub allowed_peer_types: u8,
    pub in_main_menu: bool,
    pub in_attach_menu: bool,
    pub disclaimer_required: bool,
    pub request_write_access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotWebViewInputTarget {
    WidgetText(String),
    CopilotPrompt,
    CloudKey,
    CloudValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MiniAppPopupButton {
    pub id: String,
    pub btn_type: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MiniAppPopupState {
    pub title: String,
    pub message: String,
    pub buttons: Vec<MiniAppPopupButton>,
}

#[derive(Debug, Clone)]
pub enum BotWebViewPendingAction {
    Close,
    Minimize,
    Reload {
        bot_username: String,
        short_name: String,
        chat_id: Option<i64>,
        custom_url: Option<String>,
    },
    AcceptDisclaimer {
        bot_username: String,
        short_name: String,
        allow_write_access: bool,
    },
    AllowBotSendMessage {
        bot_id: u64,
        bot_username: String,
        app_id: Option<String>,
        app_title: String,
    },
    OpenBotProfile(String),
    OpenMiniAppTos,
    OpenTelegramLink(String),
    OpenCompanionChat {
        companion_chat_id: i64,
        bot_username: String,
    },
    OpenInBrowser {
        path: String,
    },
    UninstallApp {
        bot_username: String,
        short_name: String,
    },
    SendAppAction {
        bot_username: String,
        short_name: String,
        req: MiniAppActionRequest,
    },
    CloudStorageRefresh {
        bot_username: String,
        short_name: String,
    },
    CloudStorageSet {
        bot_username: String,
        short_name: String,
        key: String,
        value: String,
    },
    CloudStorageDelete {
        bot_username: String,
        short_name: String,
        key: String,
    },
    TakeoverMiniApp,
    FinishTakeoverAndResumeAi {
        user_note: Option<String>,
        state_snapshot: Option<serde_json::Value>,
    },
    SwitchToFloatingPip,
    ExpandFromFloatingPip,
    FloatInActiveChat,
    DockToSidePanel,
    SwitchToOnlineMode {
        bot_username: String,
        short_name: String,
        web_url: Option<String>,
    },
    SwitchToOfflineFapp {
        app_id: String,
    },
    InstallAndSwitchOfflineFapp {
        app_id: String,
        version: String,
    },
    WebMcpResponseReady(MiniAppWebMcpResponse),
    FappShellAction(HostShellAction),
    CapabilitiesSynced(MiniAppCapabilitiesSyncPayload),
}

/// Visual host mode for [`BotAttachWebView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MiniAppPresentationMode {
    /// Legacy centered modal sheet with dimmed backdrop.
    #[default]
    ModalSheet,
    /// Embedded full-bleed inside a right-sidebar tab (default when opening a Mini App).
    SidePanel,
    /// Embedded inside a chat-bound draggable floating window.
    FloatingWindow,
}

/// Host power/visibility mode communicated to embedded Mini Apps (`host.visibilityChanged`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MiniAppHostPowerMode {
    /// Visible, unoccluded, and host window is active.
    Active,
    /// Hidden/occluded/window-inactive while a background workflow (AI control, PiP, transfer)
    /// is running: Mini App must pause all canvas/rAF rendering and keep only low-freq logic.
    BackgroundActive,
    /// Hidden/occluded/inactive tab/window-inactive and idle: pause all rAF, timers, and media.
    #[default]
    Suspended,
}

impl MiniAppHostPowerMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::BackgroundActive => "background_active",
            Self::Suspended => "suspended",
        }
    }
}

/// Deduplicated host lifecycle snapshot emitted to Mini Apps strictly on state transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MiniAppHostLifecycleState {
    pub visible: bool,
    pub focused: bool,
    pub window_active: bool,
    pub occluded: bool,
    pub power_mode: MiniAppHostPowerMode,
}

/// Minimum interval between passive (non-forced) GPU IOSurface freeze-frame snapshots so steady-state
/// Mini App animations/interactions never trigger continuous `takeSnapshotWithConfiguration:` readbacks.
pub const MINIAPP_PASSIVE_SNAPSHOT_COOLDOWN: std::time::Duration =
    std::time::Duration::from_secs(12);

/// Single settled post-load delay before capturing an initial freeze-frame warmup snapshot.
pub const MINIAPP_POST_LOAD_SNAPSHOT_DELAY_MS: u64 = 750;

/// Delay before sending a single retry `checkReady()` probe when WebMCP commands are queued on a
/// loaded WebView whose `__gpui_webmcp_page_ready` signal has not arrived yet.
pub const WEBMCP_READY_RECOVERY_REPROBE_MS: u64 = 1_000;

/// Total bounded grace window before force-flushing queued WebMCP commands directly into
/// `window.__GPUI_WEBMCP__.invoke(...)` (which carries its own structured timeout/error path)
/// so commands never stay stranded in `pending_webmcp_queue` until the 30s server RPC timeout.
pub const WEBMCP_READY_RECOVERY_GRACE_MS: u64 = 2_500;

/// Bounded watchdog timeout (seconds) for an online Mini App `WKWebView` initial navigation so
/// unreachable/stalled hosts surface an actionable error card (Retry + Switch to Offline `.fapp`)
/// instead of remaining indefinitely on a blank `#0B0E14` canvas.
pub const MINIAPP_ONLINE_LOAD_WATCHDOG_SECS: u64 = 15;

/// Minimum interval between telemetry-only `CapabilitiesSynced` / local bridge snapshot refreshes
/// when only volatile progress counters or running status text changed (structural tool, resource,
/// origin, error, or mode transitions always sync immediately).
pub const MINIAPP_TELEMETRY_SYNC_THROTTLE: std::time::Duration =
    std::time::Duration::from_secs(6);

fn is_dynamic_telemetry_state_key(key: &str) -> bool {
    matches!(
        key,
        "status_text"
            | "statusText"
            | "running_status"
            | "runningStatus"
            | "verified_bytes_sent"
            | "verifiedBytesSent"
            | "bytes_sent"
            | "bytesSent"
            | "uploaded_bytes"
            | "uploadedBytes"
            | "total_transfer_bytes"
            | "totalTransferBytes"
            | "total_transfer_count"
            | "totalTransferCount"
            | "global_sent_count"
            | "globalSentCount"
            | "global_data_sent_formatted"
            | "globalDataSentFormatted"
            | "current_sending_country"
            | "currentSendingCountry"
            | "current_sending_scripture"
            | "currentSendingScripture"
            | "total_bytes_to_send"
            | "totalBytesToSend"
            | "last_verified_sha256"
            | "lastVerifiedSha256"
            | "loop_count"
            | "loopCount"
            | "recovery_attempts"
            | "recoveryAttempts"
            | "chunks_acked"
            | "chunksAcked"
            | "chant_count"
            | "chantCount"
            | "todayChants"
            | "today_chants"
            | "total_practice_chants"
            | "totalPracticeChants"
            | "loopback_rounds"
            | "loopbackRounds"
            | "field_pulses"
            | "fieldPulses"
            | "progress"
            | "progress_percent"
            | "progressPercent"
            | "elapsed_secs"
            | "elapsedSecs"
            | "duration_secs"
            | "durationSecs"
            | "session_duration_formatted"
            | "online_zen_room_count"
            | "timestamp"
            | "timestamp_ms"
            | "updated_at"
            | "updatedAt"
    )
}

/// Returns a canonicalized copy of a Mini App `state_summary` with volatile high-frequency
/// telemetry counters and running status strings stripped so callers can distinguish structural
/// mode/status/error transitions from periodic progress ticks.
pub(crate) fn strip_dynamic_telemetry_state_fields(
    value: &serde_json::Value,
) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            let mut sorted_keys: Vec<&String> = map
                .keys()
                .filter(|k| !is_dynamic_telemetry_state_key(k.as_str()))
                .collect();
            sorted_keys.sort();
            for k in sorted_keys {
                if let Some(v) = map.get(k) {
                    out.insert(k.clone(), v.clone());
                }
            }
            serde_json::Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Computes a structural fingerprint of a [`MiniAppCapabilitiesSyncPayload`] covering identity,
/// origins, tools, resources, and non-telemetry state fields (ignoring volatile progress counters
/// and dynamic running status text).
pub(crate) fn capabilities_structural_fingerprint(
    payload: &MiniAppCapabilitiesSyncPayload,
) -> Option<String> {
    let stripped_summary = payload
        .state_summary
        .as_ref()
        .map(strip_dynamic_telemetry_state_fields);
    let structural_view = MiniAppCapabilitiesSyncPayload {
        bot_username: payload.bot_username.clone(),
        short_name: payload.short_name.clone(),
        observed_origin: payload.observed_origin.clone(),
        iframe_origin: payload.iframe_origin.clone(),
        tools: payload.tools.clone(),
        resources: payload.resources.clone(),
        state_summary: stripped_summary,
        manifest_version: payload.manifest_version,
    };
    serde_json::to_string(&structural_view).ok()
}

/// Expected native `WKWebView` bridge, host-RPC, and storage-isolation posture for a
/// [`BotAttachWebView`]. Comparing the live attached WebView posture against this contract
/// prevents a bridgeless `hostedUrl` WebView from ever being reused for a bridge-enabled Mini App.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeWebViewPosture {
    pub has_telegram_bridge: bool,
    pub has_fabushi_host_bridge: bool,
    pub is_hosted_url_isolated: bool,
    pub profile_id: Option<String>,
}

/// Pure deterministic gate for whether a macOS `GPUIWKWebView` may accept or become
/// `NSWindow.firstResponder`.
///
/// When `require_user_click` is `true` (all embedded Mini Apps), programmatic JS `.focus()`,
/// async WebKit IPC focus re-claims, and AppKit `Tab` key-view loops are rejected whenever the
/// host GPUI surface owns keyboard focus (`keyboard_focus_granted == false`). Only an explicit
/// user mouse-down inside the WebView bounds (`in_user_mouse_down || is_fresh_user_mouse_down_inside`)
/// may re-grant keyboard focus to the Mini App.
#[inline]
pub const fn should_accept_wkwebview_first_responder(
    alive: bool,
    allow_first_responder: bool,
    passthrough_blocked: bool,
    require_user_click: bool,
    keyboard_focus_granted: bool,
    in_user_mouse_down: bool,
    is_fresh_user_mouse_down_inside: bool,
) -> bool {
    if !alive || !allow_first_responder || passthrough_blocked {
        return false;
    }
    if !require_user_click || keyboard_focus_granted {
        return true;
    }
    in_user_mouse_down || is_fresh_user_mouse_down_inside
}

/// Returns `true` only when a native `WKWebView` surface is requested visible, has no load error,
/// and has non-degenerate canvas bounds (`>= 2.0px` in both axes, matching `sync_bounds`).
#[inline]
pub const fn is_native_surface_effectively_visible(
    visible: bool,
    has_load_error: bool,
    width_px: f32,
    height_px: f32,
) -> bool {
    visible && !has_load_error && width_px >= 2.0 && height_px >= 2.0
}

/// Canonical alias for [`BotWebViewPendingAction`].
pub type BotAttachWebViewAction = BotWebViewPendingAction;

/// Authentic BotAttachWebView component state + full Telegram Desktop Mini App interactive shell.
pub struct BotAttachWebView {
    pub active_bot: Option<AttachBotEntry>,
    pub url: String,
    pub is_open: bool,
    pub is_fullscreen: bool,
    pub theme_params_json: String,
    pub disclaimer_accepted: bool,
    pub last_active_ts: u64,
    pub updated_at: u64,

    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub bot_id: u64,
    pub app_id: Option<String>,
    pub bot_username: String,
    pub companion_chat_id: Option<i64>,
    pub source_chat_id: Option<i64>,
    pub launch_context: Option<MiniAppLaunchContext>,
    pub ui_schema: MiniAppUiSchema,
    pub cloud_storage: Vec<CloudStorageItem>,
    pub active_tab: u8,
    pub menu_open: bool,
    pub confirm_close_open: bool,
    pub write_access_prompt_open: bool,
    pub allows_write_to_pm: bool,
    pub custom_popup: Option<MiniAppPopupState>,
    pub closing_confirmation: bool,
    pub header_color_override: Option<String>,
    pub background_color_override: Option<String>,
    pub server_base_url: String,
    pub is_dirty: bool,
    pub is_loading: bool,
    pub status_toast: Option<String>,
    pub allow_write_access_checked: bool,
    pub copilot_expanded: bool,
    pub copilot_prompt: String,
    pub copilot_last_reply: Option<String>,
    pub focused_input: Option<BotWebViewInputTarget>,
    pub cloud_key_draft: String,
    pub cloud_value_draft: String,
    pub pending_actions: VecDeque<BotWebViewPendingAction>,
    pub external_modal_occluding: bool,
    pub control_mode: MiniAppControlMode,
    pub control_status_text: String,
    pub active_webmcp_tool: Option<String>,
    pub is_floating_pip: bool,
    pub pip_live_preview: bool,
    pub last_webmcp_state_summary: Option<serde_json::Value>,
    pub pending_webmcp_queue: VecDeque<MiniAppWebMcpCommand>,
    pub webmcp_page_ready: bool,
    pub webmcp_discovered_tools: Vec<WebMcpToolDescriptor>,
    pub webmcp_discovered_resources: Vec<MiniAppResourceSpec>,
    pub observed_origin: Option<String>,
    pub iframe_origin: Option<String>,
    pub webmcp_app_ready: bool,
    pub webmcp_iframe_ready: bool,
    pub webmcp_needs_rediscover: bool,
    pub webmcp_ready_probe_sent: bool,
    pub(crate) webmcp_internal_seq: u64,
    pub(crate) last_capabilities_sync_fingerprint: Option<String>,
    pub launching_short_name: String,
    pub account_scope_slug: Option<String>,
    pub last_load_error: Option<String>,
    pub presentation_mode: MiniAppPresentationMode,
    pub drag_passthrough: bool,
    /// True when a disjoint transparent-backdrop popover (such as the bottom-left Account Popover)
    /// is open: native `WKWebView` stays live & visible (no black screen), while `hitTest:` returns
    /// `nil` and `firstResponder` is disabled so clicks cleanly dismiss the popover.
    pub popover_dismiss_passthrough: bool,
    /// Most recently painted window-space viewport bounds of `#miniapp-webview-viewport`.
    pub last_canvas_bounds: Option<Bounds<Pixels>>,
    /// Warm straight-alpha BGRA8 freeze-frame snapshot of the live `WKWebView`, rendered cleanly
    /// whenever an overlapping dimmed modal (e.g. Settings) or internal menu hides the native view.
    pub cached_occlusion_snapshot: Option<Arc<RenderImage>>,
    /// Pixel dimensions `(width, height)` of [`Self::cached_occlusion_snapshot`].
    pub cached_occlusion_snapshot_size: Option<(u32, u32)>,
    /// Marks the warm occlusion snapshot dirty after load, resize, navigation, or user interaction.
    pub snapshot_dirty: bool,
    pub cached_page_text_snapshot: Option<String>,
    pub cached_page_title: Option<String>,
    pub cached_page_url: Option<String>,
    /// Authoritative installed `.fapp` reverse-DNS identifier bound to this container.
    pub active_fapp_id: Option<String>,
    /// `true` when running an installed `.fapp` offline via `fabushi-app://` + `fabushi.host.v1`.
    pub fapp_offline_mode: bool,
    /// Capability-scoped loopback URL (`LocalSceneRuntimeServer`) used when rendering interactive
    /// 3D/WebGL/game `.fapp` packages (`manifest.interactive.is_some()`), keeping `self.url` as the
    /// canonical `fabushi-app://` identity URI.
    pub fapp_loopback_url: Option<String>,
    /// Optional paired online web URL for switching an offline `.fapp` to online mode.
    pub online_fallback_url: Option<String>,
    /// Optional paired `.fapp` package ID when an online Mini App also has an offline `.fapp`.
    pub paired_fapp_app_id: Option<String>,
    /// Optional paired `.fapp` version string for on-demand installation from an online Mini App.
    pub paired_fapp_version: Option<String>,
    /// `true` when `paired_fapp_app_id` is currently installed locally.
    pub paired_fapp_installed: bool,
    /// Shared Layer-1 `.fapp` host backing verified assets and `fabushi.host.v1` JSON-RPC dispatch.
    pub fapp_host: Option<Arc<DesktopFappHost>>,
    /// Latest `fabushi.host.v1` JSON-RPC response dispatched by this view (inspectable in headless tests).
    pub last_fapp_rpc_response: Option<HostBridgeResponse>,
    /// Latest `invoice_closed` / `host.invoiceClosed` payload emitted back to the loaded MiniApp.
    pub last_invoice_closed_event: Option<serde_json::Value>,
    /// Bounded ring buffer of recent `fabushi.host.v1` host events emitted back to this WebView.
    pub last_fapp_host_events: VecDeque<(String, serde_json::Value)>,
    /// Latest `host.stateInvalidated` payload pushed from a Tier-1 Headless WASM mutation.
    pub last_state_invalidation_payload: Option<serde_json::Value>,
    /// Set when the embedded native `WKWebView` claims macOS `firstResponder` via click/focus so
    /// `AppShell` cleanly blurs GPUI inline text inputs (composer/search) without stealing focus back.
    pub pending_native_focus_claim: bool,
    /// `true` when running a standalone `hostedUrl` (third-party website) MiniApp.
    pub hosted_url_mode: bool,
    /// Bridge injection posture (hard default `HostedWebBridgeMode::None` for third-party websites).
    pub bridge_injection: HostedWebBridgeMode,
    /// Human-readable third-party website attribution shown in the Host Origin Chrome Bar tooltip/pill.
    pub hosted_attribution: Option<String>,
    /// Exact allowed top-level navigation origins for `hostedUrl` MiniApps (out-of-origin opens externally).
    pub allowed_nav_origins: Vec<String>,
    /// Isolated per-app identifier used to partition WebView cookies/localStorage (`WKWebsiteDataStore`).
    pub isolated_app_id: Option<String>,
    /// Host-authoritative navigation/origin facts bound to native WebView navigation callbacks.
    pub hosted_host_facts: Option<Arc<HostFactsCollector>>,
    /// Whether the inline attribution tooltip popover on the Host Origin Chrome Bar is expanded.
    pub hosted_attribution_expanded: bool,
    /// Optional direct report callback invoked alongside `FappShellAction("host.reportHostedApp")`.
    pub on_report_hosted_app: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
    /// `true` only while this embedded Mini App (`SidePanel` / `FloatingWindow`) actively owns
    /// keyboard focus after an explicit user click inside its surface. Cleared immediately when the
    /// user clicks back into GPUI (e.g. chat composer) or when occluded/hidden/minimized.
    pub native_keyboard_focused: bool,
    /// Mirrors whether the native surface is currently hidden/parked offscreen (`true` when hidden).
    pub native_surface_hidden: bool,
    /// Mirrors whether the host desktop window is currently active/key (`Window::is_window_active()`).
    pub host_window_active: bool,
    /// When `true` (default-on), open/visible Mini Apps stay in `BackgroundActive` instead of
    /// downgrading to `Suspended` (and avoid WebKit media suspension) while the host window is
    /// inactive or the screen is locked.
    pub keep_awake_when_locked: bool,
    /// Most recent host power mode computed for this Mini App (`Active`, `BackgroundActive`, `Suspended`).
    pub host_power_mode: MiniAppHostPowerMode,
    /// Last lifecycle state dispatched to the Mini App (`host.visibilityChanged`) for zero-churn dedup.
    pub last_emitted_host_lifecycle: Option<MiniAppHostLifecycleState>,
    /// Recorded bridge/isolation posture of the currently attached native `WKWebView`, used to
    /// detect and self-heal any configuration mismatch (e.g., bridgeless vs. CompatReadOnly).
    pub(crate) attached_webview_posture: Option<NativeWebViewPosture>,
    /// Generation fence for the bounded one-shot WebMCP ready-recovery timer.
    pub(crate) webmcp_ready_fallback_gen: u64,
    /// `true` while a bounded one-shot WebMCP ready-recovery timer is armed for the current page.
    pub(crate) webmcp_ready_fallback_armed: bool,
    /// `true` while the native `WKWebView` has a page navigation actively in flight.
    pub native_nav_in_flight: bool,
    /// `true` once the current native `WKWebView` page has completed initial load or signaled ready.
    pub native_initial_load_settled: bool,
    /// Generation fence for the bounded one-shot online load watchdog timer.
    pub(crate) online_load_watchdog_gen: u64,
    /// Stable host-side tab/window ID assigned by `AppShell` (e.g. docked `SidePanelMiniAppTab.instance_id`
    /// or floating window ID). Preserved across in-place reloads so bots can address this exact tab via `tab_id`.
    pub host_tab_id: Option<String>,
    /// `true` while a bounded one-shot online load watchdog timer is armed for the current page.
    pub(crate) online_load_watchdog_armed: bool,
    /// Structural-only fingerprint of the last emitted `CapabilitiesSynced` payload (stripping
    /// high-frequency telemetry counters/status strings) so pure progress ticks can be throttled.
    pub(crate) last_capabilities_structural_fingerprint: Option<String>,
    /// Timestamp of the last emitted `CapabilitiesSynced` payload for telemetry-only throttling.
    pub(crate) last_telemetry_capabilities_sync_at: Option<std::time::Instant>,
    /// Monotonic generation fence bumped on close/reload/relaunch to drop stale async `.fapp` RPCs.
    pub(crate) fapp_rpc_session_gen: u64,
    #[cfg(target_os = "macos")]
    pub(crate) deferred_fapp_rpcs: VecDeque<String>,
    #[cfg(target_os = "macos")]
    pub(crate) macos_webview: Option<MacOsWkWebView>,
    #[cfg(target_os = "macos")]
    pub(crate) bridge_listener_started: bool,
    #[cfg(target_os = "macos")]
    pub(crate) last_snapshot_requested_at: Option<std::time::Instant>,
    #[cfg(target_os = "macos")]
    pub(crate) snapshot_refresh_gen: u64,
    #[cfg(target_os = "macos")]
    pub(crate) last_synced_allow_focus: Option<bool>,
    #[cfg(target_os = "macos")]
    pub(crate) last_synced_drag_passthrough: Option<bool>,
    #[cfg(target_os = "macos")]
    pub(crate) last_synced_popover_passthrough: Option<bool>,
}

impl Drop for BotAttachWebView {
    fn drop(&mut self) {
        if let Some(old) = self.cached_occlusion_snapshot.take() {
            crate::ui::enqueue_evicted_render_image(old);
        }
    }
}

impl BotAttachWebView {
    pub fn new() -> Self {
        let palette = TdesktopThemePalette::default();
        Self {
            active_bot: None,
            url: String::new(),
            is_open: false,
            is_fullscreen: false,
            theme_params_json: Self::build_theme_params_json(&palette),
            disclaimer_accepted: false,
            last_active_ts: 0,
            updated_at: 0,
            palette,
            language_id: "en".to_string(),
            bot_id: 0,
            app_id: None,
            bot_username: String::new(),
            companion_chat_id: None,
            source_chat_id: None,
            launch_context: None,
            ui_schema: MiniAppUiSchema::default(),
            cloud_storage: Vec::new(),
            active_tab: 0,
            menu_open: false,
            confirm_close_open: false,
            write_access_prompt_open: false,
            allows_write_to_pm: false,
            custom_popup: None,
            closing_confirmation: false,
            header_color_override: None,
            background_color_override: None,
            server_base_url: String::new(),
            is_dirty: false,
            is_loading: false,
            status_toast: None,
            allow_write_access_checked: true,
            copilot_expanded: true,
            copilot_prompt: String::new(),
            copilot_last_reply: None,
            focused_input: None,
            cloud_key_draft: String::new(),
            cloud_value_draft: String::new(),
            pending_actions: VecDeque::new(),
            external_modal_occluding: false,
            control_mode: MiniAppControlMode::Idle,
            control_status_text: String::new(),
            active_webmcp_tool: None,
            is_floating_pip: false,
            pip_live_preview: true,
            last_webmcp_state_summary: None,
            pending_webmcp_queue: VecDeque::new(),
            webmcp_page_ready: false,
            webmcp_discovered_tools: Vec::new(),
            webmcp_discovered_resources: Vec::new(),
            observed_origin: None,
            iframe_origin: None,
            webmcp_app_ready: false,
            webmcp_iframe_ready: false,
            webmcp_needs_rediscover: false,
            webmcp_ready_probe_sent: false,
            webmcp_internal_seq: 0,
            last_capabilities_sync_fingerprint: None,
            launching_short_name: String::new(),
            account_scope_slug: None,
            last_load_error: None,
            presentation_mode: MiniAppPresentationMode::ModalSheet,
            drag_passthrough: false,
            popover_dismiss_passthrough: false,
            last_canvas_bounds: None,
            cached_occlusion_snapshot: None,
            cached_occlusion_snapshot_size: None,
            snapshot_dirty: true,
            cached_page_text_snapshot: None,
            cached_page_title: None,
            cached_page_url: None,
            active_fapp_id: None,
            fapp_offline_mode: false,
            fapp_loopback_url: None,
            online_fallback_url: None,
            paired_fapp_app_id: None,
            paired_fapp_version: None,
            paired_fapp_installed: false,
            fapp_host: None,
            last_fapp_rpc_response: None,
            last_invoice_closed_event: None,
            last_fapp_host_events: VecDeque::new(),
            last_state_invalidation_payload: None,
            pending_native_focus_claim: false,
            hosted_url_mode: false,
            bridge_injection: HostedWebBridgeMode::None,
            hosted_attribution: None,
            allowed_nav_origins: Vec::new(),
            isolated_app_id: None,
            hosted_host_facts: None,
            hosted_attribution_expanded: false,
            on_report_hosted_app: None,
            native_keyboard_focused: false,
            native_surface_hidden: false,
            host_window_active: true,
            keep_awake_when_locked: true,
            host_power_mode: MiniAppHostPowerMode::Suspended,
            last_emitted_host_lifecycle: None,
            attached_webview_posture: None,
            webmcp_ready_fallback_gen: 0,
            webmcp_ready_fallback_armed: false,
            native_nav_in_flight: false,
            native_initial_load_settled: false,
            online_load_watchdog_gen: 0,
            host_tab_id: None,
            online_load_watchdog_armed: false,
            last_capabilities_structural_fingerprint: None,
            last_telemetry_capabilities_sync_at: None,
            fapp_rpc_session_gen: 0,
            #[cfg(target_os = "macos")]
            deferred_fapp_rpcs: VecDeque::new(),
            #[cfg(target_os = "macos")]
            macos_webview: None,
            #[cfg(target_os = "macos")]
            bridge_listener_started: false,
            #[cfg(target_os = "macos")]
            last_snapshot_requested_at: None,
            #[cfg(target_os = "macos")]
            snapshot_refresh_gen: 0,
            #[cfg(target_os = "macos")]
            last_synced_allow_focus: None,
            #[cfg(target_os = "macos")]
            last_synced_drag_passthrough: None,
            #[cfg(target_os = "macos")]
            last_synced_popover_passthrough: None,
        }
    }

    fn reset_capabilities_sync_tracking(&mut self) {
        self.last_capabilities_sync_fingerprint = None;
        self.last_capabilities_structural_fingerprint = None;
        self.last_telemetry_capabilities_sync_at = None;
    }

    #[cfg(target_os = "macos")]
    fn sync_fapp_fast_path_to_webview(&self) {
        if let Some(ref wv) = self.macos_webview {
            if self.fapp_offline_mode && !self.hosted_url_mode {
                if let (Some(host), Some(app_id)) =
                    (self.fapp_host.as_ref(), self.bound_fapp_app_id())
                {
                    wv.configure_fapp_fast_path(Some((
                        Arc::clone(host),
                        app_id,
                        self.fapp_rpc_session_gen,
                    )));
                    return;
                }
            }
            wv.configure_fapp_fast_path(None);
        }
    }

    fn bump_fapp_rpc_session_gen(&mut self) {
        self.fapp_rpc_session_gen = self.fapp_rpc_session_gen.wrapping_add(1);
        #[cfg(target_os = "macos")]
        {
            self.deferred_fapp_rpcs.clear();
            self.sync_fapp_fast_path_to_webview();
        }
    }

    pub fn set_account_scope_slug(&mut self, scope_slug: Option<String>) {
        if self.account_scope_slug != scope_slug {
            self.account_scope_slug = scope_slug;
            #[cfg(target_os = "macos")]
            self.destroy_native_webview();
        }
    }

    fn build_theme_params_json(palette: &TdesktopThemePalette) -> String {
        format!(
            "{{\"bg_color\":\"#{:06x}\",\"secondary_bg_color\":\"#{:06x}\",\"text_color\":\"#{:06x}\",\"hint_color\":\"#{:06x}\",\"button_color\":\"#{:06x}\"}}",
            palette.modal_bg & 0xFFFFFF,
            palette.card_bg & 0xFFFFFF,
            palette.text_primary & 0xFFFFFF,
            palette.text_secondary & 0xFFFFFF,
            palette.accent & 0xFFFFFF
        )
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
        self.theme_params_json = Self::build_theme_params_json(&palette);
        if self.should_inject_webview_bridge() {
            let theme_ev = format!("{{\"theme_params\":{}}}", self.theme_params_json);
            self.dispatch_js_event("theme_changed", &theme_ev);
        }
        #[cfg(target_os = "macos")]
        if self.fapp_offline_mode && !self.hosted_url_mode {
            if let Some(ref wv) = self.macos_webview {
                let theme_val: serde_json::Value =
                    serde_json::from_str(&self.theme_params_json).unwrap_or_default();
                wv.dispatch_fabushi_host_event("host.themeChanged", &theme_val);
            }
        }
    }

    /// Pushes a lightweight `host.stateInvalidated` event to an ALREADY-OPEN offline `.fapp`
    /// WebView after Tier-1 Headless WASM mutates shared `AppStorageStore` state.
    ///
    /// Strictly zero-focus-steal: never activates, shows, foregrounds, or focuses the WebView.
    pub fn notify_fapp_state_invalidated(
        &mut self,
        payload: &serde_json::Value,
        state_summary: Option<&serde_json::Value>,
    ) -> bool {
        if !self.fapp_offline_mode || self.hosted_url_mode {
            return false;
        }
        if let Some(summary) = state_summary {
            let prev_bg = self.has_active_background_work();
            self.last_webmcp_state_summary = Some(summary.clone());
            if self.has_active_background_work() != prev_bg {
                self.sync_host_lifecycle_state();
            }
        }
        self.last_state_invalidation_payload = Some(payload.clone());
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            wv.dispatch_fabushi_host_event("host.stateInvalidated", payload);
        }
        true
    }

    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        self.language_id = lang_id.into();
    }

    pub fn set_server_base_url(&mut self, base_url: impl Into<String>) {
        self.server_base_url = base_url.into().trim_end_matches('/').to_string();
    }

    /// Returns `true` when the active Mini App URL targets the offline `fabushi-app://` scheme.
    pub fn is_fapp_offline_uri(&self) -> bool {
        is_fabushi_app_uri(&self.url)
    }

    /// Returns `true` iff this WebView container is permitted to inject host/Telegram JS bridges
    /// or append `#tgWebAppData=...`. Third-party `hostedUrl` apps with `HostedWebBridgeMode::None`
    /// ALWAYS return `false`.
    pub fn should_inject_webview_bridge(&self) -> bool {
        self.bridge_injection != HostedWebBridgeMode::None
    }

    /// Returns the deterministic per-`app_id` isolated WebView storage profile ID when isolation is active.
    pub fn isolated_storage_profile_id(&self) -> Option<String> {
        let app_id = self
            .isolated_app_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let scope = self
            .account_scope_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        Some(format!("acct:{scope}:isolated-app:{app_id}"))
    }

    /// Computes the exact native `WKWebView` bridge, host-RPC, and storage-isolation posture
    /// required for the current Mini App state.
    pub fn desired_native_webview_posture(&self) -> NativeWebViewPosture {
        if self.hosted_url_mode || !self.should_inject_webview_bridge() {
            let app_key = self
                .isolated_app_id
                .as_deref()
                .or(self.app_id.as_deref())
                .unwrap_or("hosted-web")
                .trim();
            let scope = self
                .account_scope_slug
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            let profile_id = (!app_key.is_empty())
                .then(|| format!("acct:{scope}:hosted-app:{app_key}"));
            NativeWebViewPosture {
                has_telegram_bridge: self.should_inject_webview_bridge(),
                has_fabushi_host_bridge: false,
                is_hosted_url_isolated: true,
                profile_id,
            }
        } else {
            let profile_id = self
                .isolated_storage_profile_id()
                .or_else(|| {
                    self.account_scope_slug.as_deref().map(|slug| {
                        let bot_key = if self.bot_username.trim().is_empty() {
                            self.bot_id.to_string()
                        } else {
                            self.bot_username.trim().to_string()
                        };
                        format!("acct:{slug}:miniapp:{bot_key}")
                    })
                })
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            NativeWebViewPosture {
                has_telegram_bridge: true,
                has_fabushi_host_bridge: true,
                is_hosted_url_isolated: false,
                profile_id,
            }
        }
    }

    /// Returns the actual posture of the currently attached native `WKWebView`, if any.
    pub fn attached_native_webview_posture(&self) -> Option<NativeWebViewPosture> {
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            return Some(NativeWebViewPosture {
                has_telegram_bridge: wv.has_telegram_bridge(),
                has_fabushi_host_bridge: wv.has_fabushi_host_bridge(),
                is_hosted_url_isolated: wv.is_hosted_url_isolated(),
                profile_id: wv.profile_id().map(str::to_string),
            });
        }
        self.attached_webview_posture.clone()
    }

    /// Returns `true` when an attached native WebView exists whose bridge/isolation posture no
    /// longer matches [`Self::desired_native_webview_posture`] (for example, a bridgeless
    /// `hostedUrl` WebView when `CompatReadOnly` / `.fapp` bridge injection is now required).
    pub fn has_native_webview_posture_mismatch(&self) -> bool {
        let Some(attached) = self.attached_native_webview_posture() else {
            return false;
        };
        attached != self.desired_native_webview_posture()
    }

    /// Verifies any existing native WebView against [`Self::desired_native_webview_posture`] and
    /// tears down a mismatched instance (resetting WebMCP readiness so the next sync recreates it
    /// with the exact required bridge and storage profile). Returns `true` if torn down.
    pub fn ensure_native_webview_posture_matches(&mut self) -> bool {
        if !self.has_native_webview_posture_mismatch() {
            return false;
        }
        let attached = self.attached_native_webview_posture();
        let desired = self.desired_native_webview_posture();
        eprintln!(
            "[webmcp] WARN: Destroying mismatched native WKWebView posture (bot={}, short={}): attached={:?}, desired={:?}",
            self.bot_username,
            self.current_short_name(),
            attached,
            desired
        );
        self.destroy_native_webview();
        self.webmcp_page_ready = false;
        self.webmcp_iframe_ready = false;
        self.webmcp_ready_probe_sent = false;
        self.webmcp_app_ready = false;
        self.reset_capabilities_sync_tracking();
        true
    }

    /// Returns `true` only once launch metadata & bridge posture are settled so `sync_native_webview`
    /// never instantiates a premature bridgeless `WKWebView` while `/launch` is still in flight.
    pub fn should_attach_native_webview(&self) -> bool {
        self.should_load_native_webview_url()
    }

    /// Returns `true` when queued WebMCP commands are waiting on a loaded, bridge-enabled WebView
    /// whose `__gpui_webmcp_page_ready` handshake has not arrived yet (eligible for bounded recovery).
    pub fn should_force_flush_unready_webmcp_queue(&self) -> bool {
        !self.pending_webmcp_queue.is_empty()
            && !self.webmcp_page_ready
            && !self.is_loading
            && self.last_load_error.is_none()
            && self.should_inject_webview_bridge()
    }

    /// Returns the host-authoritative current origin for the Origin Chrome Bar (bound exclusively
    /// to native host navigation callbacks / `HostFactsCollector`, never to page-controlled JS).
    pub fn authoritative_hosted_origin(&self) -> Option<String> {
        self.hosted_host_facts
            .as_ref()
            .and_then(|c| c.current_origin())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| browser_policy::destination_origin(&self.url))
    }

    /// Returns the host-authoritative current URL for opening in an external system browser.
    pub fn authoritative_hosted_url(&self) -> String {
        if let Some(ref collector) = self.hosted_host_facts {
            let snap = collector.snapshot();
            let cur = snap.current_url.trim();
            if browser_policy::is_public_http_url(cur) {
                return cur.to_string();
            }
        }
        self.url.clone()
    }

    /// Returns a snapshot of the host-authoritative [`BrowserHostFacts`] for this `hostedUrl` WebView.
    pub fn hosted_browser_host_facts(&self) -> Option<BrowserHostFacts> {
        self.hosted_host_facts.as_ref().map(|c| c.snapshot())
    }

    /// Updates host-authoritative navigation state from native WebView navigation events.
    pub fn update_authoritative_hosted_navigation(&mut self, url: &str, title: Option<&str>) {
        let trimmed = url.trim();
        if trimmed.is_empty() || !browser_policy::is_public_http_url(trimmed) {
            return;
        }
        let origin = browser_policy::destination_origin(trimmed).unwrap_or_default();
        if let Some(ref collector) = self.hosted_host_facts {
            collector.record_navigation_observation("navigation", origin, trimmed, title);
        }
        if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
            self.cached_page_title = Some(t.chars().take(240).collect());
        }
        self.cached_page_url = Some(trimmed.chars().take(1024).collect());
    }

    /// Records a blocked or externally-redirected out-of-origin navigation in [`HostFactsCollector`].
    pub fn record_blocked_hosted_navigation(&mut self, attempted_url: &str, reason: &str) {
        if let Some(ref collector) = self.hosted_host_facts {
            let origin = browser_policy::destination_origin(attempted_url);
            collector.record_blocked_origin(
                attempted_url,
                origin,
                "HOSTED_NAV_OUT_OF_ORIGIN",
                reason,
            );
        }
    }

    /// Invokes the configured report callback (if any) and emits a host shell action to report
    /// the active `hostedUrl` MiniApp.
    pub fn trigger_report_hosted_app(&mut self) {
        let app_id = self
            .isolated_app_id
            .clone()
            .or_else(|| self.app_id.clone())
            .unwrap_or_default();
        let origin = self
            .authoritative_hosted_origin()
            .unwrap_or_else(|| self.url.clone());
        let url = self.authoritative_hosted_url();
        let title = self.ui_schema.title.clone();
        if let Some(ref cb) = self.on_report_hosted_app {
            cb(&app_id, &origin);
        }
        self.pending_actions
            .push_back(BotWebViewPendingAction::FappShellAction(HostShellAction {
                app_id,
                method: "host.reportHostedApp".to_string(),
                payload: serde_json::json!({
                    "origin": origin,
                    "url": url,
                    "title": title,
                }),
            }));
    }

    /// Loads a standalone `hostedUrl` (third-party website) MiniApp from a validated
    /// [`DesktopHostedLaunchPlan`] with strict storage isolation, origin allowlisting,
    /// non-spoofable `BrowserHostFacts` tracking, and zero bridge injection by default.
    pub fn load_hosted_url_plan(&mut self, plan: &DesktopHostedLaunchPlan) {
        let ts = now_unix_secs();
        self.reset_for_new_launch();
        self.hosted_url_mode = true;
        // Defense-in-depth: third-party directory sites NEVER receive host JS bridge injection.
        self.bridge_injection = if plan.ownership_mode == HostedWebOwnershipMode::ThirdPartyDirectory {
            HostedWebBridgeMode::None
        } else {
            plan.bridge_injection
        };
        self.hosted_attribution = Some(plan.attribution_text.clone());
        self.allowed_nav_origins = plan.allowed_nav_origins.clone();
        self.isolated_app_id = Some(plan.app_id.clone());
        self.app_id = Some(plan.app_id.clone());
        self.launching_short_name = plan.slug.clone();
        self.url = plan.launch_url.clone();
        self.ui_schema = MiniAppUiSchema {
            title: plan.title.clone(),
            subtitle: plan.canonical_origin.clone(),
            ..MiniAppUiSchema::default()
        };
        self.header_color_override = plan.theme_color.clone();
        let collector = Arc::new(HostFactsCollector::new(
            format!("hosted-miniapp:{}", plan.app_id),
            format!("webview:{}", plan.app_id),
        ));
        collector.record_navigation_observation(
            "launch",
            &plan.canonical_origin,
            &plan.launch_url,
            Some(&plan.title),
        );
        self.hosted_host_facts = Some(collector);
        self.cached_page_title = Some(plan.title.clone());
        self.cached_page_url = Some(plan.launch_url.clone());
        self.disclaimer_accepted = true;
        self.is_open = true;
        self.is_loading = false;
        self.native_nav_in_flight = true;
        self.native_initial_load_settled = false;
        self.online_load_watchdog_armed = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        self.last_load_error = None;
        self.status_toast = None;
        self.last_active_ts = ts;
        self.updated_at = ts;
        self.ensure_native_webview_posture_matches();
    }

    /// Explicitly binds a companion `bot_id` (e.g. `@fabushi_bot`'s server DB user ID) onto this
    /// offline `.fapp` WebView container so online->offline transitions retain bot identity.
    pub fn set_fapp_companion_bot_id(&mut self, bot_id: i64) {
        if bot_id <= 0 {
            return;
        }
        let bid = bot_id as u64;
        self.bot_id = bid;
        if let Some(ref mut entry) = self.active_bot {
            entry.bot_id = bid;
        }
    }

    /// Returns the host-authoritative `fabushi-app://<app_id>` origin when this WebView is running
    /// a verified installed `.fapp` offline, preventing guest JS from spoofing or clearing origin.
    pub fn authoritative_fapp_origin(&self) -> Option<String> {
        if !self.fapp_offline_mode {
            return None;
        }
        self.active_fapp_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| format!("{}://{id}", fabushi_harness::apps::FABUSHI_APP_URI_SCHEME))
    }

    /// Launches a verified installed `.fapp` offline via `fabushi-app://<app_id>/<web_index>`
    /// (on macOS `WKWebView` via `WKURLSchemeHandler`) and/or L1 `MiniAppUiSchema` (on Linux/Windows/headless).
    pub fn load_fapp_offline(
        &mut self,
        host: Arc<DesktopFappHost>,
        app_id: &str,
    ) -> Result<DesktopFappLaunchSpec, InstallerError> {
        let spec = host.prepare_offline_launch(app_id)?;
        set_active_desktop_fapp_host(Some(Arc::clone(&host)));
        let same_app_transition = self
            .paired_fapp_app_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&spec.app_id))
            || self
                .active_fapp_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&spec.app_id))
            || self
                .app_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&spec.app_id))
            || (!spec.compat_bot_username.trim().is_empty()
                && self
                    .bot_username
                    .trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(spec.compat_bot_username.trim().trim_start_matches('@')));
        let preserved_bot_id = if same_app_transition && self.bot_id > 0 {
            self.bot_id
        } else {
            0
        };
        let entry = AttachBotEntry {
            bot_id: preserved_bot_id,
            name: spec.name.clone(),
            short_name: spec.compat_short_name.clone(),
            allowed_peer_types: peer_types::SAME_BOT
                | peer_types::BOT
                | peer_types::USER
                | peer_types::GROUP
                | peer_types::BROADCAST,
            in_main_menu: true,
            in_attach_menu: true,
            disclaimer_required: false,
            request_write_access: false,
        };
        self.reset_for_new_launch();
        self.app_id = Some(spec.app_id.clone());
        self.active_fapp_id = Some(spec.app_id.clone());
        self.isolated_app_id = Some(spec.app_id.clone());
        self.fapp_offline_mode = true;
        self.fapp_loopback_url = spec.interactive_loopback_url.clone();
        self.online_fallback_url = spec.fallback_web_url.clone();
        self.paired_fapp_app_id = Some(spec.app_id.clone());
        self.paired_fapp_version = Some(spec.version.clone());
        self.paired_fapp_installed = true;
        self.hosted_url_mode = false;
        self.bridge_injection = HostedWebBridgeMode::CompatReadOnly;
        self.fapp_host = Some(host);
        self.bot_username = spec.compat_bot_username.clone();
        self.launching_short_name = spec.compat_short_name.clone();
        self.ui_schema = spec.ui_schema.clone();
        self.webmcp_discovered_tools = spec
            .ai_tools
            .iter()
            .map(|t| WebMcpToolDescriptor {
                name: t.name.clone(),
                description: t.description.clone(),
                input_schema: t.input_schema.clone(),
                read_only: t.risk_level.eq_ignore_ascii_case("low") && !t.requires_approval,
                ..Default::default()
            })
            .collect();
        self.observed_origin = self.authoritative_fapp_origin();
        self.iframe_origin = None;
        self.webmcp_page_ready = false;
        self.webmcp_iframe_ready = false;
        self.webmcp_app_ready = false;
        self.webmcp_needs_rediscover = true;
        self.webmcp_ready_probe_sent = false;
        self.launch(entry, spec.entry_uri.clone());
        self.disclaimer_accepted = true;
        self.is_loading = false;
        self.native_nav_in_flight = false;
        self.native_initial_load_settled = false;
        self.online_load_watchdog_armed = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        self.status_toast = None;
        self.ensure_native_webview_posture_matches();
        Ok(spec)
    }

    fn bound_fapp_app_id(&self) -> Option<String> {
        self.active_fapp_id
            .clone()
            .or_else(|| parse_desktop_fapp_uri(&self.url).ok().map(|(id, _)| id))
    }

    /// Applies the completed [`FappRpcDispatchOutcome`] on the GPUI main thread without re-parsing
    /// `request_json` or re-serializing the response payload.
    fn apply_fapp_rpc_dispatch_outcome(
        &mut self,
        app_id: &str,
        outcome: FappRpcDispatchOutcome,
    ) {
        let FappRpcDispatchOutcome {
            response_json,
            response,
            method,
            request_params,
            shell_actions,
        } = outcome;
        let mut deferred_to_native_modal = false;
        if response.ok {
            for action in shell_actions {
                if action.app_id == app_id {
                    self.apply_fapp_shell_action(action);
                }
            }
            if let Some(m) = method.as_deref() {
                if m.starts_with("ai.") {
                    self.sync_webmcp_tools_after_fapp_rpc(
                        app_id,
                        m,
                        request_params.as_ref(),
                        &response,
                    );
                } else if m.starts_with("auth.") || m.starts_with("payments.") {
                    self.emit_post_rpc_auth_payment_events(app_id, m, &response);
                }
            }
        } else {
            deferred_to_native_modal = self.maybe_enqueue_auth_payment_modal_action(
                app_id,
                request_params.as_ref(),
                &response,
            );
        }
        self.last_fapp_rpc_response = Some(response);

        #[cfg(target_os = "macos")]
        if !deferred_to_native_modal && !response_json.is_empty() {
            if let Some(ref wv) = self.macos_webview {
                wv.dispatch_fabushi_host_response(&response_json);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (deferred_to_native_modal, response_json);
    }

    /// Zero-blocking async dispatch for incoming `fabushi.host.v1` JSON-RPC requests from live
    /// WebView bridge events: offloads JSON parsing, Tokio I/O (`net.udp.*`, `net.fetch`,
    /// `storage.*`, `ai.*`), app-isolated shell action draining, and response serialization to
    /// `DesktopFappHost`'s Tokio runtime and delivers the completed outcome back via `cx.spawn`.
    pub fn spawn_fabushi_host_rpc_async(
        &mut self,
        request_json: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(app_id) = self.bound_fapp_app_id() else {
            let err = HostBridgeResponse::err(
                "unbound",
                RPC_ERR_INVALID_REQUEST,
                "INVALID_REQUEST",
                "no active installed .fapp bound to this WebView container",
                None,
            );
            self.deliver_fapp_rpc_response(err);
            return false;
        };
        let Some(host) = self.fapp_host.clone() else {
            let err = HostBridgeResponse::err(
                "no_host",
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                "DesktopFappHost is not attached to this WebView",
                None,
            );
            self.deliver_fapp_rpc_response(err);
            return false;
        };

        let expected_gen = self.fapp_rpc_session_gen;
        let rx = host.spawn_bridge_rpc_bound(app_id.clone(), request_json);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let Ok(outcome) = rx.await else {
                return;
            };
            let _ = weak.update(app, |this, cx| {
                if this.fapp_rpc_session_gen != expected_gen
                    || !this.fapp_offline_mode
                    || this.hosted_url_mode
                    || this.bound_fapp_app_id().as_deref() != Some(app_id.as_str())
                {
                    return;
                }
                let before_fp = this.chrome_notify_fingerprint();
                let before_actions = this.pending_actions.len();
                this.apply_fapp_rpc_dispatch_outcome(&app_id, outcome);
                if this.chrome_notify_fingerprint() != before_fp
                    || this.pending_actions.len() != before_actions
                    || !this.pending_actions.is_empty()
                {
                    cx.notify();
                }
            });
        })
        .detach();
        false
    }

    /// Dispatches an incoming `fabushi.host.v1` JSON-RPC request against the attached
    /// [`DesktopFappHost`], binding the authoritative `active_fapp_id`, applying shell UI effects,
    /// and returning the JSON-RPC response (also delivered back to macOS `WKWebView` when attached).
    pub fn handle_fabushi_host_rpc_json(&mut self, request_json: &str) -> HostBridgeResponse {
        let Some(app_id) = self.bound_fapp_app_id() else {
            let err = HostBridgeResponse::err(
                "unbound",
                RPC_ERR_INVALID_REQUEST,
                "INVALID_REQUEST",
                "no active installed .fapp bound to this WebView container",
                None,
            );
            self.last_fapp_rpc_response = Some(err.clone());
            return err;
        };
        let Some(host) = self.fapp_host.clone() else {
            let err = HostBridgeResponse::err(
                "no_host",
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                "DesktopFappHost is not attached to this WebView",
                None,
            );
            self.last_fapp_rpc_response = Some(err.clone());
            return err;
        };

        let outcome = super::fapp_host::run_fapp_async(
            host.dispatch_bridge_rpc_bound_with_outcome(&app_id, request_json),
        );
        let resp = outcome.response.clone();
        self.apply_fapp_rpc_dispatch_outcome(&app_id, outcome);
        resp
    }

    /// Delivers a deferred `fabushi.host.v1` JSON-RPC response (e.g. after the user confirms or
    /// cancels the Native Auth Scope Consent modal or Native Payment Sheet) back to the WebView.
    pub fn deliver_fapp_rpc_response(&mut self, resp: HostBridgeResponse) {
        self.last_fapp_rpc_response = Some(resp.clone());
        if !self.should_inject_webview_bridge() {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            if let Ok(resp_json) = serde_json::to_string(&resp) {
                wv.dispatch_fabushi_host_response(&resp_json);
            }
        }
    }

    /// Emits a `fabushi.host.v1` host event into the attached WebView and records it in
    /// [`Self::last_fapp_host_events`] for deterministic inspection.
    pub fn emit_fapp_host_event(&mut self, event_name: &str, payload: &serde_json::Value) {
        if !self.should_inject_webview_bridge() {
            return;
        }
        if self.last_fapp_host_events.len() >= 16 {
            self.last_fapp_host_events.pop_front();
        }
        self.last_fapp_host_events
            .push_back((event_name.to_string(), payload.clone()));
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            wv.dispatch_fabushi_host_event(event_name, payload);
        }
    }

    /// Emits both Telegram WebApp compat `invoice_closed` and `fabushi.host.v1` `host.invoiceClosed`
    /// back into the MiniApp WebView when the Native Payment Sheet settles, fails, or is cancelled.
    pub fn emit_invoice_closed(
        &mut self,
        raw_url: Option<&str>,
        order_id: Option<&str>,
        status: &str,
        rail: Option<&str>,
        receipt_id: Option<&str>,
    ) {
        let mut tg_obj = serde_json::Map::new();
        tg_obj.insert("status".to_string(), serde_json::json!(status));
        if let Some(u) = raw_url.map(str::trim).filter(|s| !s.is_empty()) {
            tg_obj.insert("url".to_string(), serde_json::json!(u));
            tg_obj.insert("slug".to_string(), serde_json::json!(u));
        }
        if let Some(oid) = order_id.map(str::trim).filter(|s| !s.is_empty()) {
            tg_obj.insert("order_id".to_string(), serde_json::json!(oid));
        }
        if let Some(r) = rail.map(str::trim).filter(|s| !s.is_empty()) {
            tg_obj.insert("rail".to_string(), serde_json::json!(r));
        }
        if let Some(rcpt) = receipt_id.map(str::trim).filter(|s| !s.is_empty()) {
            tg_obj.insert("receipt_id".to_string(), serde_json::json!(rcpt));
        }
        let tg_payload = serde_json::Value::Object(tg_obj);
        self.dispatch_js_event("invoice_closed", &tg_payload.to_string());

        let mut host_obj = serde_json::Map::new();
        host_obj.insert("status".to_string(), serde_json::json!(status));
        if let Some(u) = raw_url.map(str::trim).filter(|s| !s.is_empty()) {
            host_obj.insert("url".to_string(), serde_json::json!(u));
            host_obj.insert("slug".to_string(), serde_json::json!(u));
        }
        if let Some(oid) = order_id.map(str::trim).filter(|s| !s.is_empty()) {
            host_obj.insert("orderId".to_string(), serde_json::json!(oid));
        }
        if let Some(r) = rail.map(str::trim).filter(|s| !s.is_empty()) {
            host_obj.insert("rail".to_string(), serde_json::json!(r));
        }
        if let Some(rcpt) = receipt_id.map(str::trim).filter(|s| !s.is_empty()) {
            host_obj.insert("receiptId".to_string(), serde_json::json!(rcpt));
        }
        let host_payload = serde_json::Value::Object(host_obj);
        self.last_invoice_closed_event = Some(host_payload.clone());
        self.emit_fapp_host_event("host.invoiceClosed", &host_payload);
    }

    /// Emits `host.authScopeChanged` into the MiniApp WebView when scopes are granted or revoked.
    pub fn emit_auth_scope_changed(
        &mut self,
        app_id: &str,
        granted_scopes: &[String],
        revoked_scopes: &[String],
    ) {
        let mut obj = serde_json::Map::new();
        obj.insert("appId".to_string(), serde_json::json!(app_id));
        obj.insert(
            "grantedScopes".to_string(),
            serde_json::json!(granted_scopes),
        );
        if !revoked_scopes.is_empty() {
            obj.insert(
                "revokedScopes".to_string(),
                serde_json::json!(revoked_scopes),
            );
        }
        self.emit_fapp_host_event("host.authScopeChanged", &serde_json::Value::Object(obj));
    }

    fn emit_post_rpc_auth_payment_events(
        &mut self,
        app_id: &str,
        method: &str,
        resp: &HostBridgeResponse,
    ) {
        match method {
            "auth.requestScope" => {
                if let Some(granted) = resp
                    .result
                    .as_ref()
                    .and_then(|r| r.get("grantedScopes"))
                    .and_then(|v| v.as_array())
                {
                    let scopes: Vec<String> = granted
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect();
                    self.emit_auth_scope_changed(app_id, &scopes, &[]);
                }
            }
            "payments.requestPayment" | "payments.requestSubscription" => {
                if let Some(res) = resp.result.as_ref() {
                    let status = res
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("pending");
                    let order_id = res.get("orderId").and_then(|v| v.as_str());
                    let rail = res.get("rail").and_then(|v| v.as_str());
                    let receipt_id = res.get("receiptId").and_then(|v| v.as_str());
                    if status == "paid" {
                        self.emit_invoice_closed(None, order_id, "paid", rail, receipt_id);
                    }
                }
            }
            _ => {}
        }
    }

    fn maybe_enqueue_auth_payment_modal_action(
        &mut self,
        app_id: &str,
        request_params: Option<&serde_json::Value>,
        resp: &HostBridgeResponse,
    ) -> bool {
        let Some(ref err) = resp.error else {
            return false;
        };
        if err.code != RPC_ERR_APPROVAL_REQUIRED || err.kind != "APPROVAL_REQUIRED" {
            return false;
        }
        let Some(details) = err.details.as_ref() else {
            return false;
        };
        let rpc_method = details
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let app_name = if self.ui_schema.title.trim().is_empty() {
            app_id.to_string()
        } else {
            self.ui_schema.title.clone()
        };
        match rpc_method {
            "auth.requestScope" => {
                let scopes: Vec<String> = details
                    .get("scopes")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let high_risk: Vec<String> = details
                    .get("highRiskScopes")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let approval_hash = details
                    .get("approvalHash")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let reason = request_params.and_then(|p| {
                    p.get("reason")
                        .and_then(|r| r.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
                self.pending_actions
                    .push_back(BotWebViewPendingAction::FappShellAction(HostShellAction {
                        app_id: app_id.to_string(),
                        method: "host.openAuthScopeConsent".to_string(),
                        payload: serde_json::json!({
                            "requestId": resp.id,
                            "appId": app_id,
                            "appName": app_name,
                            "scopes": scopes,
                            "highRiskScopes": high_risk,
                            "reason": reason,
                            "approvalHash": approval_hash,
                        }),
                    }));
                true
            }
            "payments.requestPayment" | "payments.requestSubscription" => {
                let Some(pay_token) = details
                    .get("payToken")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return false;
                };
                let preferred_rail = details
                    .get("preferredRail")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let approval_hash = details
                    .get("approvalHash")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let order_id = extract_order_id_from_pay_token(pay_token).unwrap_or_default();
                self.pending_actions
                    .push_back(BotWebViewPendingAction::FappShellAction(HostShellAction {
                        app_id: app_id.to_string(),
                        method: "host.openPaymentSheet".to_string(),
                        payload: serde_json::json!({
                            "requestId": resp.id,
                            "rpcMethod": rpc_method,
                            "appId": app_id,
                            "appName": app_name,
                            "payToken": pay_token,
                            "orderId": order_id,
                            "preferredRail": preferred_rail,
                            "approvalHash": approval_hash,
                            "isSubscription": rpc_method == "payments.requestSubscription",
                        }),
                    }));
                true
            }
            _ => false,
        }
    }

    fn sync_webmcp_tools_after_fapp_rpc(
        &mut self,
        app_id: &str,
        method: &str,
        request_params: Option<&serde_json::Value>,
        resp: &HostBridgeResponse,
    ) {
        match method {
            "ai.registerTools" => {
                let Some(tools) = request_params
                    .and_then(|p| p.get("tools"))
                    .and_then(|v| v.as_array())
                else {
                    return;
                };
                for tool in tools {
                    let Some(name) = tool
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let desc = tool
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let input_schema = tool
                        .get("inputSchema")
                        .cloned()
                        .filter(|v| v.is_object())
                        .unwrap_or_else(|| serde_json::json!({ "type": "object" }));
                    let read_only = tool
                        .get("riskLevel")
                        .and_then(|v| v.as_str())
                        .is_some_and(|r| r.eq_ignore_ascii_case("low"))
                        && !tool
                            .get("requiresApproval")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                    let entry = WebMcpToolDescriptor {
                        name: name.to_string(),
                        description: desc,
                        input_schema,
                        read_only,
                        ..Default::default()
                    };
                    if let Some(existing) = self
                        .webmcp_discovered_tools
                        .iter_mut()
                        .find(|t| t.name == name)
                    {
                        *existing = entry;
                    } else {
                        self.webmcp_discovered_tools.push(entry);
                    }
                }
                self.maybe_queue_capabilities_sync();
            }
            "ai.unregisterTools" => {
                let Some(removed) = resp
                    .result
                    .as_ref()
                    .and_then(|r| r.get("removed"))
                    .and_then(|v| v.as_array())
                else {
                    return;
                };
                let slug = self
                    .fapp_host
                    .as_ref()
                    .and_then(|h| h.get_installed(app_id))
                    .map(|r| r.slug)
                    .unwrap_or_default();
                let prefix = format!("app.{slug}.");
                let names_to_remove: std::collections::HashSet<String> = removed
                    .iter()
                    .filter_map(|v| v.as_str())
                    .flat_map(|full| {
                        let bare = full.strip_prefix(&prefix).unwrap_or(full).to_string();
                        [full.to_string(), bare]
                    })
                    .collect();
                self.webmcp_discovered_tools
                    .retain(|t| !names_to_remove.contains(&t.name));
                self.maybe_queue_capabilities_sync();
            }
            "ai.emitState" => {
                if let Some(state_val) = request_params.and_then(|p| p.get("state")) {
                    let prev_bg = self.has_active_background_work();
                    if state_val.is_object() {
                        if self.last_webmcp_state_summary.as_ref() != Some(state_val) {
                            self.last_webmcp_state_summary = Some(state_val.clone());
                            self.maybe_queue_capabilities_sync();
                            if self.has_active_background_work() != prev_bg {
                                self.sync_host_lifecycle_state();
                            }
                        }
                    } else if let Some(s) =
                        state_val.as_str().map(str::trim).filter(|s| !s.is_empty())
                    {
                        let next = serde_json::json!({ "status_text": s });
                        if self.last_webmcp_state_summary.as_ref() != Some(&next) {
                            self.last_webmcp_state_summary = Some(next);
                            self.maybe_queue_capabilities_sync();
                            if self.has_active_background_work() != prev_bg {
                                self.sync_host_lifecycle_state();
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Feeds a runtime WebContent crash into the attached [`DesktopFappHost`] Circuit Breaker
    /// and closes the WebView when the app enters `Quarantined` status.
    pub fn handle_fabushi_app_crash(&mut self, reason: &str) {
        let Some(app_id) = self.active_fapp_id.clone() else {
            return;
        };
        let Some(host) = self.fapp_host.clone() else {
            return;
        };
        if let Ok(decision) = host.record_app_crash(&app_id, reason) {
            if decision.quarantined {
                let msg = format!(
                    "应用 {app_id} 连续崩溃已触发熔断隔离 ({})",
                    reason.trim()
                );
                self.close();
                self.status_toast = Some(msg.clone());
                self.pending_actions
                    .push_back(BotWebViewPendingAction::FappShellAction(HostShellAction {
                        app_id,
                        method: "host.appQuarantined".to_string(),
                        payload: serde_json::json!({
                            "reason": reason,
                            "message": msg,
                        }),
                    }));
            }
        }
    }

    fn apply_fapp_shell_action(&mut self, action: HostShellAction) {
        match action.method.as_str() {
            "ui.toast" => {
                if let Some(msg) = action
                    .payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.status_toast = Some(msg.to_string());
                }
            }
            "ui.close" => {
                self.close();
                self.pending_actions.push_back(BotWebViewPendingAction::Close);
            }
            "ui.setChrome" => {
                if let Some(title) = action
                    .payload
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.ui_schema.title = title.to_string();
                }
                if let Some(color) = action
                    .payload
                    .get("headerColor")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.header_color_override = Some(color.to_string());
                }
                if let Some(bg) = action
                    .payload
                    .get("backgroundColor")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.background_color_override = Some(bg.to_string());
                }
                if let Some(vis) = action
                    .payload
                    .get("backButtonVisible")
                    .and_then(|v| v.as_bool())
                {
                    self.ui_schema.back_button_visible = vis;
                }
                if let Some(mb) = action.payload.get("mainButton").filter(|v| v.is_object()) {
                    apply_setup_button_json(&mut self.ui_schema.main_button, mb);
                }
                if let Some(sb) = action
                    .payload
                    .get("secondaryButton")
                    .filter(|v| v.is_object())
                {
                    apply_setup_button_json(&mut self.ui_schema.secondary_button, sb);
                }
            }
            "ui.modal" => {
                let title = action
                    .payload
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let message = action
                    .payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut buttons: Vec<MiniAppPopupButton> = action
                    .payload
                    .get("buttons")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .enumerate()
                            .filter_map(|(idx, item)| {
                                let obj = item.as_object()?;
                                let id = obj
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("btn_{idx}"));
                                let btn_type = obj
                                    .get("type")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("default")
                                    .to_string();
                                let text = obj
                                    .get("text")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(&id)
                                    .to_string();
                                Some(MiniAppPopupButton { id, btn_type, text })
                            })
                            .take(4)
                            .collect()
                    })
                    .unwrap_or_default();
                if buttons.is_empty() {
                    buttons.push(MiniAppPopupButton {
                        id: "ok".to_string(),
                        btn_type: "ok".to_string(),
                        text: "OK".to_string(),
                    });
                }
                self.custom_popup = Some(MiniAppPopupState {
                    title,
                    message,
                    buttons,
                });
            }
            "ui.openExternal" => {
                if let Some(url) = action
                    .payload
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| {
                        let b = s.as_bytes();
                        let is_http = b
                            .get(..7)
                            .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
                            || b.get(..8)
                                .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"));
                        is_http && browser_policy::is_public_http_url(s)
                    })
                {
                    self.pending_actions
                        .push_back(BotWebViewPendingAction::OpenInBrowser {
                            path: url.to_string(),
                        });
                }
            }
            _ => {
                self.pending_actions
                    .push_back(BotWebViewPendingAction::FappShellAction(action));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn apply_fapp_shell_action_for_test(&mut self, action: HostShellAction) {
        self.apply_fapp_shell_action(action);
    }

    pub fn launch(&mut self, bot: AttachBotEntry, url: impl Into<String>) {
        let ts = now_unix_secs();
        self.disclaimer_accepted = !bot.disclaimer_required;
        self.allow_write_access_checked = bot.request_write_access;
        if bot.bot_id > 0 {
            self.bot_id = bot.bot_id;
            if !self.hosted_url_mode && !self.fapp_offline_mode {
                self.bridge_injection = HostedWebBridgeMode::CompatReadOnly;
            }
        }
        if self.bot_username.is_empty() {
            self.bot_username = bot.short_name.clone();
        }
        self.active_bot = Some(bot);
        self.url = url.into();
        self.is_open = true;
        self.menu_open = false;
        self.confirm_close_open = false;
        self.write_access_prompt_open = false;
        self.custom_popup = None;
        self.last_load_error = None;
        self.last_active_ts = ts;
        self.updated_at = ts;
    }

    pub fn load_context(&mut self, ctx: MiniAppLaunchContext) {
        self.active_fapp_id = None;
        self.fapp_offline_mode = false;
        self.fapp_loopback_url = None;
        self.last_fapp_rpc_response = None;
        self.hosted_url_mode = false;
        self.bridge_injection = HostedWebBridgeMode::CompatReadOnly;
        self.hosted_attribution = None;
        self.allowed_nav_origins.clear();
        self.isolated_app_id = None;
        self.hosted_host_facts = None;
        self.hosted_attribution_expanded = false;
        let tos_accepted = ctx.app.app_tos_accepted || ctx.app.is_installed;
        let entry = AttachBotEntry {
            bot_id: ctx.app.bot_user_id.max(0) as u64,
            name: ctx.app.title.clone(),
            short_name: ctx.app.short_name.clone(),
            allowed_peer_types: peer_types_mask_from_strings(&ctx.app.peer_types),
            in_main_menu: true,
            in_attach_menu: ctx.companion_bot.allow_attach_menu,
            disclaimer_required: !tos_accepted,
            request_write_access: true,
        };
        let deep_url = if ctx.app.web_url.is_empty() {
            ctx.app.gpui_uri()
        } else {
            ctx.app.web_url.clone()
        };
        self.bot_id = entry.bot_id;
        self.app_id = if ctx.app.app_id.trim().is_empty() {
            None
        } else {
            Some(ctx.app.app_id.clone())
        };
        self.bot_username = ctx.app.bot_username.clone();
        self.launching_short_name = ctx.app.short_name.clone();
        self.companion_chat_id = Some(ctx.companion_chat_id);
        self.source_chat_id = ctx.source_chat_id;
        self.ui_schema = ctx.app.ui_schema.clone();
        self.cloud_storage = ctx.cloud_storage.clone();
        self.allows_write_to_pm =
            ctx.companion_bot.allows_write_to_pm || ctx.app.has_write_access;
        self.header_color_override = ctx.app.header_color.clone();
        self.background_color_override = ctx.app.background_color.clone();
        self.closing_confirmation = false;
        self.launch(entry, deep_url);
        self.disclaimer_accepted = tos_accepted;
        self.allow_write_access_checked = true;
        self.is_dirty = false;
        self.is_loading = false;
        self.native_nav_in_flight = true;
        self.native_initial_load_settled = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        self.online_load_watchdog_armed = false;
        self.status_toast = None;
        self.last_load_error = None;
        self.webmcp_page_ready = false;
        self.webmcp_iframe_ready = false;
        self.webmcp_needs_rediscover = false;
        self.webmcp_ready_probe_sent = false;
        self.webmcp_discovered_tools.clear();
        self.webmcp_discovered_resources.clear();
        self.observed_origin = None;
        self.iframe_origin = None;
        self.webmcp_app_ready = false;
        self.reset_capabilities_sync_tracking();
        self.last_webmcp_state_summary = None;
        self.webmcp_ready_fallback_gen = self.webmcp_ready_fallback_gen.wrapping_add(1);
        self.webmcp_ready_fallback_armed = false;
        self.launch_context = Some(ctx);
        self.ensure_native_webview_posture_matches();
    }

    /// Drains any queued WebMCP commands before closing so callers can immediately fail
    /// both local and server RPC waiters instead of letting them time out.
    pub fn take_pending_webmcp_commands(&mut self) -> Vec<MiniAppWebMcpCommand> {
        self.pending_webmcp_queue.drain(..).collect()
    }

    pub fn close(&mut self) {
        self.destroy_native_webview();
        self.bump_fapp_rpc_session_gen();
        self.is_open = false;
        self.is_loading = false;
        self.native_nav_in_flight = false;
        self.native_initial_load_settled = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        self.online_load_watchdog_armed = false;
        self.is_floating_pip = false;
        self.pip_live_preview = true;
        self.control_mode = MiniAppControlMode::Idle;
        self.control_status_text.clear();
        self.active_webmcp_tool = None;
        self.last_webmcp_state_summary = None;
        self.pending_webmcp_queue.clear();
        self.webmcp_page_ready = false;
        self.webmcp_iframe_ready = false;
        self.webmcp_needs_rediscover = false;
        self.webmcp_ready_probe_sent = false;
        self.webmcp_discovered_tools.clear();
        self.webmcp_discovered_resources.clear();
        self.observed_origin = None;
        self.iframe_origin = None;
        self.webmcp_app_ready = false;
        self.reset_capabilities_sync_tracking();
        self.active_bot = None;
        self.launch_context = None;
        self.bot_id = 0;
        self.bot_username.clear();
        self.url.clear();
        self.app_id = None;
        self.active_fapp_id = None;
        self.fapp_offline_mode = false;
        self.fapp_loopback_url = None;
        self.online_fallback_url = None;
        self.paired_fapp_app_id = None;
        self.paired_fapp_version = None;
        self.paired_fapp_installed = false;
        self.last_fapp_rpc_response = None;
        self.hosted_url_mode = false;
        self.bridge_injection = HostedWebBridgeMode::None;
        self.hosted_attribution = None;
        self.allowed_nav_origins.clear();
        self.isolated_app_id = None;
        self.hosted_host_facts = None;
        self.hosted_attribution_expanded = false;
        self.launching_short_name.clear();
        self.last_load_error = None;
        self.menu_open = false;
        self.confirm_close_open = false;
        self.write_access_prompt_open = false;
        self.custom_popup = None;
        self.focused_input = None;
        self.cached_page_text_snapshot = None;
        self.cached_page_title = None;
        self.cached_page_url = None;
        self.pending_native_focus_claim = false;
        self.native_keyboard_focused = false;
        self.native_surface_hidden = true;
        self.host_power_mode = MiniAppHostPowerMode::Suspended;
        self.last_emitted_host_lifecycle = None;
    }

    /// Clears previous Mini App runtime/WebMCP/native WebView state before starting a new `/launch`
    /// on a reused `BotAttachWebView` overlay entity.
    pub fn reset_for_new_launch(&mut self) {
        self.destroy_native_webview();
        self.active_bot = None;
        self.launch_context = None;
        self.app_id = None;
        self.active_fapp_id = None;
        self.fapp_offline_mode = false;
        self.fapp_loopback_url = None;
        self.online_fallback_url = None;
        self.paired_fapp_app_id = None;
        self.paired_fapp_version = None;
        self.paired_fapp_installed = false;
        self.last_fapp_rpc_response = None;
        self.hosted_url_mode = false;
        self.bridge_injection = HostedWebBridgeMode::None;
        self.hosted_attribution = None;
        self.allowed_nav_origins.clear();
        self.isolated_app_id = None;
        self.hosted_host_facts = None;
        self.hosted_attribution_expanded = false;
        self.bot_id = 0;
        self.bot_username.clear();
        self.companion_chat_id = None;
        self.source_chat_id = None;
        self.url.clear();
        self.disclaimer_accepted = false;
        self.is_fullscreen = false;
        self.last_active_ts = 0;
        self.updated_at = 0;
        self.ui_schema = MiniAppUiSchema::default();
        self.cloud_storage.clear();
        self.active_tab = 0;
        self.menu_open = false;
        self.confirm_close_open = false;
        self.write_access_prompt_open = false;
        self.allows_write_to_pm = false;
        self.custom_popup = None;
        self.closing_confirmation = false;
        self.header_color_override = None;
        self.background_color_override = None;
        self.is_dirty = false;
        self.status_toast = None;
        self.last_load_error = None;
        self.copilot_prompt.clear();
        self.copilot_last_reply = None;
        self.focused_input = None;
        self.cloud_key_draft.clear();
        self.cloud_value_draft.clear();
        self.control_mode = MiniAppControlMode::Idle;
        self.control_status_text.clear();
        self.active_webmcp_tool = None;
        self.is_floating_pip = false;
        self.pip_live_preview = true;
        self.last_webmcp_state_summary = None;
        self.pending_webmcp_queue.clear();
        self.webmcp_page_ready = false;
        self.webmcp_discovered_tools.clear();
        self.webmcp_discovered_resources.clear();
        self.observed_origin = None;
        self.iframe_origin = None;
        self.webmcp_app_ready = false;
        self.webmcp_iframe_ready = false;
        self.webmcp_needs_rediscover = false;
        self.webmcp_ready_probe_sent = false;
        self.reset_capabilities_sync_tracking();
        self.bump_fapp_rpc_session_gen();
        self.launching_short_name.clear();
        self.pending_actions.clear();
        self.cached_page_text_snapshot = None;
        self.cached_page_title = None;
        self.cached_page_url = None;
        self.pending_native_focus_claim = false;
        self.native_keyboard_focused = false;
        self.native_surface_hidden = false;
        self.host_power_mode = MiniAppHostPowerMode::Suspended;
        self.last_emitted_host_lifecycle = None;
        self.native_nav_in_flight = false;
        self.native_initial_load_settled = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        self.online_load_watchdog_armed = false;
    }

    pub fn minimize(&mut self) {
        self.is_open = false;
        self.menu_open = false;
        self.confirm_close_open = false;
        self.write_access_prompt_open = false;
        self.custom_popup = None;
        self.focused_input = None;
        self.pending_native_focus_claim = false;
        self.native_keyboard_focused = false;
        self.hide_native_webview();
    }

    pub fn set_fullscreen(&mut self, fullscreen: bool) {
        self.is_fullscreen = fullscreen;
    }

    pub fn accept_disclaimer(&mut self) {
        self.disclaimer_accepted = true;
        if let Some(ref mut bot) = self.active_bot {
            bot.disclaimer_required = false;
        }
    }

    pub fn apply_action_response(&mut self, resp: MiniAppActionResponse) {
        self.is_loading = false;
        let js_payload = serde_json::json!({
            "ui_schema": &resp.ui_schema,
            "state_json": &resp.state_json,
        })
        .to_string();
        self.ui_schema = resp.ui_schema;
        if let Some(cid) = resp.companion_chat_id {
            self.companion_chat_id = Some(cid);
        }
        if let Some(reply) = resp.ai_reply.or(resp.companion_bot_message) {
            self.copilot_last_reply = Some(reply);
            self.copilot_expanded = true;
        }
        if let Some(toast) = resp.toast {
            self.status_toast = Some(toast);
        }
        if resp.close_app {
            self.close();
            self.pending_actions.push_back(BotWebViewPendingAction::Close);
        } else {
            self.dispatch_js_event("miniapp_action_result", &js_payload);
        }
    }

    pub fn apply_cloud_storage(&mut self, items: Vec<CloudStorageItem>) {
        self.cloud_storage = items;
    }

    pub fn take_pending_actions(&mut self) -> Vec<BotWebViewPendingAction> {
        self.pending_actions.drain(..).collect()
    }

    pub fn has_focused_text_input(&self) -> bool {
        self.is_open && self.focused_input.is_some()
    }

    pub fn active_input_text(&self) -> String {
        match &self.focused_input {
            Some(BotWebViewInputTarget::CopilotPrompt) => self.copilot_prompt.clone(),
            Some(BotWebViewInputTarget::CloudKey) => self.cloud_key_draft.clone(),
            Some(BotWebViewInputTarget::CloudValue) => self.cloud_value_draft.clone(),
            Some(BotWebViewInputTarget::WidgetText(id)) => self
                .ui_schema
                .widgets
                .iter()
                .find(|w| &w.id == id)
                .map(|w| w.value.clone())
                .unwrap_or_default(),
            None => String::new(),
        }
    }

    pub fn push_text_to_focused_input(&mut self, text: &str) -> bool {
        let Some(target) = self.focused_input.clone() else {
            return false;
        };
        match target {
            BotWebViewInputTarget::CopilotPrompt => {
                self.copilot_prompt.push_str(text);
                true
            }
            BotWebViewInputTarget::CloudKey => {
                self.cloud_key_draft.push_str(text);
                true
            }
            BotWebViewInputTarget::CloudValue => {
                self.cloud_value_draft.push_str(text);
                true
            }
            BotWebViewInputTarget::WidgetText(id) => {
                if let Some(w) = self.ui_schema.widgets.iter_mut().find(|w| w.id == id) {
                    w.value.push_str(text);
                    self.is_dirty = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn set_focused_input_text(&mut self, next: String) -> bool {
        let Some(target) = self.focused_input.clone() else {
            return false;
        };
        match target {
            BotWebViewInputTarget::CopilotPrompt => {
                self.copilot_prompt = next;
                true
            }
            BotWebViewInputTarget::CloudKey => {
                self.cloud_key_draft = next;
                true
            }
            BotWebViewInputTarget::CloudValue => {
                self.cloud_value_draft = next;
                true
            }
            BotWebViewInputTarget::WidgetText(id) => {
                if let Some(w) = self.ui_schema.widgets.iter_mut().find(|w| w.id == id) {
                    w.value = next;
                    self.is_dirty = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn backspace_focused_input(&mut self) -> bool {
        let Some(target) = self.focused_input.clone() else {
            return false;
        };
        match target {
            BotWebViewInputTarget::CopilotPrompt => {
                self.copilot_prompt.pop();
                true
            }
            BotWebViewInputTarget::CloudKey => {
                self.cloud_key_draft.pop();
                true
            }
            BotWebViewInputTarget::CloudValue => {
                self.cloud_value_draft.pop();
                true
            }
            BotWebViewInputTarget::WidgetText(id) => {
                if let Some(w) = self.ui_schema.widgets.iter_mut().find(|w| w.id == id) {
                    w.value.pop();
                    self.is_dirty = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn submit_focused_input(&mut self) -> bool {
        let Some(target) = self.focused_input.clone() else {
            return false;
        };
        match target {
            BotWebViewInputTarget::CopilotPrompt => {
                self.trigger_ai_copilot();
                true
            }
            BotWebViewInputTarget::CloudKey | BotWebViewInputTarget::CloudValue => {
                self.trigger_save_cloud_storage();
                true
            }
            BotWebViewInputTarget::WidgetText(id) => {
                if let Some(val) = self
                    .ui_schema
                    .widgets
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| w.value.clone())
                {
                    self.queue_widget_event(id, serde_json::json!(val));
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn current_short_name(&self) -> String {
        if self.is_loading && !self.launching_short_name.is_empty() {
            return self.launching_short_name.clone();
        }
        self.active_bot
            .as_ref()
            .map(|b| b.short_name.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| self.launch_context.as_ref().map(|c| c.app.short_name.clone()))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                (!self.launching_short_name.is_empty()).then(|| self.launching_short_name.clone())
            })
            .unwrap_or_else(|| "app".to_string())
    }

    pub(crate) fn target_chat_i64(&self) -> Option<i64> {
        self.source_chat_id.or(self.companion_chat_id)
    }

    pub(crate) fn is_offline_fapp_mode(&self) -> bool {
        self.fapp_offline_mode || is_fabushi_app_uri(&self.url)
    }

    pub(crate) fn is_hosted_url_mode(&self) -> bool {
        self.hosted_url_mode && !self.is_offline_fapp_mode()
    }

    pub(crate) fn persisted_app_id(&self) -> Option<String> {
        [
            self.active_fapp_id.as_deref(),
            self.app_id.as_deref(),
            self.isolated_app_id.as_deref(),
            self.launch_context.as_ref().map(|c| c.app.app_id.as_str()),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
    }

    pub(crate) fn persisted_live_url(&self) -> String {
        if let Some(u) = self
            .cached_page_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"))
        {
            return u.to_string();
        }
        let u = self.url.trim();
        if !u.is_empty() && !u.eq_ignore_ascii_case("about:blank") {
            return u.to_string();
        }
        self.launch_context
            .as_ref()
            .map(|c| c.app.web_url.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
    }

    pub(crate) fn persisted_display_title(&self) -> String {
        for cand in [
            Some(self.ui_schema.title.as_str()),
            self.launch_context.as_ref().map(|c| c.app.title.as_str()),
            self.cached_page_title.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let trimmed = cand.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        self.current_short_name()
    }

    pub(crate) fn persisted_launch_mode_str(&self) -> Option<&'static str> {
        self.launch_context.as_ref().map(|c| match c.launch_mode {
            MiniAppLaunchMode::CompactSheet => "compact_sheet",
            MiniAppLaunchMode::FullSize => "full_size",
            MiniAppLaunchMode::FullScreen => "full_screen",
            MiniAppLaunchMode::AttachMenu => "attach_menu",
            MiniAppLaunchMode::MenuButton => "menu_button",
            MiniAppLaunchMode::InlineKeyboard => "inline_keyboard",
            MiniAppLaunchMode::DirectLink => "direct_link",
            MiniAppLaunchMode::MainMiniApp => "main_mini_app",
        })
    }

    pub(crate) fn parse_persisted_launch_mode(raw: Option<&str>) -> MiniAppLaunchMode {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("compact_sheet") => MiniAppLaunchMode::CompactSheet,
            Some("full_size") => MiniAppLaunchMode::FullSize,
            Some("full_screen") => MiniAppLaunchMode::FullScreen,
            Some("attach_menu") => MiniAppLaunchMode::AttachMenu,
            Some("menu_button") => MiniAppLaunchMode::MenuButton,
            Some("inline_keyboard") => MiniAppLaunchMode::InlineKeyboard,
            Some("direct_link") => MiniAppLaunchMode::DirectLink,
            Some("main_mini_app") => MiniAppLaunchMode::MainMiniApp,
            _ => MiniAppLaunchMode::FullSize,
        }
    }

    pub(crate) fn persisted_start_param(&self) -> Option<String> {
        self.launch_context
            .as_ref()
            .and_then(|c| c.start_param.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    pub(crate) fn apply_restored_hidden_state(&mut self, hide_native: bool) {
        if hide_native {
            self.hide_native_webview();
        }
    }

    pub fn queue_widget_event(&mut self, widget_id: String, value: serde_json::Value) {
        self.is_dirty = true;
        self.is_loading = true;
        self.pending_actions
            .push_back(BotWebViewPendingAction::SendAppAction {
                bot_username: self.bot_username.clone(),
                short_name: self.current_short_name(),
                req: MiniAppActionRequest::widget_event(
                    widget_id,
                    value,
                    self.target_chat_i64(),
                ),
            });
    }

    pub fn trigger_ai_copilot(&mut self) {
        let prompt = self.copilot_prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        self.copilot_prompt.clear();
        self.is_loading = true;
        self.pending_actions
            .push_back(BotWebViewPendingAction::SendAppAction {
                bot_username: self.bot_username.clone(),
                short_name: self.current_short_name(),
                req: MiniAppActionRequest::ai_copilot(prompt, self.target_chat_i64()),
            });
    }

    pub fn trigger_save_cloud_storage(&mut self) {
        let key = self.cloud_key_draft.trim().to_string();
        let val = self.cloud_value_draft.clone();
        if key.is_empty() {
            return;
        }
        self.pending_actions
            .push_back(BotWebViewPendingAction::CloudStorageSet {
                bot_username: self.bot_username.clone(),
                short_name: self.current_short_name(),
                key,
                value: val,
            });
        self.cloud_key_draft.clear();
        self.cloud_value_draft.clear();
    }

    /// Resolves a pending `web_app_request_write_access` prompt and notifies the loaded Mini App JS.
    pub fn resolve_write_access(&mut self, allowed: bool) {
        self.write_access_prompt_open = false;
        if allowed {
            self.allows_write_to_pm = true;
            self.dispatch_js_event("write_access_requested", r#"{"status":"allowed"}"#);
        } else {
            self.dispatch_js_event("write_access_requested", r#"{"status":"cancelled"}"#);
        }
    }

    /// Dismisses any active `showPopup` dialog and emits `popup_closed` back to the Mini App JS.
    pub fn resolve_custom_popup(&mut self, button_id: Option<&str>) {
        self.custom_popup = None;
        let payload = match button_id {
            Some(id) => serde_json::json!({ "button_id": id }).to_string(),
            None => "{}".to_string(),
        };
        self.dispatch_js_event("popup_closed", &payload);
    }

    /// Dispatches a Telegram WebApp event into the attached macOS `WKWebView` when active
    /// and host bridge injection is permitted (`bridge_injection != HostedWebBridgeMode::None`).
    pub fn dispatch_js_event(&self, event_type: &str, event_data_json: &str) {
        if !self.should_inject_webview_bridge() {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            wv.dispatch_telegram_event(event_type, event_data_json);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (event_type, event_data_json);
    }

    /// Builds the resolved `http(s)://...#tgWebAppData=...`, standalone `https://...` (when
    /// `bridge_injection == HostedWebBridgeMode::None`), interactive loopback `http://127.0.0.1:...`
    /// (`LocalSceneRuntimeServer`), or offline `fabushi-app://...` URL for loading in native `WKWebView`.
    pub fn resolved_webview_url(&self) -> String {
        if self.fapp_offline_mode {
            if let Some(loopback) = self
                .fapp_loopback_url
                .as_deref()
                .map(str::trim)
                .filter(|u| u.starts_with("http://127.0.0.1:"))
            {
                return loopback.to_string();
            }
        }
        let raw = self.url.trim();
        if is_fabushi_app_uri(raw) {
            return raw.to_string();
        }
        // CRITICAL SECURITY: Third-party standalone `hostedUrl` websites (or any WebView with
        // `bridge_injection == HostedWebBridgeMode::None`) MUST NEVER receive `#tgWebAppData=...`.
        if self.bridge_injection == HostedWebBridgeMode::None {
            return raw.to_string();
        }
        let server_base = self.server_base_url.trim().trim_end_matches('/');
        let base_url = if raw.is_empty() || raw.starts_with("gpui-miniapp://") {
            if server_base.is_empty() {
                return raw.to_string();
            }
            let bot = self.bot_username.trim().trim_start_matches('@');
            let short = self.current_short_name();
            format!("{server_base}/miniapps/{bot}/{short}")
        } else if raw.starts_with('/') {
            if server_base.is_empty() {
                return raw.to_string();
            }
            format!("{server_base}{raw}")
        } else {
            raw.to_string()
        };

        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            return base_url;
        }
        if base_url.contains("tgWebAppData=") {
            return base_url;
        }
        let init_qs = self
            .launch_context
            .as_ref()
            .map(|c| c.init_data.raw_query_string.as_str())
            .unwrap_or("");
        let frag = format!(
            "tgWebAppData={}&tgWebAppVersion=8.0&tgWebAppPlatform=tdesktop&tgWebAppThemeParams={}",
            percent_encode_component(init_qs),
            percent_encode_component(&self.theme_params_json),
        );
        if base_url.contains('#') {
            format!("{base_url}&{frag}")
        } else {
            format!("{base_url}#{frag}")
        }
    }

    /// Returns `true` when an AppKit `WKWebView` child view is currently attached.
    pub fn has_native_webview(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.macos_webview.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Pure decision helper determining whether a hidden/background Mini App tab still needs a
    /// temporary `1x1` GPUI sync canvas mounted to attach/load its native WebView or flush queued
    /// WebMCP/RPC work. Once attached, posture-matched, URL-loaded, and actively listening, the
    /// async bridge task pumps events directly with zero per-render canvas churn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn hidden_native_sync_mount_needed(
        disclaimer_accepted: bool,
        should_attach: bool,
        has_background_reason: bool,
        native_attached: bool,
        bridge_listener_started: bool,
        posture_mismatch: bool,
        url_loaded: bool,
        has_pending_webmcp: bool,
        has_deferred_rpcs: bool,
    ) -> bool {
        if !disclaimer_accepted || !should_attach || !has_background_reason {
            return false;
        }
        !native_attached
            || !bridge_listener_started
            || posture_mismatch
            || !url_loaded
            || has_pending_webmcp
            || has_deferred_rpcs
    }

    /// Returns `true` only while a hidden/parked/collapsed Mini App tab still requires a temporary
    /// `1x1` GPUI sync canvas (`push_hidden_webmcp_sync_layer`) during `AppShell::render()`.
    pub fn needs_hidden_native_sync_mount(&self) -> bool {
        let has_background_reason = self.control_mode == MiniAppControlMode::AiControlling
            || !self.pending_webmcp_queue.is_empty()
            || self.has_active_background_work();
        #[cfg(target_os = "macos")]
        let (native_attached, url_loaded, bridge_listener_started, has_deferred_rpcs) = {
            let attached = self.macos_webview.is_some();
            let loaded = if let Some(ref wv) = self.macos_webview {
                if self.last_load_error.is_some() {
                    true
                } else {
                    let resolved = self.resolved_webview_url();
                    !resolved.is_empty() && wv.loaded_url() == resolved.as_str()
                }
            } else {
                false
            };
            (
                attached,
                loaded,
                self.bridge_listener_started,
                !self.deferred_fapp_rpcs.is_empty(),
            )
        };
        #[cfg(not(target_os = "macos"))]
        let (native_attached, url_loaded, bridge_listener_started, has_deferred_rpcs) =
            (false, false, false, false);

        Self::hidden_native_sync_mount_needed(
            self.disclaimer_accepted,
            self.should_attach_native_webview(),
            has_background_reason,
            native_attached,
            bridge_listener_started,
            self.has_native_webview_posture_mismatch(),
            url_loaded,
            !self.pending_webmcp_queue.is_empty(),
            has_deferred_rpcs,
        )
    }

    /// Returns `true` when this Mini App's native macOS `WKWebView` is currently expected to be
    /// visible on screen (open, disclaimer accepted, past loading/error, and not covered by any
    /// internal or external overlay), so fullscreen floating Bot dock overlays know to render via
    /// the topmost native sibling `NSView`.
    pub fn is_native_webview_actively_visible_for_overlay(&self) -> bool {
        let overlay_covering = !self.disclaimer_accepted
            || self.is_loading
            || self.last_load_error.is_some()
            || self.external_modal_occluding
            || self.write_access_prompt_open
            || self.menu_open
            || self.confirm_close_open
            || self.custom_popup.is_some();
        self.is_open && !overlay_covering && !self.native_surface_hidden
    }

    /// Returns `true` when the attached macOS `WKWebView` is visible above the window canvas.
    pub fn is_native_webview_visible(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.macos_webview
                .as_ref()
                .is_some_and(|wv| !wv.is_hidden())
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Hides the native child `WKWebView` without destroying its DOM/JS session (used on minimize/modal),
    /// yields keyboard focus back to host GPUI, and transitions the Mini App into power-save mode.
    pub fn hide_native_webview(&mut self) {
        self.native_surface_hidden = true;
        self.native_keyboard_focused = false;
        self.pending_native_focus_claim = false;
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.macos_webview {
            wv.set_hidden(true);
            self.last_synced_allow_focus = Some(false);
        }
        self.sync_host_lifecycle_state();
    }

    /// Parks the native child `WKWebView` hidden & media-suspended during Floating PiP so background
    /// tabs consume 0% CPU/GPU while yielding focus and signaling `background_active` to Mini Apps.
    pub fn park_native_webview_for_pip(&mut self) {
        self.native_surface_hidden = true;
        self.native_keyboard_focused = false;
        self.pending_native_focus_claim = false;
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.macos_webview {
            wv.park_for_pip();
            self.last_synced_allow_focus = Some(false);
        }
        self.sync_host_lifecycle_state();
    }

    /// Returns `true` only when the Mini App host sheet/pane/floating window is open and unoccluded
    /// so its native `WKWebView` is legitimately allowed to own macOS `NSWindow.firstResponder`
    /// keyboard focus. Floating PiP live previews, parked background WebViews, and active drag
    /// passthrough states ALWAYS return `false`.
    pub fn allows_native_webview_keyboard_focus(&self) -> bool {
        self.is_open
            && !self.is_floating_pip
            && self.disclaimer_accepted
            && !self.is_loading
            && self.last_load_error.is_none()
            && !self.external_modal_occluding
            && !self.popover_dismiss_passthrough
            && !self.drag_passthrough
            && !self.write_access_prompt_open
            && !self.menu_open
            && !self.confirm_close_open
            && self.custom_popup.is_none()
            && self.focused_input.is_none()
    }

    /// Returns `true` when this Mini App should currently retain native macOS `NSWindow.firstResponder`
    /// keyboard focus.
    ///
    /// - Fullscreen `ModalSheet` Mini Apps own keyboard whenever open & unoccluded.
    /// - Embedded `SidePanel` and `FloatingWindow` Mini Apps coexist with the chat composer and ONLY
    ///   own keyboard focus while `native_keyboard_focused` is actively granted (or a fresh click
    ///   claim is pending), preventing programmatic JS `.focus()` or idle renders from stealing input.
    pub fn has_native_keyboard_focus(&self) -> bool {
        if !self.allows_native_webview_keyboard_focus() {
            return false;
        }
        match self.presentation_mode {
            MiniAppPresentationMode::ModalSheet => true,
            MiniAppPresentationMode::SidePanel | MiniAppPresentationMode::FloatingWindow => {
                self.native_keyboard_focused || self.has_pending_native_focus_claim()
            }
        }
    }

    /// Returns whether this Mini App keeps open/visible surfaces in `BackgroundActive` instead of
    /// `Suspended` when the host window is inactive or the screen is locked.
    pub fn keep_awake_when_locked(&self) -> bool {
        self.keep_awake_when_locked
    }

    /// Updates the lock-screen/background keep-awake policy for this Mini App and immediately
    /// resynchronizes its host lifecycle state when the value changes.
    pub fn set_keep_awake_when_locked(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.keep_awake_when_locked == enabled {
            return;
        }
        self.keep_awake_when_locked = enabled;
        if self.sync_host_lifecycle_state() {
            cx.notify();
        }
    }

    /// Inspects a JSON state summary object (flat or nested under `state` / `state_summary` /
    /// `payload` / `broadcast`) for active background workflow flags (`is_transferring`,
    /// `is_in_session`, `loop_active`, and their camelCase equivalents).
    fn json_state_has_active_background_work(v: &serde_json::Value) -> bool {
        let has_flag = |obj: &serde_json::Value| -> bool {
            [
                "is_transferring",
                "isTransferring",
                "is_in_session",
                "isInSession",
                "loop_active",
                "loopActive",
            ]
            .iter()
            .any(|k| obj.get(*k).and_then(|b| b.as_bool()).unwrap_or(false))
        };
        if has_flag(v) {
            return true;
        }
        ["state", "state_summary", "payload", "broadcast"]
            .iter()
            .filter_map(|nested| v.get(*nested).filter(|inner| inner.is_object()))
            .any(has_flag)
    }

    /// Returns `true` when this Mini App has an active background workflow (AI control, PiP, active
    /// global transfer, active continuous loop across between-round pauses, or active zen session)
    /// that should enter `BackgroundActive` instead of full `Suspended` when hidden/occluded/window-inactive.
    pub fn has_active_background_work(&self) -> bool {
        if self.control_mode == MiniAppControlMode::AiControlling || self.is_floating_pip {
            return true;
        }
        self.last_webmcp_state_summary
            .as_ref()
            .is_some_and(Self::json_state_has_active_background_work)
    }

    /// Computes the authoritative host visibility & power-save lifecycle snapshot for this Mini App.
    pub fn compute_host_lifecycle_state(&self) -> MiniAppHostLifecycleState {
        let surface_open = self.is_open || (self.is_floating_pip && self.pip_live_preview);
        let base_visible = surface_open
            && self.disclaimer_accepted
            && !self.is_loading
            && self.last_load_error.is_none()
            && !self.external_modal_occluding
            && !self.native_surface_hidden;
        #[cfg(target_os = "macos")]
        let visible = base_visible
            && self
                .macos_webview
                .as_ref()
                .map_or(true, |wv| !wv.is_hidden());
        #[cfg(not(target_os = "macos"))]
        let visible = base_visible;
        let window_active = self.host_window_active;
        let occluded = self.external_modal_occluding || !visible;
        let focused = visible && window_active && self.has_native_keyboard_focus();
        let power_mode = if visible && window_active && !self.external_modal_occluding {
            MiniAppHostPowerMode::Active
        } else if self.has_active_background_work() || (self.keep_awake_when_locked && visible) {
            MiniAppHostPowerMode::BackgroundActive
        } else {
            MiniAppHostPowerMode::Suspended
        };
        MiniAppHostLifecycleState {
            visible,
            focused,
            window_active,
            occluded,
            power_mode,
        }
    }

    /// Emits `host.visibilityChanged` (when bridge injection is permitted) and suspends/resumes
    /// native macOS WebKit media playback strictly on state transitions — zero polling/IPC churn.
    pub fn sync_host_lifecycle_state(&mut self) -> bool {
        let next = self.compute_host_lifecycle_state();
        #[cfg(target_os = "macos")]
        if let Some(ref mut wv) = self.macos_webview {
            wv.set_media_playback_suspended(next.power_mode == MiniAppHostPowerMode::Suspended);
        }
        if self.last_emitted_host_lifecycle == Some(next) {
            return false;
        }
        self.host_power_mode = next.power_mode;
        self.last_emitted_host_lifecycle = Some(next);
        #[cfg(target_os = "macos")]
        {
            let allow_bridge_js = self.should_inject_webview_bridge() || self.fapp_offline_mode;
            if let Some(ref wv) = self.macos_webview {
                if allow_bridge_js {
                    wv.dispatch_host_visibility_state(
                        next.visible,
                        next.focused,
                        next.window_active,
                        next.occluded,
                        next.power_mode.as_str(),
                    );
                }
            }
        }
        true
    }

    /// Synchronizes host window activation state (`Window::is_window_active()`), transitioning
    /// idle/background Mini Apps into `Suspended` / `BackgroundActive` when the app loses focus.
    pub fn set_host_window_active(&mut self, active: bool) -> bool {
        if self.host_window_active == active {
            return false;
        }
        self.host_window_active = active;
        if !active {
            self.native_keyboard_focused = false;
            self.pending_native_focus_claim = false;
            #[cfg(target_os = "macos")]
            if let Some(ref mut wv) = self.macos_webview {
                wv.yield_keyboard_focus_to_host("window_inactive");
            }
        }
        self.sync_host_lifecycle_state();
        true
    }

    /// Applies a spatial occlusion decision from [`ShellNativeOcclusionContext`].
    ///
    /// When transitioning into `popover_dismiss_passthrough` (e.g. bottom-left Account Popover
    /// opened while this Mini App stays live and unoccluded), immediately captures a fresh BGRA8
    /// freeze-frame snapshot while the `WKWebView` is still visible so clicking Settings next has
    /// a 0ms pixel-exact frame ready.
    pub fn set_occlusion_decision(&mut self, decision: NativeWebViewOcclusionDecision) {
        let entering_popover_passthrough =
            !self.popover_dismiss_passthrough && decision.popover_dismiss_passthrough;
        self.external_modal_occluding = decision.visually_occluded;
        self.set_popover_dismiss_passthrough(decision.popover_dismiss_passthrough);
        if decision.popover_dismiss_passthrough || decision.visually_occluded {
            self.native_keyboard_focused = false;
            self.pending_native_focus_claim = false;
            self.set_native_webview_allow_focus(false);
        }
        if entering_popover_passthrough && !decision.visually_occluded {
            self.request_native_occlusion_snapshot(true);
        }
        self.sync_host_lifecycle_state();
    }

    /// Updates click-to-dismiss hit-test passthrough on the attached `WKWebView` while keeping
    /// the surface visually live during disjoint popovers.
    pub fn set_popover_dismiss_passthrough(&mut self, passthrough: bool) {
        self.popover_dismiss_passthrough = passthrough;
        #[cfg(target_os = "macos")]
        if self.last_synced_popover_passthrough != Some(passthrough) {
            if let Some(ref wv) = self.macos_webview {
                wv.set_popover_passthrough(passthrough);
                self.last_synced_popover_passthrough = Some(passthrough);
            }
        }
    }

    /// Clears any cached BGRA8 freeze-frame snapshot and safely queues its GPU atlas release.
    pub fn clear_occlusion_snapshot(&mut self) {
        if let Some(old) = self.cached_occlusion_snapshot.take() {
            crate::ui::enqueue_evicted_render_image(old);
        }
        self.cached_occlusion_snapshot_size = None;
        self.snapshot_dirty = true;
    }

    /// Installs a freshly captured BGRA8 freeze-frame `RenderImage` and safely evicts the prior one.
    pub fn apply_occlusion_snapshot_image(
        &mut self,
        img: Arc<RenderImage>,
        width: u32,
        height: u32,
    ) {
        if let Some(old) = self.cached_occlusion_snapshot.replace(img) {
            crate::ui::enqueue_evicted_render_image(old);
        }
        self.cached_occlusion_snapshot_size = Some((width, height));
        self.snapshot_dirty = false;
    }

    /// Requests a fast asynchronous GPU IOSurface BGRA8 freeze-frame capture from the live macOS
    /// `WKWebView` (heavily throttled to [`MINIAPP_PASSIVE_SNAPSHOT_COOLDOWN`] unless `force == true`
    /// so steady-state Mini App execution incurs zero continuous GPU readbacks).
    pub fn request_native_occlusion_snapshot(&mut self, force: bool) -> bool {
        #[cfg(target_os = "macos")]
        {
            if !self.is_open
                || self.is_loading
                || self.last_load_error.is_some()
                || self.external_modal_occluding
                || MacOsWkWebView::is_headless_or_offline_test_env()
            {
                return false;
            }
            if !force {
                if !self.host_window_active {
                    return false;
                }
                if let Some(last) = self.last_snapshot_requested_at {
                    if last.elapsed() < MINIAPP_PASSIVE_SNAPSHOT_COOLDOWN {
                        return false;
                    }
                }
            }
            let Some(ref wv) = self.macos_webview else {
                return false;
            };
            if wv.is_hidden() {
                return false;
            }
            if wv.request_bgra_snapshot() {
                self.last_snapshot_requested_at = Some(std::time::Instant::now());
                self.snapshot_dirty = false;
                return true;
            }
            false
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = force;
            false
        }
    }

    /// Schedules a single lightweight post-load BGRA8 warmup capture (+750ms) so SPA/WASM
    /// Mini Apps have a crisp freeze-frame ready after initial hydration without redundant readbacks.
    pub fn schedule_post_load_snapshot_refreshes(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            if MacOsWkWebView::is_headless_or_offline_test_env() {
                return;
            }
            self.snapshot_refresh_gen = self.snapshot_refresh_gen.wrapping_add(1);
            let expected_gen = self.snapshot_refresh_gen;
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(
                        MINIAPP_POST_LOAD_SNAPSHOT_DELAY_MS,
                    ))
                    .await;
                let _ = weak.update(app, |this, _| {
                    if this.snapshot_refresh_gen != expected_gen
                        || !this.is_open
                        || !this.host_window_active
                        || this.external_modal_occluding
                    {
                        return;
                    }
                    this.snapshot_dirty = true;
                    this.request_native_occlusion_snapshot(true);
                });
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = cx;
        }
    }

    /// Returns `true` only once `/launch` has finished and launch metadata is ready so the
    /// native `WKWebView` never performs a premature load with empty `tgWebAppData` while
    /// parked at `1x1` during an in-flight `/launch` request.
    pub fn should_load_native_webview_url(&self) -> bool {
        !self.is_loading
            && (self.hosted_url_mode
                || self.launch_context.is_some()
                || self.active_bot.is_some()
                || self.fapp_host.is_some())
    }

    /// Surfaces a native `WKWebView` navigation/process error in the viewport and fails any
    /// queued WebMCP commands immediately so AI orchestration never hangs waiting on a broken WebView.
    pub fn handle_native_navigation_failed(&mut self, url: &str, error: &str) {
        let clean_err = error.trim();
        let msg = if clean_err.is_empty() {
            "Mini App page failed to load".to_string()
        } else {
            clean_err.to_string()
        };
        let detail = if url.trim().is_empty() {
            msg.clone()
        } else {
            format!("{msg} ({})", url.trim())
        };
        self.is_loading = false;
        self.native_nav_in_flight = false;
        self.native_initial_load_settled = false;
        self.online_load_watchdog_armed = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        self.webmcp_page_ready = false;
        self.webmcp_iframe_ready = false;
        self.webmcp_ready_probe_sent = false;
        self.last_load_error = Some(detail.clone());
        self.active_webmcp_tool = None;
        self.control_status_text = format!("小程序加载失败: {msg}");
        while let Some(cmd) = self.pending_webmcp_queue.pop_front() {
            self.pending_actions
                .push_back(BotWebViewPendingAction::WebMcpResponseReady(
                    MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        result: serde_json::json!({}),
                        error: Some(format!("Mini App 加载失败: {detail}")),
                        tools: Vec::new(),
                        state_summary: Some(serde_json::json!({
                            "load_error": detail,
                            "status_text": self.control_status_text,
                        })),
                        control_mode: self.control_mode,
                        ..Default::default()
                    },
                ));
        }
    }

    /// Returns `true` when an online/hosted Mini App WebView is still waiting for its initial
    /// native navigation to settle (eligible for the bounded online load watchdog).
    pub fn should_arm_online_load_watchdog(&self) -> bool {
        !self.fapp_offline_mode
            && !self.is_loading
            && self.native_nav_in_flight
            && !self.native_initial_load_settled
            && !self.webmcp_page_ready
            && self.last_load_error.is_none()
            && self.is_open
            && self.disclaimer_accepted
    }

    /// Arms a single bounded one-shot watchdog (`MINIAPP_ONLINE_LOAD_WATCHDOG_SECS`) for initial
    /// online Mini App loads so stalled/unreachable HTTP hosts surface an actionable error card
    /// (with Retry and Switch to Offline `.fapp`) instead of remaining a blank `#0B0E14` canvas.
    pub fn schedule_online_load_watchdog(&mut self, cx: &mut Context<Self>) {
        if !self.should_arm_online_load_watchdog() || self.online_load_watchdog_armed {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            if MacOsWkWebView::is_headless_or_offline_test_env() || self.macos_webview.is_none() {
                return;
            }
            self.online_load_watchdog_armed = true;
            self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
            let expected_gen = self.online_load_watchdog_gen;
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor()
                    .timer(std::time::Duration::from_secs(
                        MINIAPP_ONLINE_LOAD_WATCHDOG_SECS,
                    ))
                    .await;
                let _ = weak.update(app, |this, cx| {
                    if this.online_load_watchdog_gen != expected_gen {
                        return;
                    }
                    this.online_load_watchdog_armed = false;
                    if !this.should_arm_online_load_watchdog() {
                        return;
                    }
                    let target_url = this.resolved_webview_url();
                    let display_url = target_url
                        .split('#')
                        .next()
                        .unwrap_or(&target_url)
                        .to_string();
                    this.handle_native_navigation_failed(
                        &display_url,
                        &format!(
                            "在线小程序加载超时（>{MINIAPP_ONLINE_LOAD_WATCHDOG_SECS}s 未响应），请重试或切换离线版 (.fapp)"
                        ),
                    );
                    this.sync_host_lifecycle_state();
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = cx;
        }
    }

    /// Updates whether the attached native `WKWebView` may claim macOS `firstResponder`.
    pub fn set_native_webview_allow_focus(&mut self, allow: bool) {
        if !allow {
            self.native_keyboard_focused = false;
            self.pending_native_focus_claim = false;
        }
        #[cfg(target_os = "macos")]
        if self.last_synced_allow_focus != Some(allow) {
            if let Some(ref mut wv) = self.macos_webview {
                wv.set_allow_first_responder(allow);
                self.last_synced_allow_focus = Some(allow);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = allow;
    }

    /// Makes the attached native `WKWebView` hit-test transparent while GPUI drag/resize is active.
    pub fn set_drag_passthrough(&mut self, passthrough: bool) {
        self.drag_passthrough = passthrough;
        #[cfg(target_os = "macos")]
        if self.last_synced_drag_passthrough != Some(passthrough) {
            if let Some(ref wv) = self.macos_webview {
                wv.set_drag_passthrough(passthrough);
                self.last_synced_drag_passthrough = Some(passthrough);
            }
        }
    }

    /// Raises the attached native `WKWebView` to the top of its parent `NSView` z-order.
    pub fn bring_native_webview_to_front(&self) {
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            wv.bring_to_front();
        }
    }

    /// Returns the underlying live `BrowserSessionBackend` on macOS when a native `WKWebView` is attached.
    pub fn native_browser_backend(
        &self,
    ) -> Option<std::sync::Arc<dyn bot_browser::BrowserSessionBackend>> {
        #[cfg(target_os = "macos")]
        {
            self.macos_webview.as_ref().map(|wv| wv.backend())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Builds a structured, bounded observational summary of this Mini App's current state,
    /// UI widgets, WebMCP tools, and live DOM text for chat-bound bot awareness.
    pub fn extract_bot_context_summary(&self) -> String {
        let mut lines = Vec::new();
        let title = self
            .cached_page_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!self.ui_schema.title.trim().is_empty()).then_some(self.ui_schema.title.as_str()))
            .unwrap_or("Mini App");
        let bot_un = self.bot_username.trim().trim_start_matches('@');
        let short_name = self.current_short_name();
        let live_url = if self.hosted_url_mode {
            self.authoritative_hosted_url()
        } else if self.fapp_offline_mode {
            self.url.clone()
        } else {
            self.cached_page_url
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| self.resolved_webview_url())
        };

        lines.push(format!("Title: {title}"));
        if let Some(ref tid) = self.host_tab_id {
            if !tid.trim().is_empty() {
                lines.push(format!("TabID: {}", tid.trim()));
            }
        }
        let kind_label = if self.fapp_offline_mode {
            "Plugin (Offline .fapp)"
        } else {
            "Mini App (Online Web)"
        };
        lines.push(format!("Kind: {kind_label}"));
        if self.fapp_offline_mode {
            if let Some(ref fapp_id) = self.active_fapp_id {
                lines.push(format!("PluginAppID: {fapp_id}"));
            }
        } else if self.hosted_url_mode {
            if let Some(origin) = self.authoritative_hosted_origin() {
                lines.push(format!("Distribution: hostedUrl (Third-Party Web) | Origin: {origin}"));
            }
            if let Some(ref attr) = self.hosted_attribution {
                lines.push(format!("Attribution: {attr}"));
            }
        } else if !bot_un.is_empty() {
            lines.push(format!("Bot: @{bot_un} | ShortName: {short_name}"));
        }
        if !live_url.trim().is_empty() {
            lines.push(format!("URL: {live_url}"));
        }
        if !self.ui_schema.subtitle.trim().is_empty() {
            lines.push(format!("Subtitle: {}", self.ui_schema.subtitle.trim()));
        }
        lines.push(format!(
            "ControlMode: {:?} | WebMCPReady: {}",
            self.control_mode, self.webmcp_page_ready
        ));
        if !self.control_status_text.trim().is_empty() {
            lines.push(format!("Status: {}", self.control_status_text.trim()));
        }
        if let Some(ref toast) = self.status_toast {
            if !toast.trim().is_empty() {
                lines.push(format!("Toast: {}", toast.trim()));
            }
        }
        if !self.webmcp_discovered_tools.is_empty() {
            let tool_list: Vec<String> = self
                .webmcp_discovered_tools
                .iter()
                .take(24)
                .map(|t| {
                    if t.description.trim().is_empty() {
                        t.name.clone()
                    } else {
                        format!("{} ({})", t.name, t.description.trim())
                    }
                })
                .collect();
            lines.push(format!("WebMCP Tools: {}", tool_list.join("; ")));
        }
        if let Some(ref summary) = self.last_webmcp_state_summary {
            if let Ok(json_str) = serde_json::to_string(summary) {
                let clipped: String = json_str.chars().take(2000).collect();
                lines.push(format!("WebMCP State Summary: {clipped}"));
            }
        }
        if !self.ui_schema.widgets.is_empty() {
            let mut widget_lines = Vec::new();
            for w in self.ui_schema.widgets.iter().take(20) {
                let mut parts = Vec::new();
                if !w.label.trim().is_empty() {
                    parts.push(w.label.trim().to_string());
                }
                if !w.value.trim().is_empty() {
                    parts.push(format!("value={}", w.value.trim()));
                }
                if let Some(ref sub) = w.subtitle {
                    if !sub.trim().is_empty() {
                        parts.push(sub.trim().to_string());
                    }
                }
                if !parts.is_empty() {
                    widget_lines.push(format!("- [{}] {}", w.id, parts.join(" | ")));
                }
            }
            if !widget_lines.is_empty() {
                lines.push(format!("UI Widgets:\n{}", widget_lines.join("\n")));
            }
        }
        if let Some(ref main_btn) = self.ui_schema.main_button {
            if main_btn.is_visible && !main_btn.text.trim().is_empty() {
                lines.push(format!("MainButton: {}", main_btn.text.trim()));
            }
        }
        if let Some(ref sec_btn) = self.ui_schema.secondary_button {
            if sec_btn.is_visible && !sec_btn.text.trim().is_empty() {
                lines.push(format!("SecondaryButton: {}", sec_btn.text.trim()));
            }
        }
        if let Some(ref text_snap) = self.cached_page_text_snapshot {
            let trimmed = text_snap.trim();
            if !trimmed.is_empty() {
                let clipped: String = trimmed.chars().take(3000).collect();
                lines.push(format!("Visible Page Content:\n{clipped}"));
            }
        }
        lines.join("\n")
    }

    /// Updates live AI/takeover control status metadata shown in chrome banner and Floating PiP card.
    pub fn apply_control_status(
        &mut self,
        mode: MiniAppControlMode,
        status_text: &str,
        active_tool: Option<&str>,
    ) {
        self.control_mode = mode;
        if !status_text.trim().is_empty() {
            self.control_status_text = status_text.to_string();
        } else if mode == MiniAppControlMode::Idle {
            self.control_status_text = "已完成 · 可展开查看".to_string();
        }
        self.active_webmcp_tool = if mode == MiniAppControlMode::Idle {
            None
        } else {
            active_tool.map(|s| s.to_string())
        };
    }

    fn apply_bridge_origin_and_ready(&mut self, parsed: &serde_json::Value) {
        if let Some(fapp_origin) = self.authoritative_fapp_origin() {
            // Host-authoritative origin for verified offline `.fapp` containers:
            // never let guest JS spoof another app_id or overwrite with opaque `"null"`/`""`.
            self.observed_origin = Some(fapp_origin);
            self.iframe_origin = None;
        } else {
            // Online WebView: never allow guest JS to spoof reserved `fabushi-app:` origins.
            if let Some(orig) = parsed
                .get("observed_origin")
                .or_else(|| parsed.get("observedOrigin"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_reserved_fapp_scheme_origin(s))
            {
                self.observed_origin = Some(orig.to_string());
            }
            if let Some(iorig) = parsed
                .get("iframe_origin")
                .or_else(|| parsed.get("iframeOrigin"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_reserved_fapp_scheme_origin(s))
            {
                self.iframe_origin = Some(iorig.to_string());
            }
        }
        if parsed
            .get("app_ready")
            .or_else(|| parsed.get("appReady"))
            .and_then(|v| v.as_bool())
            == Some(true)
        {
            self.webmcp_app_ready = true;
        }
    }

    /// Emits a deduplicated [`BotWebViewPendingAction::CapabilitiesSynced`] when tools, resources,
    /// or live state summary change on the active Mini App page.
    fn maybe_queue_capabilities_sync(&mut self) {
        let clean_bot = self.bot_username.trim().trim_start_matches('@');
        let short_name = self.current_short_name();
        if clean_bot.is_empty() || short_name.trim().is_empty() {
            return;
        }
        if self.webmcp_discovered_tools.is_empty()
            && self.webmcp_discovered_resources.is_empty()
            && self.last_webmcp_state_summary.is_none()
        {
            return;
        }
        let observed_origin = self.authoritative_fapp_origin().or_else(|| {
            self.observed_origin
                .clone()
                .filter(|s| !is_reserved_fapp_scheme_origin(s))
        });
        let iframe_origin = if self.fapp_offline_mode {
            None
        } else {
            self.iframe_origin
                .clone()
                .filter(|s| !is_reserved_fapp_scheme_origin(s))
        };
        let payload = MiniAppCapabilitiesSyncPayload {
            bot_username: clean_bot.to_string(),
            short_name: short_name.clone(),
            observed_origin,
            iframe_origin,
            tools: self.webmcp_discovered_tools.clone(),
            resources: self.webmcp_discovered_resources.clone(),
            state_summary: self.last_webmcp_state_summary.clone(),
            manifest_version: Some(FAMAP_MANIFEST_SCHEMA_VERSION),
        };
        let Ok(fp) = serde_json::to_string(&payload) else {
            return;
        };
        if self.last_capabilities_sync_fingerprint.as_deref() == Some(fp.as_str()) {
            return;
        }
        let structural_fp = capabilities_structural_fingerprint(&payload);
        let is_structural_change = structural_fp.is_none()
            || self.last_capabilities_structural_fingerprint.as_deref()
                != structural_fp.as_deref();
        if !is_structural_change
            && self
                .last_telemetry_capabilities_sync_at
                .is_some_and(|t| t.elapsed() < MINIAPP_TELEMETRY_SYNC_THROTTLE)
        {
            return;
        }
        self.last_capabilities_sync_fingerprint = Some(fp);
        self.last_capabilities_structural_fingerprint = structural_fp;
        self.last_telemetry_capabilities_sync_at = Some(std::time::Instant::now());
        // Coalesce any still-queued CapabilitiesSynced for the same app so bursts never spam WS.
        self.pending_actions.retain(|act| {
            !matches!(
                act,
                BotWebViewPendingAction::CapabilitiesSynced(prev)
                    if prev.bot_username.eq_ignore_ascii_case(clean_bot)
                        && prev.short_name.eq_ignore_ascii_case(&short_name)
            )
        });
        self.pending_actions
            .push_back(BotWebViewPendingAction::CapabilitiesSynced(payload));
    }

    /// Probes the attached native `WKWebView` for WebMCP readiness (`window.__GPUI_WEBMCP__.checkReady()`),
    /// ensuring already-loaded documents or iframe wrappers respond immediately even when the UI is idle.
    pub fn probe_webmcp_ready(&mut self) {
        if !self.should_inject_webview_bridge()
            || self.webmcp_page_ready
            || self.last_load_error.is_some()
        {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            if MacOsWkWebView::is_headless_or_offline_test_env() {
                return;
            }
            if let Some(ref wv) = self.macos_webview {
                self.webmcp_ready_probe_sent = true;
                wv.evaluate_js(
                    "try{window.__GPUI_WEBMCP__&&typeof window.__GPUI_WEBMCP__.checkReady==='function'&&window.__GPUI_WEBMCP__.checkReady();}catch(_){}",
                );
            }
        }
    }

    /// Enqueues or immediately executes a server or local WebMCP command against this Mini App WebView.
    pub fn dispatch_webmcp_command(&mut self, cmd: MiniAppWebMcpCommand) {
        if cmd.operation == "request_takeover" {
            self.control_mode = MiniAppControlMode::WaitingForTakeover;
            self.control_status_text = cmd
                .status_message
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "AI 请求您手动接管小程序".to_string());
            self.active_webmcp_tool = None;
            self.is_open = true;
            self.is_floating_pip = false;
            self.disclaimer_accepted = true;
            self.sync_host_lifecycle_state();
            return;
        }

        if self.hosted_url_mode && !self.should_inject_webview_bridge() {
            self.active_webmcp_tool = None;
            self.control_mode = MiniAppControlMode::Idle;
            self.control_status_text = "第三方网页小程序未启用 WebMCP 桥接".to_string();
            self.pending_actions
                .push_back(BotWebViewPendingAction::WebMcpResponseReady(
                    MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        result: serde_json::json!({
                            "unavailable": true,
                            "reason": "hosted_bridge_disabled",
                            "operation": cmd.operation,
                            "tool_name": cmd.tool_name,
                            "resource_uri": cmd.resource_uri,
                        }),
                        error: Some(
                            "该第三方网页小程序已禁用宿主桥接脚本，不支持 WebMCP 自动化操控"
                                .to_string(),
                        ),
                        tools: Vec::new(),
                        resources: None,
                        state_summary: self.last_webmcp_state_summary.clone(),
                        control_mode: MiniAppControlMode::Idle,
                        observed_origin: self.observed_origin.clone(),
                        iframe_origin: self.iframe_origin.clone(),
                        app_ready: self.webmcp_app_ready,
                        execution_surface: None,
                        tab_id: self.host_tab_id.clone(),
                    },
                ));
            return;
        }

        if !self.is_open {
            self.set_native_webview_allow_focus(false);
        }
        self.control_mode = MiniAppControlMode::AiControlling;
        self.sync_host_lifecycle_state();
        self.active_webmcp_tool = cmd
            .tool_name
            .clone()
            .or_else(|| (cmd.operation == "read_resource").then(|| cmd.resource_uri.clone()).flatten());
        let app_title_opt = (!self.ui_schema.title.trim().is_empty())
            .then_some(self.ui_schema.title.as_str());
        self.control_status_text = cmd
            .status_message
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if cmd.operation == "read_resource" {
                    cmd.resource_uri
                        .as_deref()
                        .map(|u| format!("正在读取资源 {u}"))
                        .unwrap_or_else(|| "AI 正在读取小程序资源".to_string())
                } else {
                    cmd.tool_name
                        .as_deref()
                        .map(|t| {
                            format!(
                                "正在调用 {}",
                                format_miniapp_tool_display_label(t, app_title_opt)
                            )
                        })
                        .unwrap_or_else(|| "AI 正在读取小程序状态".to_string())
                }
            });
        self.pending_webmcp_queue.push_back(cmd);
        self.flush_pending_webmcp_queue();
        if !self.pending_webmcp_queue.is_empty() && !self.webmcp_page_ready && !self.is_loading {
            self.probe_webmcp_ready();
        }
    }

    /// Flushes queued WebMCP commands into the live `WKWebView`, or returns an honest structured
    /// `desktop_webview_unavailable` error when no embedded WebView exists on this platform.
    pub fn flush_pending_webmcp_queue(&mut self) {
        self.flush_pending_webmcp_queue_inner(false);
    }

    /// Force-flushes queued WebMCP commands directly into `window.__GPUI_WEBMCP__.invoke(...)`
    /// after the bounded ready-recovery grace window expires so commands never stay stranded
    /// indefinitely if `__gpui_webmcp_page_ready` was missed or delayed.
    pub fn flush_pending_webmcp_queue_force(&mut self) {
        self.flush_pending_webmcp_queue_inner(true);
    }

    fn flush_pending_webmcp_queue_inner(&mut self, allow_unready_fallback: bool) {
        if self.pending_webmcp_queue.is_empty() {
            return;
        }
        #[cfg(target_os = "macos")]
        let webview_unavailable = MacOsWkWebView::is_headless_or_offline_test_env();
        #[cfg(not(target_os = "macos"))]
        let webview_unavailable = {
            let _ = allow_unready_fallback;
            true
        };

        if webview_unavailable {
            let auth_origin = self
                .authoritative_fapp_origin()
                .or_else(|| self.observed_origin.clone());
            let iframe_origin = if self.fapp_offline_mode {
                None
            } else {
                self.iframe_origin.clone()
            };
            while let Some(cmd) = self.pending_webmcp_queue.pop_front() {
                clear_pending_webmcp_native_upload_paths(&cmd.request_id);
                self.active_webmcp_tool = None;
                self.control_mode = MiniAppControlMode::Idle;
                self.control_status_text = "当前平台无嵌入式 WebView".to_string();
                self.pending_actions
                    .push_back(BotWebViewPendingAction::WebMcpResponseReady(
                        MiniAppWebMcpResponse {
                            request_id: cmd.request_id,
                            ok: false,
                            result: serde_json::json!({
                                "unavailable": true,
                                "reason": "desktop_webview_unavailable",
                                "operation": cmd.operation,
                                "tool_name": cmd.tool_name,
                                "resource_uri": cmd.resource_uri,
                            }),
                            error: Some(
                                "desktop_webview_unavailable: embedded WebView is not available on this platform; server_action fallback may be used"
                                    .to_string(),
                            ),
                            tools: Vec::new(),
                            resources: None,
                            state_summary: self.last_webmcp_state_summary.clone(),
                            control_mode: MiniAppControlMode::Idle,
                            observed_origin: auth_origin.clone(),
                            iframe_origin: iframe_origin.clone(),
                            app_ready: self.webmcp_app_ready,
                            execution_surface: None,
                            tab_id: self.host_tab_id.clone(),
                        },
                    ));
            }
            return;
        }

        #[cfg(target_os = "macos")]
        {
            if !self.webmcp_page_ready && !allow_unready_fallback {
                return;
            }
            if !self.should_inject_webview_bridge() {
                return;
            }
            if allow_unready_fallback && !self.webmcp_page_ready {
                self.probe_webmcp_ready();
            }
            let Some(ref wv) = self.macos_webview else {
                return;
            };
            while let Some(cmd) = self.pending_webmcp_queue.pop_front() {
                if let Some(native_paths) = take_pending_webmcp_native_upload_paths(&cmd.request_id) {
                    wv.arm_next_file_chooser_paths(native_paths);
                }
                let js = build_webmcp_invoke_js(&cmd);
                wv.evaluate_js(&js);
            }
        }
    }

    /// Arms a single bounded one-shot recovery timer when queued WebMCP commands are waiting on a
    /// loaded `WKWebView` whose `__gpui_webmcp_page_ready` handshake has not arrived yet:
    /// sends one retry `checkReady()` probe at +1.0s, then force-flushes directly into
    /// `window.__GPUI_WEBMCP__.invoke(...)` at +2.5s (0% idle polling).
    pub fn schedule_webmcp_ready_recovery(&mut self, cx: &mut Context<Self>) {
        if !self.should_force_flush_unready_webmcp_queue() || self.webmcp_ready_fallback_armed {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            if MacOsWkWebView::is_headless_or_offline_test_env() || self.macos_webview.is_none() {
                return;
            }
            self.webmcp_ready_fallback_armed = true;
            self.webmcp_ready_fallback_gen = self.webmcp_ready_fallback_gen.wrapping_add(1);
            let expected_gen = self.webmcp_ready_fallback_gen;
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                app.background_executor()
                    .timer(std::time::Duration::from_millis(
                        WEBMCP_READY_RECOVERY_REPROBE_MS,
                    ))
                    .await;
                let still_waiting = weak
                    .update(app, |this, _| {
                        if this.webmcp_ready_fallback_gen != expected_gen {
                            return false;
                        }
                        if !this.should_force_flush_unready_webmcp_queue() {
                            this.webmcp_ready_fallback_armed = false;
                            return false;
                        }
                        this.probe_webmcp_ready();
                        true
                    })
                    .unwrap_or(false);
                if !still_waiting {
                    return;
                }
                let remaining_ms =
                    WEBMCP_READY_RECOVERY_GRACE_MS.saturating_sub(WEBMCP_READY_RECOVERY_REPROBE_MS);
                if remaining_ms > 0 {
                    app.background_executor()
                        .timer(std::time::Duration::from_millis(remaining_ms))
                        .await;
                }
                let _ = weak.update(app, |this, cx| {
                    if this.webmcp_ready_fallback_gen != expected_gen {
                        return;
                    }
                    this.webmcp_ready_fallback_armed = false;
                    if !this.should_force_flush_unready_webmcp_queue() {
                        return;
                    }
                    eprintln!(
                        "[webmcp] WARN: __gpui_webmcp_page_ready not received within {}ms (bot={}, short={}); force-flushing {} queued WebMCP command(s)",
                        WEBMCP_READY_RECOVERY_GRACE_MS,
                        this.bot_username,
                        this.current_short_name(),
                        this.pending_webmcp_queue.len()
                    );
                    this.flush_pending_webmcp_queue_force();
                    if !this.pending_actions.is_empty() {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = cx;
        }
    }

    /// Detaches and releases the native child `WKWebView` (`removeFromSuperview`).
    pub fn destroy_native_webview(&mut self) {
        self.clear_occlusion_snapshot();
        self.bump_fapp_rpc_session_gen();
        self.last_canvas_bounds = None;
        self.popover_dismiss_passthrough = false;
        self.native_keyboard_focused = false;
        self.pending_native_focus_claim = false;
        self.native_surface_hidden = true;
        self.host_power_mode = MiniAppHostPowerMode::Suspended;
        self.last_emitted_host_lifecycle = None;
        self.attached_webview_posture = None;
        self.webmcp_ready_fallback_armed = false;
        self.webmcp_ready_fallback_gen = self.webmcp_ready_fallback_gen.wrapping_add(1);
        self.native_nav_in_flight = false;
        self.native_initial_load_settled = false;
        self.online_load_watchdog_armed = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        #[cfg(target_os = "macos")]
        {
            if let Some(mut wv) = self.macos_webview.take() {
                wv.destroy();
            }
            self.bridge_listener_started = false;
            self.last_snapshot_requested_at = None;
            self.snapshot_refresh_gen = self.snapshot_refresh_gen.wrapping_add(1);
            self.last_synced_allow_focus = None;
            self.last_synced_drag_passthrough = None;
            self.last_synced_popover_passthrough = None;
        }
    }

    /// Reloads the live `WKWebView` when attached, re-loads offline `.fapp` locally when in
    /// offline mode without an attached WebView, or queues an HTTP reload action otherwise.
    pub fn reload_webview(&mut self) {
        self.bump_fapp_rpc_session_gen();
        self.last_load_error = None;
        self.webmcp_page_ready = false;
        self.webmcp_iframe_ready = false;
        self.webmcp_needs_rediscover = true;
        self.webmcp_ready_probe_sent = false;
        self.webmcp_ready_fallback_armed = false;
        self.webmcp_ready_fallback_gen = self.webmcp_ready_fallback_gen.wrapping_add(1);
        self.online_load_watchdog_armed = false;
        self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
        self.webmcp_discovered_tools.clear();
        self.snapshot_dirty = true;
        self.last_emitted_host_lifecycle = None;
        self.webmcp_discovered_resources.clear();
        self.observed_origin = self.authoritative_fapp_origin();
        self.iframe_origin = None;
        self.webmcp_app_ready = false;
        self.reset_capabilities_sync_tracking();
        let tore_down_mismatched = self.ensure_native_webview_posture_matches();
        if self.fapp_offline_mode {
            if let (Some(host), Some(app_id)) = (self.fapp_host.clone(), self.active_fapp_id.clone())
            {
                if let Ok(loopback_opt) = host.resolve_interactive_loopback_entry_url(&app_id) {
                    self.fapp_loopback_url = loopback_opt;
                }
            }
        }
        #[cfg(target_os = "macos")]
        if self.macos_webview.is_some() {
            let resolved_url = self.resolved_webview_url();
            let can_load_url = self.should_load_native_webview_url()
                && (resolved_url.starts_with("http://")
                    || resolved_url.starts_with("https://")
                    || is_fabushi_app_uri(&resolved_url));
            let started = if let Some(ref mut wv) = self.macos_webview {
                if can_load_url {
                    wv.reload_or_load_url(&resolved_url)
                } else {
                    wv.reload();
                    true
                }
            } else {
                false
            };
            self.is_loading = false;
            if started && !self.fapp_offline_mode {
                self.native_nav_in_flight = true;
                self.native_initial_load_settled = false;
            } else if !started {
                self.native_nav_in_flight = false;
                let _ = self.drain_native_bridge_events();
            }
            return;
        }
        // Offline `.fapp` containers reload locally via `load_fapp_offline` (never legacy online RPC).
        if self.fapp_offline_mode {
            if let (Some(host), Some(app_id)) = (self.fapp_host.clone(), self.active_fapp_id.clone())
            {
                let keep_mode = self.presentation_mode;
                if self.load_fapp_offline(host, &app_id).is_ok() {
                    self.presentation_mode = keep_mode;
                }
            }
            self.is_loading = false;
            return;
        }
        // Standalone `hostedUrl` containers do NOT use legacy
        // `/api/v1/miniapps/{bot}/{short}/launch` reload RPCs.
        if self.hosted_url_mode {
            self.is_loading = false;
            self.native_nav_in_flight = true;
            self.native_initial_load_settled = false;
            return;
        }
        // If we just tore down a posture-mismatched WebView while already holding a valid
        // `launch_context`, let the next frame immediately re-attach with the corrected bridge
        // config instead of discarding launch state via a redundant HTTP reload.
        if tore_down_mismatched && (self.launch_context.is_some() || self.active_bot.is_some()) {
            self.is_loading = false;
            self.native_nav_in_flight = !self.fapp_offline_mode;
            self.native_initial_load_settled = false;
            return;
        }
        self.is_loading = true;
        self.native_nav_in_flight = false;
        self.native_initial_load_settled = false;
        self.pending_actions.push_back(BotWebViewPendingAction::Reload {
            bot_username: self.bot_username.clone(),
            short_name: self.current_short_name(),
            chat_id: self.target_chat_i64(),
            custom_url: gpui_telegram_proto::miniapp_contracts::sanitize_webapp_custom_url(&self.url),
        });
    }

    /// Returns `true` when the embedded native `WKWebView` claimed macOS `firstResponder`
    /// (user clicked inside a SidePanel/Floating MiniApp) and `AppShell` has not consumed it yet.
    pub fn has_pending_native_focus_claim(&self) -> bool {
        if self.pending_native_focus_claim {
            return true;
        }
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            return !wv.is_hidden() && wv.has_pending_became_first_responder();
        }
        false
    }

    /// Consumes any pending native `WKWebView` focus claim so `AppShell` blurs GPUI inline inputs.
    pub fn take_native_focus_claim(&mut self) -> bool {
        let pending = std::mem::take(&mut self.pending_native_focus_claim);
        #[cfg(target_os = "macos")]
        {
            let native = self
                .macos_webview
                .as_ref()
                .is_some_and(|wv| wv.take_became_first_responder());
            pending || native
        }
        #[cfg(not(target_os = "macos"))]
        {
            pending
        }
    }

    /// Consumes a pending user-initiated focus claim and grants active keyboard focus to this
    /// embedded Mini App, notifying its JS bridge (`host.focusChanged { focused: true }`) when permitted.
    pub fn grant_native_focus_from_claim(&mut self) -> bool {
        if !self.allows_native_webview_keyboard_focus() {
            self.clear_native_focus_claim();
            return false;
        }
        if !self.take_native_focus_claim() {
            return false;
        }
        self.native_keyboard_focused = true;
        #[cfg(target_os = "macos")]
        {
            let allow_bridge_js = self.should_inject_webview_bridge() || self.fapp_offline_mode;
            let focus_interactive_canvas = self.fapp_loopback_url.is_some();
            if allow_bridge_js {
                if let Some(ref mut wv) = self.macos_webview {
                    wv.notify_host_focus_changed(true, "user_click");
                    if focus_interactive_canvas {
                        wv.evaluate_js(
                            "try{window.focus();var c=document.querySelector('canvas');if(c){if(!c.hasAttribute('tabindex'))c.setAttribute('tabindex','-1');c.focus({preventScroll:true});}}catch(_){}",
                        );
                    }
                }
            }
        }
        self.sync_host_lifecycle_state();
        true
    }

    /// Yields keyboard focus from this embedded Mini App back to host GPUI:
    /// clears pending focus claims & queued `BecameFirstResponder` events, revokes WebView
    /// keyboard focus authorization (blocking programmatic JS `.focus()` steals), blurs any
    /// active DOM/shadow/iframe input element, emits `host.focusChanged { focused: false }`
    /// (when bridge injection is enabled), and restores macOS `NSWindow.firstResponder` to `GPUIView`.
    pub fn yield_native_focus_to_host(&mut self, reason: &str) -> bool {
        let had_focus = self.native_keyboard_focused || self.pending_native_focus_claim;
        self.native_keyboard_focused = false;
        self.pending_native_focus_claim = false;
        #[cfg(target_os = "macos")]
        let native_yielded = if let Some(ref mut wv) = self.macos_webview {
            wv.yield_keyboard_focus_to_host(reason)
        } else {
            false
        };
        #[cfg(not(target_os = "macos"))]
        let native_yielded = {
            let _ = reason;
            false
        };
        self.sync_host_lifecycle_state();
        had_focus || native_yielded
    }

    /// Clears any stale pending native `WKWebView` focus claim and yields focus back to host GPUI.
    pub fn clear_native_focus_claim(&mut self) {
        let _ = self.yield_native_focus_to_host("host_input_focused");
    }

    /// Compact fingerprint of GPUI-visible chrome & pending shell actions used to suppress
    /// redundant `cx.notify()` full redraws on silent background Mini App RPC / state messages.
    pub fn chrome_notify_fingerprint(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.pending_actions.len().hash(&mut h);
        self.pending_native_focus_claim.hash(&mut h);
        self.is_open.hash(&mut h);
        self.is_loading.hash(&mut h);
        self.native_nav_in_flight.hash(&mut h);
        self.native_initial_load_settled.hash(&mut h);
        self.last_load_error.hash(&mut h);
        self.status_toast.hash(&mut h);
        self.header_color_override.hash(&mut h);
        self.background_color_override.hash(&mut h);
        self.ui_schema.title.hash(&mut h);
        self.ui_schema.back_button_visible.hash(&mut h);
        self.ui_schema.settings_button_visible.hash(&mut h);
        if let Some(ref b) = self.ui_schema.main_button {
            (
                b.is_visible,
                b.is_active,
                b.is_progress_visible,
                &b.text,
                &b.color,
                &b.text_color,
            )
                .hash(&mut h);
        }
        if let Some(ref b) = self.ui_schema.secondary_button {
            (
                b.is_visible,
                b.is_active,
                b.is_progress_visible,
                &b.text,
                &b.color,
                &b.text_color,
            )
                .hash(&mut h);
        }
        self.write_access_prompt_open.hash(&mut h);
        self.confirm_close_open.hash(&mut h);
        self.closing_confirmation.hash(&mut h);
        if let Some(ref p) = self.custom_popup {
            (&p.title, &p.message, p.buttons.len()).hash(&mut h);
        }
        let ctrl_tag: u8 = match self.control_mode {
            MiniAppControlMode::Idle => 0,
            MiniAppControlMode::AiControlling => 1,
            MiniAppControlMode::WaitingForTakeover => 2,
            MiniAppControlMode::UserTakeover => 3,
        };
        ctrl_tag.hash(&mut h);
        self.control_status_text.hash(&mut h);
        self.active_webmcp_tool.hash(&mut h);
        if self.is_floating_pip || self.control_mode != MiniAppControlMode::Idle {
            if let Some(ref s) = self.last_webmcp_state_summary {
                s.to_string().hash(&mut h);
            }
        }
        h.finish()
    }

    /// Drains queued JS->Rust bridge & lifecycle events and completed BGRA8 freeze-frame snapshots
    /// from the native `WKWebView` and dispatches them.
    pub fn drain_native_bridge_events(&mut self) -> bool {
        self.drain_native_bridge_events_with_cx(None)
    }

    fn drain_native_bridge_events_with_cx(&mut self, mut cx: Option<&mut Context<Self>>) -> bool {
        #[cfg(target_os = "macos")]
        {
            const MAX_DEFERRED_FAPP_RPCS: usize = 256;
            let mut changed = false;
            if let Some(entity_cx) = cx.as_deref_mut() {
                while let Some(req) = self.deferred_fapp_rpcs.pop_front() {
                    if self.fapp_offline_mode && !self.hosted_url_mode {
                        let _ = self.spawn_fabushi_host_rpc_async(req, entity_cx);
                    }
                }
            }
            if let Some(snap) = self
                .macos_webview
                .as_ref()
                .and_then(|wv| wv.take_pending_bgra_snapshot())
            {
                let (w, h) = (snap.width, snap.height);
                if let Some(img) =
                    crate::views::app_shell::webview_occlusion::bgra8_snapshot_to_render_image(
                        w, h, snap.bgra,
                    )
                {
                    self.apply_occlusion_snapshot_image(img, w, h);
                    if self.external_modal_occluding
                        || self.menu_open
                        || self.write_access_prompt_open
                        || self.confirm_close_open
                        || self.custom_popup.is_some()
                    {
                        changed = true;
                    }
                }
            }
            let (events, deferred_outcomes) = match self.macos_webview.as_ref() {
                Some(wv) => (wv.drain_miniapp_events(), wv.drain_deferred_fapp_outcomes()),
                None => {
                    return changed
                        || !self.pending_actions.is_empty()
                        || (cx.is_none() && !self.deferred_fapp_rpcs.is_empty());
                }
            };
            for (app_id, expected_gen, outcome) in deferred_outcomes {
                if self.fapp_rpc_session_gen == expected_gen
                    && self.fapp_offline_mode
                    && !self.hosted_url_mode
                    && self.bound_fapp_app_id().as_deref() == Some(app_id.as_str())
                {
                    let before_fp = self.chrome_notify_fingerprint();
                    let before_actions = self.pending_actions.len();
                    self.apply_fapp_rpc_dispatch_outcome(&app_id, outcome);
                    if self.chrome_notify_fingerprint() != before_fp
                        || self.pending_actions.len() != before_actions
                        || !self.pending_actions.is_empty()
                    {
                        changed = true;
                    }
                }
            }
            if events.is_empty() {
                return changed
                    || !self.pending_actions.is_empty()
                    || (cx.is_none() && !self.deferred_fapp_rpcs.is_empty());
            }
            for ev in events {
                match ev {
                    WkWebViewEvent::BridgeMessage {
                        event_type,
                        event_data,
                    } => {
                        if event_type == "__gpui_visual_dirty" {
                            self.snapshot_dirty = true;
                        } else if event_type.trim() == "__fabushi_host_rpc" {
                            if self.fapp_offline_mode && !self.hosted_url_mode {
                                if let Some(entity_cx) = cx.as_deref_mut() {
                                    let _ = self.spawn_fabushi_host_rpc_async(event_data, entity_cx);
                                } else {
                                    if self.deferred_fapp_rpcs.len() >= MAX_DEFERRED_FAPP_RPCS {
                                        self.deferred_fapp_rpcs.pop_front();
                                    }
                                    self.deferred_fapp_rpcs.push_back(event_data);
                                    changed = true;
                                }
                            }
                        } else if self.should_inject_webview_bridge() {
                            let before_fp = self.chrome_notify_fingerprint();
                            let before_actions = self.pending_actions.len();
                            let was_ready = self.webmcp_page_ready;
                            self.handle_bridge_event(&event_type, &event_data);
                            if !was_ready && self.webmcp_page_ready {
                                self.last_emitted_host_lifecycle = None;
                                self.sync_host_lifecycle_state();
                            }
                            if self.chrome_notify_fingerprint() != before_fp
                                || self.pending_actions.len() != before_actions
                                || !self.pending_actions.is_empty()
                            {
                                changed = true;
                            }
                        }
                    }
                    WkWebViewEvent::NavigationFailed { url, error } => {
                        self.handle_native_navigation_failed(&url, &error);
                        self.sync_host_lifecycle_state();
                        changed = true;
                    }
                    WkWebViewEvent::LoadingChanged { is_loading } => {
                        if is_loading {
                            if !self.native_nav_in_flight {
                                self.native_nav_in_flight = true;
                                changed = true;
                            }
                        } else {
                            let was_in_flight = self.native_nav_in_flight;
                            let was_settled = self.native_initial_load_settled;
                            self.native_nav_in_flight = false;
                            self.native_initial_load_settled = true;
                            self.online_load_watchdog_armed = false;
                            self.online_load_watchdog_gen =
                                self.online_load_watchdog_gen.wrapping_add(1);
                            if was_in_flight || !was_settled {
                                changed = true;
                            }
                            self.snapshot_dirty = true;
                            self.last_emitted_host_lifecycle = None;
                            self.sync_host_lifecycle_state();
                            if self.should_inject_webview_bridge()
                                && !self.webmcp_page_ready
                                && self.last_load_error.is_none()
                            {
                                self.probe_webmcp_ready();
                                if !self.pending_webmcp_queue.is_empty() {
                                    changed = true;
                                }
                            }
                        }
                    }
                    WkWebViewEvent::NavigationChanged { url, .. } => {
                        self.snapshot_dirty = true;
                        self.last_emitted_host_lifecycle = None;
                        self.sync_host_lifecycle_state();
                        if self.hosted_url_mode && browser_policy::is_public_http_url(&url) {
                            self.update_authoritative_hosted_navigation(&url, None);
                            changed = true;
                        }
                        if (url.starts_with("http://")
                            || url.starts_with("https://")
                            || is_fabushi_app_uri(&url))
                            && self.last_load_error.is_some()
                        {
                            self.last_load_error = None;
                            changed = true;
                        }
                    }
                    WkWebViewEvent::FabushiHostRpc { request_json } => {
                        if self.fapp_offline_mode && !self.hosted_url_mode {
                            if let Some(entity_cx) = cx.as_deref_mut() {
                                let _ = self.spawn_fabushi_host_rpc_async(request_json, entity_cx);
                            } else {
                                if self.deferred_fapp_rpcs.len() >= MAX_DEFERRED_FAPP_RPCS {
                                    self.deferred_fapp_rpcs.pop_front();
                                }
                                self.deferred_fapp_rpcs.push_back(request_json);
                                changed = true;
                            }
                        }
                    }
                    WkWebViewEvent::FabushiAppCrashed { reason, .. } => {
                        if self.fapp_offline_mode && !self.hosted_url_mode {
                            self.handle_fabushi_app_crash(&reason);
                            changed = true;
                        }
                    }
                    WkWebViewEvent::BecameFirstResponder => {
                        if self.allows_native_webview_keyboard_focus() {
                            self.pending_native_focus_claim = true;
                            changed = true;
                        }
                    }
                    WkWebViewEvent::TitleChanged { title } => {
                        if self.hosted_url_mode && !title.trim().is_empty() {
                            let cur_url = self.authoritative_hosted_url();
                            let cur_origin = self.authoritative_hosted_origin();
                            if let Some(ref collector) = self.hosted_host_facts {
                                collector.update_current_page(&cur_url, cur_origin, &title);
                            }
                            self.cached_page_title = Some(title.trim().chars().take(240).collect());
                            changed = true;
                        }
                    }
                    WkWebViewEvent::OpenInNewTab { url }
                    | WkWebViewEvent::PopupRequested { url } => {
                        if self.hosted_url_mode && browser_policy::is_public_http_url(&url) {
                            self.record_blocked_hosted_navigation(
                                &url,
                                "Out-of-origin navigation opened in external system browser",
                            );
                            self.pending_actions.push_back(
                                BotWebViewPendingAction::OpenInBrowser { path: url },
                            );
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
            if !self.pending_actions.is_empty()
                || (cx.is_none() && !self.deferred_fapp_rpcs.is_empty())
            {
                changed = true;
            }
            changed
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &mut cx;
            !self.pending_actions.is_empty()
        }
    }

    /// Synchronizes child macOS `WKWebView` attachment, URL, frame bounds, and bridge wakeup task.
    pub fn sync_native_webview(
        &mut self,
        window: &mut Window,
        bounds: Bounds<Pixels>,
        visible: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let bw = f32::from(bounds.size.width);
        let bh = f32::from(bounds.size.height);
        if bw > 1.0 && bh > 1.0 {
            if let Some(prev) = self.last_canvas_bounds {
                if (f32::from(prev.size.width) - bw).abs() > 2.0
                    || (f32::from(prev.size.height) - bh).abs() > 2.0
                {
                    self.snapshot_dirty = true;
                }
            }
            self.last_canvas_bounds = Some(bounds);
        }
        let has_load_error = self.last_load_error.is_some();
        let effective_visible =
            is_native_surface_effectively_visible(visible, has_load_error, bw, bh);
        self.native_surface_hidden = !effective_visible;
        #[cfg(target_os = "macos")]
        {
            if MacOsWkWebView::is_headless_or_offline_test_env() {
                self.sync_host_lifecycle_state();
                return !self.pending_actions.is_empty();
            }
            if let Some(ref wv) = self.macos_webview {
                if !wv.matches_window(window) {
                    self.destroy_native_webview();
                }
            }
            // Self-heal any attached WebView whose bridge/isolation posture no longer matches
            // (e.g., preventing a bridgeless hostedUrl WebView from ever serving a bridge-enabled Mini App).
            self.ensure_native_webview_posture_matches();
            if self.macos_webview.is_none() && self.should_attach_native_webview() {
                let desired_posture = self.desired_native_webview_posture();
                let attached = if self.hosted_url_mode || !self.should_inject_webview_bridge() {
                    let app_key = self
                        .isolated_app_id
                        .as_deref()
                        .or(self.app_id.as_deref())
                        .unwrap_or("hosted-web");
                    let cfg = WkWebViewConfig::hosted_web_isolated(
                        app_key,
                        self.account_scope_slug.as_deref(),
                        self.allowed_nav_origins.clone(),
                        self.should_inject_webview_bridge(),
                    );
                    MacOsWkWebView::attach_with_config(window, cfg)
                } else if self.fapp_loopback_url.is_some() {
                    let cfg = match desired_posture
                        .profile_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(pid) => WkWebViewConfig::miniapp_for_profile(pid),
                        None => WkWebViewConfig::miniapp_default(),
                    }
                    .with_disable_navigation_gestures(true);
                    MacOsWkWebView::attach_with_config(window, cfg)
                } else {
                    MacOsWkWebView::attach_for_profile(
                        window,
                        desired_posture.profile_id.as_deref(),
                    )
                };
                if let Some((wv, mut rx)) = attached {
                    self.attached_webview_posture = Some(desired_posture);
                    self.macos_webview = Some(wv);
                    self.sync_fapp_fast_path_to_webview();
                    self.last_synced_allow_focus = None;
                    self.last_synced_drag_passthrough = None;
                    self.last_synced_popover_passthrough = None;
                    self.last_emitted_host_lifecycle = None;
                    if !self.bridge_listener_started {
                        self.bridge_listener_started = true;
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            while rx.recv().await.is_some() {
                                let alive = weak
                                    .update(app, |this, cx| {
                                        let was_ready = this.webmcp_page_ready;
                                        let had_change =
                                            this.drain_native_bridge_events_with_cx(Some(cx));
                                        if !was_ready && this.webmcp_page_ready {
                                            this.schedule_post_load_snapshot_refreshes(cx);
                                        }
                                        if this.should_arm_online_load_watchdog()
                                            && !this.online_load_watchdog_armed
                                        {
                                            this.schedule_online_load_watchdog(cx);
                                        }
                                        if this.should_force_flush_unready_webmcp_queue()
                                            && !this.webmcp_ready_fallback_armed
                                        {
                                            this.schedule_webmcp_ready_recovery(cx);
                                        }
                                        if this.snapshot_dirty
                                            && !this.native_nav_in_flight
                                            && !this.external_modal_occluding
                                            && this.host_window_active
                                            && (this.cached_occlusion_snapshot.is_none()
                                                || this.last_snapshot_requested_at.is_none_or(|t| {
                                                    t.elapsed() >= MINIAPP_PASSIVE_SNAPSHOT_COOLDOWN
                                                }))
                                        {
                                            this.request_native_occlusion_snapshot(false);
                                        }
                                        if had_change || !this.pending_actions.is_empty() {
                                            cx.notify();
                                        }
                                    })
                                    .is_ok();
                                if !alive {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                }
            }
            self.sync_fapp_fast_path_to_webview();
            let mut had_events = self.drain_native_bridge_events_with_cx(Some(cx));
            let can_load = self.should_load_native_webview_url();
            let resolved_url_opt = can_load.then(|| self.resolved_webview_url());
            let allow_bridge_js = self.should_inject_webview_bridge();
            let allow_focus = self.allows_native_webview_keyboard_focus() && effective_visible;
            let mut loaded_new_url = false;
            let mut load_url_rejected = false;
            if let Some(ref mut wv) = self.macos_webview {
                if self.last_synced_drag_passthrough != Some(self.drag_passthrough) {
                    wv.set_drag_passthrough(self.drag_passthrough);
                    self.last_synced_drag_passthrough = Some(self.drag_passthrough);
                }
                if self.last_synced_popover_passthrough != Some(self.popover_dismiss_passthrough) {
                    wv.set_popover_passthrough(self.popover_dismiss_passthrough);
                    self.last_synced_popover_passthrough = Some(self.popover_dismiss_passthrough);
                }
                if let Some(ref resolved_url) = resolved_url_opt {
                    if resolved_url.starts_with("http://")
                        || resolved_url.starts_with("https://")
                        || is_fabushi_app_uri(resolved_url)
                    {
                        let same_url = wv.loaded_url() == resolved_url.as_str();
                        if !same_url && !has_load_error {
                            let is_fapp = is_fabushi_app_uri(resolved_url) || self.fapp_offline_mode;
                            if is_fapp {
                                if let Some(ref host) = self.fapp_host {
                                    set_active_desktop_fapp_host(Some(Arc::clone(host)));
                                }
                            }
                            self.webmcp_ready_probe_sent = false;
                            self.webmcp_ready_fallback_armed = false;
                            self.webmcp_ready_fallback_gen =
                                self.webmcp_ready_fallback_gen.wrapping_add(1);
                            self.online_load_watchdog_armed = false;
                            self.online_load_watchdog_gen =
                                self.online_load_watchdog_gen.wrapping_add(1);
                            self.last_load_error = None;
                            self.snapshot_dirty = true;
                            self.last_emitted_host_lifecycle = None;
                            if wv.load_url(resolved_url) {
                                loaded_new_url = true;
                                if !is_fapp {
                                    self.native_nav_in_flight = true;
                                    self.native_initial_load_settled = false;
                                } else {
                                    self.native_nav_in_flight = false;
                                }
                            } else {
                                self.native_nav_in_flight = false;
                                load_url_rejected = true;
                            }
                        } else if same_url
                            && allow_bridge_js
                            && !has_load_error
                            && !self.webmcp_page_ready
                            && !self.webmcp_ready_probe_sent
                        {
                            self.webmcp_ready_probe_sent = true;
                            wv.evaluate_js(
                                "try{window.__GPUI_WEBMCP__&&typeof window.__GPUI_WEBMCP__.checkReady==='function'&&window.__GPUI_WEBMCP__.checkReady();}catch(_){}",
                            );
                        }
                    }
                }
                let effective_visible_now = effective_visible && !load_url_rejected;
                if effective_visible_now {
                    let zoom = if self.is_floating_pip && !self.is_open {
                        0.78
                    } else {
                        1.0
                    };
                    wv.set_page_zoom(zoom);
                    wv.sync_bounds(bounds, true);
                } else if self.is_floating_pip && !has_load_error && !load_url_rejected {
                    wv.park_for_pip();
                    self.last_synced_allow_focus = Some(false);
                } else {
                    wv.sync_bounds(bounds, false);
                    self.last_synced_allow_focus = Some(false);
                }
                // Sync allow_first_responder AFTER sync_bounds/park_for_pip so a transient
                // <2px or hidden frame can never leave last_synced_allow_focus out of sync with
                // WKWebView's internal `allow_first_responder` flag.
                let effective_allow_focus = allow_focus && !wv.is_hidden();
                if self.last_synced_allow_focus != Some(effective_allow_focus) {
                    wv.set_allow_first_responder(effective_allow_focus);
                    self.last_synced_allow_focus = Some(effective_allow_focus);
                }
            }
            if load_url_rejected {
                had_events = self.drain_native_bridge_events_with_cx(Some(cx)) || had_events;
            }
            self.sync_host_lifecycle_state();
            if self.should_arm_online_load_watchdog() && !self.online_load_watchdog_armed {
                self.schedule_online_load_watchdog(cx);
            }
            if loaded_new_url {
                self.schedule_post_load_snapshot_refreshes(cx);
            } else if effective_visible
                && !self.is_loading
                && !self.native_nav_in_flight
                && self.host_window_active
                && (self.cached_occlusion_snapshot.is_none() || self.snapshot_dirty)
            {
                self.request_native_occlusion_snapshot(false);
            }
            if allow_bridge_js {
                self.flush_pending_webmcp_queue();
                if self.should_force_flush_unready_webmcp_queue()
                    && !self.webmcp_ready_fallback_armed
                {
                    self.schedule_webmcp_ready_recovery(cx);
                }
            }
            had_events || !self.pending_actions.is_empty()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (window, cx);
            self.ensure_native_webview_posture_matches();
            self.sync_host_lifecycle_state();
            !self.pending_actions.is_empty()
        }
    }

    /// Triggers a lightweight non-blocking JS probe on macOS to refresh cached visible DOM text
    /// (`cached_page_title`, `cached_page_url`, `cached_page_text_snapshot`) for bot awareness.
    pub fn request_page_text_snapshot(&self) {
        if !self.should_inject_webview_bridge() {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(ref wv) = self.macos_webview {
            wv.evaluate_js(
                "(function(){try{if(window.TelegramWebviewProxy&&typeof window.TelegramWebviewProxy.postEvent==='function'){var t=String(document.title||'');var u=String(window.location.href||'');var body=document.body?(document.body.innerText||document.body.textContent||''):'';body=body.replace(/\\n{3,}/g,'\\n\\n').trim().slice(0,3500);window.TelegramWebviewProxy.postEvent('gpui_page_text_snapshot',JSON.stringify({title:t,url:u,text:body}));}}catch(_){}})();",
            );
        }
    }

    /// Processes an incoming Telegram WebApp JS bridge event (`TelegramWebviewProxy.postEvent`),
    /// a `fabushi.host.v1` JSON-RPC bridge message (`__fabushi_host_rpc`), or a native WebContent
    /// crash notification (`__fabushi_app_crashed`).
    pub fn handle_bridge_event(&mut self, event_type: &str, event_data: &str) {
        if self.hosted_url_mode && !self.should_inject_webview_bridge() {
            return;
        }
        if event_type.trim() == "__fabushi_host_rpc" {
            if !self.hosted_url_mode {
                let _ = self.handle_fabushi_host_rpc_json(event_data);
            }
            return;
        }
        if event_type.trim() == "__fabushi_app_crashed" {
            if !self.hosted_url_mode {
                self.handle_fabushi_app_crash(event_data);
            }
            return;
        }
        let parsed: serde_json::Value = serde_json::from_str(event_data).unwrap_or_default();
        match event_type.trim() {
            "web_app_request_write_access" => {
                if self.allows_write_to_pm {
                    self.dispatch_js_event("write_access_requested", r#"{"status":"allowed"}"#);
                } else {
                    self.write_access_prompt_open = true;
                }
            }
            "web_app_setup_main_button" => {
                apply_setup_button_json(&mut self.ui_schema.main_button, &parsed);
            }
            "web_app_setup_secondary_button" => {
                apply_setup_button_json(&mut self.ui_schema.secondary_button, &parsed);
            }
            "web_app_setup_back_button" => {
                if let Some(vis) = parsed.get("is_visible").and_then(|v| v.as_bool()) {
                    self.ui_schema.back_button_visible = vis;
                }
            }
            "web_app_setup_settings_button" => {
                if let Some(vis) = parsed.get("is_visible").and_then(|v| v.as_bool()) {
                    self.ui_schema.settings_button_visible = vis;
                }
            }
            "web_app_setup_closing_behavior" => {
                if let Some(need) = parsed.get("need_confirmation").and_then(|v| v.as_bool()) {
                    self.closing_confirmation = need;
                }
            }
            "web_app_open_link" => {
                if let Some(url) = parsed.get("url").and_then(|v| v.as_str()) {
                    let clean = url.trim();
                    if clean.starts_with("http://") || clean.starts_with("https://") {
                        self.pending_actions.push_back(
                            BotWebViewPendingAction::OpenInBrowser {
                                path: clean.to_string(),
                            },
                        );
                    }
                }
            }
            "web_app_open_tg_link" => {
                let path_full = parsed
                    .get("path_full")
                    .or_else(|| parsed.get("url"))
                    .or_else(|| parsed.get("path"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if !path_full.is_empty() {
                    self.pending_actions
                        .push_back(BotWebViewPendingAction::OpenTelegramLink(
                            path_full.to_string(),
                        ));
                }
            }
            "web_app_open_invoice" => {
                let raw_invoice = parsed
                    .get("url")
                    .or_else(|| parsed.get("slug"))
                    .or_else(|| parsed.get("pay_token"))
                    .or_else(|| parsed.get("payToken"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if self
                    .fapp_host
                    .as_ref()
                    .is_some_and(|h| h.is_offline_mode())
                {
                    self.emit_invoice_closed(Some(raw_invoice), None, "failed", None, None);
                    return;
                }
                let Ok(target) = parse_invoice_url_or_token(raw_invoice) else {
                    self.emit_invoice_closed(Some(raw_invoice), None, "failed", None, None);
                    return;
                };
                let app_id = self
                    .active_fapp_id
                    .clone()
                    .or_else(|| self.app_id.clone())
                    .unwrap_or_default();
                let app_name = if self.ui_schema.title.trim().is_empty() {
                    if app_id.is_empty() {
                        self.current_short_name()
                    } else {
                        app_id.clone()
                    }
                } else {
                    self.ui_schema.title.clone()
                };
                let preferred_rail = target.preferred_rail.or_else(|| {
                    parsed
                        .get("preferred_rail")
                        .or_else(|| parsed.get("preferredRail"))
                        .or_else(|| parsed.get("rail"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                });
                self.pending_actions
                    .push_back(BotWebViewPendingAction::FappShellAction(HostShellAction {
                        app_id,
                        method: "host.openInvoice".to_string(),
                        payload: serde_json::json!({
                            "rawUrl": target.raw_input,
                            "payToken": target.pay_token,
                            "orderId": target.order_id,
                            "preferredRail": preferred_rail,
                            "appName": app_name,
                        }),
                    }));
            }
            "web_app_open_popup" => {
                let title = parsed
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let message = parsed
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let buttons = parsed
                    .get("buttons")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                let id = item
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let btn_type = item
                                    .get("type")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("default")
                                    .to_string();
                                let text = item
                                    .get("text")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                let label = if !text.is_empty() {
                                    text
                                } else {
                                    match btn_type.as_str() {
                                        "ok" => "OK".to_string(),
                                        "cancel" => "Cancel".to_string(),
                                        "close" => "Close".to_string(),
                                        _ => String::new(),
                                    }
                                };
                                if label.is_empty() {
                                    None
                                } else {
                                    Some(MiniAppPopupButton {
                                        id: if id.is_empty() { btn_type.clone() } else { id },
                                        btn_type,
                                        text: label,
                                    })
                                }
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let buttons = if buttons.is_empty() {
                    vec![MiniAppPopupButton {
                        id: "ok".to_string(),
                        btn_type: "ok".to_string(),
                        text: "OK".to_string(),
                    }]
                } else {
                    buttons
                };
                self.custom_popup = Some(MiniAppPopupState {
                    title,
                    message,
                    buttons,
                });
            }
            "web_app_data_send" => {
                let data = parsed
                    .get("data")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| event_data.to_string());
                self.pending_actions
                    .push_back(BotWebViewPendingAction::SendAppAction {
                        bot_username: self.bot_username.clone(),
                        short_name: self.current_short_name(),
                        req: MiniAppActionRequest::send_data(data, self.target_chat_i64()),
                    });
            }
            "web_app_close" => {
                self.close();
                self.pending_actions.push_back(BotWebViewPendingAction::Close);
            }
            "web_app_set_header_color" => {
                if let Some(color) = parsed.get("color").and_then(|v| v.as_str()) {
                    let clean = color.trim();
                    self.header_color_override = (!clean.is_empty()).then(|| clean.to_string());
                }
            }
            "web_app_set_background_color" => {
                if let Some(color) = parsed.get("color").and_then(|v| v.as_str()) {
                    let clean = color.trim();
                    self.background_color_override = (!clean.is_empty()).then(|| clean.to_string());
                }
            }
            "web_app_ready" => {
                self.last_load_error = None;
                self.native_nav_in_flight = false;
                self.native_initial_load_settled = true;
                self.online_load_watchdog_armed = false;
                self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
                self.snapshot_dirty = true;
                self.request_page_text_snapshot();
            }
            "web_app_action" => {
                let action_type = parsed
                    .get("action_type")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("widget_event")
                    .to_string();
                let widget_id = parsed
                    .get("widget_id")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let value = parsed.get("value").cloned();
                self.is_dirty = true;
                self.pending_actions
                    .push_back(BotWebViewPendingAction::SendAppAction {
                        bot_username: self.bot_username.clone(),
                        short_name: self.current_short_name(),
                        req: MiniAppActionRequest {
                            action_type,
                            widget_id,
                            value,
                            chat_id: self.target_chat_i64(),
                            ..Default::default()
                        },
                    });
            }
            "gpui_page_text_snapshot" => {
                if let Some(title) = parsed
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.cached_page_title = Some(title.chars().take(240).collect());
                }
                if let Some(url) = parsed
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.cached_page_url = Some(url.chars().take(1024).collect());
                }
                if let Some(text) = parsed
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.cached_page_text_snapshot = Some(text.chars().take(3500).collect());
                }
            }
            "__gpui_webmcp_host_error" | "gpui_webmcp_host_error" | "mixed_content_blocked" => {
                let is_mixed_content = event_type
                    .trim()
                    .eq_ignore_ascii_case("mixed_content_blocked")
                    || is_mixed_content_blocked_value(&parsed);
                let failed_url = parsed
                    .get("iframe_url")
                    .or_else(|| parsed.get("iframeUrl"))
                    .or_else(|| parsed.get("url"))
                    .or_else(|| parsed.get("state_summary").and_then(|s| s.get("url")))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| self.url.as_str())
                    .to_string();
                let msg = parsed
                    .get("error")
                    .or_else(|| parsed.get("message"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        if is_mixed_content {
                            "HTTPS 页面无法加载明文 HTTP 内嵌小程序（Mixed Content 被拦截），请切换离线版 (.fapp) 或升级为 HTTPS"
                                .to_string()
                        } else {
                            "小程序宿主容器加载失败".to_string()
                        }
                    });
                self.handle_native_navigation_failed(&failed_url, &msg);
            }
            "switch_to_offline_mode" => {
                if !self.fapp_offline_mode && !self.hosted_url_mode && self.paired_fapp_installed {
                    if let Some(paired_id) = self
                        .paired_fapp_app_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                    {
                        let requested_field = parsed.get("app_id").or_else(|| parsed.get("appId"));
                        let requested_matches = match requested_field {
                            None | Some(serde_json::Value::Null) => true,
                            Some(serde_json::Value::String(s)) => {
                                let trimmed = s.trim();
                                trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&paired_id)
                            }
                            Some(_) => false,
                        };
                        if requested_matches {
                            self.pending_actions.push_back(
                                BotWebViewPendingAction::SwitchToOfflineFapp { app_id: paired_id },
                            );
                        }
                    }
                }
            }
            "__gpui_webmcp_page_ready" | "gpui_webmcp_ready" | "iframe_ready" => {
                if parsed
                    .get("host_wrapper_only")
                    .and_then(|v| v.as_bool())
                    == Some(true)
                {
                    return;
                }
                self.last_load_error = None;
                self.native_nav_in_flight = false;
                self.native_initial_load_settled = true;
                self.online_load_watchdog_armed = false;
                self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
                self.webmcp_page_ready = true;
                self.webmcp_iframe_ready = true;
                self.webmcp_ready_probe_sent = false;
                self.webmcp_ready_fallback_armed = false;
                self.webmcp_ready_fallback_gen = self.webmcp_ready_fallback_gen.wrapping_add(1);
                self.snapshot_dirty = true;
                self.apply_bridge_origin_and_ready(&parsed);
                let mut incoming_has_domain_tools = false;
                if let Some(tools_val) = parsed.get("tools") {
                    if let Ok(tools) =
                        serde_json::from_value::<Vec<WebMcpToolDescriptor>>(tools_val.clone())
                    {
                        incoming_has_domain_tools = has_non_builtin_webmcp_tools(&tools);
                        if !incoming_has_domain_tools
                            && has_non_builtin_webmcp_tools(&self.webmcp_discovered_tools)
                        {
                            self.webmcp_discovered_tools = merge_webmcp_tools_preserving_existing(
                                &self.webmcp_discovered_tools,
                                tools,
                            );
                        } else if !tools.is_empty() || self.webmcp_app_ready {
                            self.webmcp_discovered_tools = tools;
                        }
                    }
                }
                if let Some(res_val) = parsed.get("resources") {
                    if let Ok(resources) =
                        serde_json::from_value::<Vec<MiniAppResourceSpec>>(res_val.clone())
                    {
                        self.webmcp_discovered_resources = resources;
                    }
                }
                if let Some(summary) = parsed.get("state_summary").filter(|v| v.is_object()) {
                    let prev_bg = self.has_active_background_work();
                    self.last_webmcp_state_summary = Some(summary.clone());
                    if self.has_active_background_work() != prev_bg {
                        self.sync_host_lifecycle_state();
                    }
                }
                self.request_page_text_snapshot();
                self.maybe_queue_capabilities_sync();

                let tools_arrived = incoming_has_domain_tools
                    || (self.webmcp_app_ready && !self.webmcp_discovered_tools.is_empty());
                let has_pending_discover = self
                    .pending_webmcp_queue
                    .iter()
                    .any(|c| c.operation == "discover");
                let should_rediscover = !tools_arrived
                    && !has_pending_discover
                    && (self.webmcp_needs_rediscover || !self.webmcp_app_ready);
                self.webmcp_needs_rediscover = false;
                if should_rediscover {
                    #[cfg(target_os = "macos")]
                    if !MacOsWkWebView::is_headless_or_offline_test_env() {
                        if let Some(ref wv) = self.macos_webview {
                            self.webmcp_internal_seq = self.webmcp_internal_seq.wrapping_add(1);
                            let req_id =
                                format!("__gpui_internal_discover_{}", self.webmcp_internal_seq);
                            let discover_cmd = MiniAppWebMcpCommand {
                                request_id: req_id,
                                operation: "discover".to_string(),
                                arguments: serde_json::json!({}),
                                ..Default::default()
                            };
                            wv.evaluate_js(&build_webmcp_invoke_js(&discover_cmd));
                        }
                    }
                }
                self.flush_pending_webmcp_queue();
            }
            "__gpui_webmcp_page_unready" | "gpui_webmcp_unready" => {
                self.webmcp_page_ready = false;
                self.webmcp_iframe_ready = false;
                self.webmcp_app_ready = false;
                self.webmcp_discovered_tools.clear();
                self.webmcp_discovered_resources.clear();
                self.reset_capabilities_sync_tracking();
                self.webmcp_needs_rediscover = true;
                self.webmcp_ready_probe_sent = false;
                self.webmcp_ready_fallback_armed = false;
                self.webmcp_ready_fallback_gen = self.webmcp_ready_fallback_gen.wrapping_add(1);
            }
            "gpui_webmcp_tools_changed" => {
                self.apply_bridge_origin_and_ready(&parsed);
                if let Some(tools_val) = parsed.get("tools") {
                    if let Ok(tools) =
                        serde_json::from_value::<Vec<WebMcpToolDescriptor>>(tools_val.clone())
                    {
                        if self.fapp_offline_mode
                            && !self.webmcp_app_ready
                            && !has_non_builtin_webmcp_tools(&tools)
                            && has_non_builtin_webmcp_tools(&self.webmcp_discovered_tools)
                        {
                            self.webmcp_discovered_tools = merge_webmcp_tools_preserving_existing(
                                &self.webmcp_discovered_tools,
                                tools,
                            );
                        } else {
                            self.webmcp_discovered_tools = tools;
                        }
                    }
                }
                if let Some(res_val) = parsed.get("resources") {
                    if let Ok(resources) =
                        serde_json::from_value::<Vec<MiniAppResourceSpec>>(res_val.clone())
                    {
                        self.webmcp_discovered_resources = resources;
                    }
                }
                if let Some(summary) = parsed.get("state_summary").filter(|v| v.is_object()) {
                    let prev_bg = self.has_active_background_work();
                    self.last_webmcp_state_summary = Some(summary.clone());
                    if self.has_active_background_work() != prev_bg {
                        self.sync_host_lifecycle_state();
                    }
                }
                self.native_nav_in_flight = false;
                self.native_initial_load_settled = true;
                self.online_load_watchdog_armed = false;
                self.online_load_watchdog_gen = self.online_load_watchdog_gen.wrapping_add(1);
                self.webmcp_page_ready = true;
                self.webmcp_iframe_ready = true;
                self.webmcp_ready_fallback_armed = false;
                self.webmcp_ready_fallback_gen = self.webmcp_ready_fallback_gen.wrapping_add(1);
                self.maybe_queue_capabilities_sync();
                self.flush_pending_webmcp_queue();
            }
            "webmcp_state_update" | "gpui_webmcp_state_update" => {
                let prev_bg = self.has_active_background_work();
                self.apply_bridge_origin_and_ready(&parsed);
                let summary = parsed
                    .get("state_summary")
                    .or_else(|| parsed.get("payload"))
                    .cloned()
                    .unwrap_or(parsed);
                let next_summary = if summary.is_object() {
                    Some(summary)
                } else {
                    summary
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| serde_json::json!({ "status_text": s }))
                };
                if let Some(next_val) = next_summary {
                    if self.last_webmcp_state_summary.as_ref() != Some(&next_val) {
                        self.last_webmcp_state_summary = Some(next_val);
                        self.maybe_queue_capabilities_sync();
                        if self.has_active_background_work() != prev_bg {
                            self.sync_host_lifecycle_state();
                        }
                    }
                }
            }
            "web_app_cloud_storage_set" => {
                if let Some(key) = parsed
                    .get("key")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let value = parsed
                        .get("value")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    self.pending_actions
                        .push_back(BotWebViewPendingAction::CloudStorageSet {
                            bot_username: self.bot_username.clone(),
                            short_name: self.current_short_name(),
                            key: key.to_string(),
                            value,
                        });
                }
            }
            "web_app_cloud_storage_delete" => {
                if let Some(key) = parsed
                    .get("key")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.pending_actions
                        .push_back(BotWebViewPendingAction::CloudStorageDelete {
                            bot_username: self.bot_username.clone(),
                            short_name: self.current_short_name(),
                            key: key.to_string(),
                        });
                }
            }
            "webmcp_response" => {
                match serde_json::from_str::<MiniAppWebMcpResponse>(event_data) {
                    Ok(mut resp) => {
                        if !resp.tools.is_empty() {
                            if self.fapp_offline_mode
                                && !has_non_builtin_webmcp_tools(&resp.tools)
                                && has_non_builtin_webmcp_tools(&self.webmcp_discovered_tools)
                            {
                                self.webmcp_discovered_tools =
                                    merge_webmcp_tools_preserving_existing(
                                        &self.webmcp_discovered_tools,
                                        resp.tools.clone(),
                                    );
                            } else {
                                self.webmcp_discovered_tools = resp.tools.clone();
                            }
                        }
                        if let Some(ref resources) = resp.resources {
                            if !resources.is_empty() {
                                self.webmcp_discovered_resources = resources.clone();
                            }
                        }
                        if let Some(fapp_origin) = self.authoritative_fapp_origin() {
                            self.observed_origin = Some(fapp_origin.clone());
                            self.iframe_origin = None;
                            resp.observed_origin = Some(fapp_origin);
                            resp.iframe_origin = None;
                        } else {
                            // Online WebView: strip and reject any guest-spoofed `fabushi-app:` origin.
                            let safe_orig = resp
                                .observed_origin
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && !is_reserved_fapp_scheme_origin(s))
                                .map(ToString::to_string);
                            if let Some(ref orig) = safe_orig {
                                self.observed_origin = Some(orig.clone());
                            }
                            resp.observed_origin = safe_orig.or_else(|| {
                                self.observed_origin
                                    .clone()
                                    .filter(|s| !is_reserved_fapp_scheme_origin(s))
                            });

                            let safe_iorig = resp
                                .iframe_origin
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && !is_reserved_fapp_scheme_origin(s))
                                .map(ToString::to_string);
                            if let Some(ref iorig) = safe_iorig {
                                self.iframe_origin = Some(iorig.clone());
                            }
                            resp.iframe_origin = safe_iorig.or_else(|| {
                                self.iframe_origin
                                    .clone()
                                    .filter(|s| !is_reserved_fapp_scheme_origin(s))
                            });
                        }
                        if resp.app_ready {
                            self.webmcp_app_ready = true;
                        }
                        if resp.resources.is_none() && !self.webmcp_discovered_resources.is_empty() {
                            resp.resources = Some(self.webmcp_discovered_resources.clone());
                        }
                        if !resp.app_ready {
                            resp.app_ready = self.webmcp_app_ready;
                        }
                        if let Some(ref summary) = resp.state_summary {
                            let prev_bg = self.has_active_background_work();
                            self.last_webmcp_state_summary = Some(summary.clone());
                            if self.has_active_background_work() != prev_bg {
                                self.sync_host_lifecycle_state();
                            }
                        }
                        let is_mixed_content = !resp.ok
                            && (is_mixed_content_blocked_value(&parsed)
                                || json_field_is_mixed_content_blocked(&resp.result, "reason")
                                || json_field_is_mixed_content_blocked(&resp.result, "error_code")
                                || json_field_is_mixed_content_blocked(&resp.result, "code")
                                || resp.state_summary.as_ref().is_some_and(|s| {
                                    json_field_is_mixed_content_blocked(s, "error_code")
                                        || json_field_is_mixed_content_blocked(s, "reason")
                                        || json_field_is_mixed_content_blocked(s, "code")
                                })
                                || resp
                                    .error
                                    .as_deref()
                                    .is_some_and(str_contains_mixed_content_blocked));
                        let mixed_content_err = is_mixed_content.then(|| {
                            let err = resp
                                .error
                                .clone()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| {
                                    "HTTPS 页面无法加载明文 HTTP 内嵌小程序（Mixed Content 被拦截）"
                                        .to_string()
                                });
                            let failed_url = parsed
                                .get("iframe_url")
                                .or_else(|| parsed.get("iframeUrl"))
                                .or_else(|| parsed.get("url"))
                                .or_else(|| {
                                    resp.state_summary.as_ref().and_then(|s| s.get("url"))
                                })
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(self.url.as_str())
                                .to_string();
                            (failed_url, err)
                        });
                        self.maybe_queue_capabilities_sync();
                        if resp.request_id.starts_with("__gpui_internal_discover_") {
                            if let Some((failed_url, err)) = mixed_content_err {
                                self.handle_native_navigation_failed(&failed_url, &err);
                            }
                            return;
                        }
                        self.active_webmcp_tool = None;
                        if resp.ok {
                            self.control_status_text = "已完成 · 可展开查看".to_string();
                        } else if let Some(ref err) = resp.error {
                            self.control_status_text = format!("操作提示: {err}");
                        }
                        self.pending_actions
                            .push_back(BotWebViewPendingAction::WebMcpResponseReady(resp));
                        if let Some((failed_url, err)) = mixed_content_err {
                            self.handle_native_navigation_failed(&failed_url, &err);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[webmcp] WARN: Failed to deserialize webmcp_response (bot={}, short={}): {}",
                            self.bot_username,
                            self.current_short_name(),
                            err
                        );
                        let fallback_req_id = parsed
                            .get("request_id")
                            .or_else(|| parsed.get("requestId"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        if let Some(req_id) = fallback_req_id {
                            if !req_id.starts_with("__gpui_internal_discover_") {
                                self.active_webmcp_tool = None;
                                let err_msg = format!(
                                    "小程序返回的 WebMCP 响应格式无效（反序列化失败: {err}）"
                                );
                                self.control_status_text = format!("操作提示: {err_msg}");
                                self.pending_actions.push_back(
                                    BotWebViewPendingAction::WebMcpResponseReady(
                                        MiniAppWebMcpResponse {
                                            request_id: req_id,
                                            ok: false,
                                            result: serde_json::json!({
                                                "reason": "webmcp_response_deserialize_error",
                                                "parse_error": err.to_string(),
                                            }),
                                            error: Some(err_msg),
                                            tools: Vec::new(),
                                            resources: None,
                                            state_summary: self.last_webmcp_state_summary.clone(),
                                            control_mode: MiniAppControlMode::Idle,
                                            observed_origin: self
                                                .authoritative_fapp_origin()
                                                .or_else(|| {
                                                    self.observed_origin
                                                        .clone()
                                                        .filter(|s| !is_reserved_fapp_scheme_origin(s))
                                                }),
                                            iframe_origin: if self.fapp_offline_mode {
                                                None
                                            } else {
                                                self.iframe_origin
                                                    .clone()
                                                    .filter(|s| !is_reserved_fapp_scheme_origin(s))
                                            },
                                            app_ready: self.webmcp_app_ready,
                                            execution_surface: None,
                                            tab_id: self.host_tab_id.clone(),
                                        },
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn json_field_is_mixed_content_blocked(val: &serde_json::Value, key: &str) -> bool {
    val.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .is_some_and(|s| s.eq_ignore_ascii_case("mixed_content_blocked"))
}

fn str_contains_mixed_content_blocked(raw: &str) -> bool {
    raw.to_ascii_lowercase().contains("mixed_content_blocked")
}

fn is_mixed_content_blocked_value(val: &serde_json::Value) -> bool {
    json_field_is_mixed_content_blocked(val, "code")
        || json_field_is_mixed_content_blocked(val, "reason")
        || json_field_is_mixed_content_blocked(val, "error_code")
        || val.get("state_summary").is_some_and(|s| {
            json_field_is_mixed_content_blocked(s, "error_code")
                || json_field_is_mixed_content_blocked(s, "reason")
                || json_field_is_mixed_content_blocked(s, "code")
        })
        || val.get("result").is_some_and(|r| {
            json_field_is_mixed_content_blocked(r, "reason")
                || json_field_is_mixed_content_blocked(r, "error_code")
                || json_field_is_mixed_content_blocked(r, "code")
        })
        || val
            .get("error")
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
            .is_some_and(str_contains_mixed_content_blocked)
}

fn is_reserved_fapp_scheme_origin(raw: &str) -> bool {
    let trimmed = raw.trim();
    is_fabushi_app_uri(trimmed)
        || trimmed
            .as_bytes()
            .get(..12)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"fabushi-app:"))
}

fn is_builtin_webmcp_tool_name(name: &str) -> bool {
    let clean = name.trim();
    clean == "get_state"
        || fabushi_harness::miniapp::BUILTIN_DOM_FALLBACK_TOOLS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(clean))
}

fn has_non_builtin_webmcp_tools(tools: &[WebMcpToolDescriptor]) -> bool {
    tools.iter().any(|t| !is_builtin_webmcp_tool_name(&t.name))
}

fn merge_webmcp_tools_preserving_existing(
    existing: &[WebMcpToolDescriptor],
    incoming: Vec<WebMcpToolDescriptor>,
) -> Vec<WebMcpToolDescriptor> {
    let mut out = incoming;
    for prev in existing {
        if !is_builtin_webmcp_tool_name(&prev.name) && !out.iter().any(|t| t.name == prev.name) {
            out.push(prev.clone());
        }
    }
    out
}

fn apply_setup_button_json(slot: &mut Option<MiniAppActionButton>, parsed: &serde_json::Value) {
    let btn = slot.get_or_insert_with(|| MiniAppActionButton {
        is_active: true,
        ..Default::default()
    });
    if let Some(v) = parsed.get("is_visible").and_then(|v| v.as_bool()) {
        btn.is_visible = v;
    }
    if let Some(v) = parsed.get("is_active").and_then(|v| v.as_bool()) {
        btn.is_active = v;
    }
    if let Some(v) = parsed.get("is_progress_visible").and_then(|v| v.as_bool()) {
        btn.is_progress_visible = v;
    }
    if let Some(text) = parsed.get("text").and_then(|v| v.as_str()) {
        btn.text = text.to_string();
    }
    if let Some(color_val) = parsed.get("color") {
        if color_val.is_null() {
            btn.color = None;
        } else if let Some(s) = color_val.as_str() {
            let trimmed = s.trim();
            btn.color = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
    }
    if let Some(tc_val) = parsed.get("text_color") {
        if tc_val.is_null() {
            btn.text_color = None;
        } else if let Some(s) = tc_val.as_str() {
            let trimmed = s.trim();
            btn.text_color = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
    }
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

impl Default for BotAttachWebView {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_projected_miniapp_tool_label_formatting() {
        assert_eq!(
            format_miniapp_tool_display_label(
                "miniapp__fabushi__fabushi_send_dharma",
                Some("全球法布施")
            ),
            "全球法布施 · fabushi_send_dharma"
        );
        assert_eq!(
            format_miniapp_tool_display_label("miniapp__fabushi__fabushi_send_dharma", None),
            "fabushi · fabushi_send_dharma"
        );
        assert_eq!(
            format_miniapp_tool_display_label("fabushi_get_status", Some("全球法布施")),
            "fabushi_get_status"
        );
        assert_eq!(
            extract_projected_miniapp_short_name("miniapp__coffee__order_drink"),
            Some("coffee")
        );
        assert_eq!(extract_projected_miniapp_short_name("web_search"), None);
    }

    #[test]
    fn test_build_webmcp_invoke_js_supports_read_resource() {
        let cmd = MiniAppWebMcpCommand {
            request_id: "req_res_1".to_string(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            operation: "read_resource".to_string(),
            resource_uri: Some("miniapp://fabushi/sutras".to_string()),
            arguments: serde_json::json!({}),
            ..Default::default()
        };
        let js = build_webmcp_invoke_js(&cmd);
        assert!(js.contains("window.__GPUI_WEBMCP__.invoke"));
        assert!(js.contains("\"read_resource\""));
        assert!(js.contains("miniapp://fabushi/sutras"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn test_non_macos_webmcp_returns_honest_desktop_webview_unavailable() {
        let mut wv = BotAttachWebView::new();
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();

        wv.dispatch_webmcp_command(MiniAppWebMcpCommand {
            request_id: "req_unavail_1".to_string(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            operation: "discover".to_string(),
            arguments: serde_json::json!({}),
            ..Default::default()
        });

        let actions = wv.take_pending_actions();
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            BotWebViewPendingAction::WebMcpResponseReady(resp) => {
                assert_eq!(resp.request_id, "req_unavail_1");
                assert!(!resp.ok, "must NOT fake success when embedded WebView is absent");
                assert!(
                    resp.tools.is_empty(),
                    "must NOT synthesize fake stub tools on unavailable WebView"
                );
                assert!(resp
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("desktop_webview_unavailable")));
                assert_eq!(resp.result["unavailable"], serde_json::json!(true));
                assert!(resp.result.get("headless_desktop").is_none());
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn test_bridge_events_parse_famap_fields_and_deduplicate_capabilities_sync() {
        let mut wv = BotAttachWebView::new();
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();

        let ready_payload = serde_json::json!({
            "observed_origin": "https://connect.ombhrum.com",
            "iframe_origin": "https://fabushi.app",
            "app_ready": true,
            "tools": [
                {
                    "name": "fabushi_send_dharma",
                    "description": "Send dharma sutra",
                    "input_schema": { "type": "object" },
                    "read_only": false
                }
            ],
            "resources": [
                {
                    "uri": "miniapp://fabushi/sutras",
                    "name": "Sutras",
                    "description": "8 canonical sutras",
                    "mime_type": "application/json",
                    "read_only": true
                }
            ],
            "state_summary": { "active_tab": "home", "is_transferring": false }
        })
        .to_string();

        wv.handle_bridge_event("gpui_webmcp_ready", &ready_payload);
        assert!(wv.webmcp_app_ready);
        assert_eq!(
            wv.observed_origin.as_deref(),
            Some("https://connect.ombhrum.com")
        );
        assert_eq!(wv.iframe_origin.as_deref(), Some("https://fabushi.app"));
        assert_eq!(wv.webmcp_discovered_tools.len(), 1);
        assert_eq!(wv.webmcp_discovered_resources.len(), 1);

        let first_actions = wv.take_pending_actions();
        assert_eq!(first_actions.len(), 1);
        match &first_actions[0] {
            BotWebViewPendingAction::CapabilitiesSynced(sync) => {
                assert_eq!(sync.bot_username, "fabushi_bot");
                assert_eq!(sync.short_name, "fabushi");
                assert_eq!(
                    sync.observed_origin.as_deref(),
                    Some("https://connect.ombhrum.com")
                );
                assert_eq!(sync.iframe_origin.as_deref(), Some("https://fabushi.app"));
                assert_eq!(sync.tools.len(), 1);
                assert_eq!(sync.resources.len(), 1);
            }
            other => panic!("expected CapabilitiesSynced, got {other:?}"),
        }

        // Identical ready event must be deduplicated (zero duplicate WS frames).
        wv.handle_bridge_event("gpui_webmcp_ready", &ready_payload);
        assert!(wv.take_pending_actions().is_empty());

        // Distinct state update emits a fresh CapabilitiesSynced.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            &serde_json::json!({
                "observed_origin": "https://connect.ombhrum.com",
                "payload": { "active_tab": "home", "is_transferring": true }
            })
            .to_string(),
        );
        let state_actions = wv.take_pending_actions();
        assert_eq!(state_actions.len(), 1);
        assert!(matches!(
            state_actions[0],
            BotWebViewPendingAction::CapabilitiesSynced(_)
        ));

        // webmcp_response inherits cached origin/resources/app_ready when omitted on wire.
        wv.handle_bridge_event(
            "webmcp_response",
            &serde_json::json!({
                "request_id": "req_42",
                "ok": true,
                "result": { "dispatched": true },
                "tools": []
            })
            .to_string(),
        );
        let resp_actions = wv.take_pending_actions();
        let resp = resp_actions
            .iter()
            .find_map(|a| match a {
                BotWebViewPendingAction::WebMcpResponseReady(r) => Some(r),
                _ => None,
            })
            .expect("WebMcpResponseReady");
        assert_eq!(
            resp.observed_origin.as_deref(),
            Some("https://connect.ombhrum.com")
        );
        assert_eq!(resp.iframe_origin.as_deref(), Some("https://fabushi.app"));
        assert!(resp.app_ready);
        assert_eq!(resp.resources.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn test_should_accept_wkwebview_first_responder_blocks_programmatic_steal_and_allows_user_click()
    {
        // Dead, disallowed, or passthrough-blocked surfaces ALWAYS reject firstResponder.
        assert!(!should_accept_wkwebview_first_responder(
            false, true, false, true, true, true, true
        ));
        assert!(!should_accept_wkwebview_first_responder(
            true, false, false, true, true, true, true
        ));
        assert!(!should_accept_wkwebview_first_responder(
            true, true, true, true, true, true, true
        ));

        // Embedded Mini App (`require_user_click == true`) whose focus was yielded to host GPUI
        // MUST reject programmatic JS `.focus()`, async WebKit IPC, and Tab key-view steals.
        assert!(!should_accept_wkwebview_first_responder(
            true, true, false, true, false, false, false
        ));

        // Explicit user click inside the Mini App (`in_user_mouse_down` or fresh inside-bounds
        // mouseDown NSEvent) MUST be allowed to reclaim firstResponder.
        assert!(should_accept_wkwebview_first_responder(
            true, true, false, true, false, true, false
        ));
        assert!(should_accept_wkwebview_first_responder(
            true, true, false, true, false, false, true
        ));

        // Once explicitly granted, typing & IME inside the Mini App stays accepted until yielded.
        assert!(should_accept_wkwebview_first_responder(
            true, true, false, true, true, false, false
        ));

        // Non-MiniApp general browser WebViews (`require_user_click == false`) keep legacy policy.
        assert!(should_accept_wkwebview_first_responder(
            true, true, false, false, false, false, false
        ));
    }

    #[test]
    fn test_miniapp_host_power_lifecycle_transitions_and_background_work() {
        let mut wv = BotAttachWebView::new();
        assert!(
            wv.keep_awake_when_locked(),
            "BotAttachWebView must default keep_awake_when_locked to true"
        );
        // Disable keep-awake to exercise power-saving Suspended transitions on idle window blur.
        wv.keep_awake_when_locked = false;
        wv.presentation_mode = MiniAppPresentationMode::SidePanel;
        wv.is_open = true;
        wv.disclaimer_accepted = true;
        wv.is_loading = false;
        wv.native_surface_hidden = false;
        wv.host_window_active = true;

        // Visible + active window -> Active power mode, unfocused until user explicitly clicks.
        let s1 = wv.compute_host_lifecycle_state();
        assert!(s1.visible);
        assert!(!s1.focused);
        assert!(s1.window_active);
        assert!(!s1.occluded);
        assert_eq!(s1.power_mode, MiniAppHostPowerMode::Active);
        assert!(wv.sync_host_lifecycle_state());
        assert!(
            !wv.sync_host_lifecycle_state(),
            "repeated sync with unchanged state must be a zero-IPC no-op"
        );

        // User claims focus -> focused becomes true.
        wv.pending_native_focus_claim = true;
        assert!(wv.grant_native_focus_from_claim());
        assert!(wv.has_native_keyboard_focus());
        assert!(wv.compute_host_lifecycle_state().focused);

        // Window loses activation while idle with keep_awake_when_locked=false -> Suspended.
        assert!(wv.set_host_window_active(false));
        assert!(!wv.native_keyboard_focused);
        assert!(!wv.has_native_keyboard_focus());
        let s2 = wv.compute_host_lifecycle_state();
        assert!(!s2.window_active);
        assert!(!s2.focused);
        assert_eq!(s2.power_mode, MiniAppHostPowerMode::Suspended);

        // If a global transfer is running while window is inactive/hidden -> BackgroundActive.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":true}}"#,
        );
        assert!(wv.has_active_background_work());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::BackgroundActive
        );
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::BackgroundActive);

        // Transfer finishes while still inactive -> drops cleanly back to Suspended.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":false}}"#,
        );
        assert!(!wv.has_active_background_work());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::Suspended
        );

        // Window reactivates -> returns to Active, still unfocused until clicked.
        assert!(wv.set_host_window_active(true));
        let s3 = wv.compute_host_lifecycle_state();
        assert_eq!(s3.power_mode, MiniAppHostPowerMode::Active);
        assert!(!s3.focused);

        // Hiding the Mini App tab (switched side-panel tab) -> Suspended immediately.
        wv.hide_native_webview();
        let s4 = wv.compute_host_lifecycle_state();
        assert!(!s4.visible);
        assert!(s4.occluded);
        assert_eq!(s4.power_mode, MiniAppHostPowerMode::Suspended);
    }

    #[test]
    fn test_miniapp_loop_active_keeps_background_active_across_pauses() {
        let mut wv = BotAttachWebView::new();
        wv.keep_awake_when_locked = false;
        wv.presentation_mode = MiniAppPresentationMode::SidePanel;
        wv.is_open = true;
        wv.disclaimer_accepted = true;
        wv.is_loading = false;
        wv.native_surface_hidden = false;
        wv.host_window_active = false;
        wv.sync_host_lifecycle_state();
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::Suspended);

        // 1. Snake-case `loop_active: true` during between-round `loop_waiting` (`is_transferring: false`)
        //    must stay BackgroundActive even with `keep_awake_when_locked == false`.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":false,"loop_active":true}}"#,
        );
        assert!(wv.has_active_background_work());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::BackgroundActive
        );
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::BackgroundActive);

        // Even when tab is hidden in the background, an active loop stays BackgroundActive.
        wv.hide_native_webview();
        assert!(wv.has_active_background_work());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::BackgroundActive
        );

        // 2. CamelCase `loopActive: true` is recognized identically.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"activeTab":"home","isTransferring":false,"loopActive":true}}"#,
        );
        assert!(wv.has_active_background_work());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::BackgroundActive
        );

        // 3. Nested JSON summary (e.g., `{"broadcast":{"loop_active":true}}`) is also recognized.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"broadcast":{"loop_active":true}}}"#,
        );
        assert!(wv.has_active_background_work());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::BackgroundActive
        );

        // 4. Stopping the loop (`loop_active: false`, even if user preference `is_looping: true`)
        //    clears background work and returns cleanly to Suspended when keep_awake_when_locked=false.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":false,"is_looping":true,"loop_active":false,"loopActive":false}}"#,
        );
        assert!(!wv.has_active_background_work());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::Suspended
        );
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::Suspended);
    }

    #[test]
    fn test_miniapp_keep_awake_when_locked_policy_transitions() {
        let mut wv = BotAttachWebView::new();
        assert!(wv.keep_awake_when_locked());
        wv.presentation_mode = MiniAppPresentationMode::SidePanel;
        wv.is_open = true;
        wv.disclaimer_accepted = true;
        wv.is_loading = false;
        wv.native_surface_hidden = false;
        wv.host_window_active = true;
        wv.sync_host_lifecycle_state();
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::Active);

        // 1. keep_awake_when_locked=true + visible + host_window_active=false (idle on lock screen)
        //    -> stays BackgroundActive (NOT Suspended) while yielding keyboard focus.
        assert!(!wv.has_active_background_work());
        assert!(wv.set_host_window_active(false));
        let locked_state = wv.compute_host_lifecycle_state();
        assert!(locked_state.visible);
        assert!(!locked_state.window_active);
        assert!(!locked_state.focused);
        assert_eq!(locked_state.power_mode, MiniAppHostPowerMode::BackgroundActive);
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::BackgroundActive);

        // 2. Disabling keep_awake_when_locked while idle + host_window_active=false restores
        //    power-saving Suspended immediately upon lifecycle sync.
        wv.keep_awake_when_locked = false;
        assert!(wv.sync_host_lifecycle_state());
        assert_eq!(
            wv.compute_host_lifecycle_state().power_mode,
            MiniAppHostPowerMode::Suspended
        );
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::Suspended);

        // 3. Re-enabling keep_awake_when_locked while visible + host_window_active=false returns
        //    immediately to BackgroundActive.
        wv.keep_awake_when_locked = true;
        assert!(wv.sync_host_lifecycle_state());
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::BackgroundActive);

        // 4. Hiding an idle tab (not visible in host & no active background work) still transitions
        //    to Suspended even when keep_awake_when_locked is true.
        wv.hide_native_webview();
        let hidden_idle = wv.compute_host_lifecycle_state();
        assert!(!hidden_idle.visible);
        assert_eq!(hidden_idle.power_mode, MiniAppHostPowerMode::Suspended);
        assert_eq!(wv.host_power_mode, MiniAppHostPowerMode::Suspended);
    }

    #[test]
    fn test_chrome_notify_fingerprint_suppresses_silent_state_redraws() {
        let mut wv = BotAttachWebView::new();
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();
        wv.is_open = true;
        wv.disclaimer_accepted = true;

        // First page text snapshot updates hidden bot-awareness cache without changing GPUI chrome.
        let fp0 = wv.chrome_notify_fingerprint();
        wv.handle_bridge_event(
            "gpui_page_text_snapshot",
            r#"{"title":"全球法布施","url":"fabushi-app://com.fabushi.global-dharma/ui/web/index.html","text":"正在运行"}"#,
        );
        assert_eq!(
            wv.chrome_notify_fingerprint(),
            fp0,
            "non-visual page text snapshot must not trigger GPUI redraws"
        );

        // Duplicate webmcp_state_update must not enqueue a second CapabilitiesSynced or dirty chrome.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":false}}"#,
        );
        let _ = wv.take_pending_actions();
        let fp1 = wv.chrome_notify_fingerprint();
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":false}}"#,
        );
        assert!(wv.take_pending_actions().is_empty());
        assert_eq!(wv.chrome_notify_fingerprint(), fp1);

        // Visible chrome change (header color) MUST change fingerprint so GPUI repaints.
        wv.handle_bridge_event("web_app_set_header_color", r##"{"color":"#112233"}"##);
        assert_ne!(wv.chrome_notify_fingerprint(), fp1);
    }

    #[test]
    fn test_host_visibility_and_focus_js_builders_escape_and_deep_blur() {
        let vis_js = super::super::fapp_host::build_fabushi_host_visibility_js(
            false,
            false,
            false,
            true,
            "suspended",
        );
        assert!(vis_js.contains("host.visibilityChanged"));
        assert!(vis_js.contains("fabushi:hostVisibility"));
        assert!(vis_js.contains("fabushi:host-visibility"));
        assert!(vis_js.contains("__FABUSHI_HOST_STATE__"));
        assert!(vis_js.contains("suspended"));

        let blur_js = super::super::fapp_host::build_fabushi_host_focus_js(
            false,
            "host_mouse_down</script>",
        );
        assert!(blur_js.contains("host.focusChanged"));
        assert!(blur_js.contains("fabushi:hostFocus"));
        assert!(blur_js.contains("shadowRoot"));
        assert!(blur_js.contains("IFRAME"));
        assert!(blur_js.contains("el.blur()"));
        assert!(
            !blur_js.contains("</script>"),
            "JS string literal must strictly escape HTML script tags"
        );

        let dom_only_blur = super::super::fapp_host::build_dom_only_blur_js();
        assert!(dom_only_blur.contains("shadowRoot"));
        assert!(dom_only_blur.contains("el.blur()"));
        assert!(
            !dom_only_blur.contains("__FABUSHI_HOST_STATE__"),
            "zero-bridge DOM blur must never inject host globals into third-party hostedUrl sites"
        );

        let focus_js = super::super::fapp_host::build_fabushi_host_focus_js(true, "user_click");
        assert!(focus_js.contains("host.focusChanged"));
        assert!(!focus_js.contains("el.blur()"));
    }

    #[test]
    fn test_native_surface_effective_visibility_rejects_degenerate_bounds() {
        assert!(!is_native_surface_effectively_visible(true, false, 0.0, 0.0));
        assert!(!is_native_surface_effectively_visible(true, false, 1.9, 600.0));
        assert!(!is_native_surface_effectively_visible(true, false, 400.0, 1.5));
        assert!(!is_native_surface_effectively_visible(false, false, 400.0, 600.0));
        assert!(!is_native_surface_effectively_visible(true, true, 400.0, 600.0));
        assert!(is_native_surface_effectively_visible(true, false, 2.0, 2.0));
        assert!(is_native_surface_effectively_visible(true, false, 420.0, 780.0));
    }

    #[test]
    fn test_close_clears_launch_context_and_hosted_bridge_disabled_fails_fast() {
        let mut wv = BotAttachWebView::new();
        wv.bot_id = 9001;
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();
        wv.is_loading = true;
        wv.launch_context = Some(MiniAppLaunchContext {
            app: gpui_telegram_proto::miniapp_contracts::MiniAppEntry {
                app_id: "app_fabushi".to_string(),
                bot_user_id: 9001,
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                title: "全球法布施".to_string(),
                web_url: "https://fabushi.app/".to_string(),
                ..Default::default()
            },
            companion_chat_id: 42,
            source_chat_id: Some(42),
            ..Default::default()
        });
        wv.pending_webmcp_queue.push_back(MiniAppWebMcpCommand {
            request_id: "wmcp_before_close".to_string(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            operation: "discover".to_string(),
            ..Default::default()
        });

        let drained = wv.take_pending_webmcp_commands();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].request_id, "wmcp_before_close");

        wv.close();
        assert!(wv.launch_context.is_none());
        assert!(wv.active_bot.is_none());
        assert!(wv.bot_username.is_empty());
        assert_eq!(wv.bot_id, 0);
        assert!(!wv.is_loading);

        // Hosted URL app with bridge_injection == None must fail WebMCP fast instead of queuing forever.
        wv.hosted_url_mode = true;
        wv.bridge_injection = HostedWebBridgeMode::None;
        wv.dispatch_webmcp_command(MiniAppWebMcpCommand {
            request_id: "wmcp_hosted_no_bridge".to_string(),
            operation: "discover".to_string(),
            ..Default::default()
        });
        assert!(wv.pending_webmcp_queue.is_empty());
        let actions = wv.take_pending_actions();
        assert!(actions.iter().any(|a| matches!(
            a,
            BotWebViewPendingAction::WebMcpResponseReady(r)
                if r.request_id == "wmcp_hosted_no_bridge"
                    && !r.ok
                    && r.result["reason"] == "hosted_bridge_disabled"
        )));
    }

    #[test]
    fn test_d1_no_premature_attach_while_loading_and_posture_mismatch_self_heals() {
        let mut wv = BotAttachWebView::new();
        wv.set_account_scope_slug(Some("user_42".to_string()));
        wv.reset_for_new_launch();
        wv.is_open = true;
        wv.disclaimer_accepted = true;
        wv.is_loading = true;
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();

        // 1. Even with `disclaimer_accepted = true` during AI auto-launch, native WebView MUST NOT
        //    attach while `/launch` is still in flight (`is_loading == true`).
        assert!(
            !wv.should_attach_native_webview(),
            "must never prematurely attach WKWebView while /launch is in flight"
        );

        // 2. Simulate a poisoned bridgeless `hosted-web` WebView attached prior to `load_context`.
        wv.attached_webview_posture = Some(NativeWebViewPosture {
            has_telegram_bridge: false,
            has_fabushi_host_bridge: false,
            is_hosted_url_isolated: true,
            profile_id: Some("acct:user_42:hosted-app:hosted-web".to_string()),
        });
        wv.webmcp_page_ready = true;

        let ctx = MiniAppLaunchContext {
            app: gpui_telegram_proto::miniapp_contracts::MiniAppEntry {
                app_id: "com.fabushi.global-dharma".to_string(),
                bot_user_id: 9001,
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                title: "全球法布施".to_string(),
                web_url: "https://fabushi.app/".to_string(),
                app_tos_accepted: true,
                ..Default::default()
            },
            companion_chat_id: 42,
            source_chat_id: Some(42),
            ..Default::default()
        };

        // 3. `load_context` switches to `CompatReadOnly` and MUST immediately detect and tear down
        //    the mismatched bridgeless posture.
        wv.load_context(ctx);
        assert!(wv.should_inject_webview_bridge());
        assert!(wv.should_attach_native_webview());
        assert!(
            wv.attached_webview_posture.is_none(),
            "load_context must destroy mismatched bridgeless WebView posture"
        );
        assert!(!wv.webmcp_page_ready);

        let desired = wv.desired_native_webview_posture();
        assert!(desired.has_telegram_bridge);
        assert!(desired.has_fabushi_host_bridge);
        assert!(!desired.is_hosted_url_isolated);
        assert_eq!(
            desired.profile_id.as_deref(),
            Some("acct:user_42:miniapp:fabushi_bot")
        );

        // 4. Reloading a poisoned posture WebView tears it down without discarding `launch_context`
        //    or queueing a redundant HTTP reload action.
        wv.attached_webview_posture = Some(NativeWebViewPosture {
            has_telegram_bridge: false,
            has_fabushi_host_bridge: false,
            is_hosted_url_isolated: true,
            profile_id: Some("acct:user_42:hosted-app:hosted-web".to_string()),
        });
        assert!(wv.has_native_webview_posture_mismatch());
        wv.reload_webview();
        assert!(wv.attached_webview_posture.is_none());
        assert!(!wv.is_loading);
        assert!(
            wv.take_pending_actions().is_empty(),
            "posture self-heal reload must re-attach locally without emitting redundant HTTP Reload"
        );
    }

    #[test]
    fn test_d4_malformed_webmcp_response_fails_fast_and_pending_actions_always_notify() {
        let mut wv = BotAttachWebView::new();
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();
        wv.bridge_injection = HostedWebBridgeMode::CompatReadOnly;
        wv.is_loading = false;

        // 1. Malformed `webmcp_response` (e.g., boolean `requires_approval: true` breaking enum serde)
        //    MUST fail fast with a structured `ok: false` WebMcpResponseReady carrying `request_id`.
        wv.handle_bridge_event(
            "webmcp_response",
            r#"{"request_id":"wmcp_bad_enum_1","ok":true,"result":{},"tools":[{"name":"bad_tool","requires_approval":true}]}"#,
        );
        assert!(
            wv.drain_native_bridge_events(),
            "drain_native_bridge_events must return true whenever pending_actions is non-empty"
        );
        let actions = wv.take_pending_actions();
        assert!(actions.iter().any(|a| matches!(
            a,
            BotWebViewPendingAction::WebMcpResponseReady(r)
                if r.request_id == "wmcp_bad_enum_1"
                    && !r.ok
                    && r.result["reason"] == "webmcp_response_deserialize_error"
                    && r.error.as_deref().is_some_and(|e| e.contains("反序列化失败"))
        )));

        // 2. Bounded ready-recovery predicate activates only when commands wait on an unready,
        //    loaded, bridge-enabled WebView and deactivates once ready.
        wv.pending_webmcp_queue.push_back(MiniAppWebMcpCommand {
            request_id: "wmcp_recover_1".to_string(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            operation: "discover".to_string(),
            ..Default::default()
        });
        assert!(wv.should_force_flush_unready_webmcp_queue());
        wv.webmcp_page_ready = true;
        assert!(!wv.should_force_flush_unready_webmcp_queue());

        // 3. `build_webmcp_invoke_js` includes webkit.messageHandlers fallback for error replies.
        let js = build_webmcp_invoke_js(&MiniAppWebMcpCommand {
            request_id: "wmcp_js_fallback".to_string(),
            operation: "discover".to_string(),
            ..Default::default()
        });
        assert!(js.contains("webkit.messageHandlers.telegramWebviewProxy.postMessage"));
    }

    #[test]
    fn test_online_native_nav_watchdog_and_mixed_content_host_error_recovery() {
        let mut wv = BotAttachWebView::new();
        wv.is_open = true;
        wv.bridge_injection = HostedWebBridgeMode::CompatReadOnly;
        wv.paired_fapp_app_id = Some("com.fabushi.global-dharma".to_string());
        wv.paired_fapp_installed = true;

        let ctx = MiniAppLaunchContext {
            app: gpui_telegram_proto::miniapp_contracts::MiniAppEntry {
                app_id: "com.fabushi.global-dharma".to_string(),
                bot_user_id: 600_001,
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                title: "全球法布施".to_string(),
                web_url: "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi".to_string(),
                app_tos_accepted: true,
                ..Default::default()
            },
            companion_chat_id: 42,
            source_chat_id: Some(42),
            ..Default::default()
        };
        wv.load_context(ctx);
        assert!(!wv.is_loading);
        assert!(wv.native_nav_in_flight);
        assert!(!wv.native_initial_load_settled);
        assert!(wv.should_arm_online_load_watchdog());

        // `web_app_ready` settles initial load and disarms the online load watchdog.
        wv.handle_bridge_event("web_app_ready", "{}");
        assert!(!wv.native_nav_in_flight);
        assert!(wv.native_initial_load_settled);
        assert!(!wv.should_arm_online_load_watchdog());

        // Simulated HTTPS->HTTP mixed-content host error immediately surfaces load error and
        // fails queued WebMCP commands instead of hanging on a blank canvas.
        wv.pending_webmcp_queue.push_back(MiniAppWebMcpCommand {
            request_id: "wmcp_mc_1".to_string(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            operation: "discover".to_string(),
            ..Default::default()
        });
        wv.handle_bridge_event(
            "__gpui_webmcp_host_error",
            r#"{"reason":"mixed_content_blocked","iframe_url":"http://34.46.77.133"}"#,
        );
        assert!(!wv.native_nav_in_flight);
        assert!(!wv.should_arm_online_load_watchdog());
        assert!(wv
            .last_load_error
            .as_deref()
            .is_some_and(|e| e.contains("Mixed Content") && e.contains("34.46.77.133")));
        let actions = wv.take_pending_actions();
        assert!(actions.iter().any(|a| matches!(
            a,
            BotWebViewPendingAction::WebMcpResponseReady(r)
                if r.request_id == "wmcp_mc_1" && !r.ok
        )));

        // Also verify `webmcp_response` with `result.reason == "mixed_content_blocked"` surfaces
        // the viewport load error alongside delivering the structured response.
        wv.last_load_error = None;
        wv.handle_bridge_event(
            "webmcp_response",
            r#"{"request_id":"wmcp_mc_2","ok":false,"result":{"reason":"mixed_content_blocked"},"error":"Blocked insecure HTTP iframe"}"#,
        );
        assert!(wv
            .last_load_error
            .as_deref()
            .is_some_and(|e| e.contains("Blocked insecure HTTP iframe")));
        let actions2 = wv.take_pending_actions();
        assert!(actions2.iter().any(|a| matches!(
            a,
            BotWebViewPendingAction::WebMcpResponseReady(r)
                if r.request_id == "wmcp_mc_2"
                    && !r.ok
                    && r.result["reason"] == "mixed_content_blocked"
        )));
    }

    #[test]
    fn test_load_fapp_offline_preserves_same_app_bot_id_and_companion_setter() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let host = Arc::new(
            DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open host"),
        );
        host.ensure_flagship_installed().expect("install flagship");

        let mut wv = BotAttachWebView::new();
        wv.bot_id = 600_001;
        wv.bot_username = "fabushi_bot".to_string();
        wv.paired_fapp_app_id = Some("com.fabushi.global-dharma".to_string());
        wv.paired_fapp_installed = true;

        // Same-app online->offline transition preserves non-zero companion `bot_id`.
        wv.load_fapp_offline(Arc::clone(&host), "com.fabushi.global-dharma")
            .expect("load offline flagship");
        assert!(wv.fapp_offline_mode);
        assert!(!wv.native_nav_in_flight);
        assert!(!wv.should_arm_online_load_watchdog());
        assert_eq!(wv.bot_id, 600_001);
        assert_eq!(wv.active_bot.as_ref().map(|b| b.bot_id), Some(600_001));

        // Explicit companion setter updates both `bot_id` and `active_bot.bot_id`.
        wv.set_fapp_companion_bot_id(600_099);
        assert_eq!(wv.bot_id, 600_099);
        assert_eq!(wv.active_bot.as_ref().map(|b| b.bot_id), Some(600_099));
        // Non-positive IDs are ignored.
        wv.set_fapp_companion_bot_id(0);
        assert_eq!(wv.bot_id, 600_099);

        // Unrelated previous bot does NOT leak `bot_id` into flagship offline launch.
        let mut other_wv = BotAttachWebView::new();
        other_wv.bot_id = 999_888;
        other_wv.bot_username = "third_party_bot".to_string();
        other_wv
            .load_fapp_offline(Arc::clone(&host), "com.fabushi.global-dharma")
            .expect("load offline flagship from unrelated view");
        assert_eq!(other_wv.bot_id, 0);
        assert_eq!(other_wv.active_bot.as_ref().map(|b| b.bot_id), Some(0));
    }

    #[test]
    fn test_mixed_content_all_schema_fields_and_gated_switch_to_offline_mode() {
        let mut wv = BotAttachWebView::new();
        wv.is_open = true;
        wv.disclaimer_accepted = true;
        wv.bridge_injection = HostedWebBridgeMode::CompatReadOnly;
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();
        wv.url = "https://connect.ombhrum.com/miniapps/fabushi_bot/fabushi".to_string();
        wv.paired_fapp_app_id = Some("com.fabushi.global-dharma".to_string());
        wv.paired_fapp_installed = true;

        // 1. `__gpui_webmcp_host_error` with `code == "mixed_content_blocked"` (sdk_relay_js / bots_miniapps)
        //    and no `error` string must still synthesize the Mixed Content diagnostic.
        wv.handle_bridge_event(
            "__gpui_webmcp_host_error",
            r#"{"code":"mixed_content_blocked","url":"http://34.46.77.133"}"#,
        );
        assert!(wv
            .last_load_error
            .as_deref()
            .is_some_and(|e| e.contains("Mixed Content") && e.contains("34.46.77.133")));
        let _ = wv.take_pending_actions();

        // 2. `webmcp_response` emitted by `sdk_relay_js.rs` / `bots_miniapps.rs` (`result: {}`,
        //    top-level `error_code: "mixed_content_blocked"`, `state_summary.error_code`).
        wv.last_load_error = None;
        wv.handle_bridge_event(
            "webmcp_response",
            r#"{"request_id":"wmcp_mc_code","ok":false,"error_code":"mixed_content_blocked","result":{},"error":"Blocked by mixed content policy","state_summary":{"kind":"iframe_host","iframe_ready":false,"url":"http://34.46.77.133","error_code":"mixed_content_blocked"}}"#,
        );
        assert!(wv
            .last_load_error
            .as_deref()
            .is_some_and(|e| e.contains("Blocked by mixed content policy") && e.contains("34.46.77.133")));
        let _ = wv.take_pending_actions();

        // 3. `webmcp_response` with ONLY `state_summary.error_code == "mixed_content_blocked"` and empty `result`.
        wv.last_load_error = None;
        wv.handle_bridge_event(
            "webmcp_response",
            r#"{"request_id":"wmcp_mc_summary","ok":false,"result":{},"state_summary":{"error_code":"mixed_content_blocked","url":"http://34.46.77.133"}}"#,
        );
        assert!(wv
            .last_load_error
            .as_deref()
            .is_some_and(|e| e.contains("Mixed Content") && e.contains("34.46.77.133")));
        let _ = wv.take_pending_actions();

        // 4. `webmcp_response` with ONLY `error` containing `"mixed_content_blocked"` and empty `result`.
        wv.last_load_error = None;
        wv.handle_bridge_event(
            "webmcp_response",
            r#"{"request_id":"wmcp_mc_errstr","ok":false,"result":{},"error":"mixed_content_blocked: HTTP iframe denied"}"#,
        );
        assert!(wv
            .last_load_error
            .as_deref()
            .is_some_and(|e| e.contains("mixed_content_blocked: HTTP iframe denied")));
        let _ = wv.take_pending_actions();

        // 5. `switch_to_offline_mode` MUST strictly enforce `paired_fapp_installed` and `app_id` match.
        // 5a. Matching `app_id` emits SwitchToOfflineFapp with host-authoritative `paired_fapp_app_id`.
        wv.handle_bridge_event(
            "switch_to_offline_mode",
            r#"{"app_id":"COM.FABUSHI.GLOBAL-DHARMA"}"#,
        );
        let actions = wv.take_pending_actions();
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            BotWebViewPendingAction::SwitchToOfflineFapp { app_id }
                if app_id == "com.fabushi.global-dharma"
        ));

        // 5b. Omitted or empty `app_id` defaults to `self.paired_fapp_app_id`.
        wv.handle_bridge_event("switch_to_offline_mode", r#"{}"#);
        wv.handle_bridge_event("switch_to_offline_mode", r#"{"app_id":"   "}"#);
        let actions_default = wv.take_pending_actions();
        assert_eq!(actions_default.len(), 2);
        assert!(actions_default.iter().all(|a| matches!(
            a,
            BotWebViewPendingAction::SwitchToOfflineFapp { app_id }
                if app_id == "com.fabushi.global-dharma"
        )));

        // 5c. Mismatched non-empty `app_id` or non-string `app_id` MUST be rejected (prevents guest
        //     from launching arbitrary `.fapp` packages).
        wv.handle_bridge_event(
            "switch_to_offline_mode",
            r#"{"app_id":"com.evil.arbitrary-fapp"}"#,
        );
        wv.handle_bridge_event("switch_to_offline_mode", r#"{"app_id":12345}"#);
        assert!(
            wv.take_pending_actions().is_empty(),
            "mismatched or non-string app_id must be rejected"
        );

        // 5d. Rejected when `paired_fapp_installed == false`.
        wv.paired_fapp_installed = false;
        wv.handle_bridge_event(
            "switch_to_offline_mode",
            r#"{"app_id":"com.fabushi.global-dharma"}"#,
        );
        assert!(
            wv.take_pending_actions().is_empty(),
            "switch_to_offline_mode must be ignored when paired_fapp_installed is false"
        );

        // 5e. Ignored when already in offline mode.
        wv.paired_fapp_installed = true;
        wv.fapp_offline_mode = true;
        wv.handle_bridge_event(
            "switch_to_offline_mode",
            r#"{"app_id":"com.fabushi.global-dharma"}"#,
        );
        assert!(wv.take_pending_actions().is_empty());
    }

    #[test]
    fn test_capabilities_sync_throttles_dynamic_telemetry_but_syncs_structural_changes_immediately()
    {
        let mut wv = BotAttachWebView::new();
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();
        wv.is_open = true;
        wv.disclaimer_accepted = true;
        wv.bridge_injection = HostedWebBridgeMode::CompatReadOnly;

        // 1. First state update is structural (None -> Some) and emits immediately.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":true,"status_text":"已送达 1/249 国","running_status":"sending 1/249","verified_bytes_sent":1024}}"#,
        );
        assert_eq!(wv.take_pending_actions().len(), 1);

        // 2. Rapid dynamic telemetry-only updates within the 6s throttle window are suppressed
        //    while keeping `last_webmcp_state_summary` fresh in memory and chrome fingerprint stable.
        let fp_before = wv.chrome_notify_fingerprint();
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":true,"status_text":"已送达 12/249 国","running_status":"sending 12/249","verified_bytes_sent":40960}}"#,
        );
        assert!(
            wv.take_pending_actions().is_empty(),
            "telemetry-only status_text/counter ticks within 6s must not storm CapabilitiesSynced"
        );
        assert_eq!(
            wv.chrome_notify_fingerprint(),
            fp_before,
            "telemetry-only tick on docked MiniApp must not dirty chrome fingerprint"
        );
        assert_eq!(
            wv.last_webmcp_state_summary
                .as_ref()
                .and_then(|s| s.get("verified_bytes_sent"))
                .and_then(|v| v.as_u64()),
            Some(40960)
        );

        // 3. Structural change (is_transferring false -> true / error field) bypasses throttle immediately.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":false,"status_text":"已完成","running_status":"idle","verified_bytes_sent":40960}}"#,
        );
        assert_eq!(
            wv.take_pending_actions().len(),
            1,
            "structural mode/status transition must immediately emit CapabilitiesSynced"
        );

        // 4. Once the 6s throttle window expires, a telemetry-only update emits cleanly.
        wv.last_telemetry_capabilities_sync_at =
            std::time::Instant::now().checked_sub(MINIAPP_TELEMETRY_SYNC_THROTTLE + std::time::Duration::from_secs(1));
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":false,"status_text":"已完成 · 累计 50KB","running_status":"idle 50KB","verified_bytes_sent":51200}}"#,
        );
        assert_eq!(
            wv.take_pending_actions().len(),
            1,
            "telemetry update after throttle window elapsed must emit CapabilitiesSynced"
        );
    }

    #[test]
    fn test_loop_count_and_scripture_updates_respect_capabilities_throttle() {
        let mut wv = BotAttachWebView::new();
        wv.is_open = true;
        wv.disclaimer_accepted = true;
        wv.bot_username = "fabushi_bot".to_string();
        wv.launching_short_name = "fabushi".to_string();
        wv.bridge_injection = HostedWebBridgeMode::CompatReadOnly;
        wv.url = "fabushi-app://com.fabushi.global-dharma/ui/web/index.html".to_string();
        wv.presentation_mode = MiniAppPresentationMode::SidePanel;

        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":true,"loop_active":true,"loop_count":1,"loopCount":1,"current_sending_scripture":"《僧伽吒经》四卷","currentSendingScripture":"《僧伽吒经》四卷","total_bytes_to_send":19621200,"last_verified_sha256":"aaa1","recovery_attempts":0,"status_text":"第 1 轮"}}"#,
        );
        assert_eq!(wv.take_pending_actions().len(), 1);

        // Round increments, scripture switches, sha256/total_bytes/recovery_attempts updates
        // within MINIAPP_TELEMETRY_SYNC_THROTTLE must NOT bypass the throttle.
        wv.handle_bridge_event(
            "gpui_webmcp_state_update",
            r#"{"payload":{"active_tab":"home","is_transferring":true,"loop_active":true,"loop_count":628,"loopCount":628,"current_sending_scripture":"《地藏经》全文","currentSendingScripture":"《地藏经》全文","total_bytes_to_send":51200000,"last_verified_sha256":"bbb2","recovery_attempts":1,"status_text":"第 628 轮"}}"#,
        );
        assert!(
            wv.take_pending_actions().is_empty(),
            "loop_count / scripture / total_bytes_to_send / sha256 updates must stay throttled"
        );
    }

    #[test]
    fn test_hidden_bg_tab_skips_sync_canvas_once_attached_and_listening() {
        // Pure decision table covering every macOS & cross-platform transition:
        // 1. Before native attach -> needs 1x1 hidden sync canvas.
        assert!(BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, true, false, false, false, false, false, false
        ));
        // 2. Attached, listener not started yet -> still needs mount.
        assert!(BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, true, true, false, false, true, false, false
        ));
        // 3. Attached & listening, URL not loaded yet -> still needs mount.
        assert!(BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, true, true, true, false, false, false, false
        ));
        // 4. Attached, posture-matched, URL loaded, listening, queues empty -> ZERO per-render mount!
        assert!(!BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, true, true, true, false, true, false, false
        ));
        // 5. Posture mismatch or queued WebMCP / deferred RPCs re-arm temporary mount.
        assert!(BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, true, true, true, true, true, false, false
        ));
        assert!(BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, true, true, true, false, true, true, false
        ));
        assert!(BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, true, true, true, false, true, false, true
        ));
        // 6. Idle tab (no background reason) never mounts hidden sync canvas.
        assert!(!BotAttachWebView::hidden_native_sync_mount_needed(
            true, true, false, false, false, false, false, false, false
        ));

        // End-to-end state check on BotAttachWebView:
        let mut wv = BotAttachWebView::new();
        wv.disclaimer_accepted = true;
        wv.fapp_offline_mode = true;
        wv.app_id = Some("com.fabushi.global-dharma".to_string());
        wv.url = "fabushi-app://com.fabushi.global-dharma/ui/web/index.html".to_string();
        wv.launch_context = Some(MiniAppLaunchContext::default());
        wv.last_webmcp_state_summary = Some(serde_json::json!({
            "is_transferring": true,
            "loop_active": true
        }));
        assert!(
            wv.needs_hidden_native_sync_mount(),
            "unattached looping background tab must request initial hidden sync mount"
        );
        // Once background work stops on an unattached tab, hidden sync mount returns false.
        wv.last_webmcp_state_summary = Some(serde_json::json!({
            "is_transferring": false,
            "loop_active": false
        }));
        assert!(
            !wv.needs_hidden_native_sync_mount(),
            "idle hidden tab with no active background work must not mount hidden sync canvas"
        );
    }

    #[test]
    fn test_pending_webmcp_native_upload_paths_single_use_and_clear() {
        let p = std::path::PathBuf::from("/tmp/fabushi_native_upload_test.mp3");
        register_pending_webmcp_native_upload_paths("req-native-1", vec![p.clone()]);
        assert_eq!(
            take_pending_webmcp_native_upload_paths("req-native-1"),
            Some(vec![p.clone()])
        );
        // Single-use: second take returns None.
        assert_eq!(take_pending_webmcp_native_upload_paths("req-native-1"), None);

        // Explicit clear removes armed entry before take.
        register_pending_webmcp_native_upload_paths("req-native-2", vec![p]);
        clear_pending_webmcp_native_upload_paths("req-native-2");
        assert_eq!(take_pending_webmcp_native_upload_paths("req-native-2"), None);
    }
}
