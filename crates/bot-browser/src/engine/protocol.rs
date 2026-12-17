//! Line-delimited JSON wire protocol between Fabushi Desktop (`bot-browser`) and the standalone
//! CEF 156 out-of-process browser engine sidecar (`apps/browser-engine`), 100% wire-compatible
//! with OpenCode's `browser-pane` protocol (`HostMsg` / `EngineMsg`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::device::Device;

pub const MOD_SHIFT: u8 = 1 << 0;
pub const MOD_CTRL: u8 = 1 << 1;
pub const MOD_ALT: u8 = 1 << 2;
pub const MOD_CMD: u8 = 1 << 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerBtn {
    #[default]
    Primary,
    Secondary,
    Middle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorKind {
    #[default]
    Default,
    Pointer,
    Text,
    Crosshair,
    ResizeColumn,
    ResizeRow,
    Grab,
    Grabbing,
    NotAllowed,
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewKindTag {
    Local,
    Remote,
    Artifact,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewSpec {
    Local { root: String, document: String },
    Remote { root: String, session_prefix: String, document: String },
    Artifact { artifact_id: String, path: String },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProxyConfig {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,
}

impl std::fmt::Debug for RemoteProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteProxyConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username.as_ref().map(|_| "<redacted>"))
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("realm", &self.realm)
            .finish()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextKind {
    #[default]
    Default,
    Preview {
        workspace: String,
        grant: String,
    },
    Artifact {
        artifact_id: String,
    },
    Private,
    RemoteServer {
        #[serde(alias = "partition")]
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proxy: Option<RemoteProxyConfig>,
    },
    FingerprintProfile {
        profile_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proxy: Option<RemoteProxyConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accept_language: Option<String>,
    },
}

impl ContextKind {
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }

    pub fn is_isolated(&self) -> bool {
        !self.is_default()
    }

    /// Returns a wire/UI/log-safe copy with `RemoteProxyConfig` credentials stripped (`proxy: None`).
    pub fn redacted(&self) -> Self {
        match self {
            Self::RemoteServer { server_id, .. } => Self::RemoteServer {
                server_id: server_id.trim().to_owned(),
                proxy: None,
            },
            Self::FingerprintProfile {
                profile_id,
                accept_language,
                ..
            } => Self::FingerprintProfile {
                profile_id: profile_id.trim().to_owned(),
                proxy: None,
                accept_language: accept_language
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            },
            Self::Preview { workspace, grant } => Self::Preview {
                workspace: workspace.trim().to_owned(),
                grant: grant.trim().to_owned(),
            },
            Self::Artifact { artifact_id } => Self::Artifact {
                artifact_id: artifact_id.trim().to_owned(),
            },
            other => other.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub tab_id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub zoom: f64,
    pub cursor: CursorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    #[serde(default, skip_serializing_if = "ContextKind::is_default")]
    pub context: ContextKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewKindTag>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_driven: bool,
    #[serde(default)]
    pub document: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audible: bool,
}

impl TabSnapshot {
    /// Returns a snapshot copy with `context` redacted so no proxy credentials ever leak.
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        copy.context = self.context.redacted();
        copy
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PickedElement {
    pub tab_id: u64,
    pub eref: String,
    pub backend_node_id: i64,
    pub selector: String,
    pub label: String,
    pub role: Option<String>,
    pub name: Option<String>,
    pub text: Option<String>,
    pub rect: [f32; 4],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DownloadFile {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    pub state: DownloadState,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default)]
    pub user_save: bool,
    #[serde(default)]
    pub auto_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Pending,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDialog {
    pub id: u64,
    pub kind: DialogKind,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub default_text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogKind {
    Alert,
    Confirm,
    Prompt,
    Leave,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileDialogKind {
    Open,
    OpenMultiple,
    OpenFolder,
    Save,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionKind {
    Camera,
    Microphone,
    Location,
    Notifications,
    ClipboardRead,
}

impl PermissionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Location => "location",
            Self::Notifications => "notifications",
            Self::ClipboardRead => "clipboard-read",
        }
    }

    pub fn display_label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Camera, true) => "摄像头",
            (Self::Camera, false) => "camera",
            (Self::Microphone, true) => "麦克风",
            (Self::Microphone, false) => "microphone",
            (Self::Location, true) => "位置信息",
            (Self::Location, false) => "location",
            (Self::Notifications, true) => "通知",
            (Self::Notifications, false) => "notifications",
            (Self::ClipboardRead, true) => "剪贴板读取",
            (Self::ClipboardRead, false) => "clipboard",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitePermissionEntry {
    pub origin: String,
    pub kind: PermissionKind,
    pub allow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionPrompt {
    pub id: u64,
    pub origin: String,
    pub top_origin: String,
    pub kinds: Vec<PermissionKind>,
    #[serde(default)]
    pub is_media: bool,
}

impl PermissionPrompt {
    pub fn primary_reason(&self) -> browser_policy::BrowserPermissionPromptReason {
        use browser_policy::BrowserPermissionPromptReason as Reason;
        match self.kinds.first().copied() {
            Some(PermissionKind::Camera) => Reason::Camera,
            Some(PermissionKind::Microphone) => Reason::Microphone,
            Some(PermissionKind::Location) => Reason::Location,
            Some(PermissionKind::Notifications) => Reason::Notifications,
            Some(PermissionKind::ClipboardRead) => Reason::Clipboard,
            None => Reason::PermissionPrompt,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthChallenge {
    pub id: u64,
    pub origin: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub realm: String,
    pub scheme: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionMenuItemKind {
    #[default]
    Normal,
    Checkbox,
    Radio,
    Separator,
}

fn default_menu_enabled() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionMenuItem {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: ExtensionMenuItemKind,
    #[serde(default)]
    pub checked: bool,
    #[serde(default = "default_menu_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ExtensionMenuItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionMenuGroup {
    pub ext_id: String,
    pub title: String,
    pub items: Vec<ExtensionMenuItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageContextMenu {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    #[serde(default)]
    pub page_url: String,
    #[serde(default)]
    pub frame_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_url: Option<String>,
    #[serde(default)]
    pub is_image: bool,
    #[serde(default)]
    pub has_image_contents: bool,
    #[serde(default)]
    pub is_editable: bool,
    #[serde(default)]
    pub selection_text: String,
    #[serde(default)]
    pub can_cut: bool,
    #[serde(default)]
    pub can_copy: bool,
    #[serde(default)]
    pub can_paste: bool,
    #[serde(default)]
    pub can_select_all: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub misspelled_word: Option<String>,
    #[serde(default)]
    pub suggestions: Vec<String>,
    #[serde(default)]
    pub spellcheck: bool,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub dictionaries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<ExtensionMenuGroup>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextMenuCommand {
    Back,
    Forward,
    Reload,
    HardReload,
    Cut,
    Copy,
    CutToHost,
    CopyToHost,
    Paste,
    PastePlain,
    SelectAll,
    SaveImage { url: String },
    ReplaceMisspelling { word: String },
    AddToDictionary { word: String },
    ExtensionItem { ext_id: String, item_id: String },
    CopyImage,
    ToggleSpellcheck,
    ToggleLanguage { value: String },
}

fn default_cookie_path() -> String {
    "/".to_owned()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CookieSameSite {
    #[default]
    Unspecified,
    NoRestriction,
    Lax,
    Strict,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireCookie {
    pub host: String,
    pub name: String,
    pub value: String,
    #[serde(default = "default_cookie_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<f64>,
    #[serde(default)]
    pub same_site: CookieSameSite,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineCapabilities {
    pub chromium_major: u32,
    pub pid: u32,
    pub downloads: bool,
    pub policy: bool,
    pub prompts: bool,
    pub popups: bool,
    pub find: bool,
    pub context_menu: bool,
    pub partitions: bool,
    pub remote_proxy: bool,
    pub agent_tools: bool,
    pub preview: bool,
    pub permission_sync: bool,
    pub frame_authority: bool,
    pub extensions: bool,
    pub cookies: bool,
    pub agent_files: bool,
    pub menu_extras: bool,
    pub tab_lifecycle: bool,
    pub tab_hibernation: bool,
    pub host_clipboard: bool,
    pub x11_clipboard: bool,
    pub fingerprint_profiles: bool,
    pub host_file_dialogs: bool,
    pub profile_temporary: bool,
    pub profile_fallback_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMsg {
    Hello {
        mach_service: Option<String>,
        pid: u32,
        #[serde(default)]
        prompts: bool,
        #[serde(default)]
        extensions: bool,
        #[serde(default)]
        download_save: bool,
        #[serde(default)]
        tab_lifecycle: bool,
        /// True when the host desktop app can natively handle macOS WebAuthn / Passkey
        /// requests via `AuthenticationServices` anchored to its key `NSWindow`.
        #[serde(default)]
        host_passkeys: bool,
        /// Enables daily-driver features (bookmarks/DevTools/print/save/view-source/autofill) on
        /// non-agent human tabs while keeping agent-driven & preview tabs hardened.
        #[serde(default)]
        daily_driver: bool,
        /// True when the foreground desktop app presents native OS file open/save dialogs on behalf
        /// of the windowless CEF sidecar (`EngineMsg::FileDialogRequest` -> `HostMsg::AnswerFileDialog`).
        #[serde(default)]
        host_file_dialogs: bool,
    },
    OpenTab {
        tab_id: u64,
        url: String,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        focused: bool,
        #[serde(default)]
        file_roots: Vec<String>,
        #[serde(default)]
        context: ContextKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<PreviewSpec>,
        #[serde(default)]
        agent_driven: bool,
        #[serde(default)]
        isolated: bool,
        #[serde(default)]
        allow_extension_pages: bool,
        #[serde(default)]
        is_popup: bool,
        #[serde(default)]
        ext_open_request_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprint: Option<browser_policy::FingerprintProfileSpec>,
    },
    SetTabPolicy { tab_id: u64, file_roots: Vec<String> },
    CloseTab { tab_id: u64 },
    FocusTab { tab_id: u64 },
    SetVisibleTabs { tab_ids: Vec<u64> },
    SetTabUnthrottled { tab_id: u64, active: bool },
    FreezeTab { tab_id: u64, frozen: bool },
    HibernateTab { tab_id: u64 },
    Navigate { tab_id: u64, url: String },
    Back { tab_id: u64 },
    Forward { tab_id: u64 },
    Reload {
        tab_id: u64,
        #[serde(default)]
        ignore_cache: bool,
    },
    Stop { tab_id: u64 },
    SetZoom { tab_id: u64, factor: f64 },
    SetColorScheme { dark: bool },
    SetFrameRate { fps: u32 },
    Resize { tab_id: u64, width_pt: f32, height_pt: f32, scale: f32 },
    Emulate { tab_id: u64, device: Option<Device>, scale: f32 },
    MouseMove { tab_id: u64, x: f32, y: f32, mods: u8, leave: bool },
    MouseButton { tab_id: u64, x: f32, y: f32, button: PointerBtn, up: bool, clicks: u32, mods: u8 },
    Wheel { tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: u8 },
    Key { tab_id: u64, down: bool, text: Option<String>, named: Option<String>, mods: u8 },
    EditCmd { tab_id: u64, cmd: String },
    CopySelection { tab_id: u64, cut: bool },
    PasteText { tab_id: u64, text: String },
    Ime {
        tab_id: u64,
        commit: Option<String>,
        preedit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection_start: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection_end: Option<u32>,
    },
    SetInspect { tab_id: u64, enabled: bool },
    HighlightNode { tab_id: u64, backend_node_id: Option<i64> },
    CdpCall { tab_id: u64, request_id: u64, method: String, params: Value, session_id: Option<String> },
    TypedCdpCall {
        tab_id: u64,
        request_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
        #[serde(default)]
        frame_id: Option<String>,
    },
    /// Sets files on a `<input type="file">` strictly from `<profile>/opencode-page-uploads/<tab_id>/`.
    UploadFiles {
        tab_id: u64,
        request_id: u64,
        backend_node_id: i64,
        files: Vec<String>,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        frame_id: Option<String>,
    },
    /// Drops staged files onto `(x, y)` strictly from `<profile>/opencode-page-uploads/<tab_id>/`.
    DropFiles {
        tab_id: u64,
        request_id: u64,
        x: f64,
        y: f64,
        files: Vec<String>,
    },
    SiteCookies { tab_id: u64, request_id: u64 },
    ClearSite { tab_id: u64, request_id: u64 },
    ClearSiteCache { tab_id: u64, request_id: u64 },
    Find {
        tab_id: u64,
        query: String,
        forward: bool,
        match_case: bool,
        find_next: bool,
        #[serde(default)]
        user_initiated: bool,
    },
    StopFind { tab_id: u64, clear_selection: bool },
    ContextMenuAction { tab_id: u64, id: u64, action: Option<ContextMenuCommand> },
    ProfileCookiesList {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
    },
    ProfileCookiesSet {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
        cookies: Vec<WireCookie>,
    },
    ProfileCookieDelete {
        request_id: u64,
        #[serde(default)]
        partition: Option<String>,
        url: String,
        name: String,
    },
    ClearProfileData {
        request_id: u64,
        #[serde(default)]
        sites: Vec<String>,
    },
    SetShareSignIns { enabled: bool },
    FrameRead { tab_id: u64, pool: u64, frame_id: u64 },
    DmabufFailed { reason: String },
    AnswerDialog { tab_id: u64, id: u64, accept: bool, text: String },
    AnswerPermission {
        tab_id: u64,
        id: u64,
        allow: bool,
        #[serde(default)]
        dismiss: bool,
        #[serde(default)]
        persist: bool,
    },
    ResetPermission { origin: String, kind: PermissionKind },
    SyncSitePermissions { entries: Vec<SitePermissionEntry> },
    AnswerAuth { tab_id: u64, id: u64, username: Option<String>, password: Option<String> },
    AnswerDownloadSave { tab_id: u64, id: u64, path: Option<String> },
    AnswerFileDialog {
        tab_id: u64,
        id: u64,
        #[serde(default)]
        paths: Option<Vec<String>>,
    },
    StartDownload {
        tab_id: u64,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
        #[serde(default)]
        auto_open: bool,
        #[serde(default)]
        agent_download: bool,
    },
    AnswerPasskey {
        tab_id: u64,
        request_id: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
    },
    SetAgentDriven { tab_id: u64, agent_driven: bool },
    SetProfileProxy {
        profile_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proxy: Option<RemoteProxyConfig>,
    },
    UpdateTabFingerprint {
        tab_id: u64,
        fingerprint: browser_policy::FingerprintProfileSpec,
    },
    Ping { request_id: u64 },
    Shutdown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineMsg {
    Ready {
        chromium_major: u32,
        pid: u32,
        #[serde(default)]
        downloads: bool,
        #[serde(default)]
        policy: bool,
        #[serde(default)]
        prompts: bool,
        #[serde(default)]
        popups: bool,
        #[serde(default)]
        find: bool,
        #[serde(default)]
        context_menu: bool,
        #[serde(default)]
        partitions: bool,
        #[serde(default)]
        remote_proxy: bool,
        #[serde(default)]
        agent_tools: bool,
        #[serde(default)]
        preview: bool,
        #[serde(default)]
        permission_sync: bool,
        #[serde(default)]
        preview_credit: bool,
        #[serde(default)]
        frame_authority: bool,
        #[serde(default)]
        extensions: bool,
        #[serde(default)]
        cookies: bool,
        #[serde(default)]
        agent_files: bool,
        #[serde(default)]
        passkeys: bool,
        #[serde(default)]
        trace_isolation: bool,
        #[serde(default)]
        menu_extras: bool,
        #[serde(default)]
        tab_lifecycle: bool,
        #[serde(default)]
        tab_hibernation: bool,
        #[serde(default)]
        host_clipboard: bool,
        #[serde(default)]
        x11_clipboard: bool,
        #[serde(default)]
        fingerprint_profiles: bool,
        #[serde(default)]
        host_file_dialogs: bool,
        /// Authoritative runtime profile directory opened by the connected engine process
        /// (lasting profile or `<profile>-throwaway/pid-<pid>` fallback).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_dir: Option<String>,
        /// True when the connected engine fell back to a throwaway profile (`Profile.temporary`).
        #[serde(default)]
        temporary_profile: bool,
        /// Diagnostic explanation when `temporary_profile == true`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_fallback_reason: Option<String>,
    },
    CopiedImage { tab_id: u64, png_b64: String },
    CopiedText { tab_id: u64, text: String },
    DownloadOnlyTab { tab_id: u64 },
    ProfileCookies { request_id: u64, cookies: Vec<WireCookie> },
    ProfileCookiesImported { request_id: u64, imported: u32, failed: u32 },
    ProfileProbeReady { request_id: u64, written: bool, cache_dir: String },
    ProfileActionDone { request_id: u64, ok: bool },
    Refused { tab_id: u64, reason: String },
    ControlledPermissionRefused {
        tab_id: u64,
        #[serde(default)]
        url: Option<String>,
    },
    PermissionPromptBlocked {
        tab_id: u64,
        origin: String,
        reason: browser_policy::BrowserPermissionPromptReason,
    },
    Dialog { tab_id: u64, dialog: PageDialog },
    DialogsReset { tab_id: u64 },
    PermissionRequest { tab_id: u64, request: PermissionPrompt },
    PermissionDismissed { tab_id: u64, id: u64 },
    AuthRequest { tab_id: u64, challenge: AuthChallenge },
    AuthReset { tab_id: u64 },
    AuthAgentRequired { tab_id: u64, origin: String },
    PopupOpen {
        tab_id: u64,
        url: String,
        background: bool,
        /// Present when CEF created a managed windowless OSR popup tab preserving `window.opener`
        /// (required by Google Sign-In `gsi/transform`, Apple Sign-In, and OAuth `postMessage` flows).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adopted_tab_id: Option<u64>,
    },
    PopupBlocked { tab_id: u64, url: String },
    AppLinkBlocked { tab_id: u64, url: String },
    PasskeyRefused {
        tab_id: u64,
        #[serde(default)]
        origin: Option<String>,
        #[serde(default)]
        main_frame: bool,
        kind: String,
    },
    /// A human-controlled tab requested a WebAuthn / Passkey ceremony that the host app can
    /// fulfill natively via macOS `AuthenticationServices` (`ASAuthorizationController`).
    PasskeyRequest {
        tab_id: u64,
        request_id: u64,
        origin: String,
        kind: String,
        options_json: String,
    },
    FileChooserBlocked { tab_id: u64 },
    FileDialogRequest {
        tab_id: u64,
        id: u64,
        mode: FileDialogKind,
        #[serde(default)]
        title: String,
        #[serde(default)]
        default_file_path: String,
        #[serde(default)]
        accept_filters: Vec<String>,
        #[serde(default)]
        accept_extensions: Vec<String>,
        #[serde(default)]
        accept_descriptions: Vec<String>,
    },
    FindResult { tab_id: u64, count: u32, active_match: u32, final_update: bool },
    ContextMenu { tab_id: u64, menu: PageContextMenu },
    PageDiagnostic { tab_id: u64, level: String, event: String, fields: Value },
    TabList { tabs: Vec<TabSnapshot> },
    TabUpdate { tab: TabSnapshot },
    TabClosed { tab_id: u64 },
    InspectState { tab_id: u64, active: bool, picked: Option<PickedElement> },
    CdpResponse { tab_id: u64, request_id: u64, ok: bool, result: Value },
    CdpEvent { tab_id: u64, method: String, params: Value, session_id: Option<String> },
    CpuFrame { tab_id: u64, frame_id: u64, width: u32, height: u32, bgra_b64: String },
    SharedFrame { tab_id: u64, frame_id: u64, width: u32, height: u32, texture: String, release_fence: String },
    Download { tab_id: u64, file: DownloadFile },
    DownloadSaveRequest {
        tab_id: u64,
        id: u64,
        name: String,
        mime: String,
        #[serde(default)]
        executable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_bytes: Option<u64>,
        #[serde(default)]
        auto_open: bool,
    },
    UnsupportedVideo {
        tab_id: u64,
        src: String,
        filename: String,
        mime: String,
        page_url: String,
        #[serde(default)]
        has_dirty_editable: bool,
    },
    DmabufPool { tab_id: u64, pool: u64, buffers: u32, width: u32, height: u32, stride: u32, offset: u32, modifier: u64 },
    DmabufFrame { tab_id: u64, frame_id: u64, pool: u64, slot: u32 },
    Pong {
        request_id: u64,
        #[serde(default)]
        awake_tabs: usize,
        #[serde(default)]
        total_tabs: usize,
    },
    #[serde(other)]
    Unknown,
}
