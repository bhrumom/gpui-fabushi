//! Pure-Rust GPUI Settings View for Magpie AI Subscriptions, Presets, Routing & Privacy Masking.
//! Backend contract: `crates/gpui_telegram_client/src/net/hermes_client.rs` (`Magpie*Dto`).

use std::collections::{BTreeMap, HashMap};

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::hermes_client::{
    MagpieImportRequest, MagpieMaskingConfigDto, MagpieMaskingPreviewRequest,
    MagpieMaskingPreviewResponse, MagpiePresetDto, MagpieProbeResponse, MagpieProviderDto,
    MagpieRoutingGroupDto, MagpieRoutingGroupMemberDto, MagpieSaveProviderRequest, MagpieStateDto,
    MagpieSubscriptionDto,
};
use serde::{Deserialize, Serialize};

fn default_sub_usable() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionAccountDto {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default = "default_sub_usable")]
    pub usable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

impl Default for SubscriptionAccountDto {
    fn default() -> Self {
        Self {
            id: String::new(),
            email: None,
            account_id: None,
            kind: String::new(),
            label: String::new(),
            plan: None,
            models: Vec::new(),
            active: false,
            usable: true,
            unavailable_code: None,
            unavailable_reason: None,
        }
    }
}

impl SubscriptionAccountDto {
    /// Returns `true` when this subscription has verified usable credentials and may be selected.
    pub fn is_selectable(&self) -> bool {
        self.usable
            && self
                .unavailable_reason
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
    }

    /// Returns the account's sign-in email when available (preferring `email`, falling back to
    /// email-shaped `account_id`, email suffix on `id`, or parenthesized email in `label`).
    pub fn display_email(&self) -> Option<&str> {
        if let Some(em) = self
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| s.contains('@'))
        {
            return Some(em);
        }
        if let Some(acct) = self
            .account_id
            .as_deref()
            .map(str::trim)
            .filter(|s| s.contains('@'))
        {
            return Some(acct);
        }
        if let Some((_, suffix)) = self.id.split_once(':') {
            let trimmed = suffix.trim();
            if trimmed.contains('@') {
                return Some(trimmed);
            }
        }
        if let Some(start) = self.label.find('(') {
            if let Some(end) = self.label[start + 1..].find(')') {
                let inner = &self.label[start + 1..start + 1 + end];
                for seg in inner.split('·') {
                    let trimmed = seg.trim();
                    if trimmed.contains('@') {
                        return Some(trimmed);
                    }
                }
            }
        }
        None
    }

    /// Returns `true` when this account lives in an app-managed isolated multi-account slot
    /// (`codex_acct:*`, `claude_acct:*`, `grok_acct:*`, `antigravity_acct:*`, `gemini_acct:*`)
    /// that can be removed directly from the Providers UI.
    pub fn is_removable_isolated_account(&self) -> bool {
        let Some((prefix, slot)) = self.id.split_once(':') else {
            return false;
        };
        matches!(
            prefix,
            "codex_acct" | "claude_acct" | "grok_acct" | "antigravity_acct" | "gemini_acct"
        ) && !slot.is_empty()
            && !slot.starts_with("openbot_")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionActivateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionActivateResponse {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub active_provider_id: String,
    #[serde(default)]
    pub active_model: String,
}

pub fn sub_dto_to_account_dto(s: &MagpieSubscriptionDto) -> SubscriptionAccountDto {
    let mut models: Vec<String> = match s.kind.as_str() {
        "google_vertex" | "google-vertex" => fabushi_harness::gateway::default_models_for_subscription_kind(
            fabushi_harness::gateway::SubscriptionKind::GoogleVertex,
        )
        .iter()
        .map(|m| (*m).to_string())
        .collect(),
        "codex_chatgpt" | "codex" => fabushi_harness::gateway::default_models_for_subscription_kind(
            fabushi_harness::gateway::SubscriptionKind::CodexChatGpt,
        )
        .iter()
        .map(|m| (*m).to_string())
        .collect(),
        "claude_code" | "claude" => fabushi_harness::gateway::default_models_for_subscription_kind(
            fabushi_harness::gateway::SubscriptionKind::ClaudeCode,
        )
        .iter()
        .map(|m| (*m).to_string())
        .collect(),
        "gemini_code_assist" | "gemini" => fabushi_harness::gateway::default_models_for_subscription_kind(
            fabushi_harness::gateway::SubscriptionKind::GeminiCodeAssist,
        )
        .iter()
        .map(|m| (*m).to_string())
        .collect(),
        "github_copilot" => fabushi_harness::gateway::default_models_for_subscription_kind(
            fabushi_harness::gateway::SubscriptionKind::GitHubCopilot,
        )
        .iter()
        .map(|m| (*m).to_string())
        .collect(),
        _ => Vec::new(),
    };
    if let Some(ref dm) = s.default_model {
        let trimmed = dm.trim();
        if !trimmed.is_empty() && !models.iter().any(|m| m == trimmed) {
            models.insert(0, trimmed.to_string());
        }
    }
    let usable = s.is_selectable();
    SubscriptionAccountDto {
        id: s.id.clone(),
        email: s.email.clone(),
        account_id: s.account_id.clone(),
        kind: s.kind.clone(),
        label: s.label.clone(),
        plan: s.plan.clone(),
        models,
        active: usable && s.active,
        usable,
        unavailable_code: s.unavailable_code.clone(),
        unavailable_reason: s.unavailable_reason.clone(),
    }
}

use crate::components::openbot_model_picker::{
    canonical_provider_icon_key, format_model_display_label, friendly_provider_name,
    render_chevrons_up_down, render_provider_icon,
};
use crate::components::ui::{
    TextInputController, delete_prev_word, pop_last_char, sanitize_paste_text,
};
use crate::i18n::tr_str;
use crate::theme::assets::IconName;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::{
    classify_provider_recovery, UnavailableBadgeTone,
};
use crate::views::connect::{
    builtin_id_to_primary_integration_id, integration_id_to_builtin_id, is_first_party_integration,
    provider_icon_key, ConnectModalEvent, ConnectModalOpenRequest, ConnectModalTab,
    ConnectProviderModal,
};
use crate::views::computer_workbench::render_ime_text_preview;
use crate::views::settings::sections::openbot_providers_catalog::{
    builtin_provider_def, canonical_builtin_provider_id, format_protocol_label,
    format_runtime_size_mb, CustomApiKeyPreset, OpenBotBuiltInProviderDef, CUSTOM_API_KEY_PRESETS,
    OPENBOT_BUILTIN_PROVIDERS,
};
use crate::views::settings::settings_theme_ui::{
    SETTINGS_CARD_BG_DARK, SETTINGS_CARD_BG_LIGHT, SETTINGS_CARD_RADIUS_PX, settings_card,
    settings_container, settings_empty_state, settings_subsection_title, settings_toggle_row,
};
use crate::views::stage::openbot_stage_chrome::{openbot_stage_icon, OpenBotStageIcon};
use gpui_telegram_client::{CredentialSummaryDto, IntegrationViewDto, IntegrationsClient};
use fabushi_harness::runtime_downloads::{
    LocalProviderPrefsStore, ProviderModelVisibilityStore, ProviderRuntimeProbeState,
    RuntimeInstallPhase,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiProvidersTab {
    #[default]
    Overview,
    Routing,
    PrivacyImport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiPresetCategory {
    #[default]
    All,
    Vendor,
    Relay,
    Local,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiProviderField {
    #[default]
    None,
    PresetSearch,
    ProviderModelSearch,
    BuiltInApiKey,
    ProviderId,
    DisplayName,
    BaseUrl,
    ApiKey,
    Model,
    GroupId,
    GroupName,
    GroupTargets,
    GroupFastModel,
    GroupDeepModel,
    MaskCustomWords,
    MaskAllowList,
    MaskPreviewText,
    ImportText,
}

#[derive(Debug, Clone)]
pub enum SettingsAiProvidersEvent {
    RefreshState,
    ScanSubscriptions,
    FetchSubscriptionModels(String),
    ActivateSubscription {
        subscription_id: String,
        model: Option<String>,
    },
    /// Launches interactive browser OAuth PKCE or managed CLI re-login and auto-activates upon completion.
    ReauthenticateProvider {
        provider_id: String,
        kind_hint: Option<String>,
    },
    /// Cancels any currently running interactive browser/CLI re-authentication flow.
    CancelReauthenticate,
    /// Force-refreshes credentials/connectivity for a provider or subscription and re-activates when usable.
    RefreshAndActivateProvider {
        provider_id: String,
        model: Option<String>,
    },
    /// Opens an `http://` or `https://` URL (e.g. API key console) in the system browser.
    OpenExternalUrl(String),
    SaveProvider(MagpieSaveProviderRequest),
    DeleteProvider(String),
    ProbeProvider {
        provider_id: String,
        model: Option<String>,
    },
    ToggleAllowLocalFallback(bool),
    SetRoutingStrategy(String),
    UpsertRoutingGroup(MagpieRoutingGroupDto),
    DeleteRoutingGroup(String),
    UpdateMasking(MagpieMaskingConfigDto),
    PreviewMasking(MagpieMaskingPreviewRequest),
    ImportConfig(MagpieImportRequest),
    CopyText(String),

    // 1:1 OpenBot Managed Runtime, Multi-Account, Model Visibility & Custom Endpoint Discovery Events
    ProbeProviderRuntimes,
    DownloadProviderRuntime {
        provider_id: String,
    },
    CancelProviderRuntimeDownload {
        provider_id: String,
    },
    UpdateProviderRuntime {
        provider_id: String,
    },
    UpdateAllProviderRuntimes,
    RestartProviderRuntime {
        provider_id: String,
    },
    RemoveProviderRuntime {
        provider_id: String,
    },
    AddProviderAccount {
        provider_id: String,
    },
    RemoveProviderAccount {
        provider_id: String,
        account_id: String,
    },
    SaveBuiltInProviderApiKey {
        provider_id: String,
        api_key: String,
    },
    RemoveBuiltInProviderApiKey {
        provider_id: String,
    },
    SetProviderModelVisible {
        provider_id: String,
        model_id: String,
        visible: bool,
    },
    SetAllProviderModelsVisible {
        provider_id: String,
        model_ids: Vec<String>,
        visible: bool,
    },
    ResetProviderModelsVisibility {
        provider_id: String,
    },
    SetDefaultBuiltInProvider {
        provider_id: String,
    },
    SetBuiltInProviderEnabled {
        provider_id: String,
        enabled: bool,
    },
    DiscoverCustomEndpointModels {
        base_url: String,
        api_key: String,
        api_mode: String,
    },
    /// Navigates directly to the unified Fabushi Subscription & Billing Center.
    OpenBillingCenter,
}

#[derive(Debug, Clone)]
struct ConnectedProviderEntry {
    id: String,
    kind: String,
    icon_key: String,
    display_name: String,
    subtitle: String,
    is_subscription: bool,
    is_active: bool,
    active_model: Option<String>,
    model_count: usize,
    usable: bool,
    unavailable_code: Option<String>,
    unavailable_reason: Option<String>,
}

pub struct SettingsAiProvidersSections {
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub tab: AiProvidersTab,
    pub category: AiPresetCategory,
    pub state: Option<MagpieStateDto>,
    pub subscription_accounts: Vec<SubscriptionAccountDto>,
    pub local_discovered_subscriptions: Vec<SubscriptionAccountDto>,
    pub selected_subscription_models: HashMap<String, String>,
    pub loading: bool,
    pub status_message: Option<String>,
    pub error_message: Option<String>,
    pub probe_result: Option<MagpieProbeResponse>,
    pub masking_preview_result: Option<MagpieMaskingPreviewResponse>,
    /// Currently running interactive browser/CLI re-login provider ID (e.g., `codex:...`, `google_vertex:...`).
    pub reauth_provider_id: Option<String>,
    /// Live status banner text for an active interactive browser/CLI re-login session.
    pub reauth_status_message: Option<String>,
    /// Provider/subscription IDs currently executing a force-refresh & re-activate request.
    pub refreshing_provider_ids: std::collections::HashSet<String>,

    // 1:1 OpenBot managed runtime, model visibility & local prefs state
    pub runtime_probes: BTreeMap<String, ProviderRuntimeProbeState>,
    pub model_visibility: ProviderModelVisibilityStore,
    pub provider_prefs: LocalProviderPrefsStore,
    pub selected_builtin_provider_id: Option<String>,
    pub custom_providers_page_open: bool,
    pub provider_model_search: String,
    pub builtin_api_key_draft: String,
    pub builtin_api_key_editor_open: bool,
    pub discovered_custom_models: Vec<String>,
    pub discovering_custom_models: bool,

    // OpenBot Providers list & drill-down UI state
    pub default_provider_dropdown_open: bool,
    pub selected_subscription_detail_id: Option<String>,
    pub editing_existing_provider_id: Option<String>,

    // Provider preset / custom editor state
    pub editor_open: bool,
    pub selected_preset_id: Option<String>,
    pub selected_region_id: Option<String>,
    pub draft_provider_id: String,
    pub draft_name: String,
    pub draft_api_mode: String,
    pub draft_base_url: String,
    pub draft_api_key: String,
    pub draft_model: String,
    pub draft_no_key: bool,
    pub draft_editing_has_key: bool,
    pub draft_allow_local_fallback: bool,
    pub preset_search: String,

    // Routing group form drafts
    pub group_id_draft: String,
    pub group_name_draft: String,
    pub group_strategy_draft: String,
    pub group_targets_draft: String,
    pub group_fast_model_draft: String,
    pub group_deep_model_draft: String,

    // Masking & Import drafts
    pub masking_draft: MagpieMaskingConfigDto,
    pub mask_custom_words_draft: String,
    pub mask_allow_list_draft: String,
    pub mask_preview_draft: String,
    pub import_raw_draft: String,
    pub import_activate: bool,

    pub active_field: AiProviderField,
    pub editor_session_gen: u64,
    pub ime_controller: Option<Entity<TextInputController>>,
    pub pending_event: Option<SettingsAiProvidersEvent>,

    // Native OC-F28 Connect Provider Modal & Multi-Account Manager integration
    pub connect_modal: Option<Entity<ConnectProviderModal>>,
    pub connect_modal_open: bool,
    pub connect_integrations: Vec<IntegrationViewDto>,
    pub connect_credentials: Vec<CredentialSummaryDto>,
    pub connect_integrations_client: Option<IntegrationsClient>,
    pub pending_connect_open: Option<ConnectModalOpenRequest>,
}

impl SettingsAiProvidersSections {
    /// Creates a new live AI Providers settings section view initialized with `palette` and `lang`.
    pub fn new_live(palette: TdesktopThemePalette, lang: &str) -> Self {
        Self {
            palette,
            language_id: lang.to_string(),
            tab: AiProvidersTab::Overview,
            category: AiPresetCategory::All,
            state: None,
            subscription_accounts: Vec::new(),
            local_discovered_subscriptions: Vec::new(),
            selected_subscription_models: HashMap::new(),
            loading: true,
            status_message: None,
            error_message: None,
            probe_result: None,
            masking_preview_result: None,
            reauth_provider_id: None,
            reauth_status_message: None,
            refreshing_provider_ids: std::collections::HashSet::new(),
            runtime_probes: BTreeMap::new(),
            model_visibility: ProviderModelVisibilityStore::default(),
            provider_prefs: LocalProviderPrefsStore::default(),
            selected_builtin_provider_id: None,
            custom_providers_page_open: false,
            provider_model_search: String::new(),
            builtin_api_key_draft: String::new(),
            builtin_api_key_editor_open: false,
            discovered_custom_models: Vec::new(),
            discovering_custom_models: false,
            default_provider_dropdown_open: false,
            selected_subscription_detail_id: None,
            editing_existing_provider_id: None,
            editor_open: false,
            selected_preset_id: None,
            selected_region_id: None,
            draft_provider_id: String::new(),
            draft_name: String::new(),
            draft_api_mode: "chat_completions".to_string(),
            draft_base_url: String::new(),
            draft_api_key: String::new(),
            draft_model: String::new(),
            draft_no_key: false,
            draft_editing_has_key: false,
            draft_allow_local_fallback: false,
            preset_search: String::new(),
            group_id_draft: String::new(),
            group_name_draft: String::new(),
            group_strategy_draft: "smart".to_string(),
            group_targets_draft: String::new(),
            group_fast_model_draft: String::new(),
            group_deep_model_draft: String::new(),
            masking_draft: MagpieMaskingConfigDto::default(),
            mask_custom_words_draft: String::new(),
            mask_allow_list_draft: String::new(),
            mask_preview_draft: String::new(),
            import_raw_draft: String::new(),
            import_activate: true,
            active_field: AiProviderField::None,
            editor_session_gen: 0,
            ime_controller: None,
            pending_event: None,
            connect_modal: None,
            connect_modal_open: false,
            connect_integrations: Vec::new(),
            connect_credentials: Vec::new(),
            connect_integrations_client: None,
            pending_connect_open: None,
        }
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    /// Clears all user-scoped Magpie provider/subscription state and form drafts on logout or account switch.
    pub fn reset_on_logout(&mut self) {
        let palette = self.palette;
        let lang = self.language_id.clone();
        let ime_controller = self.ime_controller.take();
        *self = Self::new_live(palette, &lang);
        self.loading = false;
        self.ime_controller = ime_controller;
    }

    pub fn set_language(&mut self, lang: &str) {
        self.language_id = lang.to_string();
    }

    pub fn take_event(&mut self) -> Option<SettingsAiProvidersEvent> {
        self.pending_event.take()
    }

    /// Takes any pending request to open the unified Connect Provider modal in a parent overlay.
    pub fn take_connect_open_request(&mut self) -> Option<ConnectModalOpenRequest> {
        self.pending_connect_open.take()
    }

    /// Injects the live [`IntegrationsClient`] powering the native Connect Provider Modal &
    /// Multi-Account Manager (`OC-F28`), propagating to any active modal entity.
    pub fn set_integrations_client(
        &mut self,
        client: IntegrationsClient,
        cx: &mut Context<Self>,
    ) {
        self.connect_integrations_client = Some(client.clone());
        if let Some(modal) = self.connect_modal.clone() {
            modal.update(cx, |m, mcx| m.set_client(client, mcx));
        }
        cx.notify();
    }

    /// Synchronizes live backend integration & multi-account credential catalogs into both
    /// `SettingsAiProvidersSections` and its embedded [`ConnectProviderModal`].
    pub fn sync_connect_catalog(
        &mut self,
        integrations: Vec<IntegrationViewDto>,
        credentials: Vec<CredentialSummaryDto>,
        cx: &mut Context<Self>,
    ) {
        self.connect_integrations = integrations.clone();
        self.connect_credentials = credentials.clone();
        if let Some(modal) = self.connect_modal.clone() {
            modal.update(cx, |m, mcx| {
                m.hydrate_catalog(integrations, credentials);
                mcx.notify();
            });
        }
        cx.notify();
    }

    fn ensure_connect_modal(&mut self, cx: &mut Context<Self>) -> Entity<ConnectProviderModal> {
        if let Some(existing) = self.connect_modal.clone() {
            return existing;
        }
        let pal = self.palette;
        let lang = self.language_id.clone();
        let client_opt = self.connect_integrations_client.clone();
        let integrations = self.connect_integrations.clone();
        let credentials = self.connect_credentials.clone();
        let modal = cx.new(move |_| {
            let mut m = ConnectProviderModal::new(pal, &lang);
            if let Some(c) = client_opt {
                m = m.with_client(c);
            }
            if !integrations.is_empty() || !credentials.is_empty() {
                m.hydrate_catalog(integrations, credentials);
            }
            m
        });
        cx.observe(&modal, |this, modal_ent, cx| {
            let ev = modal_ent.update(cx, |m, _| m.take_event());
            let (ints, creds) = {
                let m = modal_ent.read(cx);
                (m.integrations.clone(), m.accounts.credentials.clone())
            };
            if !ints.is_empty() {
                this.connect_integrations = ints;
            }
            this.connect_credentials = creds;
            if let Some(ev) = ev {
                match ev {
                    ConnectModalEvent::Closed => {
                        this.connect_modal_open = false;
                    }
                    ConnectModalEvent::Connected { .. } | ConnectModalEvent::CredentialsChanged => {
                        this.pending_event = Some(SettingsAiProvidersEvent::RefreshState);
                    }
                    ConnectModalEvent::OpenExternalUrl(url) => {
                        this.pending_event = Some(SettingsAiProvidersEvent::OpenExternalUrl(url));
                    }
                    ConnectModalEvent::CopyText(txt) => {
                        this.pending_event = Some(SettingsAiProvidersEvent::CopyText(txt));
                    }
                }
                cx.notify();
            }
        })
        .detach();
        self.connect_modal = Some(modal.clone());
        modal
    }

    /// Opens the native Connect Provider modal (optionally pre-selecting `initial_provider_id`).
    pub fn open_connect_modal(
        &mut self,
        initial_provider_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.open_connect_modal_on_tab(initial_provider_id, ConnectModalTab::Providers, cx);
    }

    /// Opens the native Connect Provider modal on a specific tab (`Providers`, `Accounts`, or `Import`).
    pub fn open_connect_modal_on_tab(
        &mut self,
        initial_provider_id: Option<String>,
        tab: ConnectModalTab,
        cx: &mut Context<Self>,
    ) {
        let modal = self.ensure_connect_modal(cx);
        let pal = self.palette;
        let lang = self.language_id.clone();
        modal.update(cx, |m, mcx| {
            m.set_palette(pal);
            m.set_language(&lang);
            m.open_for_provider(initial_provider_id, tab, mcx);
        });
        self.connect_modal_open = true;
        cx.notify();
    }

    /// Queues a deferred request to open the Connect Provider modal on the next observer tick.
    pub fn queue_connect_open_request(
        &mut self,
        initial_provider_id: Option<String>,
        tab: ConnectModalTab,
    ) {
        self.pending_connect_open = Some(ConnectModalOpenRequest {
            initial_provider_id,
            tab,
        });
    }

    /// Closes the embedded Connect Provider modal cleanly (cancelling any orphaned OAuth attempt).
    pub fn close_connect_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.connect_modal.clone() {
            modal.update(cx, |m, mcx| m.request_close(mcx));
        }
        self.connect_modal_open = false;
        cx.notify();
    }

    /// Synchronizes live interactive re-authentication and per-row refresh progress from `AppShell`.
    pub fn sync_recovery_progress(
        &mut self,
        reauth_provider_id: Option<String>,
        reauth_status_message: Option<String>,
        refreshing_ids: std::collections::HashSet<String>,
    ) {
        self.reauth_provider_id = reauth_provider_id;
        self.reauth_status_message = reauth_status_message;
        self.refreshing_provider_ids = refreshing_ids;
    }

    pub fn is_provider_reauthing(&self, provider_id: &str) -> bool {
        self.reauth_provider_id.as_deref() == Some(provider_id)
    }

    pub fn is_provider_refreshing(&self, provider_id: &str) -> bool {
        self.refreshing_provider_ids.contains(provider_id)
    }

    /// Emits `ReauthenticateProvider` for a subscription or OAuth provider.
    pub fn trigger_reauthenticate_provider(&mut self, provider_id: &str, kind_hint: Option<&str>) {
        self.error_message = None;
        self.reauth_provider_id = Some(provider_id.to_string());
        self.pending_event = Some(SettingsAiProvidersEvent::ReauthenticateProvider {
            provider_id: provider_id.to_string(),
            kind_hint: kind_hint.map(str::to_string),
        });
    }

    /// Emits `CancelReauthenticate` to abort any in-flight browser/CLI login flow.
    pub fn trigger_cancel_reauthenticate(&mut self) {
        self.reauth_provider_id = None;
        self.reauth_status_message = None;
        self.pending_event = Some(SettingsAiProvidersEvent::CancelReauthenticate);
    }

    /// Emits `RefreshAndActivateProvider` for a provider or subscription.
    pub fn trigger_refresh_and_activate(&mut self, provider_id: &str, model: Option<String>) {
        self.error_message = None;
        self.refreshing_provider_ids.insert(provider_id.to_string());
        self.pending_event = Some(SettingsAiProvidersEvent::RefreshAndActivateProvider {
            provider_id: provider_id.to_string(),
            model,
        });
    }

    /// Opens the matching subscription detail or provider editor for direct recovery (e.g. from Model Picker or Chat error card).
    pub fn open_provider_for_recovery(&mut self, provider_id: &str) {
        let pid = provider_id.trim();
        if pid.is_empty() {
            self.close_detail_view();
            return;
        }
        if self
            .effective_subscriptions()
            .iter()
            .any(|s| s.id == pid)
        {
            self.open_subscription_detail(pid);
            return;
        }
        if let Some(prov) = self
            .state
            .as_ref()
            .and_then(|st| st.providers.iter().find(|p| p.provider_id == pid))
            .cloned()
        {
            self.open_provider_editor(&prov);
            if !prov.no_key_required {
                self.active_field = AiProviderField::ApiKey;
            }
            return;
        }
        self.close_detail_view();
    }

    /// Selects a target model for the specified local subscription card.
    pub fn select_subscription_model(&mut self, sub_id: &str, model: &str) {
        self.selected_subscription_models
            .insert(sub_id.to_string(), model.to_string());
    }

    /// Dispatches an event to activate the specified local subscription agent as primary,
    /// refusing activation when the subscription is verified unavailable.
    pub fn activate_subscription_action(&mut self, sub_id: &str) {
        if let Some(sub) = self
            .effective_subscriptions()
            .into_iter()
            .find(|s| s.id == sub_id)
        {
            if !sub.is_selectable() {
                self.loading = false;
                let reason = sub.unavailable_reason.unwrap_or_else(|| {
                    tr_str(
                        &self.language_id,
                        "该服务商凭据当前不可用，请点击「重新登录」或「刷新激活」后再试",
                        "This provider is currently unavailable — please re-login or refresh first",
                    )
                    .to_string()
                });
                self.set_status(None, Some(reason));
                return;
            }
        }
        let chosen_model = self.selected_subscription_models.get(sub_id).cloned();
        self.loading = true;
        self.pending_event = Some(SettingsAiProvidersEvent::ActivateSubscription {
            subscription_id: sub_id.to_string(),
            model: chosen_model,
        });
    }

    /// Resolves effective discovered subscription accounts, merging server DTOs with locally
    /// discovered subscriptions (deduplicated by `id`) and preserving verified unavailability
    /// conservatively from either source.
    pub fn effective_subscriptions(&self) -> Vec<SubscriptionAccountDto> {
        let mut list = if !self.subscription_accounts.is_empty() {
            self.subscription_accounts.clone()
        } else if let Some(ref st) = self.state {
            st.subscriptions
                .iter()
                .map(sub_dto_to_account_dto)
                .collect()
        } else {
            Vec::new()
        };

        if !self.local_discovered_subscriptions.is_empty() {
            for local in &self.local_discovered_subscriptions {
                if let Some(existing) = list.iter_mut().find(|s| s.id == local.id) {
                    if !local.is_selectable() {
                        existing.usable = false;
                        if local.unavailable_code.is_some() {
                            existing.unavailable_code = local.unavailable_code.clone();
                        }
                        if local.unavailable_reason.is_some() {
                            existing.unavailable_reason = local.unavailable_reason.clone();
                        }
                        existing.active = false;
                    }
                } else {
                    list.push(local.clone());
                }
            }
        }

        if let Some(ref st) = self.state {
            for sub in &mut list {
                if let Some(st_sub) = st.subscriptions.iter().find(|s| s.id == sub.id) {
                    if !st_sub.is_selectable() {
                        sub.usable = false;
                        if st_sub.unavailable_code.is_some() {
                            sub.unavailable_code = st_sub.unavailable_code.clone();
                        }
                        if st_sub.unavailable_reason.is_some() {
                            sub.unavailable_reason = st_sub.unavailable_reason.clone();
                        }
                    }
                }
                if let Some(st_prov) = st.providers.iter().find(|p| p.provider_id == sub.id) {
                    if !st_prov.is_selectable() {
                        sub.usable = false;
                        if st_prov.unavailable_code.is_some() {
                            sub.unavailable_code = st_prov.unavailable_code.clone();
                        }
                        if st_prov.unavailable_reason.is_some() {
                            sub.unavailable_reason = st_prov.unavailable_reason.clone();
                        }
                    }
                }
                sub.active = sub.is_selectable()
                    && (sub.id == st.active_provider
                        || (sub.kind == "google_vertex"
                            && st.active_provider == "magpie_provider:google-vertex"));
            }
        }
        list
    }

    /// Synchronizes client-side locally discovered subscription records into the view.
    pub fn sync_local_subscriptions(&mut self, local_subs: Vec<SubscriptionAccountDto>) {
        if let Some(ref st) = self.state {
            let mut updated = local_subs;
            for sa in &mut updated {
                sa.active = sa.is_selectable() && sa.id == st.active_provider;
            }
            self.local_discovered_subscriptions = updated;
        } else {
            self.local_discovered_subscriptions = local_subs;
        }
    }

    /// Synchronizes explicit `SubscriptionAccountDto` records fetched from the server.
    pub fn sync_subscriptions(&mut self, subs: Vec<SubscriptionAccountDto>) {
        self.loading = false;
        if let Some(ref st) = self.state {
            let mut updated = subs;
            for sa in &mut updated {
                sa.active = sa.is_selectable() && sa.id == st.active_provider;
            }
            self.subscription_accounts = updated;
        } else {
            self.subscription_accounts = subs;
        }
    }

    /// Hydrates live Magpie backend state into the view while preserving unsaved input drafts.
    pub fn sync_state(&mut self, state: MagpieStateDto) {
        self.loading = false;
        self.draft_allow_local_fallback = state.allow_local_fallback;
        self.masking_draft = state.masking.clone();
        if self.active_field != AiProviderField::MaskCustomWords {
            self.mask_custom_words_draft = state.masking.custom_words.join(", ");
        }
        if self.active_field != AiProviderField::MaskAllowList {
            self.mask_allow_list_draft = state.masking.allow_list.join(", ");
        }
        if self.group_strategy_draft.trim().is_empty() && !state.routing_strategy.is_empty() {
            self.group_strategy_draft = state.routing_strategy.clone();
        }

        // Reconcile subscription_accounts against state.subscriptions:
        // retain existing server-fetched DTOs still present, prune removed IDs, append newly discovered ones.
        let state_ids: std::collections::HashSet<&str> = state
            .subscriptions
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        self.subscription_accounts
            .retain(|sa| state_ids.contains(sa.id.as_str()));

        for sub in &state.subscriptions {
            if let Some(existing) = self
                .subscription_accounts
                .iter_mut()
                .find(|sa| sa.id == sub.id)
            {
                existing.usable = sub.is_selectable();
                existing.unavailable_code = sub.unavailable_code.clone();
                existing.unavailable_reason = sub.unavailable_reason.clone();
            } else {
                self.subscription_accounts
                    .push(sub_dto_to_account_dto(sub));
            }
        }

        // Always synchronize active flag and selected model according to current active provider
        for sa in &mut self.subscription_accounts {
            if let Some(st_prov) = state.providers.iter().find(|p| p.provider_id == sa.id) {
                if !st_prov.is_selectable() {
                    sa.usable = false;
                    if st_prov.unavailable_code.is_some() {
                        sa.unavailable_code = st_prov.unavailable_code.clone();
                    }
                    if st_prov.unavailable_reason.is_some() {
                        sa.unavailable_reason = st_prov.unavailable_reason.clone();
                    }
                }
            }
            sa.active = sa.is_selectable()
                && (sa.id == state.active_provider
                    || (sa.kind == "google_vertex"
                        && state.active_provider == "magpie_provider:google-vertex"));
            if sa.active && !state.active_model.trim().is_empty() {
                self.selected_subscription_models
                    .insert(sa.id.clone(), state.active_model.trim().to_string());
            }
        }
        for sa in &mut self.local_discovered_subscriptions {
            sa.active = sa.is_selectable()
                && (sa.id == state.active_provider
                    || (sa.kind == "google_vertex"
                        && state.active_provider == "magpie_provider:google-vertex"));
            if sa.active && !state.active_model.trim().is_empty() {
                self.selected_subscription_models
                    .insert(sa.id.clone(), state.active_model.trim().to_string());
            }
        }

        self.state = Some(state);
    }

    pub fn set_status(&mut self, status: Option<String>, error: Option<String>) {
        self.loading = false;
        self.status_message = status;
        self.error_message = error;
    }

    pub fn clear_status(&mut self) {
        self.status_message = None;
        self.error_message = None;
        self.probe_result = None;
    }

    /// Triggers a targeted refresh & reactivation for the currently inspected subscription or
    /// provider (or scans all subscriptions when on the overview page), clearing stale errors.
    pub fn trigger_banner_refresh_action(&mut self) {
        self.error_message = None;
        if let Some(sub_id) = self.selected_subscription_detail_id.clone() {
            let mdl = self.selected_subscription_models.get(&sub_id).cloned();
            self.trigger_refresh_and_activate(&sub_id, mdl);
        } else if let Some(pid) = self.editing_existing_provider_id.clone() {
            self.trigger_refresh_and_activate(&pid, None);
        } else {
            self.loading = true;
            self.pending_event = Some(SettingsAiProvidersEvent::ScanSubscriptions);
        }
    }

    fn current_preset(&self) -> Option<&MagpiePresetDto> {
        let pid = self.selected_preset_id.as_deref()?;
        self.state
            .as_ref()
            .and_then(|st| st.presets.iter().find(|p| p.id == pid))
    }

    fn resolve_preset_url(
        preset: &MagpiePresetDto,
        region_id: Option<&str>,
        proto: &str,
    ) -> (Option<String>, Vec<String>) {
        let region = region_id
            .and_then(|rid| preset.regions.iter().find(|r| r.id == rid))
            .or_else(|| preset.regions.first());
        let pick_url = |chat: &Option<String>,
                        resp: &Option<String>,
                        anth: &Option<String>,
                        gem: &Option<String>| {
            match proto {
                "codex_responses" => resp.clone().or_else(|| chat.clone()),
                "anthropic_messages" => anth.clone().or_else(|| chat.clone()),
                "gemini_generate_content" => gem.clone().or_else(|| chat.clone()),
                _ => chat
                    .clone()
                    .or_else(|| resp.clone())
                    .or_else(|| anth.clone())
                    .or_else(|| gem.clone()),
            }
        };
        if let Some(reg) = region {
            let url = pick_url(&reg.chat_url, &reg.responses_url, &reg.anthropic_url, &reg.gemini_url)
                .or_else(|| {
                    pick_url(
                        &preset.chat_url,
                        &preset.responses_url,
                        &preset.anthropic_url,
                        &preset.gemini_url,
                    )
                });
            let models = if reg.models.is_empty() {
                preset.suggested_models.clone()
            } else {
                reg.models.clone()
            };
            (url, models)
        } else {
            let url = pick_url(
                &preset.chat_url,
                &preset.responses_url,
                &preset.anthropic_url,
                &preset.gemini_url,
            );
            (url, preset.suggested_models.clone())
        }
    }

    /// Populates the provider configuration editor from a catalog preset ID.
    pub fn open_preset_editor(&mut self, preset_id: &str) {
        let preset_opt = self
            .state
            .as_ref()
            .and_then(|st| st.presets.iter().find(|p| p.id == preset_id))
            .cloned();
        self.tab = AiProvidersTab::Overview;
        self.default_provider_dropdown_open = false;
        self.selected_subscription_detail_id = None;
        self.editing_existing_provider_id = None;
        self.editor_open = true;
        self.editor_session_gen = self.editor_session_gen.wrapping_add(1);
        self.error_message = None;
        self.probe_result = None;
        self.draft_api_key.clear();

        if let Some(preset) = preset_opt {
            let reg_id = preset.regions.first().map(|r| r.id.clone());
            let proto = if preset.default_protocol.trim().is_empty() {
                "chat_completions".to_string()
            } else {
                preset.default_protocol.clone()
            };
            let (url, models) = Self::resolve_preset_url(&preset, reg_id.as_deref(), &proto);
            self.selected_preset_id = Some(preset.id.clone());
            self.selected_region_id = reg_id;
            self.draft_provider_id = preset.id.clone();
            self.draft_name = preset.name.clone();
            self.draft_api_mode = proto;
            self.draft_base_url = url.unwrap_or_default();
            self.draft_model = if !preset.default_model.trim().is_empty() {
                preset.default_model.clone()
            } else {
                models.first().cloned().unwrap_or_default()
            };
            self.draft_no_key = preset.no_key;
            self.draft_editing_has_key = false;
            self.active_field = if preset.no_key {
                AiProviderField::Model
            } else {
                AiProviderField::ApiKey
            };
        } else {
            self.selected_preset_id = None;
            self.selected_region_id = None;
            self.draft_provider_id = "custom".to_string();
            self.draft_name = "Custom Provider".to_string();
            self.draft_api_mode = "chat_completions".to_string();
            self.draft_base_url.clear();
            self.draft_model.clear();
            self.draft_no_key = false;
            self.draft_editing_has_key = false;
            self.active_field = AiProviderField::BaseUrl;
        }
    }

    /// Opens an OpenBot "其他服务商" row: prefers a matching Magpie preset, otherwise pre-fills
    /// a clean custom provider editor with the selected provider's ID & display name.
    pub fn open_other_provider_editor(
        &mut self,
        provider_key: &str,
        display_name: &str,
        preset_id_hint: Option<&str>,
    ) {
        if let Some(pid) = preset_id_hint {
            let has_preset = self
                .state
                .as_ref()
                .is_some_and(|st| st.presets.iter().any(|p| p.id == pid));
            if has_preset {
                self.open_preset_editor(pid);
                return;
            }
        }
        self.open_preset_editor(provider_key);
        if self.selected_preset_id.is_none() {
            self.draft_provider_id = provider_key.to_string();
            self.draft_name = display_name.to_string();
        }
    }

    /// Synchronizes probed downloadable runtime states across all managed providers.
    pub fn sync_runtime_probes(&mut self, probes: BTreeMap<String, ProviderRuntimeProbeState>) {
        self.runtime_probes = probes;
    }

    /// Updates a single provider's live runtime download/probe state (e.g., streaming progress).
    pub fn update_runtime_probe(&mut self, probe: ProviderRuntimeProbeState) {
        self.runtime_probes.insert(probe.provider_id.clone(), probe);
    }

    /// Synchronizes persisted model visibility preferences.
    pub fn sync_model_visibility(&mut self, vis: ProviderModelVisibilityStore) {
        self.model_visibility = vis;
    }

    /// Synchronizes persisted local OpenBot provider preferences.
    pub fn sync_provider_prefs(&mut self, prefs: LocalProviderPrefsStore) {
        self.provider_prefs = prefs;
    }

    /// Stores live-discovered models returned from `GET {base_url}/models` in the Custom Provider editor.
    pub fn set_discovered_custom_models(&mut self, models: Vec<String>) {
        self.discovering_custom_models = false;
        if self.draft_model.trim().is_empty() {
            if let Some(first) = models.first() {
                self.draft_model = first.clone();
            }
        }
        self.discovered_custom_models = models;
    }

    /// Opens the 1:1 OpenBot detail page (`服务商 > {Name}`) for a built-in provider.
    pub fn open_builtin_provider_detail(&mut self, provider_id: &str) {
        let canon = canonical_builtin_provider_id(provider_id).unwrap_or(provider_id);
        let switched = self.selected_builtin_provider_id.as_deref() != Some(canon);
        self.tab = AiProvidersTab::Overview;
        self.default_provider_dropdown_open = false;
        self.editor_open = false;
        self.editing_existing_provider_id = None;
        self.selected_subscription_detail_id = None;
        self.custom_providers_page_open = false;
        self.selected_builtin_provider_id = Some(canon.to_string());
        self.active_field = AiProviderField::None;
        if switched {
            self.provider_model_search.clear();
            self.builtin_api_key_draft.clear();
            self.builtin_api_key_editor_open = false;
            self.error_message = None;
            self.probe_result = None;
        }
    }

    /// Opens the 1:1 OpenBot Custom Providers drill-down page (`服务商 > 自定义服务商`).
    pub fn open_custom_providers_page(&mut self) {
        self.tab = AiProvidersTab::Overview;
        self.default_provider_dropdown_open = false;
        self.selected_builtin_provider_id = None;
        self.selected_subscription_detail_id = None;
        self.custom_providers_page_open = true;
        self.editor_open = false;
        self.editing_existing_provider_id = None;
        self.active_field = AiProviderField::None;
        self.error_message = None;
        self.probe_result = None;
        self.discovered_custom_models.clear();
        self.discovering_custom_models = false;
    }

    /// Opens the new Custom Provider form inside `自定义服务商` using a quick API-key / local preset.
    pub fn open_new_custom_provider_with_preset(&mut self, preset: &CustomApiKeyPreset) {
        self.tab = AiProvidersTab::Overview;
        self.default_provider_dropdown_open = false;
        self.selected_builtin_provider_id = None;
        self.selected_subscription_detail_id = None;
        self.custom_providers_page_open = true;
        self.editing_existing_provider_id = None;
        self.editor_open = true;
        self.editor_session_gen = self.editor_session_gen.wrapping_add(1);
        self.selected_preset_id = None;
        self.selected_region_id = None;
        self.draft_provider_id = preset.id.to_string();
        self.draft_name = preset.display_name.to_string();
        self.draft_api_mode = preset.api_mode.to_string();
        self.draft_base_url = preset.base_url.to_string();
        self.draft_api_key.clear();
        self.draft_model = preset.default_model.to_string();
        self.draft_no_key = preset.no_key;
        self.draft_editing_has_key = false;
        self.discovered_custom_models.clear();
        self.discovering_custom_models = false;
        self.error_message = None;
        self.probe_result = None;
        self.active_field = if preset.no_key {
            AiProviderField::Model
        } else {
            AiProviderField::ApiKey
        };
    }

    /// Submits the inline built-in provider API key form.
    pub fn submit_builtin_api_key(&mut self) -> bool {
        let Some(pid) = self.selected_builtin_provider_id.clone() else {
            return false;
        };
        let key = self.builtin_api_key_draft.trim().to_string();
        if key.is_empty() {
            self.error_message = Some(
                tr_str(&self.language_id, "请输入 API 密钥", "Please enter an API key").to_string(),
            );
            return false;
        }
        self.error_message = None;
        self.builtin_api_key_draft.clear();
        self.builtin_api_key_editor_open = false;
        self.active_field = AiProviderField::None;
        self.provider_prefs
            .provider_api_keys
            .insert(pid.clone(), key.clone());
        self.pending_event = Some(SettingsAiProvidersEvent::SaveBuiltInProviderApiKey {
            provider_id: pid,
            api_key: key,
        });
        true
    }

    /// Opens the drill-down detail view for a connected local/server subscription.
    pub fn open_subscription_detail(&mut self, sub_id: &str) {
        let switched_target = self.selected_subscription_detail_id.as_deref() != Some(sub_id);
        self.tab = AiProvidersTab::Overview;
        self.default_provider_dropdown_open = false;
        self.editor_open = false;
        self.editing_existing_provider_id = None;
        self.selected_builtin_provider_id = None;
        self.custom_providers_page_open = false;
        self.selected_subscription_detail_id = Some(sub_id.to_string());
        self.active_field = AiProviderField::None;
        if switched_target {
            self.error_message = None;
            self.probe_result = None;
        }
    }

    /// Returns from any provider detail or editor sub-view back to the main OpenBot Providers list.
    pub fn close_detail_view(&mut self) {
        self.editor_open = false;
        self.editing_existing_provider_id = None;
        self.selected_subscription_detail_id = None;
        self.selected_builtin_provider_id = None;
        self.custom_providers_page_open = false;
        self.builtin_api_key_editor_open = false;
        self.builtin_api_key_draft.clear();
        self.provider_model_search.clear();
        self.discovered_custom_models.clear();
        self.discovering_custom_models = false;
        self.default_provider_dropdown_open = false;
        self.active_field = AiProviderField::None;
        self.error_message = None;
    }

    /// Progressive Escape handler for OpenBot Providers: closes dropdown -> exits inline editors ->
    /// exits detail/custom sub-views -> clears search.
    pub fn handle_escape_key(&mut self) -> bool {
        if self.default_provider_dropdown_open {
            self.default_provider_dropdown_open = false;
            return true;
        }
        if self.builtin_api_key_editor_open {
            self.builtin_api_key_editor_open = false;
            self.builtin_api_key_draft.clear();
            self.active_field = AiProviderField::None;
            return true;
        }
        if self.custom_providers_page_open && self.editor_open {
            self.editor_open = false;
            self.editing_existing_provider_id = None;
            self.active_field = AiProviderField::None;
            self.error_message = None;
            return true;
        }
        if self.selected_builtin_provider_id.is_some()
            || self.custom_providers_page_open
            || self.selected_subscription_detail_id.is_some()
            || self.editor_open
        {
            self.close_detail_view();
            return true;
        }
        if !self.preset_search.is_empty() {
            self.preset_search.clear();
            return true;
        }
        if self.active_field != AiProviderField::None {
            self.active_field = AiProviderField::None;
            return true;
        }
        false
    }

    /// Populates the provider configuration editor from an existing saved provider.
    pub fn open_provider_editor(&mut self, prov: &MagpieProviderDto) {
        self.tab = AiProvidersTab::Overview;
        self.default_provider_dropdown_open = false;
        self.selected_subscription_detail_id = None;
        self.editing_existing_provider_id = Some(prov.provider_id.clone());
        self.editor_open = true;
        self.editor_session_gen = self.editor_session_gen.wrapping_add(1);
        self.error_message = None;
        self.probe_result = None;
        self.selected_preset_id = prov.preset_id.clone();
        self.selected_region_id = prov.region_id.clone();
        self.draft_provider_id = prov.provider_id.clone();
        self.draft_name = prov.name.clone();
        self.draft_api_mode = if prov.api_mode.trim().is_empty() {
            "chat_completions".to_string()
        } else {
            prov.api_mode.clone()
        };
        self.draft_base_url = prov.base_url.clone().unwrap_or_default();
        self.draft_api_key.clear();
        self.draft_model = prov.default_model.clone();
        self.draft_no_key = prov.no_key_required;
        self.draft_editing_has_key = prov.has_api_key;
        self.active_field = if prov.no_key_required {
            AiProviderField::Model
        } else {
            AiProviderField::ApiKey
        };
    }

    pub fn select_region(&mut self, region_id: &str) {
        self.selected_region_id = Some(region_id.to_string());
        if let Some(preset) = self.current_preset().cloned() {
            let proto = self.draft_api_mode.clone();
            let (url, models) = Self::resolve_preset_url(&preset, Some(region_id), &proto);
            if let Some(u) = url {
                self.draft_base_url = u;
            }
            if !models.is_empty() && !models.contains(&self.draft_model) {
                self.draft_model = models[0].clone();
            }
        }
    }

    pub fn select_protocol(&mut self, proto: &str) {
        self.draft_api_mode = proto.to_string();
        if let Some(preset) = self.current_preset().cloned() {
            let rid = self.selected_region_id.clone();
            let (url, _) = Self::resolve_preset_url(&preset, rid.as_deref(), proto);
            if let Some(u) = url {
                self.draft_base_url = u;
            }
        }
    }

    /// Validates and emits `SettingsAiProvidersEvent::SaveProvider` for the active form.
    pub fn submit_provider_form(&mut self) -> bool {
        let pid = self.draft_provider_id.trim().to_string();
        if pid.is_empty() {
            self.error_message = Some(
                tr_str(
                    &self.language_id,
                    "请填写供应商 ID (例如 deepseek / openai / ollama)",
                    "Please enter a Provider ID (e.g. deepseek / openai / ollama)",
                )
                .to_string(),
            );
            return false;
        }
        let key_trimmed = self.draft_api_key.trim().to_string();
        if !self.draft_no_key
            && self.draft_api_mode != "local_hermes"
            && key_trimmed.is_empty()
            && !self.draft_editing_has_key
        {
            self.error_message = Some(
                tr_str(
                    &self.language_id,
                    "请输入该供应商的 API Key（或选择无需 Key 的本地 Ollama）",
                    "Please enter an API Key for this provider (or choose keyless local Ollama)",
                )
                .to_string(),
            );
            return false;
        }
        self.error_message = None;
        self.loading = true;
        self.pending_event = Some(SettingsAiProvidersEvent::SaveProvider(
            MagpieSaveProviderRequest {
                preset_id: self.selected_preset_id.clone(),
                provider_id: Some(pid),
                name: opt_non_empty(&self.draft_name),
                region_id: self.selected_region_id.clone(),
                api_key: if key_trimmed.is_empty() {
                    None
                } else {
                    Some(key_trimmed)
                },
                api_mode: opt_non_empty(&self.draft_api_mode),
                base_url: opt_non_empty(&self.draft_base_url),
                default_model: opt_non_empty(&self.draft_model),
                custom_headers: HashMap::new(),
                enabled: Some(true),
                no_key_required: Some(self.draft_no_key),
                activate: true,
                allow_local_fallback: None,
            },
        ));
        true
    }

    /// Parses group drafts into `MagpieRoutingGroupDto` and emits `UpsertRoutingGroup`.
    pub fn submit_group_form(&mut self) -> bool {
        let id = self.group_id_draft.trim().to_string();
        if id.is_empty() {
            self.error_message = Some(
                tr_str(
                    &self.language_id,
                    "请填写路由组 ID (如 coding / daily)",
                    "Please enter a group ID (e.g. coding / daily)",
                )
                .to_string(),
            );
            return false;
        }
        let members: Vec<MagpieRoutingGroupMemberDto> = self
            .group_targets_draft
            .split([',', '\n'])
            .filter_map(|raw| {
                let token = raw.trim();
                if token.is_empty() {
                    return None;
                }
                let (target, weight) = match token.split_once('@') {
                    Some((t, w)) => (t.trim().to_string(), w.trim().parse::<u32>().unwrap_or(1).max(1)),
                    None => (token.to_string(), 1),
                };
                if target.is_empty() {
                    None
                } else {
                    Some(MagpieRoutingGroupMemberDto {
                        target,
                        weight,
                        enabled: true,
                        input_cost_per_1m: None,
                        output_cost_per_1m: None,
                        free: false,
                    })
                }
            })
            .collect();
        if members.is_empty() {
            self.error_message = Some(
                tr_str(
                    &self.language_id,
                    "请至少填写一个目标模型 (如 deepseek/deepseek-chat, openai/gpt-4o-mini)",
                    "Enter at least one target (e.g. deepseek/deepseek-chat, openai/gpt-4o-mini)",
                )
                .to_string(),
            );
            return false;
        }
        self.error_message = None;
        let name = if self.group_name_draft.trim().is_empty() {
            id.clone()
        } else {
            self.group_name_draft.trim().to_string()
        };
        let strategy = if self.group_strategy_draft.trim().is_empty() {
            "smart".to_string()
        } else {
            self.group_strategy_draft.trim().to_string()
        };
        self.pending_event = Some(SettingsAiProvidersEvent::UpsertRoutingGroup(
            MagpieRoutingGroupDto {
                id,
                name,
                strategy,
                members,
                intent_fast_model: opt_non_empty(&self.group_fast_model_draft),
                intent_deep_model: opt_non_empty(&self.group_deep_model_draft),
                sticky_ttl_ms: 300_000,
            },
        ));
        true
    }

    pub fn submit_masking_form(&mut self) {
        let mut cfg = self.masking_draft.clone();
        cfg.custom_words = split_csv(&self.mask_custom_words_draft);
        cfg.allow_list = split_csv(&self.mask_allow_list_draft);
        if cfg.kind_actions.is_empty() {
            cfg.kind_actions = BTreeMap::new();
        }
        self.masking_draft = cfg.clone();
        self.pending_event = Some(SettingsAiProvidersEvent::UpdateMasking(cfg));
    }

    fn ensure_ime_controller(&mut self, cx: &mut Context<Self>) {
        if self.ime_controller.is_none() {
            self.ime_controller = Some(cx.new(|_| TextInputController::new()));
        }
    }

    pub fn is_input_active(&self) -> bool {
        self.active_field != AiProviderField::None || self.connect_modal_open
    }

    pub fn active_field_text(&self) -> &str {
        match self.active_field {
            AiProviderField::None => "",
            AiProviderField::PresetSearch => &self.preset_search,
            AiProviderField::ProviderModelSearch => &self.provider_model_search,
            AiProviderField::BuiltInApiKey => &self.builtin_api_key_draft,
            AiProviderField::ProviderId => &self.draft_provider_id,
            AiProviderField::DisplayName => &self.draft_name,
            AiProviderField::BaseUrl => &self.draft_base_url,
            AiProviderField::ApiKey => &self.draft_api_key,
            AiProviderField::Model => &self.draft_model,
            AiProviderField::GroupId => &self.group_id_draft,
            AiProviderField::GroupName => &self.group_name_draft,
            AiProviderField::GroupTargets => &self.group_targets_draft,
            AiProviderField::GroupFastModel => &self.group_fast_model_draft,
            AiProviderField::GroupDeepModel => &self.group_deep_model_draft,
            AiProviderField::MaskCustomWords => &self.mask_custom_words_draft,
            AiProviderField::MaskAllowList => &self.mask_allow_list_draft,
            AiProviderField::MaskPreviewText => &self.mask_preview_draft,
            AiProviderField::ImportText => &self.import_raw_draft,
        }
    }

    fn active_field_mut(&mut self) -> Option<&mut String> {
        match self.active_field {
            AiProviderField::None => None,
            AiProviderField::PresetSearch => Some(&mut self.preset_search),
            AiProviderField::ProviderModelSearch => Some(&mut self.provider_model_search),
            AiProviderField::BuiltInApiKey => Some(&mut self.builtin_api_key_draft),
            AiProviderField::ProviderId => Some(&mut self.draft_provider_id),
            AiProviderField::DisplayName => Some(&mut self.draft_name),
            AiProviderField::BaseUrl => Some(&mut self.draft_base_url),
            AiProviderField::ApiKey => Some(&mut self.draft_api_key),
            AiProviderField::Model => Some(&mut self.draft_model),
            AiProviderField::GroupId => Some(&mut self.group_id_draft),
            AiProviderField::GroupName => Some(&mut self.group_name_draft),
            AiProviderField::GroupTargets => Some(&mut self.group_targets_draft),
            AiProviderField::GroupFastModel => Some(&mut self.group_fast_model_draft),
            AiProviderField::GroupDeepModel => Some(&mut self.group_deep_model_draft),
            AiProviderField::MaskCustomWords => Some(&mut self.mask_custom_words_draft),
            AiProviderField::MaskAllowList => Some(&mut self.mask_allow_list_draft),
            AiProviderField::MaskPreviewText => Some(&mut self.mask_preview_draft),
            AiProviderField::ImportText => Some(&mut self.import_raw_draft),
        }
    }

    pub fn active_input_text_and_preedit(&self, cx: &App) -> (String, Option<String>) {
        if self.connect_modal_open {
            if let Some(ref modal) = self.connect_modal {
                return modal.read(cx).active_input_text_and_preedit(cx);
            }
        }
        let committed = self.active_field_text().to_string();
        if let Some(ctrl) = self.ime_controller.as_ref() {
            ctrl.read(cx).text_and_preedit(committed)
        } else {
            (committed, None)
        }
    }

    pub fn clear_active_input(&mut self, cx: &mut Context<Self>) {
        if let Some(ctrl) = self.ime_controller.clone() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_field_mut() {
            dst.clear();
        }
        cx.notify();
    }

    pub fn push_input_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.connect_modal_open {
            if let Some(modal) = self.connect_modal.clone() {
                modal.update(cx, |m, mcx| m.push_input_text(text, mcx));
                cx.notify();
                return;
            }
        }
        let allow_nl = matches!(
            self.active_field,
            AiProviderField::GroupTargets | AiProviderField::ImportText | AiProviderField::MaskPreviewText
        );
        let clean = sanitize_paste_text(text, allow_nl);
        if clean.is_empty() {
            return;
        }
        if let Some(ctrl) = self.ime_controller.clone() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_field_mut() {
            dst.push_str(&clean);
        }
        cx.notify();
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<&str>, cx: &mut Context<Self>) {
        self.ensure_ime_controller(cx);
        if let Some(ctrl) = self.ime_controller.clone() {
            ctrl.update(cx, |c, _| {
                c.ime_preedit = preedit.filter(|s| !s.is_empty()).map(str::to_string);
            });
            cx.notify();
        }
    }

    fn tab_order_for_context(&self) -> &'static [AiProviderField] {
        if self.tab == AiProvidersTab::Overview && self.editor_open {
            &[
                AiProviderField::ProviderId,
                AiProviderField::DisplayName,
                AiProviderField::BaseUrl,
                AiProviderField::Model,
                AiProviderField::ApiKey,
            ]
        } else if self.tab == AiProvidersTab::Overview
            && self.selected_builtin_provider_id.is_some()
        {
            if self.builtin_api_key_editor_open {
                &[AiProviderField::BuiltInApiKey, AiProviderField::ProviderModelSearch]
            } else {
                &[AiProviderField::ProviderModelSearch]
            }
        } else if self.tab == AiProvidersTab::Routing {
            &[
                AiProviderField::GroupId,
                AiProviderField::GroupName,
                AiProviderField::GroupTargets,
                AiProviderField::GroupFastModel,
                AiProviderField::GroupDeepModel,
            ]
        } else if self.tab == AiProvidersTab::PrivacyImport {
            &[
                AiProviderField::MaskCustomWords,
                AiProviderField::MaskAllowList,
                AiProviderField::MaskPreviewText,
                AiProviderField::ImportText,
            ]
        } else {
            &[AiProviderField::PresetSearch]
        }
    }

    pub fn handle_non_char_key(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.connect_modal_open {
            if let Some(modal) = self.connect_modal.clone() {
                let handled = modal.update(cx, |m, mcx| {
                    m.handle_non_char_key(key, is_shift, is_alt, mcx)
                });
                if handled {
                    cx.notify();
                    return true;
                }
            }
        }
        if !self.is_input_active() {
            return false;
        }
        match key {
            "backspace" | "delete" => {
                if let Some(dst) = self.active_field_mut() {
                    let changed = if is_alt {
                        delete_prev_word(dst)
                    } else {
                        pop_last_char(dst)
                    };
                    if changed {
                        cx.notify();
                    }
                }
                true
            }
            "tab" => {
                let order = self.tab_order_for_context();
                if let Some(pos) = order.iter().position(|f| *f == self.active_field) {
                    let next = if is_shift {
                        (pos + order.len() - 1) % order.len()
                    } else {
                        (pos + 1) % order.len()
                    };
                    self.active_field = order[next];
                    cx.notify();
                }
                true
            }
            "enter" => {
                match self.active_field {
                    AiProviderField::BuiltInApiKey => {
                        self.submit_builtin_api_key();
                    }
                    AiProviderField::ProviderId
                    | AiProviderField::DisplayName
                    | AiProviderField::BaseUrl
                    | AiProviderField::ApiKey
                    | AiProviderField::Model => {
                        self.submit_provider_form();
                    }
                    AiProviderField::GroupId
                    | AiProviderField::GroupName
                    | AiProviderField::GroupTargets
                    | AiProviderField::GroupFastModel
                    | AiProviderField::GroupDeepModel => {
                        self.submit_group_form();
                    }
                    AiProviderField::MaskPreviewText => {
                        self.pending_event = Some(SettingsAiProvidersEvent::PreviewMasking(
                            MagpieMaskingPreviewRequest {
                                text: self.mask_preview_draft.clone(),
                                config: Some(self.masking_draft.clone()),
                            },
                        ));
                    }
                    AiProviderField::ImportText => {
                        if !self.import_raw_draft.trim().is_empty() {
                            self.pending_event = Some(SettingsAiProvidersEvent::ImportConfig(
                                MagpieImportRequest {
                                    raw: self.import_raw_draft.clone(),
                                    activate: self.import_activate,
                                },
                            ));
                        }
                    }
                    _ => {}
                }
                cx.notify();
                true
            }
            _ => false,
        }
    }

    fn pill_btn(
        id: impl Into<ElementId>,
        label: &str,
        bg_color: u32,
        fg_color: u32,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .cursor_pointer()
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(7.0))
            .bg(rgb(bg_color))
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(fg_color))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    on_click(this, cx);
                    cx.notify();
                }),
            )
            .child(label.to_string())
    }

}

fn opt_non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

impl Render for SettingsAiProvidersSections {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let lang = &self.language_id;
        div()
            .id("settings-ai-providers-root")
            .flex_1()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "AI 模型与提供商", "AI Models & Providers")),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(tr_str(lang, "已接入统一 Fabushi AI 模型网关", "Connected to unified Fabushi AI provider gateway")),
            )
    }
}
