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
        "google_vertex" | "google-vertex" => {
            fabushi_harness::gateway::default_models_for_subscription_kind(
                fabushi_harness::gateway::SubscriptionKind::GoogleVertex,
            )
            .iter()
            .map(|m| (*m).to_string())
            .collect()
        }
        "codex_chatgpt" | "codex" => {
            fabushi_harness::gateway::default_models_for_subscription_kind(
                fabushi_harness::gateway::SubscriptionKind::CodexChatGpt,
            )
            .iter()
            .map(|m| (*m).to_string())
            .collect()
        }
        "claude_code" | "claude" => fabushi_harness::gateway::default_models_for_subscription_kind(
            fabushi_harness::gateway::SubscriptionKind::ClaudeCode,
        )
        .iter()
        .map(|m| (*m).to_string())
        .collect(),
        "gemini_code_assist" | "gemini" => {
            fabushi_harness::gateway::default_models_for_subscription_kind(
                fabushi_harness::gateway::SubscriptionKind::GeminiCodeAssist,
            )
            .iter()
            .map(|m| (*m).to_string())
            .collect()
        }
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
use crate::app::preferences::CloudHostingCredentialMode;
use crate::i18n::tr_str;
use crate::theme::assets::IconName;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::{UnavailableBadgeTone, classify_provider_recovery};
use crate::views::computer_workbench::render_ime_text_preview;
use crate::views::connect::{
    ConnectModalEvent, ConnectModalOpenRequest, ConnectModalTab, ConnectProviderModal,
    builtin_id_to_primary_integration_id, integration_id_to_builtin_id, is_first_party_integration,
    provider_icon_key,
};
use crate::views::settings::sections::openbot_providers_catalog::{
    CUSTOM_API_KEY_PRESETS, CustomApiKeyPreset, OPENBOT_BUILTIN_PROVIDERS,
    OpenBotBuiltInProviderDef, builtin_provider_def, canonical_builtin_provider_id,
    format_protocol_label, format_runtime_size_mb,
};
use crate::views::settings::settings_theme_ui::{
    SETTINGS_CARD_BG_DARK, SETTINGS_CARD_BG_LIGHT, SETTINGS_CARD_RADIUS_PX, settings_card,
    settings_container, settings_empty_state, settings_subsection_title, settings_toggle_row,
};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};
use fabushi_harness::runtime_downloads::{
    LocalProviderPrefsStore, ProviderModelVisibilityStore, ProviderRuntimeProbeState,
    RuntimeInstallPhase,
};
use gpui_telegram_client::{CredentialSummaryDto, IntegrationViewDto, IntegrationsClient};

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
    /// Toggles explicit user opt-in for syncing local ChatGPT / Codex OAuth credentials to cloud hosting.
    SetAllowCloudOAuthSync(bool),
    /// Sets the preferred credential boundary for cloud-hosted / mobile-fallback bot execution.
    SetCloudHostingCredentialMode(CloudHostingCredentialMode),
    /// Immediately activates the built-in first-party Fabushi Cloud session provider (zero-setup).
    ActivateFabushiCloud,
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

    // Phase 2: Local OAuth credential boundary & cloud hosting policy
    pub allow_cloud_oauth_sync: bool,
    pub cloud_hosting_credential_mode: CloudHostingCredentialMode,
    pub is_remote_server: bool,

    // Live Fabushi Cloud subscription & hosted gateway availability telemetry
    pub fabushi_plan_tier: Option<gpui_telegram_proto::billing::BillingPlanId>,
    pub fabushi_credit_balance_micros: i64,
    pub fabushi_hosted_gateway_ready: Option<bool>,
    pub fabushi_hosted_models_count: u32,
    pub fabushi_free_daily_used: u32,
    pub fabushi_free_daily_limit: u32,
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
            allow_cloud_oauth_sync: false,
            cloud_hosting_credential_mode: CloudHostingCredentialMode::PlatformGateway,
            is_remote_server: true,
            fabushi_plan_tier: None,
            fabushi_credit_balance_micros: 0,
            fabushi_hosted_gateway_ready: None,
            fabushi_hosted_models_count: 0,
            fabushi_free_daily_used: 0,
            fabushi_free_daily_limit: 0,
        }
    }

    /// Synchronizes live Fabushi Cloud plan, credit balance, and honest hosted-gateway readiness
    /// into the hero card on the AI Providers page.
    pub fn sync_fabushi_cloud_status(
        &mut self,
        plan_tier: gpui_telegram_proto::billing::BillingPlanId,
        credit_balance_micros: i64,
        hosted_gateway_ready: Option<bool>,
        hosted_models_count: u32,
        free_daily_used: u32,
        free_daily_limit: u32,
    ) {
        self.fabushi_plan_tier = Some(plan_tier);
        self.fabushi_credit_balance_micros = credit_balance_micros;
        if hosted_gateway_ready.is_some() {
            self.fabushi_hosted_gateway_ready = hosted_gateway_ready;
        }
        if hosted_models_count > 0 {
            self.fabushi_hosted_models_count = hosted_models_count;
        }
        self.fabushi_free_daily_used = free_daily_used;
        self.fabushi_free_daily_limit = free_daily_limit;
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
    pub fn set_integrations_client(&mut self, client: IntegrationsClient, cx: &mut Context<Self>) {
        let scoped = client.with_cloud_oauth_sync(self.allow_cloud_oauth_sync);
        self.connect_integrations_client = Some(scoped.clone());
        if let Some(modal) = self.connect_modal.clone() {
            modal.update(cx, |m, mcx| m.set_client(scoped, mcx));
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
        let allow_sync = self.allow_cloud_oauth_sync;
        let client_opt = self
            .connect_integrations_client
            .clone()
            .map(|c| c.with_cloud_oauth_sync(allow_sync));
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
        let scoped_client = self
            .connect_integrations_client
            .clone()
            .map(|c| c.with_cloud_oauth_sync(self.allow_cloud_oauth_sync));
        if let Some(ref c) = scoped_client {
            self.connect_integrations_client = Some(c.clone());
        }
        modal.update(cx, |m, mcx| {
            if let Some(c) = scoped_client {
                m.set_client(c, mcx);
            }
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
        if self.effective_subscriptions().iter().any(|s| s.id == pid) {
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
        let state_ids: std::collections::HashSet<&str> =
            state.subscriptions.iter().map(|s| s.id.as_str()).collect();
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
                self.subscription_accounts.push(sub_dto_to_account_dto(sub));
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
            let url = pick_url(
                &reg.chat_url,
                &reg.responses_url,
                &reg.anthropic_url,
                &reg.gemini_url,
            )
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

    /// Synchronizes local OAuth cloud-sync boundary and cloud hosting credential preferences.
    pub fn sync_oauth_cloud_boundary_prefs(
        &mut self,
        allow_cloud_oauth_sync: bool,
        cloud_hosting_credential_mode: CloudHostingCredentialMode,
        is_remote_server: bool,
    ) {
        self.allow_cloud_oauth_sync = allow_cloud_oauth_sync;
        self.cloud_hosting_credential_mode = if !allow_cloud_oauth_sync
            && cloud_hosting_credential_mode == CloudHostingCredentialMode::ExplicitOAuthOptIn
        {
            CloudHostingCredentialMode::PlatformGateway
        } else {
            cloud_hosting_credential_mode
        };
        self.is_remote_server = is_remote_server;
        if let Some(client) = self.connect_integrations_client.take() {
            self.connect_integrations_client =
                Some(client.with_cloud_oauth_sync(allow_cloud_oauth_sync));
        }
    }

    /// Returns `true` for built-in personal consumer OAuth providers whose OAuth sign-in must
    /// run locally on Desktop when connected to a remote server and `allow_cloud_oauth_sync` is off.
    pub fn is_personal_local_oauth_builtin(builtin_id: &str) -> bool {
        matches!(
            builtin_id.trim().to_ascii_lowercase().as_str(),
            "codex" | "claude" | "antigravity" | "grok"
        )
    }

    /// Returns `true` when clicking Connect / + Add account on `builtin_id` must bypass the remote
    /// server `/api/v1/integrations/*` modal and run strictly local desktop OAuth instead.
    pub fn should_force_local_oauth_for_builtin(&self, builtin_id: &str) -> bool {
        self.is_remote_server
            && !self.allow_cloud_oauth_sync
            && Self::is_personal_local_oauth_builtin(builtin_id)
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
                tr_str(
                    &self.language_id,
                    "请输入 API 密钥",
                    "Please enter an API key",
                )
                .to_string(),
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
                    Some((t, w)) => (
                        t.trim().to_string(),
                        w.trim().parse::<u32>().unwrap_or(1).max(1),
                    ),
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

    pub fn is_active_field_masked(&self) -> bool {
        !self.connect_modal_open
            && matches!(
                self.active_field,
                AiProviderField::BuiltInApiKey | AiProviderField::ApiKey
            )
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
            AiProviderField::GroupTargets
                | AiProviderField::ImportText
                | AiProviderField::MaskPreviewText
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
                &[
                    AiProviderField::BuiltInApiKey,
                    AiProviderField::ProviderModelSearch,
                ]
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

    fn render_input_field(
        &self,
        id: &'static str,
        field: AiProviderField,
        label: &str,
        value: &str,
        placeholder: &str,
        masked: bool,
        pal: TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let ob = pal.openbot_palette();
        let focused = self.active_field == field;
        let preedit = if focused {
            self.ime_controller
                .as_ref()
                .and_then(|c| c.read(cx).ime_preedit.clone())
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_secondary())
                    .child(label.to_string()),
            )
            .child(
                div()
                    .id(id)
                    .cursor_text()
                    .min_h(px(36.0))
                    .px(px(11.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(if focused {
                        ob.text_primary()
                    } else {
                        ob.border_strong_hairline()
                    })
                    .flex()
                    .items_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.ensure_ime_controller(cx);
                            this.active_field = field;
                            cx.notify();
                        }),
                    )
                    .child(render_ime_text_preview(
                        value,
                        preedit.as_deref(),
                        placeholder,
                        focused,
                        masked,
                        pal.text_primary,
                        pal,
                    )),
            )
    }

    fn render_status_banners(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let danger_hover = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.24);
        let danger_border = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.48);
        let success_hover = TdesktopThemePalette::rgba_with_alpha(pal.success, 0.24);

        let mut col = div().flex().flex_col().gap(px(6.0));

        if let Some(err) = self.error_message.clone() {
            let is_busy = self.loading || !self.refreshing_provider_ids.is_empty();
            col = col.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                    .border_1()
                    .border_color(rgb(pal.danger))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(rgb(pal.danger))
                            .child(err),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("magpie-status-banner-refresh-btn")
                                    .cursor_pointer()
                                    .h(px(26.0))
                                    .px(px(9.0))
                                    .rounded(px(6.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.16))
                                    .border_1()
                                    .border_color(danger_border)
                                    .hover(move |s| s.bg(danger_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.danger))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.trigger_banner_refresh_action();
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_busy {
                                        tr_str(lang, "刷新中…", "Refreshing…")
                                    } else {
                                        tr_str(lang, "刷新激活", "Refresh & Activate")
                                    }),
                            )
                            .child(
                                div()
                                    .id("magpie-status-banner-dismiss-err-btn")
                                    .cursor_pointer()
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(5.0))
                                    .hover(move |s| s.bg(danger_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .text_color(rgb(pal.danger))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.error_message = None;
                                            cx.notify();
                                        }),
                                    )
                                    .child("×"),
                            ),
                    ),
            );
        }

        if let Some(msg) = self.status_message.clone() {
            col = col.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.success, 0.14))
                    .border_1()
                    .border_color(rgb(pal.success))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(rgb(pal.success))
                            .child(msg),
                    )
                    .child(
                        div()
                            .id("magpie-status-banner-dismiss-ok-btn")
                            .cursor_pointer()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(5.0))
                            .hover(move |s| s.bg(success_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .text_color(rgb(pal.success))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.status_message = None;
                                    cx.notify();
                                }),
                            )
                            .child("×"),
                    ),
            );
        }

        if let Some(p) = self.probe_result.clone() {
            let ok = p.ok;
            let col_rgb = if ok { pal.success } else { pal.danger };
            let text = if ok {
                format!(
                    "Probe OK: {} ({}) · {} ms — {}",
                    p.provider_id,
                    p.model,
                    p.latency_ms,
                    p.reply_preview.unwrap_or_default()
                )
            } else {
                format!(
                    "Probe Failed: {} ({}) · {}",
                    p.provider_id,
                    p.model,
                    p.error.unwrap_or_else(|| "error".to_string())
                )
            };
            col = col.child(
                div()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(col_rgb, 0.14))
                    .border_1()
                    .border_color(rgb(col_rgb))
                    .text_xs()
                    .text_color(rgb(col_rgb))
                    .child(text),
            );
        }

        col.into_any_element()
    }

    fn openbot_card_bg(pal: TdesktopThemePalette) -> Rgba {
        let ob = pal.openbot_palette();
        rgb(if ob.scheme.is_dark() {
            SETTINGS_CARD_BG_DARK
        } else {
            SETTINGS_CARD_BG_LIGHT
        })
    }

    /// Resolves all connected providers (local/server subscriptions + configured API/local providers)
    /// for both the `默认服务商` dropdown and the `已连接` grouped list, carrying verified usability
    /// so unusable entries can never be selected as default.
    fn connected_provider_entries(&self, lang: &str) -> Vec<ConnectedProviderEntry> {
        let mut out: Vec<ConnectedProviderEntry> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let subs = self.effective_subscriptions();
        let st_opt = self.state.as_ref();

        for sub in &subs {
            if !seen.insert(sub.id.clone()) {
                continue;
            }
            let icon_key = canonical_provider_icon_key(&sub.kind).to_string();
            let display_name = friendly_provider_name(&sub.kind, &sub.label);
            let usable = sub.is_selectable();
            let email_like = sub
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| s.contains('@'));
            let subtitle = if !usable {
                sub.unavailable_reason
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        tr_str(
                            lang,
                            "凭据已失效或不可用，请重新登录授权",
                            "Credentials expired or unavailable — re-authenticate",
                        )
                        .to_string()
                    })
            } else if let Some(email) = email_like {
                email.to_string()
            } else {
                tr_str(lang, "在这台电脑上可用", "Available on this computer").to_string()
            };
            let active_model = self
                .selected_subscription_models
                .get(&sub.id)
                .cloned()
                .or_else(|| {
                    if sub.active && usable {
                        st_opt
                            .map(|s| s.active_model.trim().to_string())
                            .filter(|m| !m.is_empty())
                    } else {
                        None
                    }
                })
                .or_else(|| sub.models.first().cloned());
            out.push(ConnectedProviderEntry {
                id: sub.id.clone(),
                kind: sub.kind.clone(),
                icon_key,
                display_name,
                subtitle,
                is_subscription: true,
                is_active: usable && sub.active,
                active_model,
                model_count: sub.models.len(),
                usable,
                unavailable_code: sub.unavailable_code.clone(),
                unavailable_reason: sub.unavailable_reason.clone(),
            });
        }

        if let Some(st) = st_opt {
            for prov in &st.providers {
                if prov.provider_id == "local_hermes"
                    && (!st.allow_local_fallback || !out.is_empty())
                {
                    continue;
                }
                if !seen.insert(prov.provider_id.clone()) {
                    continue;
                }
                let icon_key = canonical_provider_icon_key(
                    prov.preset_id.as_deref().unwrap_or(&prov.provider_id),
                )
                .to_string();
                let display_name = if prov.name.trim().is_empty() {
                    friendly_provider_name(&prov.provider_id, &prov.provider_id)
                } else {
                    prov.name.trim().to_string()
                };
                let usable = prov.is_selectable();
                let key_part = if prov.no_key_required {
                    tr_str(lang, "免 Key · 本地", "No key · Local").to_string()
                } else {
                    prov.masked_key.clone().unwrap_or_else(|| {
                        tr_str(lang, "已配置 API Key", "API Key configured").to_string()
                    })
                };
                let subtitle = if !usable {
                    prov.unavailable_reason
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            tr_str(
                                lang,
                                "服务商当前不可用，请检查 API Key 或网络",
                                "Provider unavailable — check API key or network",
                            )
                            .to_string()
                        })
                } else if prov.default_model.trim().is_empty() {
                    key_part
                } else {
                    format!("{} · {}", prov.default_model.trim(), key_part)
                };
                let is_active = usable
                    && !st.needs_provider_selection
                    && (prov.is_active || prov.provider_id == st.active_provider);
                let model_count = prov
                    .models
                    .len()
                    .max(usize::from(!prov.default_model.trim().is_empty()));
                out.push(ConnectedProviderEntry {
                    id: prov.provider_id.clone(),
                    kind: prov
                        .preset_id
                        .clone()
                        .unwrap_or_else(|| prov.api_mode.clone()),
                    icon_key,
                    display_name,
                    subtitle,
                    is_subscription: prov.is_subscription,
                    is_active,
                    active_model: opt_non_empty(&prov.default_model),
                    model_count,
                    usable,
                    unavailable_code: prov.unavailable_code.clone(),
                    unavailable_reason: prov.unavailable_reason.clone(),
                });
            }
        }
        // Keep verified usable providers ahead of unavailable ones while preserving relative order.
        out.sort_by_key(|e| !e.usable);
        out
    }

    fn render_subscription_detail(
        &self,
        sub_id: &str,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let card_bg = Self::openbot_card_bg(pal);
        let subs = self.effective_subscriptions();
        let Some(sub) = subs.into_iter().find(|s| s.id == sub_id) else {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .id("magpie-sub-detail-back-missing")
                        .cursor_pointer()
                        .text_size(px(13.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.close_detail_view();
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "← 返回服务商", "← Back to Providers")),
                )
                .into_any_element();
        };

        let icon_key = canonical_provider_icon_key(&sub.kind);
        let display_name = friendly_provider_name(&sub.kind, &sub.label);
        let is_usable = sub.is_selectable();
        let unavail_reason = sub.unavailable_reason.clone().unwrap_or_else(|| {
            tr_str(
                lang,
                "该订阅凭据已过期或认证失败，当前无法使用。重新登录后点击「全部更新」即可恢复。",
                "This subscription's credentials expired or failed auth. Re-authenticate and click Update all to restore.",
            )
            .to_string()
        });
        let account_sub = sub
            .account_id
            .clone()
            .or_else(|| sub.plan.clone())
            .unwrap_or_else(|| {
                if is_usable {
                    tr_str(lang, "在这台电脑上可用", "Available on this computer").to_string()
                } else {
                    tr_str(lang, "凭据不可用", "Credentials unavailable").to_string()
                }
            });
        let is_active = is_usable && sub.active;
        let current_chosen = if is_usable {
            self.selected_subscription_models
                .get(&sub.id)
                .cloned()
                .or_else(|| {
                    if is_active {
                        self.state
                            .as_ref()
                            .map(|st| st.active_model.trim().to_string())
                            .filter(|m| !m.is_empty())
                    } else {
                        None
                    }
                })
                .or_else(|| sub.models.first().cloned())
        } else {
            None
        };

        let sub_id_for_act = sub.id.clone();
        let sub_id_for_fetch = sub.id.clone();
        let hover_bg = ob.hover();
        let border_hairline = ob.border_hairline();
        let border_strong = ob.border_strong_hairline();
        let radio_bg = ob.surface_light();
        let radio_fg = ob.text_on_light();
        let radio_border = ob.border_strong();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();
        let danger_bg = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14);
        let danger_border = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.36);

        let mut models_card = div()
            .w_full()
            .rounded(px(SETTINGS_CARD_RADIUS_PX))
            .bg(card_bg)
            .border_1()
            .border_color(ob.frame_card_border())
            .overflow_hidden()
            .flex()
            .flex_col();

        if sub.models.is_empty() {
            models_card = models_card.child(
                div()
                    .px(px(16.0))
                    .py(px(18.0))
                    .text_size(px(13.0))
                    .text_color(text_muted)
                    .child(tr_str(
                        lang,
                        "尚未加载模型列表，点击上方「获取最新模型」拉取实时目录。",
                        "No models loaded yet. Click Fetch Models above to sync the live catalog.",
                    )),
            );
        } else {
            for (idx, model_name) in sub.models.iter().enumerate() {
                let m_id = model_name.clone();
                let m_click = model_name.clone();
                let sid = sub.id.clone();
                let is_sel = is_usable
                    && current_chosen
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(&m_id));
                let m_display = format_model_display_label(&m_id);
                let base_row = div()
                    .id(SharedString::from(format!("magpie-sub-{}-m-{}", sid, m_id)))
                    .min_h(px(44.0))
                    .px(px(16.0))
                    .py(px(9.0))
                    .when(idx > 0, |el| el.border_t_1().border_color(border_hairline))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0));
                let row = if is_usable {
                    base_row
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let already_active_model = this
                                    .state
                                    .as_ref()
                                    .is_some_and(|st| st.active_model == m_click);
                                this.select_subscription_model(&sid, &m_click);
                                if is_active && !already_active_model {
                                    this.activate_subscription_action(&sid);
                                }
                                cx.notify();
                            }),
                        )
                } else {
                    base_row.cursor_not_allowed().opacity(0.45)
                };
                models_card = models_card.child(
                    row.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(if is_sel {
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(radio_bg)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(openbot_stage_icon(
                                        OpenBotStageIcon::Check,
                                        10.0,
                                        radio_fg,
                                    ))
                            } else {
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .border_1()
                                    .border_color(radio_border)
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(if is_sel {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if !is_usable {
                                                text_muted
                                            } else if is_sel {
                                                text_pri
                                            } else {
                                                text_sec
                                            })
                                            .child(m_display.clone()),
                                    )
                                    .when(m_display != m_id, |row| {
                                        row.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(text_muted)
                                                .child(m_id.clone()),
                                        )
                                    }),
                            ),
                    )
                    .when(idx == 0 && is_usable, |row| {
                        row.child(
                            div()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(ob.bg_control_active())
                                .text_size(px(11.0))
                                .text_color(text_muted)
                                .child(tr_str(lang, "默认", "Default")),
                        )
                    })
                    .when(!is_usable, |row| {
                        row.child(
                            div()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(5.0))
                                .bg(danger_bg)
                                .text_size(px(10.5))
                                .text_color(rgb(pal.danger))
                                .child(tr_str(lang, "不可用", "Unavailable")),
                        )
                    }),
                );
            }
        }

        let recovery = classify_provider_recovery(
            &sub.id,
            Some(&sub.kind),
            true,
            sub.unavailable_code.as_deref(),
            sub.unavailable_reason.as_deref(),
        );
        let is_reauthing_this = self.reauth_provider_id.as_deref() == Some(sub.id.as_str());
        let is_refreshing_this = self.refreshing_provider_ids.contains(&sub.id);
        let badge_label = tr_str(lang, recovery.badge_zh, recovery.badge_en);
        let sub_id_reauth = sub.id.clone();
        let sub_kind_reauth = sub.kind.clone();
        let sub_id_reauth_active = sub.id.clone();
        let sub_kind_reauth_active = sub.kind.clone();
        let sub_id_refresh = sub.id.clone();
        let sub_id_refresh_card = sub.id.clone();
        let cli_hint_opt = recovery.cli_command_hint;
        let selected_model_for_refresh = self.selected_subscription_models.get(&sub.id).cloned();
        let selected_model_for_card_refresh = selected_model_for_refresh.clone();
        let amber_bg = TdesktopThemePalette::rgba_with_alpha(0xD97706, 0.16);
        let amber_border = TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.36);
        let amber_fg = rgb(if ob.scheme.is_dark() {
            0xF5A524
        } else {
            0xB45309
        });
        let tone_bg = match recovery.tone {
            UnavailableBadgeTone::Network => amber_bg,
            _ => danger_bg,
        };
        let tone_border = match recovery.tone {
            UnavailableBadgeTone::Network => amber_border,
            _ => danger_border,
        };
        let tone_fg = match recovery.tone {
            UnavailableBadgeTone::Network => amber_fg,
            _ => rgb(pal.danger),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            // Back bar
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("magpie-sub-detail-back-btn")
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(hover_bg))
                            .text_size(px(13.0))
                            .text_color(text_muted)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.close_detail_view();
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "← 服务商", "← Providers")),
                    ),
            )
            // OpenBot Recovery Card when credentials expired or failed verification
            .when(!is_usable, |col| {
                col.child(
                    div()
                        .id("magpie-sub-unavailable-banner")
                        .w_full()
                        .px(px(15.0))
                        .py(px(13.0))
                        .rounded(px(10.0))
                        .bg(tone_bg)
                        .border_1()
                        .border_color(tone_border)
                        .flex()
                        .flex_col()
                        .gap(px(9.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(tone_fg)
                                                .child(if lang.starts_with("zh") {
                                                    format!("{} · {}", display_name, badge_label)
                                                } else {
                                                    format!("{} · {}", display_name, badge_label)
                                                }),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(5.0))
                                                .bg(tone_bg)
                                                .border_1()
                                                .border_color(tone_border)
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(tone_fg)
                                                .child(tr_str(lang, "暂不可选", "Disabled")),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(text_sec)
                                        .child(if is_reauthing_this {
                                            self.reauth_status_message.clone().unwrap_or_else(|| {
                                                tr_str(
                                                    lang,
                                                    "正在等待浏览器完成授权，完成后将自动验证并激活…",
                                                    "Waiting for browser sign-in — will auto-verify and activate once completed…",
                                                )
                                                .to_string()
                                            })
                                        } else {
                                            unavail_reason.clone()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .when(recovery.supports_browser_relogin && !is_reauthing_this, |row| {
                                    let pid = sub_id_reauth.clone();
                                    let kind = sub_kind_reauth.clone();
                                    row.child(
                                        div()
                                            .id("magpie-sub-detail-reauth-btn")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(12.0))
                                            .rounded(px(7.0))
                                            .bg(radio_bg)
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(radio_fg)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.trigger_reauthenticate_provider(
                                                        &pid,
                                                        Some(&kind),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(
                                                lang,
                                                "重新登录并激活",
                                                "Re-login & Activate",
                                            )),
                                    )
                                })
                                .when(is_reauthing_this, |row| {
                                    row.child(
                                        div()
                                            .id("magpie-sub-detail-cancel-reauth-btn")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(11.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_control())
                                            .border_1()
                                            .border_color(border_strong)
                                            .hover(move |s| s.bg(hover_bg))
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(text_pri)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.trigger_cancel_reauthenticate();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "取消登录", "Cancel Sign-in")),
                                    )
                                })
                                .child({
                                    let pid = sub_id_refresh.clone();
                                    let mdl = selected_model_for_refresh.clone();
                                    let primary_refresh = !recovery.supports_browser_relogin;
                                    div()
                                        .id("magpie-sub-detail-refresh-activate-btn")
                                        .cursor_pointer()
                                        .h(px(30.0))
                                        .px(px(11.0))
                                        .rounded(px(7.0))
                                        .bg(if primary_refresh { radio_bg } else { ob.bg_control() })
                                        .when(!primary_refresh, |el| {
                                            el.border_1()
                                                .border_color(border_strong)
                                                .hover(move |s| s.bg(hover_bg))
                                        })
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if primary_refresh { radio_fg } else { text_pri })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.trigger_refresh_and_activate(&pid, mdl.clone());
                                                cx.notify();
                                            }),
                                        )
                                        .child(if is_refreshing_this {
                                            tr_str(lang, "正在验证激活…", "Verifying…")
                                        } else {
                                            tr_str(lang, "刷新并重新激活", "Refresh & Activate")
                                        })
                                })
                                .when_some(cli_hint_opt, |row, cmd_hint| {
                                    row.child(
                                        div()
                                            .id("magpie-sub-detail-copy-cli-btn")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(10.0))
                                            .rounded(px(7.0))
                                            .bg(ob.bg_control())
                                            .border_1()
                                            .border_color(border_hairline)
                                            .hover(move |s| s.bg(hover_bg))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .text_size(px(11.5))
                                            .text_color(text_muted)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.pending_event = Some(
                                                        SettingsAiProvidersEvent::CopyText(
                                                            cmd_hint.to_string(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(openbot_stage_icon(
                                                OpenBotStageIcon::Copy,
                                                11.5,
                                                text_muted,
                                            ))
                                            .child(cmd_hint),
                                    )
                                }),
                        ),
                )
            })
            // Provider summary card
            .child(
                div()
                    .id(SharedString::from(format!("magpie-sub-card-{}", sub.id)))
                    .w_full()
                    .px(px(16.0))
                    .py(px(14.0))
                    .rounded(px(SETTINGS_CARD_RADIUS_PX))
                    .bg(card_bg)
                    .border_1()
                    .border_color(ob.frame_card_border())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .w(px(36.0))
                                    .h(px(36.0))
                                    .rounded(px(9.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(border_hairline)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(!is_usable, |el| el.opacity(0.5))
                                    .child(render_provider_icon(icon_key, 20.0, text_pri, true)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(text_pri)
                                            .child(display_name),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(text_muted)
                                            .child(format!("{} · {}", account_sub, sub.kind)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .flex_shrink_0()
                            .when(is_usable, |row| {
                                let pid = sub_id_refresh_card.clone();
                                let mdl = selected_model_for_card_refresh.clone();
                                row.child(
                                    div()
                                        .id("magpie-sub-detail-header-refresh-btn")
                                        .cursor_pointer()
                                        .h(px(32.0))
                                        .px(px(11.0))
                                        .rounded(px(8.0))
                                        .bg(ob.bg_control())
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_sec)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.trigger_refresh_and_activate(
                                                    &pid,
                                                    mdl.clone(),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(if is_refreshing_this {
                                            tr_str(lang, "刷新中…", "Refreshing…")
                                        } else {
                                            tr_str(lang, "刷新激活", "Refresh")
                                        }),
                                )
                            })
                            .when(is_usable && recovery.supports_browser_relogin, |row| {
                                let pid = sub_id_reauth_active.clone();
                                let kind = sub_kind_reauth_active.clone();
                                row.child(
                                    div()
                                        .id("magpie-sub-detail-switch-account-btn")
                                        .cursor_pointer()
                                        .h(px(32.0))
                                        .px(px(11.0))
                                        .rounded(px(8.0))
                                        .bg(ob.bg_control())
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_sec)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.trigger_reauthenticate_provider(
                                                    &pid,
                                                    Some(&kind),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "重新登录", "Re-login")),
                                )
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "fetch-sub-models-{}",
                                        sub_id_for_fetch
                                    )))
                                    .cursor_pointer()
                                    .h(px(32.0))
                                    .px(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(border_strong)
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_pri)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if is_usable {
                                                this.loading = true;
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::FetchSubscriptionModels(
                                                        sub_id_for_fetch.clone(),
                                                    ),
                                                );
                                            } else {
                                                this.trigger_refresh_and_activate(
                                                    &sub_id_refresh_card,
                                                    selected_model_for_card_refresh.clone(),
                                                );
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .child(if is_usable {
                                        tr_str(lang, "获取最新模型", "Fetch Models")
                                    } else if is_refreshing_this {
                                        tr_str(lang, "刷新中…", "Refreshing…")
                                    } else {
                                        tr_str(lang, "刷新检测", "Refresh")
                                    }),
                            )
                            .child(if !is_usable {
                                div()
                                    .id(SharedString::from(format!(
                                        "magpie-sub-unusable-btn-{}",
                                        sub.id
                                    )))
                                    .cursor_not_allowed()
                                    .opacity(0.7)
                                    .h(px(32.0))
                                    .px(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(tone_bg)
                                    .border_1()
                                    .border_color(tone_border)
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tone_fg)
                                    .child(badge_label)
                            } else if is_active {
                                div()
                                    .id(SharedString::from(format!(
                                        "magpie-sub-active-btn-{}",
                                        sub.id
                                    )))
                                    .h(px(32.0))
                                    .px(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.success, 0.14))
                                    .border_1()
                                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                                        pal.success, 0.36,
                                    ))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.success())
                                    .child(tr_str(lang, "当前默认", "Default"))
                            } else {
                                div()
                                    .id(SharedString::from(format!(
                                        "magpie-activate-sub-btn-{}",
                                        sub_id_for_act
                                    )))
                                    .cursor_pointer()
                                    .h(px(32.0))
                                    .px(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(radio_bg)
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(radio_fg)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.activate_subscription_action(&sub_id_for_act);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "设为默认服务商", "Set as Default"))
                            }),
                    ),
            )
            // Models list section header
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_sec)
                    .child(if !is_usable {
                        tr_str(
                            lang,
                            "模型列表（凭据失效，暂不可选）",
                            "Models (credentials invalid — unavailable)",
                        )
                        .to_string()
                    } else if lang.starts_with("zh") {
                        format!("可用模型 ({})", sub.models.len())
                    } else {
                        format!("Available Models ({})", sub.models.len())
                    }),
            )
            .child(models_card)
            .into_any_element()
    }

    fn render_openbot_switch(
        id: impl Into<ElementId>,
        checked: bool,
        pal: TdesktopThemePalette,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ob = pal.openbot_palette();
        let track_off = if ob.scheme.is_dark() {
            rgb(0x3A3A3D)
        } else {
            rgb(0xD4D4D8)
        };
        let track_bg = if checked { rgb(0x007CF7) } else { track_off };
        div()
            .id(id)
            .cursor_pointer()
            .w(px(36.0))
            .h(px(20.0))
            .px(px(2.0))
            .rounded_full()
            .bg(track_bg)
            .flex()
            .items_center()
            .when(checked, |el| el.justify_end())
            .when(!checked, |el| el.justify_start())
            .flex_shrink_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    on_toggle(this, cx);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded_full()
                    .bg(rgb(0xFFFFFF)),
            )
    }

    /// Returns all verified usable subscription accounts mapped to a canonical built-in provider ID.
    pub fn builtin_accounts_for(&self, builtin_id: &str) -> Vec<SubscriptionAccountDto> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for sub in self.effective_subscriptions() {
            if !sub.is_selectable() {
                continue;
            }
            let mapped = canonical_builtin_provider_id(&sub.kind)
                .or_else(|| canonical_builtin_provider_id(&sub.id));
            if mapped == Some(builtin_id) && seen.insert(sub.id.clone()) {
                out.push(sub);
            }
        }
        out
    }

    /// Returns all `/api/v1/credentials` linked accounts mapped to a canonical built-in provider ID
    /// (e.g. `openai`/`chatgpt` -> `codex`, `anthropic`/`claude-agent` -> `claude`, `xai` -> `grok`,
    /// `google-ai-plan`/`google-vertex` -> `antigravity`, `fabushi` -> `fabushi`).
    pub fn connect_credentials_for_builtin(&self, builtin_id: &str) -> Vec<&CredentialSummaryDto> {
        self.connect_credentials
            .iter()
            .filter(|c| integration_id_to_builtin_id(&c.integration_id) == Some(builtin_id))
            .collect()
    }

    /// Returns linked `/api/v1/credentials` accounts for extended or custom Well-Known integrations
    /// that do not map to one of the built-in provider rows (e.g. GitLab Duo, AWS Bedrock, Azure,
    /// Snowflake Cortex, Poe, or custom Well-Known orgs).
    pub fn linked_external_only_credentials(&self) -> Vec<&CredentialSummaryDto> {
        self.connect_credentials
            .iter()
            .filter(|c| {
                integration_id_to_builtin_id(&c.integration_id)
                    .and_then(|bid| OPENBOT_BUILTIN_PROVIDERS.iter().find(|d| d.id == bid))
                    .is_none()
            })
            .collect()
    }

    /// Returns all user-configured API-key / local custom endpoint providers shown under `自定义服务商`.
    pub(crate) fn custom_endpoint_providers(&self) -> Vec<MagpieProviderDto> {
        let Some(ref st) = self.state else {
            return Vec::new();
        };
        st.providers
            .iter()
            .filter(|p| !p.is_subscription && p.provider_id != "local_hermes")
            .cloned()
            .collect()
    }

    /// Returns the merged deduplicated model catalog for a built-in provider.
    pub(crate) fn builtin_models_for(&self, def: &OpenBotBuiltInProviderDef) -> Vec<String> {
        let mut models = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for acct in self.builtin_accounts_for(def.id) {
            for m in acct.models {
                let t = m.trim();
                if !t.is_empty() && seen.insert(t.to_ascii_lowercase()) {
                    models.push(t.to_string());
                }
            }
        }
        if let Some(ref st) = self.state {
            for p in &st.providers {
                if canonical_builtin_provider_id(&p.provider_id) == Some(def.id) {
                    if !p.default_model.trim().is_empty()
                        && seen.insert(p.default_model.trim().to_ascii_lowercase())
                    {
                        models.push(p.default_model.trim().to_string());
                    }
                    for m in &p.models {
                        let t = m.trim();
                        if !t.is_empty() && seen.insert(t.to_ascii_lowercase()) {
                            models.push(t.to_string());
                        }
                    }
                }
            }
        }
        for &m in def.default_models {
            if !m.is_empty() && seen.insert(m.to_ascii_lowercase()) {
                models.push(m.to_string());
            }
        }
        models
    }

    /// Returns `true` if a built-in provider currently has an active linked integration credential,
    /// local subscription account, server-bridged provider, or API key.
    pub fn is_builtin_connected(&self, def: &OpenBotBuiltInProviderDef) -> bool {
        if !self.provider_prefs.is_enabled(def.id) {
            return false;
        }
        if !self.connect_credentials_for_builtin(def.id).is_empty() {
            return true;
        }
        if !self.builtin_accounts_for(def.id).is_empty() {
            return true;
        }
        if let Some(ref st) = self.state {
            if st.providers.iter().any(|p| {
                p.is_selectable()
                    && p.provider_id != "local_hermes"
                    && canonical_builtin_provider_id(&p.provider_id) == Some(def.id)
            }) {
                return true;
            }
        }
        if self.provider_prefs.has_api_key(def.id) {
            return true;
        }
        if def.id == "opencode" && self.builtin_runtime_probe(def).is_ready() {
            return true;
        }
        if def.id == "hermes" && self.draft_allow_local_fallback {
            return true;
        }
        false
    }

    fn builtin_runtime_probe(&self, def: &OpenBotBuiltInProviderDef) -> ProviderRuntimeProbeState {
        if let Some(p) = self.runtime_probes.get(def.id) {
            return p.clone();
        }
        ProviderRuntimeProbeState {
            provider_id: def.id.to_string(),
            requires_download: def.requires_download,
            phase: if def.requires_download {
                RuntimeInstallPhase::NotInstalled
            } else {
                RuntimeInstallPhase::Ready
            },
            installed_version: None,
            locked_version: None,
            available_version: None,
            has_update: false,
            executable_path: None,
            is_managed_copy: false,
            managed_size_bytes: 0,
            download_bytes: 0,
            progress_percent: 0,
            downloaded_bytes: 0,
            error: None,
        }
    }

    pub fn builtin_row_summary(&self, def: &OpenBotBuiltInProviderDef, lang: &str) -> String {
        let is_zh = lang.starts_with("zh");
        if !self.provider_prefs.is_enabled(def.id) {
            return tr_str(lang, "已关闭", "Off").to_string();
        }
        let probe = self.builtin_runtime_probe(def);
        match probe.phase {
            RuntimeInstallPhase::Downloading => {
                return if is_zh {
                    format!("下载中 {}%", probe.progress_percent)
                } else {
                    format!("Downloading {}%", probe.progress_percent)
                };
            }
            RuntimeInstallPhase::Verifying | RuntimeInstallPhase::Installing => {
                return tr_str(lang, "正在安装…", "Installing…").to_string();
            }
            RuntimeInstallPhase::Failed => {
                return tr_str(lang, "下载失败", "Download failed").to_string();
            }
            _ => {}
        }
        let accounts = self.builtin_accounts_for(def.id);
        let linked_creds = self.connect_credentials_for_builtin(def.id);
        // Deduplicate connected identities across local subscriptions and server-linked credentials
        let mut seen_identities: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut first_display: Option<String> = None;
        for a in &accounts {
            let key = a
                .display_email()
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_else(|| a.id.to_ascii_lowercase());
            if seen_identities.insert(key) && first_display.is_none() {
                first_display = a.display_email().map(str::to_string);
            }
        }
        for c in &linked_creds {
            let key = c
                .email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_else(|| c.credential_id.to_ascii_lowercase());
            if seen_identities.insert(key) && first_display.is_none() {
                first_display = c
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        let lbl = c.label.trim();
                        (!lbl.is_empty()).then(|| lbl.to_string())
                    });
            }
        }
        let total_accounts = seen_identities.len();
        if total_accounts > 1 {
            return if is_zh {
                format!("{total_accounts} 个账号")
            } else {
                format!("{total_accounts} accounts")
            };
        }
        if total_accounts == 1 {
            if let Some(label) = first_display {
                return label;
            }
            return tr_str(lang, "在这台电脑上可用", "Available on this computer").to_string();
        }
        if def.id == "fabushi" {
            return tr_str(
                lang,
                "官方订阅 · 免配置即开即用",
                "First-Party · Zero setup",
            )
            .to_string();
        }
        if def.id == "opencode" && probe.is_ready() {
            return tr_str(lang, "在这台电脑上可用", "Available on this computer").to_string();
        }
        if self.provider_prefs.has_api_key(def.id) {
            return tr_str(lang, "API 密钥", "API key").to_string();
        }
        if def.requires_download && !probe.is_ready() {
            if builtin_id_to_primary_integration_id(def.id).is_some() && def.supports_oauth_accounts
            {
                return tr_str(
                    lang,
                    "未连接（支持内置 OAuth）",
                    "Not connected (native OAuth)",
                )
                .to_string();
            }
            return tr_str(lang, "未下载", "Not downloaded").to_string();
        }
        if def.id == "hermes" && self.draft_allow_local_fallback {
            return tr_str(lang, "本地回退已开启", "Local fallback enabled").to_string();
        }
        tr_str(lang, "未连接", "Not connected").to_string()
    }

    fn effective_default_choice_id(&self) -> Option<String> {
        let custom_endpoints = self.custom_endpoint_providers();
        if let Some(ref st) = self.state {
            let active = st.active_provider.trim();
            if !active.is_empty() && active != "local_hermes" && !st.needs_provider_selection {
                if let Some(canon) = canonical_builtin_provider_id(active) {
                    if builtin_provider_def(canon).is_some_and(|d| self.is_builtin_connected(d)) {
                        return Some(canon.to_string());
                    }
                }
                if custom_endpoints.iter().any(|p| p.provider_id == active) {
                    return Some("custom".to_string());
                }
            }
        }
        let pref = self.provider_prefs.default_provider.trim();
        if pref == "custom" && !custom_endpoints.is_empty() {
            return Some("custom".to_string());
        }
        if let Some(def) = builtin_provider_def(pref) {
            if self.is_builtin_connected(def) {
                return Some(def.id.to_string());
            }
        }
        for def in OPENBOT_BUILTIN_PROVIDERS {
            if self.is_builtin_connected(def) {
                return Some(def.id.to_string());
            }
        }
        if !custom_endpoints.is_empty() {
            return Some("custom".to_string());
        }
        None
    }

    fn render_overview_tab(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.custom_providers_page_open {
            return self.render_openbot_custom_providers_page(pal, lang, cx);
        }
        if let Some(ref builtin_id) = self.selected_builtin_provider_id {
            return self.render_openbot_builtin_provider_detail(builtin_id, pal, lang, cx);
        }
        if self.editor_open {
            return self.render_provider_editor(pal, lang, cx);
        }
        if let Some(ref detail_sub_id) = self.selected_subscription_detail_id {
            return self.render_subscription_detail(detail_sub_id, pal, lang, cx);
        }
        self.render_openbot_providers_list(pal, lang, cx)
    }

    /// Screen 1 — 1:1 OpenBot `服务商` (`Providers`) main list:
    /// `默认服务商` card + `已连接` (grouped 1 row per provider + `自定义服务商`) + `其他服务商`.
    fn render_openbot_providers_list(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let card_bg = Self::openbot_card_bg(pal);
        let bg_control = ob.bg_control();
        let bg_control_hover = ob.bg_control_hover();
        let bg_active = ob.bg_control_active();
        let hover_bg = ob.hover();
        let border_hairline = ob.border_hairline();
        let border_strong = ob.border_strong_hairline();
        let frame_border = ob.frame_card_border();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();
        let amber_bg = TdesktopThemePalette::rgba_with_alpha(0xD97706, 0.16);
        let amber_border = TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.34);
        let amber_fg = rgb(if ob.scheme.is_dark() {
            0xF5A524
        } else {
            0xB45309
        });
        let danger_bg = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14);
        let danger_border = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.34);
        let blue_bg = TdesktopThemePalette::rgba_with_alpha(0x007CF7, 0.14);
        let blue_border = TdesktopThemePalette::rgba_with_alpha(0x007CF7, 0.36);

        let q = self.preset_search.trim().to_ascii_lowercase();
        let is_zh = lang.starts_with("zh");
        let custom_endpoints = self.custom_endpoint_providers();
        let has_any_runtime_update = OPENBOT_BUILTIN_PROVIDERS.iter().any(|def| {
            self.provider_prefs.is_enabled(def.id)
                && self
                    .runtime_probes
                    .get(def.id)
                    .is_some_and(|p| p.has_update)
        });

        let fabushi_creds = self.connect_credentials_for_builtin("fabushi");
        let fabushi_connected =
            builtin_provider_def("fabushi").is_some_and(|d| self.is_builtin_connected(d));
        let fabushi_is_active = self
            .state
            .as_ref()
            .is_some_and(|st| st.active_provider.eq_ignore_ascii_case("fabushi") && !st.needs_provider_selection);
        let gateway_unconfigured = self.fabushi_hosted_gateway_ready == Some(false);
        let fabushi_plan_badge_text: Option<String> = self.fabushi_plan_tier.map(|tier| {
            let tier_name = match tier {
                gpui_telegram_proto::billing::BillingPlanId::Free => "Free",
                gpui_telegram_proto::billing::BillingPlanId::Go => "Go",
                gpui_telegram_proto::billing::BillingPlanId::GoPlus => "Go Plus",
                gpui_telegram_proto::billing::BillingPlanId::GoTeam => "Go Teams",
                gpui_telegram_proto::billing::BillingPlanId::Credits => "Credits",
            };
            let bal = crate::views::settings::sections::settings_billing::format_usd_micros(
                self.fabushi_credit_balance_micros,
            );
            format!("{tier_name} · {bal}")
        });

        let fabushi_status_line = if gateway_unconfigured {
            tr_str(
                lang,
                "服务端尚未配置托管上游 API Key — 请联系管理员配置，或连接下方个人订阅 / BYOK",
                "Hosted upstream API keys are not configured on this server yet — contact your admin or connect a provider below",
            )
            .to_string()
        } else if let Some(tier) = self.fabushi_plan_tier {
            let bal = crate::views::settings::sections::settings_billing::format_usd_micros(
                self.fabushi_credit_balance_micros,
            );
            let models_note = if self.fabushi_hosted_models_count > 0 {
                if is_zh {
                    format!(" · {} 款云端模型", self.fabushi_hosted_models_count)
                } else {
                    format!(" · {} hosted models", self.fabushi_hosted_models_count)
                }
            } else {
                String::new()
            };
            let free_note = if tier == gpui_telegram_proto::billing::BillingPlanId::Free
                && self.fabushi_free_daily_limit > 0
            {
                if is_zh {
                    format!(
                        " · 今日免费 {}/{}",
                        self.fabushi_free_daily_used, self.fabushi_free_daily_limit
                    )
                } else {
                    format!(
                        " · Free today {}/{}",
                        self.fabushi_free_daily_used, self.fabushi_free_daily_limit
                    )
                }
            } else {
                String::new()
            };
            if is_zh {
                format!("已绑定当前登录会话（免配置）· 余额 {bal}{models_note}{free_note}")
            } else {
                format!(
                    "Zero-setup session active · Balance {bal}{models_note}{free_note}"
                )
            }
        } else if fabushi_creds.len() > 1 {
            if is_zh {
                format!(
                    "已连接 {} 个发布士账号 · 统一计费、多模型路由与云端额度",
                    fabushi_creds.len()
                )
            } else {
                format!(
                    "{} linked Fabushi accounts · unified billing, routing & cloud credits",
                    fabushi_creds.len()
                )
            }
        } else if let Some(first) = fabushi_creds.first() {
            let ident = first
                .email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(first.label.trim());
            if is_zh {
                format!("官方订阅已连接 ({ident}) · 无需外部 CLI 或额外密钥")
            } else {
                format!("First-Party connected ({ident}) · no external CLI or extra keys needed")
            }
        } else if fabushi_connected {
            tr_str(
                lang,
                "官方云端会话已就绪 · 免配置直接使用免费模型、Fabushi Go 与预充额度",
                "First-Party session ready · zero-setup across Free, Fabushi Go & Credits",
            )
            .to_string()
        } else {
            tr_str(
                lang,
                "发布士官方订阅与云端额度，免配置即开即用，支持 DeepSeek / Qwen / Claude / GPT / Gemini",
                "First-party Fabushi Cloud & Go subscription — zero setup across DeepSeek, Qwen, Claude, GPT & Gemini",
            )
            .to_string()
        };

        let fabushi_border_color = if gateway_unconfigured {
            amber_border
        } else {
            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.42)
        };
        let fabushi_primary_btn_label = if gateway_unconfigured {
            tr_str(lang, "刷新检测", "Refresh")
        } else if fabushi_is_active {
            tr_str(lang, "已激活 ✓", "Active ✓")
        } else {
            tr_str(lang, "立即激活", "Activate")
        };

        let fabushi_hero_card = div()
            .id("settings-ai-fabushi-hero-card")
            .w_full()
            .p(px(16.0))
            .rounded(px(SETTINGS_CARD_RADIUS_PX))
            .bg(card_bg)
            .border_1()
            .border_color(fabushi_border_color)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(40.0))
                            .h(px(40.0))
                            .rounded(px(10.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.34))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(render_provider_icon("fabushi", 22.0, text_pri, true)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(text_pri)
                                            .child("Fabushi Cloud / Go"),
                                    )
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                pal.accent, 0.16,
                                            ))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.accent))
                                            .child(tr_str(lang, "官方订阅", "First-Party")),
                                    )
                                    .when(gateway_unconfigured, |el| {
                                        el.child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded(px(5.0))
                                                .bg(amber_bg)
                                                .border_1()
                                                .border_color(amber_border)
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(amber_fg)
                                                .child(tr_str(
                                                    lang,
                                                    "上游未配置",
                                                    "Gateway Unconfigured",
                                                )),
                                        )
                                    })
                                    .when_some(
                                        (!gateway_unconfigured)
                                            .then_some(fabushi_plan_badge_text)
                                            .flatten(),
                                        |el, badge| {
                                            el.child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(1.5))
                                                    .rounded(px(5.0))
                                                    .bg(bg_control)
                                                    .border_1()
                                                    .border_color(border_hairline)
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(text_sec)
                                                    .child(badge),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(if gateway_unconfigured {
                                        amber_fg
                                    } else {
                                        text_muted
                                    })
                                    .child(fabushi_status_line),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("settings-ai-fabushi-connect-btn")
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(11.0))
                            .rounded(px(8.0))
                            .bg(bg_control)
                            .border_1()
                            .border_color(border_strong)
                            .hover(move |s| s.bg(bg_control_hover))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if gateway_unconfigured {
                                        this.pending_event =
                                            Some(SettingsAiProvidersEvent::RefreshState);
                                    } else {
                                        this.pending_event =
                                            Some(SettingsAiProvidersEvent::ActivateFabushiCloud);
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(fabushi_primary_btn_label),
                    )
                    .child(
                        div()
                            .id("settings-ai-fabushi-billing-btn")
                            .cursor_pointer()
                            .h(px(32.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.accent))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.pending_event =
                                        Some(SettingsAiProvidersEvent::OpenBillingCenter);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "订阅与账单", "Plans & Billing")),
                    ),
            );

        let mut connected_builtins: Vec<&OpenBotBuiltInProviderDef> = Vec::new();
        let mut other_builtins: Vec<&OpenBotBuiltInProviderDef> = Vec::new();
        for def in OPENBOT_BUILTIN_PROVIDERS {
            // First-party Fabushi Cloud / Go is elevated in the hero card above to prevent duplicate rows.
            if def.id == "fabushi" {
                continue;
            }
            let summary = self.builtin_row_summary(def, lang);
            let accounts = self.builtin_accounts_for(def.id);
            let linked_creds = self.connect_credentials_for_builtin(def.id);
            let matches_q = q.is_empty()
                || def.id.contains(&q)
                || def.display_name.to_ascii_lowercase().contains(&q)
                || def.cli_name.to_ascii_lowercase().contains(&q)
                || summary.to_ascii_lowercase().contains(&q)
                || accounts.iter().any(|a| {
                    a.label.to_ascii_lowercase().contains(&q)
                        || a.display_email()
                            .is_some_and(|e| e.to_ascii_lowercase().contains(&q))
                        || a.account_id
                            .as_deref()
                            .is_some_and(|e| e.to_ascii_lowercase().contains(&q))
                })
                || linked_creds.iter().any(|c| {
                    c.integration_id.to_ascii_lowercase().contains(&q)
                        || c.label.to_ascii_lowercase().contains(&q)
                        || c.email
                            .as_deref()
                            .is_some_and(|e| e.to_ascii_lowercase().contains(&q))
                });
            if !matches_q {
                continue;
            }
            if self.is_builtin_connected(def) {
                connected_builtins.push(def);
            } else {
                other_builtins.push(def);
            }
        }

        let linked_external_only: Vec<&CredentialSummaryDto> = self
            .linked_external_only_credentials()
            .into_iter()
            .filter(|c| {
                q.is_empty()
                    || c.integration_id.to_ascii_lowercase().contains(&q)
                    || c.label.to_ascii_lowercase().contains(&q)
                    || c.email
                        .as_deref()
                        .is_some_and(|e| e.to_ascii_lowercase().contains(&q))
            })
            .collect();

        let custom_label = tr_str(lang, "自定义服务商", "Custom provider");
        let custom_matches_q = q.is_empty()
            || custom_label.to_ascii_lowercase().contains(&q)
            || "custom api key openai anthropic ollama".contains(&q)
            || custom_endpoints.iter().any(|e| {
                e.name.to_ascii_lowercase().contains(&q)
                    || e.provider_id.to_ascii_lowercase().contains(&q)
                    || e.default_model.to_ascii_lowercase().contains(&q)
            });
        let custom_in_connected = custom_matches_q && !custom_endpoints.is_empty();
        let custom_in_other = custom_matches_q && custom_endpoints.is_empty();

        // 1. Default Provider Card (`默认服务商`)
        let default_choice_id = self.effective_default_choice_id();
        let mut default_choices: Vec<(String, &'static str, String)> = Vec::new();
        for def in OPENBOT_BUILTIN_PROVIDERS {
            if self.is_builtin_connected(def) {
                default_choices.push((
                    def.id.to_string(),
                    def.icon_key,
                    def.display_name.to_string(),
                ));
            }
        }
        if !custom_endpoints.is_empty() {
            default_choices.push(("custom".to_string(), "generic", custom_label.to_string()));
        }
        let (def_icon, def_name) = default_choice_id
            .as_deref()
            .and_then(|cid| default_choices.iter().find(|(id, _, _)| id == cid))
            .map(|(_, icon, name)| (*icon, name.clone()))
            .unwrap_or(("generic", tr_str(lang, "未选择", "None").to_string()));

        let default_dropdown_list = self.default_provider_dropdown_open.then(|| {
            let mut list = div()
                .id("openbot-default-provider-menu")
                .mt(px(12.0))
                .pt(px(8.0))
                .border_t_1()
                .border_color(border_hairline)
                .flex()
                .flex_col()
                .gap(px(2.0));
            if default_choices.is_empty() {
                list = list.child(
                    div()
                        .px(px(8.0))
                        .py(px(8.0))
                        .text_size(px(12.5))
                        .text_color(text_muted)
                        .child(tr_str(
                            lang,
                            "暂无已连接的服务商，请先在下方连接服务商或添加自定义 API 密钥。",
                            "No connected providers yet. Connect one below first.",
                        )),
                );
            } else {
                for (idx, (cid, icon_key, name)) in default_choices.iter().enumerate() {
                    let is_act = default_choice_id.as_deref() == Some(cid.as_str());
                    let cid_click = cid.clone();
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("default-prov-opt-{idx}")))
                            .cursor_pointer()
                            .h(px(36.0))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .when(is_act, |el| el.bg(bg_active))
                            .hover(move |s| if is_act { s } else { s.bg(hover_bg) })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.default_provider_dropdown_open = false;
                                    this.provider_prefs.default_provider = cid_click.clone();
                                    this.pending_event =
                                        Some(SettingsAiProvidersEvent::SetDefaultBuiltInProvider {
                                            provider_id: cid_click.clone(),
                                        });
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(render_provider_icon(icon_key, 15.0, text_pri, true))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(text_pri)
                                            .child(name.clone()),
                                    ),
                            )
                            .when(is_act, |row| {
                                row.child(openbot_stage_icon(
                                    OpenBotStageIcon::Check,
                                    13.0,
                                    text_pri,
                                ))
                            }),
                    );
                }
            }
            list
        });

        let default_provider_card =
            div()
                .id("openbot-default-provider-card")
                .w_full()
                .px(px(16.0))
                .py(px(14.0))
                .rounded(px(SETTINGS_CARD_RADIUS_PX))
                .bg(card_bg)
                .border_1()
                .border_color(frame_border)
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(16.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .child(tr_str(lang, "默认服务商", "Default provider")),
                                )
                                .child(div().text_size(px(12.5)).text_color(text_muted).child(
                                    tr_str(
                                        lang,
                                        "新助手默认使用该服务商。",
                                        "New agents use this provider by default.",
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .id("openbot-default-provider-select")
                                .cursor_pointer()
                                .min_w(px(168.0))
                                .h(px(34.0))
                                .px(px(11.0))
                                .rounded(px(8.0))
                                .bg(bg_control)
                                .border_1()
                                .border_color(if self.default_provider_dropdown_open {
                                    text_muted
                                } else {
                                    border_strong
                                })
                                .hover(move |s| s.bg(bg_control_hover))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.default_provider_dropdown_open =
                                            !this.default_provider_dropdown_open;
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(render_provider_icon(def_icon, 15.0, text_pri, true))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(text_pri)
                                                .child(def_name),
                                        ),
                                )
                                .child(render_chevrons_up_down(12.0, text_muted)),
                        ),
                )
                .when_some(default_dropdown_list, |card, menu| card.child(menu));

        // Live browser sign-in banner when active
        let accent_bg = TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14);
        let accent_border = TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.34);
        let active_reauth_banner: Option<AnyElement> = self.reauth_provider_id.as_ref().map(|_| {
            let status_txt = self.reauth_status_message.clone().unwrap_or_else(|| {
                tr_str(
                    lang,
                    "已在浏览器中打开登录页，完成授权后将自动连接…",
                    "Browser sign-in opened — will connect automatically once authorized…",
                )
                .to_string()
            });
            div()
                .id("openbot-providers-reauth-live-banner")
                .w_full()
                .px(px(14.0))
                .py(px(11.0))
                .rounded(px(10.0))
                .bg(accent_bg)
                .border_1()
                .border_color(accent_border)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.5))
                        .text_color(text_pri)
                        .child(status_txt),
                )
                .child(
                    div()
                        .id("openbot-reauth-cancel-btn")
                        .cursor_pointer()
                        .h(px(28.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .bg(bg_control)
                        .border_1()
                        .border_color(border_strong)
                        .hover(move |s| s.bg(bg_control_hover))
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .text_color(text_pri)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_cancel_reauthenticate();
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel")),
                )
                .into_any_element()
        });

        // 2. Connected Section Header (`已连接` + `全部更新` + `🔍 搜索服务商`)
        let search_focused = self.active_field == AiProviderField::PresetSearch;
        let search_preedit = if search_focused {
            self.ime_controller
                .as_ref()
                .and_then(|c| c.read(cx).ime_preedit.clone())
        } else {
            None
        };

        let connected_toolbar = div()
            .w_full()
            .pt(px(6.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_sec)
                    .child(tr_str(
                        lang,
                        "已连接外部账号与服务商",
                        "Linked External Accounts & Providers",
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when(has_any_runtime_update, |row| {
                        row.child(
                            div()
                                .id("openbot-update-all-runtimes-btn")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(11.0))
                                .rounded(px(8.0))
                                .bg(bg_control)
                                .border_1()
                                .border_color(border_strong)
                                .hover(move |s| s.bg(bg_control_hover))
                                .flex()
                                .items_center()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_pri)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_event = Some(
                                            SettingsAiProvidersEvent::UpdateAllProviderRuntimes,
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "全部更新", "Update all")),
                        )
                    })
                    .child(
                        div()
                            .id("magpie-scan-subs-btn")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .bg(bg_control)
                            .border_1()
                            .border_color(border_strong)
                            .hover(move |s| s.bg(bg_control_hover))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_sec)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.loading = true;
                                    this.pending_event =
                                        Some(SettingsAiProvidersEvent::ScanSubscriptions);
                                    cx.notify();
                                }),
                            )
                            .child(if self.loading {
                                tr_str(lang, "刷新中…", "Syncing…")
                            } else {
                                tr_str(lang, "刷新", "Refresh")
                            }),
                    )
                    .child(
                        div()
                            .id("magpie-preset-search-input")
                            .cursor_text()
                            .w(px(196.0))
                            .h(px(30.0))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .bg(bg_control)
                            .border_1()
                            .border_color(if search_focused {
                                ob.accent()
                            } else {
                                border_hairline
                            })
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    crate::components::ui::notify_caret_activity();
                                    this.ensure_ime_controller(cx);
                                    this.active_field = AiProviderField::PresetSearch;
                                    cx.notify();
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Search,
                                13.0,
                                if search_focused {
                                    ob.accent()
                                } else {
                                    text_muted
                                },
                            ))
                            .child(div().flex_1().min_w(px(0.0)).overflow_hidden().child(
                                crate::components::ui::render_unified_single_line_input(
                                    &self.preset_search,
                                    search_preedit.as_deref(),
                                    tr_str(lang, "搜索服务商", "Search providers"),
                                    search_focused,
                                    false,
                                    false,
                                    12.5,
                                    crate::components::ui::ImeAnchorKey::SettingsField,
                                    &pal,
                                ),
                            ))
                            .when(!self.preset_search.is_empty(), |box_el| {
                                box_el.child(
                                    div()
                                        .id("magpie-preset-search-clear")
                                        .cursor_pointer()
                                        .w(px(16.0))
                                        .h(px(16.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.0))
                                        .text_color(text_muted)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                crate::components::ui::notify_caret_activity();
                                                this.preset_search.clear();
                                                this.set_ime_preedit(None, cx);
                                                this.active_field = AiProviderField::PresetSearch;
                                                cx.notify();
                                            }),
                                        )
                                        .child("×"),
                                )
                            }),
                    ),
            );

        // Helper closure to build a grouped OpenBot nav row for a built-in provider
        let build_builtin_row = |def: &OpenBotBuiltInProviderDef,
                                 idx: usize,
                                 cx: &mut Context<Self>| {
            let pid_click = def.id.to_string();
            let summary = self.builtin_row_summary(def, lang);
            let probe = self.builtin_runtime_probe(def);
            let is_off = !self.provider_prefs.is_enabled(def.id);
            let status_badge: Option<AnyElement> = if is_off {
                None
            } else if matches!(
                probe.phase,
                RuntimeInstallPhase::Downloading
                    | RuntimeInstallPhase::Verifying
                    | RuntimeInstallPhase::Installing
            ) {
                Some(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(blue_bg)
                        .border_1()
                        .border_color(blue_border)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0x007CF7))
                        .child(if probe.phase == RuntimeInstallPhase::Downloading {
                            format!("{}%", probe.progress_percent)
                        } else {
                            tr_str(lang, "安装中", "Installing").to_string()
                        })
                        .into_any_element(),
                )
            } else if probe.phase == RuntimeInstallPhase::Failed {
                Some(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(danger_bg)
                        .border_1()
                        .border_color(danger_border)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.danger))
                        .child(tr_str(lang, "下载失败", "Setup failed"))
                        .into_any_element(),
                )
            } else if probe.has_update {
                Some(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .bg(amber_bg)
                        .border_1()
                        .border_color(amber_border)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(amber_fg)
                        .child(tr_str(lang, "有可用更新", "Update available"))
                        .into_any_element(),
                )
            } else {
                None
            };

            div()
                .id(SharedString::from(format!(
                    "openbot-builtin-row-{}",
                    def.id
                )))
                .cursor_pointer()
                .w_full()
                .min_h(px(56.0))
                .px(px(16.0))
                .py(px(10.0))
                .when(idx > 0, |el| el.border_t_1().border_color(border_hairline))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.open_builtin_provider_detail(&pid_click);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w(px(28.0))
                                .h(px(28.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(is_off, |el| el.opacity(0.45))
                                .child(render_provider_icon(def.icon_key, 20.0, text_pri, true)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(14.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if is_off {
                                                    text_muted
                                                } else {
                                                    text_pri
                                                })
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(def.display_name),
                                        )
                                        .when(def.id == "opencode", |row| {
                                            row.child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded(px(5.0))
                                                    .bg(bg_active)
                                                    .text_size(px(10.0))
                                                    .text_color(text_sec)
                                                    .child(tr_str(lang, "外部订阅", "External")),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(text_muted)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(summary),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .when_some(status_badge, |row, b| row.child(b))
                        .when(
                            !is_off
                                && !self.is_builtin_connected(def)
                                && builtin_id_to_primary_integration_id(def.id).is_some()
                                && def.supports_oauth_accounts,
                            |row| {
                                let connect_int_id = builtin_id_to_primary_integration_id(def.id)
                                    .unwrap_or(def.id)
                                    .to_string();
                                let pid_quick = def.id.to_string();
                                let kind_hint_quick = def.subscription_kind_hint.map(str::to_string);
                                row.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "openbot-builtin-quick-connect-{}",
                                            def.id
                                        )))
                                        .cursor_pointer()
                                        .h(px(26.0))
                                        .px(px(9.0))
                                        .rounded(px(6.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if !this.should_force_local_oauth_for_builtin(
                                                    &pid_quick,
                                                ) && this.connect_integrations_client.is_some()
                                                {
                                                    this.open_connect_modal(
                                                        Some(connect_int_id.clone()),
                                                        cx,
                                                    );
                                                    return;
                                                }
                                                this.trigger_reauthenticate_provider(
                                                    &pid_quick,
                                                    kind_hint_quick.as_deref(),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "连接", "Connect")),
                                )
                            },
                        )
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::ChevronRight,
                            14.0,
                            text_muted,
                        )),
                )
        };

        let build_custom_nav_row = |idx: usize, cx: &mut Context<Self>| {
            let names: Vec<String> = custom_endpoints
                .iter()
                .map(|p| {
                    if p.name.trim().is_empty() {
                        p.provider_id.clone()
                    } else {
                        p.name.trim().to_string()
                    }
                })
                .collect();
            let summary = if names.is_empty() {
                tr_str(
                    lang,
                    "通过 API 密钥或本地端点连接 OpenAI / Anthropic / Gemini / Ollama 等",
                    "Connect OpenAI / Anthropic / Gemini API keys or local Ollama endpoints",
                )
                .to_string()
            } else {
                names.join("、")
            };
            div()
                .id("openbot-custom-providers-nav-row")
                .cursor_pointer()
                .w_full()
                .min_h(px(56.0))
                .px(px(16.0))
                .py(px(10.0))
                .when(idx > 0, |el| el.border_t_1().border_color(border_hairline))
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.open_custom_providers_page();
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w(px(28.0))
                                .h(px(28.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(render_provider_icon("generic", 19.0, text_sec, false)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .child(custom_label),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(text_muted)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(summary),
                                ),
                        ),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::ChevronRight,
                    14.0,
                    text_muted,
                ))
        };

        let mut connected_card = div()
            .w_full()
            .rounded(px(SETTINGS_CARD_RADIUS_PX))
            .bg(card_bg)
            .border_1()
            .border_color(frame_border)
            .overflow_hidden()
            .flex()
            .flex_col();

        let mut conn_idx = 0usize;
        for def in &connected_builtins {
            connected_card = connected_card.child(build_builtin_row(def, conn_idx, cx));
            conn_idx += 1;
        }
        for (ext_idx, cred) in linked_external_only.iter().enumerate() {
            let int_id_click = cred.integration_id.clone();
            let icon_key = provider_icon_key(&cred.integration_id);
            let is_fp = is_first_party_integration(&cred.integration_id);
            let sub_text = format!(
                "{} · {}{}",
                cred.integration_id,
                cred.value_kind,
                cred.email
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|e| format!(" · {e}"))
                    .unwrap_or_default()
            );
            connected_card = connected_card.child(
                div()
                    .id(SharedString::from(format!(
                        "openbot-linked-ext-cred-{ext_idx}"
                    )))
                    .cursor_pointer()
                    .w_full()
                    .min_h(px(56.0))
                    .px(px(16.0))
                    .py(px(10.0))
                    .when(conn_idx > 0, |el| {
                        el.border_t_1().border_color(border_hairline)
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.open_connect_modal_on_tab(
                                Some(int_id_click.clone()),
                                ConnectModalTab::Accounts,
                                cx,
                            );
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(render_provider_icon(icon_key, 19.0, text_pri, true)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(14.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(text_pri)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(cred.label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded(px(5.0))
                                                    .bg(bg_active)
                                                    .text_size(px(10.0))
                                                    .text_color(text_sec)
                                                    .child(if is_fp {
                                                        tr_str(lang, "官方订阅", "First-Party")
                                                    } else {
                                                        tr_str(lang, "外部账号", "External")
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(text_muted)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(sub_text),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when(cred.active, |row| {
                                row.child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.16))
                                        .text_size(px(10.5))
                                        .text_color(rgb(0x10B981))
                                        .child(tr_str(lang, "已激活", "Active")),
                                )
                            })
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::ChevronRight,
                                14.0,
                                text_muted,
                            )),
                    ),
            );
            conn_idx += 1;
        }
        if custom_in_connected {
            connected_card = connected_card.child(build_custom_nav_row(conn_idx, cx));
            conn_idx += 1;
        }
        if conn_idx == 0 {
            connected_card = connected_card.child(
                div()
                    .px(px(16.0))
                    .py(px(16.0))
                    .text_size(px(13.0))
                    .text_color(text_muted)
                    .child(if q.is_empty() {
                        tr_str(
                            lang,
                            "暂无已连接的外部账号或服务商，点击上方「+ 连接服务商」或从下方选择连接。",
                            "No linked external accounts or providers yet. Click '+ Connect Provider' above or pick one below.",
                        )
                    } else {
                        tr_str(lang, "已连接中无匹配的服务商", "No matching connected providers")
                    }),
            );
        }

        // 3. Other External Providers Section (`其他外部服务商`)
        let mut others_card = div()
            .w_full()
            .rounded(px(SETTINGS_CARD_RADIUS_PX))
            .bg(card_bg)
            .border_1()
            .border_color(frame_border)
            .overflow_hidden()
            .flex()
            .flex_col();

        let mut other_idx = 0usize;
        for def in &other_builtins {
            others_card = others_card.child(build_builtin_row(def, other_idx, cx));
            other_idx += 1;
        }
        if custom_in_other {
            others_card = others_card.child(build_custom_nav_row(other_idx, cx));
            other_idx += 1;
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(fabushi_hero_card)
            .child(default_provider_card)
            .child(self.render_oauth_cloud_boundary_card(pal, lang, cx))
            .when_some(active_reauth_banner, |col, b| col.child(b))
            .child(connected_toolbar)
            .child(connected_card)
            .when(other_idx > 0, |col| {
                col.child(
                    div()
                        .w_full()
                        .pt(px(6.0))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_sec)
                        .child(tr_str(lang, "其他外部服务商", "Other External Providers")),
                )
                .child(others_card)
            })
            .into_any_element()
    }

    /// Renders the Phase 2 Local OAuth Credential Boundary & Cloud Hosting selector card.
    fn render_oauth_cloud_boundary_card(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_dark = pal.mode.is_dark();
        let card_bg = Self::openbot_card_bg(pal);
        let bg_control = ob.bg_control();
        let bg_control_hover = ob.bg_control_hover();
        let frame_border = ob.border_hairline();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();
        let active_bg =
            TdesktopThemePalette::rgba_with_alpha(pal.accent, if is_dark { 0.22 } else { 0.14 });
        let active_border =
            TdesktopThemePalette::rgba_with_alpha(pal.accent, if is_dark { 0.50 } else { 0.36 });

        let allow_sync = self.allow_cloud_oauth_sync;
        let active_mode = if !allow_sync
            && self.cloud_hosting_credential_mode == CloudHostingCredentialMode::ExplicitOAuthOptIn
        {
            CloudHostingCredentialMode::PlatformGateway
        } else {
            self.cloud_hosting_credential_mode
        };

        let mut mode_options: Vec<(CloudHostingCredentialMode, &'static str, &'static str)> = vec![
            (
                CloudHostingCredentialMode::PlatformGateway,
                "Fabushi 云端计费网关（推荐）",
                "Fabushi Cloud Gateway (Recommended)",
            ),
            (
                CloudHostingCredentialMode::CustomApiKey,
                "使用我配置的云端 API Key",
                "Use my Cloud API Key",
            ),
        ];
        if allow_sync {
            mode_options.push((
                CloudHostingCredentialMode::ExplicitOAuthOptIn,
                "使用已显式同步的 OAuth",
                "Use Explicitly Synced OAuth",
            ));
        }

        let mode_row = div()
            .id("settings-ai-cloud-credential-mode-group")
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .children(mode_options.into_iter().map(|(mode_val, zh_lbl, en_lbl)| {
                let is_sel = active_mode == mode_val;
                let id_str = match mode_val {
                    CloudHostingCredentialMode::PlatformGateway => {
                        "settings-ai-cloud-cred-platform-gateway"
                    }
                    CloudHostingCredentialMode::CustomApiKey => "settings-ai-cloud-cred-custom-key",
                    CloudHostingCredentialMode::ExplicitOAuthOptIn => {
                        "settings-ai-cloud-cred-oauth-optin"
                    }
                };
                div()
                    .id(id_str)
                    .cursor_pointer()
                    .px(px(11.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(if is_sel { active_bg } else { bg_control })
                    .border_1()
                    .border_color(if is_sel { active_border } else { frame_border })
                    .hover(move |s| {
                        s.bg(if is_sel {
                            active_bg
                        } else {
                            bg_control_hover
                        })
                    })
                    .text_size(px(12.0))
                    .font_weight(if is_sel {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_sel { text_pri } else { text_sec })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.cloud_hosting_credential_mode = mode_val;
                            this.pending_event = Some(
                                SettingsAiProvidersEvent::SetCloudHostingCredentialMode(mode_val),
                            );
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, zh_lbl, en_lbl))
            }));

        div()
            .id("settings-ai-oauth-boundary-card")
            .w_full()
            .px(px(16.0))
            .py(px(14.0))
            .rounded(px(SETTINGS_CARD_RADIUS_PX))
            .bg(card_bg)
            .border_1()
            .border_color(frame_border)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(text_pri)
                                    .child(tr_str(
                                        lang,
                                        "本机 OAuth 凭证边界与云端托管",
                                        "Local OAuth Boundary & Cloud Hosting",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(text_muted)
                                    .child(tr_str(
                                        lang,
                                        "默认关闭：本机 ChatGPT / Codex OAuth 凭证仅留存本机供本地 Fabushi 执行，保护账号隐私并防止云端机房 IP 触发风控。",
                                        "Default OFF: Local ChatGPT / Codex OAuth stays strictly on this machine for local Fabushi execution to protect privacy and avoid datacenter IP risk-control.",
                                    )),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(frame_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_pri)
                                    .child(tr_str(
                                        lang,
                                        "允许将本机 ChatGPT / Codex OAuth 同步至云端",
                                        "Allow syncing local ChatGPT / Codex OAuth to cloud",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(if allow_sync {
                                        rgb(if is_dark { 0xFCD34D } else { 0xB45309 })
                                    } else {
                                        text_muted
                                    })
                                    .child(if allow_sync {
                                        tr_str(
                                            lang,
                                            "已显式开启：云端请求将携带授权头；如仅需本机执行建议关闭。",
                                            "Explicitly enabled: cloud requests will include opt-in consent header; keep OFF for local-only safety.",
                                        )
                                    } else {
                                        tr_str(
                                            lang,
                                            "已隔离（仅本机）：桌面连接与刷新均不会向云端上传本机 OAuth。",
                                            "Isolated (Local-only): desktop sign-in and refresh never upload local OAuth to the cloud.",
                                        )
                                    }),
                            ),
                    )
                    .child(Self::render_openbot_switch(
                        "settings-ai-allow-cloud-oauth-sync-switch",
                        allow_sync,
                        pal,
                        |this, _| {
                            let next = !this.allow_cloud_oauth_sync;
                            this.allow_cloud_oauth_sync = next;
                            if !next
                                && this.cloud_hosting_credential_mode
                                    == CloudHostingCredentialMode::ExplicitOAuthOptIn
                            {
                                this.cloud_hosting_credential_mode =
                                    CloudHostingCredentialMode::PlatformGateway;
                            }
                            this.pending_event =
                                Some(SettingsAiProvidersEvent::SetAllowCloudOAuthSync(next));
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .w_full()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(frame_border)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_sec)
                            .child(tr_str(
                                lang,
                                "云端托管 / 移动端回退凭证模式",
                                "Cloud Hosting & Mobile Fallback Credential Mode",
                            )),
                    )
                    .child(mode_row),
            )
            .into_any_element()
    }

    /// Screen 2 — 1:1 OpenBot Built-in Provider Detail (`服务商 > ChatGPT`, `服务商 > Grok`, etc.).
    fn render_openbot_builtin_provider_detail(
        &self,
        builtin_id: &str,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(def) = builtin_provider_def(builtin_id) else {
            return self.render_openbot_providers_list(pal, lang, cx);
        };
        let is_zh = lang.starts_with("zh");
        let ob = pal.openbot_palette();
        let card_bg = Self::openbot_card_bg(pal);
        let bg_control = ob.bg_control();
        let bg_control_hover = ob.bg_control_hover();
        let hover_bg = ob.hover();
        let border_hairline = ob.border_hairline();
        let border_strong = ob.border_strong_hairline();
        let frame_border = ob.frame_card_border();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();
        let openbot_blue = rgb(0x007CF7);
        let openbot_blue_hover = rgb(0x168BFF);
        let danger_bg = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12);
        let danger_border = TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.36);

        let probe = self.builtin_runtime_probe(def);
        let accounts = self.builtin_accounts_for(def.id);
        let linked_creds = self.connect_credentials_for_builtin(def.id);
        let primary_integration_id = builtin_id_to_primary_integration_id(def.id);
        let supports_native_connect =
            primary_integration_id.is_some() && def.supports_oauth_accounts;
        let is_enabled = self.provider_prefs.is_enabled(def.id);
        let has_api_key = self.provider_prefs.has_api_key(def.id);
        let is_connected = self.is_builtin_connected(def);
        let runtime_missing =
            def.requires_download && !probe.is_ready() && !is_connected && !supports_native_connect;
        let is_default = self.effective_default_choice_id().as_deref() == Some(def.id);
        let is_reauthing = self
            .reauth_provider_id
            .as_deref()
            .is_some_and(|r| canonical_builtin_provider_id(r) == Some(def.id));
        let is_downloading = matches!(
            probe.phase,
            RuntimeInstallPhase::Downloading
                | RuntimeInstallPhase::Verifying
                | RuntimeInstallPhase::Installing
        );

        let (dot_color, status_text): (Rgba, String) = if !is_enabled {
            (text_muted, tr_str(lang, "已关闭", "Off").to_string())
        } else if is_downloading {
            let lbl = if probe.phase == RuntimeInstallPhase::Downloading {
                if is_zh {
                    format!("下载中 {}%", probe.progress_percent)
                } else {
                    format!("Downloading {}%", probe.progress_percent)
                }
            } else {
                tr_str(lang, "正在安装", "Installing").to_string()
            };
            (openbot_blue, lbl)
        } else if probe.phase == RuntimeInstallPhase::Failed {
            (
                rgb(pal.danger),
                tr_str(lang, "下载失败", "Download failed").to_string(),
            )
        } else if is_reauthing {
            (
                openbot_blue,
                tr_str(lang, "连接中", "Connecting").to_string(),
            )
        } else if is_connected {
            (
                ob.success(),
                tr_str(lang, "已连接", "Connected").to_string(),
            )
        } else if runtime_missing {
            (
                text_muted,
                tr_str(lang, "未下载", "Not downloaded").to_string(),
            )
        } else {
            (
                text_muted,
                tr_str(lang, "未连接", "Not connected").to_string(),
            )
        };

        let header_sub = if is_default {
            tr_str(lang, "新助手的默认选项", "Default for new agents").to_string()
        } else if let Some(ref ver) = probe.installed_version {
            format!("{} · v{}", def.cli_name, ver)
        } else {
            tr_str(lang, def.description_zh, def.description_en).to_string()
        };

        // Detail Header (matches OpenBot `DetailHeader`)
        let detail_header = div()
            .w_full()
            .py(px(6.0))
            .flex()
            .items_center()
            .gap(px(14.0))
            .child(
                div()
                    .w(px(44.0))
                    .h(px(44.0))
                    .rounded(px(11.0))
                    .bg(card_bg)
                    .border_1()
                    .border_color(frame_border)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_provider_icon(def.icon_key, 24.0, text_pri, true)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(18.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(text_pri)
                                    .child(def.display_name),
                            )
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(bg_control)
                                    .border_1()
                                    .border_color(border_hairline)
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(dot_color))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(text_sec)
                                            .child(status_text),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(text_muted)
                            .child(header_sub),
                    ),
            );

        let mut col = div().flex().flex_col().gap(px(14.0)).child(detail_header);

        // 1. Sign-in / Download Card OR Accounts Card
        if is_enabled {
            if runtime_missing {
                let pid_dl = def.id.to_string();
                let pid_cancel = def.id.to_string();
                let size_txt = format_runtime_size_mb(probe.download_bytes);
                let dl_desc = if let Some(ref err) = probe.error {
                    err.clone()
                } else if is_downloading {
                    if probe.phase == RuntimeInstallPhase::Downloading {
                        if is_zh {
                            format!("正在下载 {}… {}%", def.cli_name, probe.progress_percent)
                        } else {
                            format!("Downloading {}… {}%", def.cli_name, probe.progress_percent)
                        }
                    } else {
                        tr_str(
                            lang,
                            "正在校验 SHA-256 并安装运行时…",
                            "Verifying SHA-256 & installing…",
                        )
                        .to_string()
                    }
                } else if !size_txt.is_empty() {
                    if is_zh {
                        format!(
                            "需要下载 {} 运行时（约 {}）才能连接使用。",
                            def.cli_name, size_txt
                        )
                    } else {
                        format!(
                            "Download {} runtime (~{}) to connect.",
                            def.cli_name, size_txt
                        )
                    }
                } else if is_zh {
                    format!("需要下载 {} 运行时才能连接使用。", def.cli_name)
                } else {
                    format!("Download {} runtime to connect.", def.cli_name)
                };

                let mut sign_in_card = div()
                    .w_full()
                    .px(px(16.0))
                    .py(px(14.0))
                    .rounded(px(SETTINGS_CARD_RADIUS_PX))
                    .bg(card_bg)
                    .border_1()
                    .border_color(frame_border)
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(text_pri)
                                            .child(if is_downloading {
                                                tr_str(lang, "正在下载运行时", "Downloading runtime")
                                            } else if probe.phase == RuntimeInstallPhase::Failed {
                                                tr_str(lang, "下载失败", "Download failed")
                                            } else {
                                                tr_str(lang, "未下载", "Not downloaded")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(if probe.error.is_some() {
                                                rgb(pal.danger)
                                            } else {
                                                text_muted
                                            })
                                            .child(dl_desc),
                                    ),
                            )
                            .child(if is_downloading {
                                div()
                                    .id("openbot-runtime-cancel-dl-btn")
                                    .cursor_pointer()
                                    .h(px(32.0))
                                    .px(px(14.0))
                                    .rounded(px(8.0))
                                    .bg(bg_control)
                                    .border_1()
                                    .border_color(border_strong)
                                    .hover(move |s| s.bg(bg_control_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_pri)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.pending_event = Some(
                                                SettingsAiProvidersEvent::CancelProviderRuntimeDownload {
                                                    provider_id: pid_cancel.clone(),
                                                },
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "取消", "Cancel"))
                            } else {
                                div()
                                    .id("openbot-runtime-download-btn")
                                    .cursor_pointer()
                                    .h(px(32.0))
                                    .px(px(14.0))
                                    .rounded(px(8.0))
                                    .bg(openbot_blue)
                                    .hover(move |s| s.bg(openbot_blue_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.pending_event = Some(
                                                SettingsAiProvidersEvent::DownloadProviderRuntime {
                                                    provider_id: pid_dl.clone(),
                                                },
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(if probe.phase == RuntimeInstallPhase::Failed {
                                        tr_str(lang, "重试", "Retry")
                                    } else {
                                        tr_str(lang, "下载", "Download")
                                    })
                            }),
                    );

                if is_downloading {
                    let frac = (probe.progress_percent as f32 / 100.0).clamp(0.04, 1.0);
                    sign_in_card = sign_in_card.child(
                        div()
                            .w_full()
                            .h(px(4.0))
                            .rounded_full()
                            .bg(bg_control)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .rounded_full()
                                    .bg(openbot_blue),
                            ),
                    );
                }

                col = col
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_sec)
                            .child(tr_str(lang, "登录", "Sign in")),
                    )
                    .child(sign_in_card);
            } else if !accounts.is_empty() || !linked_creds.is_empty() {
                // Connected Accounts Card (`账号` — local + server-linked accounts + `+ 添加账号`)
                let count = accounts.len() + linked_creds.len();
                let pid_add = def.id.to_string();
                let int_id_for_connect = primary_integration_id.map(str::to_string);
                let mut accts_card = div()
                    .w_full()
                    .rounded(px(SETTINGS_CARD_RADIUS_PX))
                    .bg(card_bg)
                    .border_1()
                    .border_color(frame_border)
                    .overflow_hidden()
                    .flex()
                    .flex_col();

                for (idx, acct) in accounts.iter().enumerate() {
                    let acct_id_act = acct.id.clone();
                    let acct_id_ref = acct.id.clone();
                    let acct_id_reauth = acct.id.clone();
                    let acct_id_remove = acct.id.clone();
                    let pid_remove = def.id.to_string();
                    let acct_kind = acct.kind.clone();
                    let is_removable = acct.is_removable_isolated_account();
                    let title = acct
                        .display_email()
                        .map(str::to_string)
                        .or_else(|| {
                            let lbl =
                                crate::views::app_shell::strip_legacy_gateway_brand(&acct.label);
                            (!lbl.is_empty()).then_some(lbl)
                        })
                        .or_else(|| {
                            acct.account_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| def.display_name.to_string());
                    let sub_lbl = acct
                        .plan
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            tr_str(lang, "在这台电脑上可用", "Available on this computer")
                                .to_string()
                        });
                    let is_act = acct.active;
                    let is_ref = self.refreshing_provider_ids.contains(&acct.id);

                    accts_card = accts_card.child(
                        div()
                            .id(SharedString::from(format!("openbot-acct-row-{idx}")))
                            .w_full()
                            .min_h(px(54.0))
                            .px(px(16.0))
                            .py(px(10.0))
                            .when(idx > 0, |el| el.border_t_1().border_color(border_hairline))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(text_pri)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(title),
                                            )
                                            .when(is_act, |r| {
                                                r.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.5))
                                                        .rounded(px(5.0))
                                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                                            pal.success, 0.14,
                                                        ))
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ob.success())
                                                        .child(tr_str(lang, "当前", "Active")),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(text_muted)
                                            .child(sub_lbl),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(!is_act, |row| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "openbot-acct-activate-{idx}"
                                                )))
                                                .cursor_pointer()
                                                .h(px(28.0))
                                                .px(px(10.0))
                                                .rounded(px(7.0))
                                                .bg(openbot_blue)
                                                .hover(move |s| s.bg(openbot_blue_hover))
                                                .flex()
                                                .items_center()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.activate_subscription_action(
                                                            &acct_id_act,
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "设为当前", "Use")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "openbot-acct-refresh-{idx}"
                                            )))
                                            .cursor_pointer()
                                            .h(px(28.0))
                                            .px(px(9.0))
                                            .rounded(px(7.0))
                                            .bg(bg_control)
                                            .border_1()
                                            .border_color(border_strong)
                                            .hover(move |s| s.bg(bg_control_hover))
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.5))
                                            .text_color(text_sec)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.trigger_refresh_and_activate(
                                                        &acct_id_ref,
                                                        None,
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(if is_ref {
                                                tr_str(lang, "刷新中…", "Refreshing…")
                                            } else {
                                                tr_str(lang, "刷新", "Refresh")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "openbot-acct-reauth-{idx}"
                                            )))
                                            .cursor_pointer()
                                            .h(px(28.0))
                                            .px(px(9.0))
                                            .rounded(px(7.0))
                                            .bg(bg_control)
                                            .border_1()
                                            .border_color(border_strong)
                                            .hover(move |s| s.bg(bg_control_hover))
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.5))
                                            .text_color(text_sec)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener({
                                                    let int_opt = int_id_for_connect.clone();
                                                    let pid_relogin = def.id.to_string();
                                                    move |this, _, _, cx| {
                                                        if !this
                                                            .should_force_local_oauth_for_builtin(
                                                                &pid_relogin,
                                                            )
                                                            && this
                                                                .connect_integrations_client
                                                                .is_some()
                                                        {
                                                            if let Some(ref int_id) = int_opt {
                                                                this.open_connect_modal(
                                                                    Some(int_id.clone()),
                                                                    cx,
                                                                );
                                                                return;
                                                            }
                                                        }
                                                        this.trigger_reauthenticate_provider(
                                                            &acct_id_reauth,
                                                            Some(&acct_kind),
                                                        );
                                                        cx.notify();
                                                    }
                                                }),
                                            )
                                            .child(tr_str(lang, "重新登录", "Re-login")),
                                    )
                                    .when(is_removable, |row| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "openbot-acct-remove-{idx}"
                                                )))
                                                .cursor_pointer()
                                                .h(px(28.0))
                                                .px(px(9.0))
                                                .rounded(px(7.0))
                                                .bg(danger_bg)
                                                .border_1()
                                                .border_color(danger_border)
                                                .flex()
                                                .items_center()
                                                .text_size(px(11.5))
                                                .text_color(rgb(pal.danger))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.pending_event = Some(
                                                            SettingsAiProvidersEvent::RemoveProviderAccount {
                                                                provider_id: pid_remove.clone(),
                                                                account_id: acct_id_remove.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "移除", "Remove")),
                                        )
                                    }),
                            ),
                    );
                }

                // Server-linked credentials from `/api/v1/credentials` (ConnectProviderModal)
                for (c_idx, cred) in linked_creds.iter().enumerate() {
                    let row_idx = accounts.len() + c_idx;
                    let int_id_manage = cred.integration_id.clone();
                    let cred_title = cred
                        .email
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| cred.label.clone());
                    let cred_sub = format!("{} · {}", cred.integration_id, cred.value_kind);
                    let is_act = cred.active;
                    accts_card = accts_card.child(
                        div()
                            .id(SharedString::from(format!(
                                "openbot-linked-cred-row-{c_idx}"
                            )))
                            .w_full()
                            .min_h(px(54.0))
                            .px(px(16.0))
                            .py(px(10.0))
                            .when(row_idx > 0, |el| {
                                el.border_t_1().border_color(border_hairline)
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(text_pri)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(cred_title),
                                            )
                                            .when(is_act, |r| {
                                                r.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.5))
                                                        .rounded(px(5.0))
                                                        .bg(TdesktopThemePalette::rgba_with_alpha(
                                                            pal.success,
                                                            0.14,
                                                        ))
                                                        .text_size(px(10.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(ob.success())
                                                        .child(tr_str(lang, "当前", "Active")),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(text_muted)
                                            .child(cred_sub),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "openbot-linked-cred-manage-{c_idx}"
                                    )))
                                    .cursor_pointer()
                                    .h(px(28.0))
                                    .px(px(10.0))
                                    .rounded(px(7.0))
                                    .bg(bg_control)
                                    .border_1()
                                    .border_color(border_strong)
                                    .hover(move |s| s.bg(bg_control_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .text_color(text_pri)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_connect_modal_on_tab(
                                                Some(int_id_manage.clone()),
                                                ConnectModalTab::Accounts,
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(tr_str(lang, "管理账号", "Manage")),
                            ),
                    );
                }

                if is_reauthing {
                    let reauth_msg = self.reauth_status_message.clone().unwrap_or_else(|| {
                        tr_str(
                            lang,
                            "正在浏览器中完成登录，请稍候…",
                            "Completing sign-in in your browser…",
                        )
                        .to_string()
                    });
                    accts_card = accts_card.child(
                        div()
                            .id("openbot-acct-reauth-progress-row")
                            .w_full()
                            .min_h(px(44.0))
                            .px(px(16.0))
                            .py(px(9.0))
                            .border_t_1()
                            .border_color(border_hairline)
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x007CF7, 0.08))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded_full()
                                            .bg(openbot_blue)
                                            .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(text_pri)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(reauth_msg),
                                    ),
                            ),
                    );
                }

                col = col
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(text_sec)
                                            .child(tr_str(lang, "账号", "Accounts")),
                                    )
                                    .child(div().text_size(px(12.0)).text_color(text_muted).child(
                                        if is_zh {
                                            format!("{count} / 20，每个助手使用一个账号。")
                                        } else {
                                            format!("{count} / 20. Each agent uses one account.")
                                        },
                                    )),
                            )
                            .when(is_reauthing, |row| {
                                row.child(
                                    div()
                                        .id("openbot-cancel-add-account-btn")
                                        .cursor_pointer()
                                        .h(px(30.0))
                                        .px(px(11.0))
                                        .rounded(px(8.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.trigger_cancel_reauthenticate();
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "取消登录", "Cancel sign-in")),
                                )
                            })
                            .when(
                                !is_reauthing && def.supports_oauth_accounts && count < 20,
                                |row| {
                                    let int_opt = int_id_for_connect.clone();
                                    row.child(
                                        div()
                                            .id("openbot-add-provider-account-btn")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(11.0))
                                            .rounded(px(8.0))
                                            .bg(bg_control)
                                            .border_1()
                                            .border_color(border_strong)
                                            .hover(move |s| s.bg(bg_control_hover))
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(text_pri)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    if !this.should_force_local_oauth_for_builtin(&pid_add)
                                                        && this.connect_integrations_client.is_some()
                                                    {
                                                        if let Some(ref int_id) = int_opt {
                                                            this.open_connect_modal(
                                                                Some(int_id.clone()),
                                                                cx,
                                                            );
                                                            return;
                                                        }
                                                    }
                                                    this.pending_event = Some(
                                                        SettingsAiProvidersEvent::AddProviderAccount {
                                                            provider_id: pid_add.clone(),
                                                        },
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "+ 添加账号", "+ Add account")),
                                    )
                                },
                            ),
                    )
                    .child(accts_card);
            } else if def.supports_oauth_accounts {
                // Not connected yet -> `登录` card with blue `连接` button routing locally for personal OAuth unless cloud sync opted in
                let pid_conn = def.id.to_string();
                let int_opt = primary_integration_id.map(str::to_string);
                let kind_hint = def.subscription_kind_hint.map(str::to_string);
                col = col
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_sec)
                            .child(tr_str(lang, "登录", "Sign in")),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(16.0))
                            .py(px(14.0))
                            .rounded(px(SETTINGS_CARD_RADIUS_PX))
                            .bg(card_bg)
                            .border_1()
                            .border_color(frame_border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(text_pri)
                                            .child(if is_reauthing {
                                                tr_str(lang, "正在连接…", "Connecting…")
                                            } else {
                                                tr_str(lang, "未连接", "Not connected")
                                            }),
                                    )
                                    .child(div().text_size(px(12.5)).text_color(text_muted).child(
                                        tr_str(lang, def.description_zh, def.description_en),
                                    )),
                            )
                            .child(if is_reauthing {
                                div()
                                    .id("openbot-builtin-cancel-connect-btn")
                                    .cursor_pointer()
                                    .h(px(32.0))
                                    .px(px(14.0))
                                    .rounded(px(8.0))
                                    .bg(bg_control)
                                    .border_1()
                                    .border_color(border_strong)
                                    .hover(move |s| s.bg(bg_control_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_pri)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.trigger_cancel_reauthenticate();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "取消", "Cancel"))
                            } else {
                                div()
                                    .id("openbot-builtin-connect-btn")
                                    .cursor_pointer()
                                    .h(px(32.0))
                                    .px(px(14.0))
                                    .rounded(px(8.0))
                                    .bg(openbot_blue)
                                    .hover(move |s| s.bg(openbot_blue_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if !this.should_force_local_oauth_for_builtin(&pid_conn) {
                                                if let Some(ref int_id) = int_opt {
                                                    if this.connect_integrations_client.is_some() {
                                                        this.open_connect_modal(
                                                            Some(int_id.clone()),
                                                            cx,
                                                        );
                                                        return;
                                                    }
                                                }
                                            }
                                            this.trigger_reauthenticate_provider(
                                                &pid_conn,
                                                kind_hint.as_deref(),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "连接", "Connect"))
                            }),
                    );
            }
        }

        // 2. API Key Section (`API 密钥`) — shown when enabled & runtime ready & provider supports API key
        if is_enabled && !runtime_missing && def.supports_api_key {
            let pid_rm = def.id.to_string();
            let key_console = def.key_console_url;
            let mut key_card = div()
                .w_full()
                .px(px(16.0))
                .py(px(14.0))
                .rounded(px(SETTINGS_CARD_RADIUS_PX))
                .bg(card_bg)
                .border_1()
                .border_color(frame_border)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .child(if has_api_key {
                                            tr_str(lang, "API 密钥已配置", "API key saved")
                                        } else {
                                            tr_str(lang, "无密钥", "No key")
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(text_muted)
                                        .child(tr_str(
                                            lang,
                                            "仅保存在本机，不会同步到云端。",
                                            "Stored locally on this machine only — never synced to cloud.",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .when(has_api_key, |row| {
                                    row.child(
                                        div()
                                            .id("openbot-builtin-rm-key-btn")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(10.0))
                                            .rounded(px(8.0))
                                            .bg(bg_control)
                                            .border_1()
                                            .border_color(border_strong)
                                            .hover(move |s| s.bg(bg_control_hover))
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .text_color(rgb(pal.danger))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.provider_prefs
                                                        .provider_api_keys
                                                        .remove(&pid_rm);
                                                    this.pending_event = Some(
                                                        SettingsAiProvidersEvent::RemoveBuiltInProviderApiKey {
                                                            provider_id: pid_rm.clone(),
                                                        },
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "移除", "Remove")),
                                    )
                                })
                                .child(
                                    div()
                                        .id("openbot-builtin-edit-key-btn")
                                        .cursor_pointer()
                                        .h(px(30.0))
                                        .px(px(12.0))
                                        .rounded(px(8.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.ensure_ime_controller(cx);
                                                this.builtin_api_key_editor_open =
                                                    !this.builtin_api_key_editor_open;
                                                if this.builtin_api_key_editor_open {
                                                    this.active_field =
                                                        AiProviderField::BuiltInApiKey;
                                                } else {
                                                    this.builtin_api_key_draft.clear();
                                                    this.active_field = AiProviderField::None;
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(if has_api_key {
                                            tr_str(lang, "更换密钥", "Replace key")
                                        } else {
                                            tr_str(lang, "添加密钥", "Add key")
                                        }),
                                ),
                        ),
                );

            if self.builtin_api_key_editor_open {
                key_card = key_card
                    .child(self.render_input_field(
                        "openbot-builtin-api-key-input",
                        AiProviderField::BuiltInApiKey,
                        "API Key",
                        &self.builtin_api_key_draft,
                        "sk-...",
                        true,
                        pal,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("openbot-builtin-save-key-btn")
                                    .cursor_pointer()
                                    .h(px(30.0))
                                    .px(px(14.0))
                                    .rounded(px(8.0))
                                    .bg(openbot_blue)
                                    .hover(move |s| s.bg(openbot_blue_hover))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.submit_builtin_api_key();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "保存密钥", "Save key")),
                            )
                            .when_some(key_console, |row, url| {
                                let url_str = url.to_string();
                                row.child(
                                    div()
                                        .id("openbot-builtin-key-console-btn")
                                        .cursor_pointer()
                                        .h(px(30.0))
                                        .px(px(10.0))
                                        .rounded(px(8.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(text_sec)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::OpenExternalUrl(
                                                        url_str.clone(),
                                                    ),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "获取密钥", "Get key")),
                                )
                            }),
                    );
            }

            col = col
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_sec)
                        .child(tr_str(lang, "API 密钥", "API key")),
                )
                .child(key_card);
        }

        // 3. Runtime Section (`运行时` — Version / Update / Restart)
        if is_enabled && def.requires_download && probe.is_ready() {
            let pid_upd = def.id.to_string();
            let pid_restart = def.id.to_string();
            let ver_line = match (
                &probe.installed_version,
                &probe.available_version,
                probe.has_update,
            ) {
                (Some(cur), Some(avail), true) => {
                    if is_zh {
                        format!("v{cur} · 有 v{avail} 可用")
                    } else {
                        format!("v{cur} · v{avail} available")
                    }
                }
                (Some(cur), _, _) => format!("v{cur}"),
                (None, _, _) => tr_str(lang, "已就绪", "Ready").to_string(),
            };
            let runtime_card = div()
                .w_full()
                .rounded(px(SETTINGS_CARD_RADIUS_PX))
                .bg(card_bg)
                .border_1()
                .border_color(frame_border)
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .min_h(px(52.0))
                        .px(px(16.0))
                        .py(px(10.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .child(tr_str(lang, "版本", "Version")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(text_muted)
                                        .child(ver_line),
                                ),
                        )
                        .child(if probe.has_update {
                            div()
                                .id("openbot-runtime-update-btn")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(12.0))
                                .rounded(px(8.0))
                                .bg(openbot_blue)
                                .hover(move |s| s.bg(openbot_blue_hover))
                                .flex()
                                .items_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_event =
                                            Some(SettingsAiProvidersEvent::UpdateProviderRuntime {
                                                provider_id: pid_upd.clone(),
                                            });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "更新", "Update"))
                        } else {
                            div()
                                .id("openbot-runtime-check-btn")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(12.0))
                                .rounded(px(8.0))
                                .bg(bg_control)
                                .border_1()
                                .border_color(border_strong)
                                .hover(move |s| s.bg(bg_control_hover))
                                .flex()
                                .items_center()
                                .text_size(px(12.0))
                                .text_color(text_sec)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_event =
                                            Some(SettingsAiProvidersEvent::ProbeProviderRuntimes);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "检查更新", "Check updates"))
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .min_h(px(52.0))
                        .px(px(16.0))
                        .py(px(10.0))
                        .border_t_1()
                        .border_color(border_hairline)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .child(tr_str(lang, "重启", "Restart")),
                                )
                                .child(div().text_size(px(12.0)).text_color(text_muted).child(
                                    if is_zh {
                                        format!("重启 {} 运行时并重新检测连接状态", def.cli_name)
                                    } else {
                                        format!(
                                            "Restart {} runtime and re-probe status",
                                            def.cli_name
                                        )
                                    },
                                )),
                        )
                        .child(
                            div()
                                .id("openbot-runtime-restart-btn")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(12.0))
                                .rounded(px(8.0))
                                .bg(bg_control)
                                .border_1()
                                .border_color(border_strong)
                                .hover(move |s| s.bg(bg_control_hover))
                                .flex()
                                .items_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_pri)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_event = Some(
                                            SettingsAiProvidersEvent::RestartProviderRuntime {
                                                provider_id: pid_restart.clone(),
                                            },
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "重启", "Restart")),
                        ),
                );

            col = col
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_sec)
                        .child(tr_str(lang, "运行时", "Runtime")),
                )
                .child(runtime_card);
        }

        // 4. Models Section (`模型` — search + blue visibility toggle switches matching OpenBot `image_3.png`)
        let all_models = self.builtin_models_for(def);
        if is_enabled && !runtime_missing && !all_models.is_empty() {
            let total_models = all_models.len();
            let shown_models = all_models
                .iter()
                .filter(|m| self.model_visibility.is_model_visible(def.id, m))
                .count();
            let all_hidden = shown_models == 0;
            let mq = self.provider_model_search.trim().to_ascii_lowercase();
            let filtered_models: Vec<String> = all_models
                .iter()
                .filter(|m| {
                    mq.is_empty()
                        || m.to_ascii_lowercase().contains(&mq)
                        || format_model_display_label(m)
                            .to_ascii_lowercase()
                            .contains(&mq)
                })
                .cloned()
                .collect();

            let pid_reset = def.id.to_string();
            let pid_toggle_all = def.id.to_string();
            let all_models_for_toggle = all_models.clone();
            let first_acct_for_fetch = accounts.first().map(|a| a.id.clone());

            let model_search_focused = self.active_field == AiProviderField::ProviderModelSearch;
            let model_search_preedit = if model_search_focused {
                self.ime_controller
                    .as_ref()
                    .and_then(|c| c.read(cx).ime_preedit.clone())
            } else {
                None
            };

            let mut models_card = div()
                .w_full()
                .rounded(px(SETTINGS_CARD_RADIUS_PX))
                .bg(card_bg)
                .border_1()
                .border_color(frame_border)
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .px(px(14.0))
                        .py(px(10.0))
                        .border_b_1()
                        .border_color(border_hairline)
                        .child(
                            div()
                                .id("openbot-provider-model-search-input")
                                .cursor_text()
                                .w_full()
                                .h(px(32.0))
                                .px(px(10.0))
                                .rounded(px(8.0))
                                .bg(bg_control)
                                .border_1()
                                .border_color(if model_search_focused {
                                    ob.accent()
                                } else {
                                    border_hairline
                                })
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        crate::components::ui::notify_caret_activity();
                                        this.ensure_ime_controller(cx);
                                        this.active_field = AiProviderField::ProviderModelSearch;
                                        cx.notify();
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Search,
                                    13.0,
                                    if model_search_focused {
                                        ob.accent()
                                    } else {
                                        text_muted
                                    },
                                ))
                                .child(div().flex_1().min_w(px(0.0)).overflow_hidden().child(
                                    crate::components::ui::render_unified_single_line_input(
                                        &self.provider_model_search,
                                        model_search_preedit.as_deref(),
                                        tr_str(lang, "搜索模型", "Search models"),
                                        model_search_focused,
                                        false,
                                        false,
                                        12.5,
                                        crate::components::ui::ImeAnchorKey::SettingsField,
                                        &pal,
                                    ),
                                ))
                                .when(!self.provider_model_search.is_empty(), |box_el| {
                                    box_el.child(
                                        div()
                                            .id("openbot-provider-model-search-clear")
                                            .cursor_pointer()
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .rounded_full()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.0))
                                            .text_color(text_muted)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    crate::components::ui::notify_caret_activity();
                                                    this.provider_model_search.clear();
                                                    this.set_ime_preedit(None, cx);
                                                    this.active_field =
                                                        AiProviderField::ProviderModelSearch;
                                                    cx.notify();
                                                }),
                                            )
                                            .child("×"),
                                    )
                                }),
                        ),
                );

            for (idx, mid) in filtered_models.iter().enumerate() {
                let is_vis = self.model_visibility.is_model_visible(def.id, mid);
                let display = format_model_display_label(mid);
                let pid_sw = def.id.to_string();
                let mid_sw = mid.clone();
                models_card = models_card.child(
                    div()
                        .id(SharedString::from(format!("openbot-model-vis-row-{idx}")))
                        .w_full()
                        .min_h(px(48.0))
                        .px(px(16.0))
                        .py(px(8.0))
                        .when(idx > 0, |el| el.border_t_1().border_color(border_hairline))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if is_vis {
                                                    text_pri
                                                } else {
                                                    text_muted
                                                })
                                                .child(display.clone()),
                                        )
                                        .when(idx == 0 && mq.is_empty(), |r| {
                                            r.child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded(px(5.0))
                                                    .bg(ob.bg_control_active())
                                                    .text_size(px(10.5))
                                                    .text_color(text_muted)
                                                    .child(tr_str(lang, "默认", "Default")),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(text_muted)
                                        .child(mid.clone()),
                                ),
                        )
                        .child(Self::render_openbot_switch(
                            SharedString::from(format!("openbot-model-sw-{idx}")),
                            is_vis,
                            pal,
                            move |this, _| {
                                let next = !is_vis;
                                this.model_visibility
                                    .set_model_visible(&pid_sw, &mid_sw, next);
                                this.pending_event =
                                    Some(SettingsAiProvidersEvent::SetProviderModelVisible {
                                        provider_id: pid_sw.clone(),
                                        model_id: mid_sw.clone(),
                                        visible: next,
                                    });
                            },
                            cx,
                        )),
                );
            }

            if filtered_models.is_empty() {
                models_card = models_card.child(
                    div()
                        .px(px(16.0))
                        .py(px(16.0))
                        .text_size(px(12.5))
                        .text_color(text_muted)
                        .child(tr_str(lang, "没有匹配的模型", "No matching models")),
                );
            }

            col = col
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_sec)
                                        .child(tr_str(lang, "模型", "Models")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(text_muted)
                                        .child(if is_zh {
                                            format!("{total_models} 个模型中有 {shown_models} 个显示在模型选择器中。")
                                        } else {
                                            format!("{shown_models} of {total_models} models shown in the model picker.")
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .when_some(first_acct_for_fetch, |row, sid| {
                                    row.child(
                                        div()
                                            .id("openbot-models-fetch-live-btn")
                                            .cursor_pointer()
                                            .h(px(28.0))
                                            .px(px(10.0))
                                            .rounded(px(7.0))
                                            .bg(bg_control)
                                            .border_1()
                                            .border_color(border_strong)
                                            .hover(move |s| s.bg(bg_control_hover))
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.5))
                                            .text_color(text_sec)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.loading = true;
                                                    this.pending_event = Some(
                                                        SettingsAiProvidersEvent::FetchSubscriptionModels(
                                                            sid.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "同步模型", "Fetch models")),
                                    )
                                })
                                .child(
                                    div()
                                        .id("openbot-models-reset-btn")
                                        .cursor_pointer()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .text_color(text_sec)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.model_visibility.reset_provider(&pid_reset);
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::ResetProviderModelsVisibility {
                                                        provider_id: pid_reset.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "重置", "Reset")),
                                )
                                .child(
                                    div()
                                        .id("openbot-models-toggle-all-btn")
                                        .cursor_pointer()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .text_color(text_sec)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                let make_visible = all_hidden;
                                                if make_visible {
                                                    this.model_visibility
                                                        .show_all(&pid_toggle_all);
                                                } else {
                                                    this.model_visibility.hide_all(
                                                        &pid_toggle_all,
                                                        &all_models_for_toggle,
                                                    );
                                                }
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::SetAllProviderModelsVisible {
                                                        provider_id: pid_toggle_all.clone(),
                                                        model_ids: all_models_for_toggle.clone(),
                                                        visible: make_visible,
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(if all_hidden {
                                            tr_str(lang, "全部显示", "Show all")
                                        } else {
                                            tr_str(lang, "全部隐藏", "Hide all")
                                        }),
                                ),
                        ),
                )
                .child(models_card);
        }

        // 5. Usage / Enable Section (`使用` — Set default + Use toggle)
        let pid_def = def.id.to_string();
        let pid_en = def.id.to_string();
        let mut usage_card = div()
            .w_full()
            .rounded(px(SETTINGS_CARD_RADIUS_PX))
            .bg(card_bg)
            .border_1()
            .border_color(frame_border)
            .overflow_hidden()
            .flex()
            .flex_col();

        if is_connected {
            usage_card = usage_card.child(
                div()
                    .w_full()
                    .min_h(px(52.0))
                    .px(px(16.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(border_hairline)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(text_pri)
                                    .child(tr_str(lang, "设为默认", "Default provider")),
                            )
                            .child(div().text_size(px(12.0)).text_color(text_muted).child(
                                if is_zh {
                                    format!("新助手默认使用 {}。", def.display_name)
                                } else {
                                    format!("New agents use {} by default.", def.display_name)
                                },
                            )),
                    )
                    .child(if is_default {
                        div()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.success, 0.14))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.success())
                            .child(tr_str(lang, "当前默认", "Default"))
                            .into_any_element()
                    } else {
                        div()
                            .id("openbot-builtin-set-default-btn")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(bg_control)
                            .border_1()
                            .border_color(border_strong)
                            .hover(move |s| s.bg(bg_control_hover))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_pri)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.provider_prefs.default_provider = pid_def.clone();
                                    this.pending_event =
                                        Some(SettingsAiProvidersEvent::SetDefaultBuiltInProvider {
                                            provider_id: pid_def.clone(),
                                        });
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "设为默认", "Set as default"))
                            .into_any_element()
                    }),
            );
        }

        usage_card = usage_card.child(
            div()
                .w_full()
                .min_h(px(52.0))
                .px(px(16.0))
                .py(px(10.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_pri)
                                .child(if is_zh {
                                    format!("使用 {}", def.display_name)
                                } else {
                                    format!("Use {}", def.display_name)
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(text_muted)
                                .child(tr_str(
                                    lang,
                                    "关闭后将从模型选择器中隐藏该服务商。",
                                    "Turn off to hide this provider from model pickers.",
                                )),
                        ),
                )
                .child(Self::render_openbot_switch(
                    "openbot-builtin-enabled-sw",
                    is_enabled,
                    pal,
                    move |this, _| {
                        let next = !is_enabled;
                        this.provider_prefs.set_enabled(&pid_en, next);
                        this.pending_event =
                            Some(SettingsAiProvidersEvent::SetBuiltInProviderEnabled {
                                provider_id: pid_en.clone(),
                                enabled: next,
                            });
                    },
                    cx,
                )),
        );

        col = col
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_sec)
                    .child(tr_str(lang, "使用", "Use")),
            )
            .child(usage_card);

        // 6. Danger Zone (`删除运行时`) — shown whenever our app downloaded a managed copy
        if probe.is_managed_copy {
            let pid_rm_rt = def.id.to_string();
            let size_label = format_runtime_size_mb(probe.managed_size_bytes);
            col = col.child(
                div()
                    .w_full()
                    .mt(px(4.0))
                    .px(px(16.0))
                    .py(px(14.0))
                    .rounded(px(SETTINGS_CARD_RADIUS_PX))
                    .bg(danger_bg)
                    .border_1()
                    .border_color(danger_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.danger))
                                    .child(tr_str(lang, "删除运行时", "Delete runtime")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(text_sec)
                                    .child(if !size_label.is_empty() {
                                        if is_zh {
                                            format!("移除已下载的 {} 副本（约 {}），释放本地磁盘空间。", def.cli_name, size_label)
                                        } else {
                                            format!("Remove downloaded {} runtime (~{}) to free disk space.", def.cli_name, size_label)
                                        }
                                    } else if is_zh {
                                        format!("移除已下载的 {} 本地运行时副本。", def.cli_name)
                                    } else {
                                        format!("Remove the downloaded {} runtime copy.", def.cli_name)
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("openbot-runtime-delete-btn")
                            .cursor_pointer()
                            .h(px(30.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(bg_control)
                            .border_1()
                            .border_color(danger_border)
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.danger))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.pending_event = Some(
                                        SettingsAiProvidersEvent::RemoveProviderRuntime {
                                            provider_id: pid_rm_rt.clone(),
                                        },
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "删除运行时", "Delete")),
                    ),
            );
        }

        col.into_any_element()
    }

    /// Screen 3 — 1:1 OpenBot Custom Providers (`服务商 > 自定义服务商`) managing all API-key
    /// and OpenAI/Anthropic/Gemini-compatible / local Ollama / LM Studio endpoints.
    fn render_openbot_custom_providers_page(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let card_bg = Self::openbot_card_bg(pal);
        let bg_control = ob.bg_control();
        let bg_control_hover = ob.bg_control_hover();
        let bg_active = ob.bg_control_active();
        let hover_bg = ob.hover();
        let border_hairline = ob.border_hairline();
        let border_strong = ob.border_strong_hairline();
        let frame_border = ob.frame_card_border();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();
        let openbot_blue = rgb(0x007CF7);
        let openbot_blue_hover = rgb(0x168BFF);

        let custom_endpoints = self.custom_endpoint_providers();

        let header = div()
            .w_full()
            .py(px(4.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(40.0))
                            .h(px(40.0))
                            .rounded(px(10.0))
                            .bg(card_bg)
                            .border_1()
                            .border_color(frame_border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(render_provider_icon("generic", 20.0, text_pri, false)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(17.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(text_pri)
                                    .child(tr_str(lang, "自定义服务商", "Custom provider")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(text_muted)
                                    .child(tr_str(
                                        lang,
                                        "配置 OpenAI / Anthropic / Gemini 兼容 API 密钥与本地 Ollama / LM Studio 端点。",
                                        "Configure OpenAI / Anthropic / Gemini API-key and local Ollama / LM Studio endpoints.",
                                    )),
                            ),
                    ),
            )
            .child(
                div()
                    .id("openbot-custom-add-endpoint-btn")
                    .cursor_pointer()
                    .h(px(32.0))
                    .px(px(14.0))
                    .rounded(px(8.0))
                    .bg(openbot_blue)
                    .hover(move |s| s.bg(openbot_blue_hover))
                    .flex()
                    .items_center()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.open_new_custom_provider_with_preset(&CUSTOM_API_KEY_PRESETS[0]);
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "+ 添加端点", "+ Add endpoint")),
            );

        let mut list_card = div()
            .w_full()
            .rounded(px(SETTINGS_CARD_RADIUS_PX))
            .bg(card_bg)
            .border_1()
            .border_color(frame_border)
            .overflow_hidden()
            .flex()
            .flex_col();

        if custom_endpoints.is_empty() {
            list_card = list_card.child(
                div()
                    .px(px(16.0))
                    .py(px(18.0))
                    .text_size(px(13.0))
                    .text_color(text_muted)
                    .child(tr_str(
                        lang,
                        "尚未配置任何 API 密钥或自定义端点。点击右上角「+ 添加端点」开始配置。",
                        "No API-key or custom endpoints configured yet. Click + Add endpoint above.",
                    )),
            );
        } else {
            for (idx, prov) in custom_endpoints.iter().enumerate() {
                let prov_edit = prov.clone();
                let pid_probe = prov.provider_id.clone();
                let mdl_probe = opt_non_empty(&prov.default_model);
                let pid_del = prov.provider_id.clone();
                let icon_key = canonical_provider_icon_key(
                    prov.preset_id.as_deref().unwrap_or(&prov.provider_id),
                );
                let title = if prov.name.trim().is_empty() {
                    prov.provider_id.clone()
                } else {
                    prov.name.trim().to_string()
                };
                let key_part = if prov.no_key_required {
                    tr_str(lang, "免 Key", "No key").to_string()
                } else {
                    prov.masked_key
                        .clone()
                        .unwrap_or_else(|| tr_str(lang, "已保存密钥", "Key saved").to_string())
                };
                let url_part = prov
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let sub_line = format!(
                    "{} · {} · {}",
                    format_protocol_label(&prov.api_mode, lang),
                    if prov.default_model.trim().is_empty() {
                        url_part
                    } else {
                        prov.default_model.trim()
                    },
                    key_part
                );

                list_card = list_card.child(
                    div()
                        .id(SharedString::from(format!("openbot-custom-row-{idx}")))
                        .w_full()
                        .min_h(px(58.0))
                        .px(px(16.0))
                        .py(px(10.0))
                        .when(idx > 0, |el| el.border_t_1().border_color(border_hairline))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(12.0))
                                .child(render_provider_icon(icon_key, 20.0, text_pri, true))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .text_size(px(14.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(text_pri)
                                                        .child(title),
                                                )
                                                .when(prov.is_active, |r| {
                                                    r.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.5))
                                                            .rounded(px(5.0))
                                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                                pal.success, 0.14,
                                                            ))
                                                            .text_size(px(10.5))
                                                            .text_color(ob.success())
                                                            .child(tr_str(lang, "当前", "Active")),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(text_muted)
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(sub_line),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("openbot-custom-edit-{idx}")))
                                        .cursor_pointer()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .text_color(text_pri)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.open_provider_editor(&prov_edit);
                                                this.custom_providers_page_open = true;
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "编辑", "Edit")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("openbot-custom-probe-{idx}")))
                                        .cursor_pointer()
                                        .h(px(28.0))
                                        .px(px(9.0))
                                        .rounded(px(7.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .text_color(text_sec)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::ProbeProvider {
                                                        provider_id: pid_probe.clone(),
                                                        model: mdl_probe.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "测试", "Test")),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("openbot-custom-del-{idx}")))
                                        .cursor_pointer()
                                        .h(px(28.0))
                                        .px(px(9.0))
                                        .rounded(px(7.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.danger))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::DeleteProvider(
                                                        pid_del.clone(),
                                                    ),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "删除", "Delete")),
                                ),
                        ),
                );
            }
        }

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header)
            .child(list_card);

        // Inline Custom Endpoint Editor Card (with quick API-key presets + unlocked protocol + live /models fetch)
        if self.editor_open {
            let protocols = [
                "chat_completions",
                "codex_responses",
                "anthropic_messages",
                "gemini_generate_content",
            ];
            let editor_card = div()
                .w_full()
                .p(px(16.0))
                .rounded(px(SETTINGS_CARD_RADIUS_PX))
                .bg(card_bg)
                .border_1()
                .border_color(frame_border)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text_pri)
                                .child(if self.editing_existing_provider_id.is_some() {
                                    tr_str(lang, "编辑自定义服务商", "Edit custom endpoint")
                                } else {
                                    tr_str(lang, "添加自定义服务商 (API Key / 本地)", "Add custom endpoint (API Key / Local)")
                                }),
                        )
                        .child(
                            div()
                                .id("openbot-custom-editor-close-btn")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .hover(move |s| s.bg(hover_bg))
                                .text_size(px(12.0))
                                .text_color(text_muted)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.editor_open = false;
                                        this.editing_existing_provider_id = None;
                                        this.active_field = AiProviderField::None;
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "收起", "Close")),
                        ),
                )
                // Quick API-Key / Local Presets strip
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_muted)
                                .child(tr_str(lang, "快速模板", "Quick presets")),
                        )
                        .child(div().flex().flex_wrap().gap(px(6.0)).children(
                            CUSTOM_API_KEY_PRESETS.iter().enumerate().map(|(pidx, preset)| {
                                let active = self.draft_provider_id == preset.id;
                                let p_copy = *preset;
                                div()
                                    .id(SharedString::from(format!("openbot-custom-preset-{pidx}")))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.5))
                                    .rounded(px(7.0))
                                    .bg(if active { openbot_blue } else { bg_control })
                                    .border_1()
                                    .border_color(if active { openbot_blue } else { border_strong })
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if active { rgb(0xFFFFFF) } else { text_sec })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_new_custom_provider_with_preset(&p_copy);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, preset.label_zh, preset.label_en))
                            }),
                        )),
                )
                // Unlocked Protocol Selector
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_muted)
                                .child(tr_str(lang, "接口协议", "API Protocol")),
                        )
                        .child(div().flex().flex_wrap().gap(px(6.0)).children(
                            protocols.into_iter().enumerate().map(|(idx, proto)| {
                                let active = self.draft_api_mode == proto;
                                let p_str = proto.to_string();
                                div()
                                    .id(SharedString::from(format!("openbot-custom-proto-{idx}")))
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(if active { bg_active } else { bg_control })
                                    .border_1()
                                    .border_color(if active { openbot_blue } else { border_strong })
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if active { text_pri } else { text_sec })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.draft_api_mode = p_str.clone();
                                            cx.notify();
                                        }),
                                    )
                                    .child(format_protocol_label(proto, lang))
                            }),
                        )),
                )
                .child(self.render_input_field(
                    "magpie-field-provider-id",
                    AiProviderField::ProviderId,
                    tr_str(lang, "端点 ID", "Endpoint ID"),
                    &self.draft_provider_id,
                    "deepseek / openai-api / ollama",
                    false,
                    pal,
                    cx,
                ))
                .child(self.render_input_field(
                    "magpie-field-display-name",
                    AiProviderField::DisplayName,
                    tr_str(lang, "名称", "Display Name"),
                    &self.draft_name,
                    "OpenAI API",
                    false,
                    pal,
                    cx,
                ))
                .child(self.render_input_field(
                    "magpie-field-base-url",
                    AiProviderField::BaseUrl,
                    "Base URL",
                    &self.draft_base_url,
                    "https://api.openai.com/v1",
                    false,
                    pal,
                    cx,
                ))
                // Keyless toggle row
                .child(
                    div()
                        .w_full()
                        .py(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(text_sec)
                                .child(tr_str(
                                    lang,
                                    "无需 API 密钥（本地 Ollama / LM Studio）",
                                    "No API key required (local Ollama / LM Studio)",
                                )),
                        )
                        .child(Self::render_openbot_switch(
                            "openbot-custom-no-key-sw",
                            self.draft_no_key,
                            pal,
                            |this, _| {
                                this.draft_no_key = !this.draft_no_key;
                            },
                            cx,
                        )),
                )
                .when(!self.draft_no_key, |el| {
                    let ph = if self.draft_editing_has_key {
                        tr_str(lang, "已保存密钥 · 留空保持不变", "Key saved · leave blank to keep")
                    } else {
                        "sk-..."
                    };
                    el.child(self.render_input_field(
                        "magpie-field-api-key",
                        AiProviderField::ApiKey,
                        "API Key",
                        &self.draft_api_key,
                        ph,
                        true,
                        pal,
                        cx,
                    ))
                })
                // Model input + live Discover Models (`/models`) button
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_end()
                                .gap(px(8.0))
                                .child(div().flex_1().child(self.render_input_field(
                                    "magpie-field-model",
                                    AiProviderField::Model,
                                    tr_str(lang, "默认模型", "Default Model"),
                                    &self.draft_model,
                                    "gpt-5 / deepseek-chat",
                                    false,
                                    pal,
                                    cx,
                                )))
                                .child(
                                    div()
                                        .id("openbot-custom-fetch-models-btn")
                                        .cursor_pointer()
                                        .h(px(36.0))
                                        .px(px(12.0))
                                        .rounded(px(8.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(bg_control_hover))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text_pri)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                if this.draft_base_url.trim().is_empty() {
                                                    this.error_message = Some(
                                                        tr_str(
                                                            &this.language_id,
                                                            "请先填写 Base URL 再获取模型列表",
                                                            "Enter Base URL first to discover models",
                                                        )
                                                        .to_string(),
                                                    );
                                                } else {
                                                    this.discovering_custom_models = true;
                                                    this.error_message = None;
                                                    this.pending_event = Some(
                                                        SettingsAiProvidersEvent::DiscoverCustomEndpointModels {
                                                            base_url: this.draft_base_url.trim().to_string(),
                                                            api_key: this.draft_api_key.trim().to_string(),
                                                            api_mode: this.draft_api_mode.clone(),
                                                        },
                                                    );
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(if self.discovering_custom_models {
                                            tr_str(lang, "获取中…", "Fetching…")
                                        } else {
                                            tr_str(lang, "获取模型", "Fetch models")
                                        }),
                                ),
                        )
                        .when(!self.discovered_custom_models.is_empty(), |box_el| {
                            box_el.child(div().flex().flex_wrap().gap(px(5.0)).children(
                                self.discovered_custom_models
                                    .iter()
                                    .take(24)
                                    .enumerate()
                                    .map(|(midx, mdl)| {
                                        let act = self.draft_model == *mdl;
                                        let m_val = mdl.clone();
                                        div()
                                            .id(SharedString::from(format!(
                                                "openbot-custom-disc-model-{midx}"
                                            )))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.5))
                                            .rounded(px(6.0))
                                            .bg(if act { bg_active } else { bg_control })
                                            .border_1()
                                            .border_color(if act {
                                                openbot_blue
                                            } else {
                                                border_strong
                                            })
                                            .text_size(px(11.0))
                                            .text_color(if act { text_pri } else { text_sec })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.draft_model = m_val.clone();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(mdl.clone())
                                    }),
                            ))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            div()
                                .id("magpie-save-provider-btn")
                                .cursor_pointer()
                                .h(px(34.0))
                                .px(px(16.0))
                                .rounded(px(8.0))
                                .bg(openbot_blue)
                                .hover(move |s| s.bg(openbot_blue_hover))
                                .flex()
                                .items_center()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.submit_provider_form();
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "保存并启用", "Save & Activate")),
                        ),
                );
            col = col.child(editor_card);
        }

        col.into_any_element()
    }

    fn render_provider_editor(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let hover_bg = ob.hover();
        let bg_control = ob.bg_control();
        let bg_active = ob.bg_control_active();
        let border_strong = ob.border_strong_hairline();
        let text_pri = ob.text_primary();
        let text_sec = ob.text_secondary();
        let text_muted = ob.text_muted();
        let cta_bg = ob.surface_light();
        let cta_fg = ob.text_on_light();

        let preset_opt = self.current_preset().cloned();
        let regions = preset_opt
            .as_ref()
            .map(|p| p.regions.clone())
            .unwrap_or_default();
        let protocols = preset_opt
            .as_ref()
            .filter(|p| !p.supported_protocols.is_empty())
            .map(|p| p.supported_protocols.clone())
            .unwrap_or_else(|| {
                vec![
                    "chat_completions".to_string(),
                    "codex_responses".to_string(),
                    "anthropic_messages".to_string(),
                    "gemini_generate_content".to_string(),
                ]
            });
        let suggested_models = preset_opt
            .as_ref()
            .map(|p| {
                Self::resolve_preset_url(
                    p,
                    self.selected_region_id.as_deref(),
                    &self.draft_api_mode,
                )
                .1
            })
            .unwrap_or_default();
        let keys_url = preset_opt.as_ref().and_then(|p| {
            self.selected_region_id
                .as_deref()
                .and_then(|rid| p.regions.iter().find(|r| r.id == rid))
                .and_then(|r| r.keys_url.clone())
                .or_else(|| p.keys_url.clone())
        });
        let note = preset_opt.as_ref().and_then(|p| p.note.clone());
        let key_hint = preset_opt
            .as_ref()
            .and_then(|p| p.key_hint.clone())
            .unwrap_or_else(|| "sk-...".to_string());
        let icon_key = canonical_provider_icon_key(
            self.selected_preset_id
                .as_deref()
                .unwrap_or(&self.draft_provider_id),
        );
        let existing_pid = self.editing_existing_provider_id.clone();
        let existing_prov_opt = existing_pid.as_deref().and_then(|pid| {
            self.state
                .as_ref()
                .and_then(|st| st.providers.iter().find(|p| p.provider_id == pid))
        });
        let existing_unavailable = existing_prov_opt.filter(|p| !p.is_selectable()).map(|p| {
            let recovery = classify_provider_recovery(
                &p.provider_id,
                p.preset_id.as_deref(),
                p.is_subscription,
                p.unavailable_code.as_deref(),
                p.unavailable_reason.as_deref(),
            );
            let reason = p.unavailable_reason.clone().unwrap_or_else(|| {
                tr_str(
                    lang,
                    "凭据校验失败，当前不可用，请更新配置或点击刷新激活。",
                    "Credential check failed. Update configuration or refresh to reactivate.",
                )
                .to_string()
            });
            (p.provider_id.clone(), recovery, reason)
        });

        // OpenBot Subscription Quick-Login strip for major subscription-backed vendors
        let quick_sub_login: Option<(
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            &'static str,
        )> = match icon_key {
            "codex" => Some((
                "codex",
                "codex_chatgpt",
                "已有 ChatGPT Plus / Pro 订阅？",
                "Have a ChatGPT Plus / Pro subscription?",
                "使用浏览器登录 Codex",
                "Sign in with ChatGPT (Codex)",
            )),
            "gemini" => Some((
                "google_vertex",
                "google_vertex",
                "已有 Google Cloud / Vertex AI 授权？",
                "Using Google Cloud / Vertex AI ADC?",
                "浏览器登录 Google Vertex AI",
                "Sign in to Google Vertex AI",
            )),
            "claude" => Some((
                "claude_code",
                "claude_code",
                "已有 Claude Code 订阅？",
                "Have a Claude Code subscription?",
                "登录 Claude Code",
                "Sign in to Claude Code",
            )),
            _ => None,
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("magpie-editor-back-btn")
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(hover_bg))
                            .text_size(px(13.0))
                            .text_color(text_muted)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.close_detail_view();
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "← 服务商", "← Providers")),
                    )
                    .when_some(existing_pid.clone(), |row, pid| {
                        let pid_probe = pid.clone();
                        let pid_del = pid.clone();
                        let model_probe = opt_non_empty(&self.draft_model);
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("magpie-probe-prov-btn")
                                        .cursor_pointer()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(text_pri)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::ProbeProvider {
                                                        provider_id: pid_probe.clone(),
                                                        model: model_probe.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "测试连通", "Probe")),
                                )
                                .when(pid != "local_hermes", |el| {
                                    el.child(
                                        div()
                                            .id("magpie-del-prov-btn")
                                            .cursor_pointer()
                                            .h(px(28.0))
                                            .px(px(10.0))
                                            .rounded(px(7.0))
                                            .bg(bg_control)
                                            .border_1()
                                            .border_color(border_strong)
                                            .hover(move |s| s.bg(hover_bg))
                                            .flex()
                                            .items_center()
                                            .text_size(px(12.0))
                                            .text_color(ob.danger())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.pending_event = Some(
                                                        SettingsAiProvidersEvent::DeleteProvider(
                                                            pid_del.clone(),
                                                        ),
                                                    );
                                                    this.close_detail_view();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "删除", "Delete")),
                                    )
                                }),
                        )
                    }),
            )
            .child(
                settings_card(pal)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .pb(px(4.0))
                            .child(
                                div()
                                    .w(px(32.0))
                                    .h(px(32.0))
                                    .rounded(px(8.0))
                                    .bg(bg_control)
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(render_provider_icon(icon_key, 18.0, text_pri, true)),
                            )
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(text_pri)
                                    .child(if self.draft_name.is_empty() {
                                        self.draft_provider_id.clone()
                                    } else {
                                        self.draft_name.clone()
                                    }),
                            ),
                    )
                    .when_some(existing_unavailable, |el, (pid, recovery, reason)| {
                        let is_refreshing = self.is_provider_refreshing(&pid);
                        let is_reauthing = self.is_provider_reauthing(&pid);
                        let pid_refresh = pid.clone();
                        let pid_reauth = pid.clone();
                        let model_refresh = opt_non_empty(&self.draft_model);
                        let kind_hint = recovery.subscription_kind.map(|k| k.as_str().to_string());
                        let (badge_bg, badge_fg, border_col) = match recovery.tone {
                            UnavailableBadgeTone::Expired => (
                                gpui::hsla(0.09, 0.85, 0.50, 0.14),
                                gpui::rgb(0xF59E0B),
                                gpui::hsla(0.09, 0.85, 0.50, 0.40),
                            ),
                            UnavailableBadgeTone::Network => (
                                gpui::hsla(0.58, 0.72, 0.52, 0.14),
                                gpui::rgb(0x38BDF8),
                                gpui::hsla(0.58, 0.72, 0.52, 0.38),
                            ),
                            _ => (
                                gpui::hsla(0.0, 0.72, 0.50, 0.14),
                                ob.danger(),
                                gpui::hsla(0.0, 0.72, 0.54, 0.42),
                            ),
                        };
                        el.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(9.0))
                                .rounded(px(8.0))
                                .bg(badge_bg)
                                .border_1()
                                .border_color(border_col)
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(bg_control)
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(badge_fg)
                                                .child(tr_str(lang, recovery.badge_zh, recovery.badge_en)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(badge_fg)
                                                .child(tr_str(
                                                    lang,
                                                    "当前服务商不可用，已被禁止选择",
                                                    "Provider unavailable and disabled from selection",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(text_sec)
                                        .child(reason),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .when(recovery.supports_browser_relogin, |row| {
                                            let kh = kind_hint.clone();
                                            let pid_r = pid_reauth.clone();
                                            row.child(
                                                div()
                                                    .id("magpie-editor-reauth-btn")
                                                    .cursor_pointer()
                                                    .h(px(28.0))
                                                    .px(px(11.0))
                                                    .rounded(px(7.0))
                                                    .bg(cta_bg)
                                                    .flex()
                                                    .items_center()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(cta_fg)
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            if is_reauthing {
                                                                this.trigger_cancel_reauthenticate();
                                                            } else {
                                                                this.trigger_reauthenticate_provider(
                                                                    &pid_r,
                                                                    kh.as_deref(),
                                                                );
                                                            }
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(if is_reauthing {
                                                        tr_str(lang, "取消登录", "Cancel Login")
                                                    } else {
                                                        tr_str(lang, "重新登录并激活", "Re-login & Activate")
                                                    }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .id("magpie-editor-refresh-activate-btn")
                                                .cursor_pointer()
                                                .h(px(28.0))
                                                .px(px(11.0))
                                                .rounded(px(7.0))
                                                .bg(bg_control)
                                                .border_1()
                                                .border_color(border_strong)
                                                .hover(move |s| s.bg(hover_bg))
                                                .flex()
                                                .items_center()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(text_pri)
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.trigger_refresh_and_activate(
                                                            &pid_refresh,
                                                            model_refresh.clone(),
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(if is_refreshing {
                                                    tr_str(lang, "正在校验...", "Verifying...")
                                                } else {
                                                    tr_str(lang, "刷新并重新激活", "Refresh & Reactivate")
                                                }),
                                        ),
                                ),
                        )
                    })
                    .when_some(quick_sub_login, |el, (sub_pid, sub_kind, hint_zh, hint_en, btn_zh, btn_en)| {
                        let is_reauthing_sub = self.is_provider_reauthing(sub_pid)
                            || self.reauth_provider_id.as_deref().is_some_and(|r| {
                                r.to_ascii_lowercase().contains(sub_pid)
                            });
                        el.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .bg(bg_control)
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(text_sec)
                                        .child(tr_str(lang, hint_zh, hint_en)),
                                )
                                .child(
                                    div()
                                        .id("magpie-editor-quick-sub-login-btn")
                                        .cursor_pointer()
                                        .h(px(28.0))
                                        .px(px(11.0))
                                        .rounded(px(7.0))
                                        .bg(cta_bg)
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cta_fg)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if is_reauthing_sub {
                                                    this.trigger_cancel_reauthenticate();
                                                } else {
                                                    this.trigger_reauthenticate_provider(
                                                        sub_pid,
                                                        Some(sub_kind),
                                                    );
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(if is_reauthing_sub {
                                            tr_str(lang, "登录中 · 取消", "Signing in · Cancel")
                                        } else {
                                            tr_str(lang, btn_zh, btn_en)
                                        }),
                                ),
                        )
                    })
                    .when_some(note, |el, n| {
                        el.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(text_muted)
                                .child(n),
                        )
                    })
                    .when(!regions.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(text_sec)
                                        .child(tr_str(lang, "区域 / 计费通道", "Region / Plan")),
                                )
                                .child(div().flex().flex_wrap().gap(px(6.0)).children(
                                    regions.into_iter().enumerate().map(|(idx, r)| {
                                        let active =
                                            self.selected_region_id.as_deref() == Some(r.id.as_str());
                                        let rid = r.id.clone();
                                        div()
                                            .id(SharedString::from(format!("magpie-region-pill-{idx}")))
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(7.0))
                                            .bg(if active { cta_bg } else { bg_control })
                                            .border_1()
                                            .border_color(if active { cta_bg } else { border_strong })
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if active { cta_fg } else { text_pri })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.select_region(&rid);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(r.name)
                                    }),
                                )),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(text_sec)
                                    .child(tr_str(lang, "协议格式", "Protocol")),
                            )
                            .child(div().flex().flex_wrap().gap(px(6.0)).children(
                                protocols.into_iter().enumerate().map(|(idx, proto)| {
                                    let active = self.draft_api_mode == proto;
                                    let p_clone = proto.clone();
                                    div()
                                        .id(SharedString::from(format!("magpie-proto-pill-{idx}")))
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .bg(if active { cta_bg } else { bg_control })
                                        .border_1()
                                        .border_color(if active { cta_bg } else { border_strong })
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if active { cta_fg } else { text_pri })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.select_protocol(&p_clone);
                                                cx.notify();
                                            }),
                                        )
                                        .child(proto)
                                }),
                            )),
                    )
                    .child(self.render_input_field(
                        "magpie-field-provider-id",
                        AiProviderField::ProviderId,
                        tr_str(lang, "服务商 ID", "Provider ID"),
                        &self.draft_provider_id,
                        "deepseek",
                        false,
                        pal,
                        cx,
                    ))
                    .child(self.render_input_field(
                        "magpie-field-display-name",
                        AiProviderField::DisplayName,
                        tr_str(lang, "显示名称", "Display Name"),
                        &self.draft_name,
                        "DeepSeek",
                        false,
                        pal,
                        cx,
                    ))
                    .child(self.render_input_field(
                        "magpie-field-base-url",
                        AiProviderField::BaseUrl,
                        "Base URL",
                        &self.draft_base_url,
                        "https://api.deepseek.com/v1",
                        false,
                        pal,
                        cx,
                    ))
                    .when(!suggested_models.is_empty(), |el| {
                        el.child(div().flex().flex_wrap().gap(px(5.0)).children(
                            suggested_models.into_iter().enumerate().map(|(idx, m)| {
                                let active = self.draft_model == m;
                                let m_val = m.clone();
                                div()
                                    .id(SharedString::from(format!("magpie-model-chip-{idx}")))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(if active { bg_active } else { bg_control })
                                    .border_1()
                                    .border_color(if active { text_muted } else { border_strong })
                                    .text_xs()
                                    .text_color(if active { text_pri } else { text_sec })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.draft_model = m_val.clone();
                                            cx.notify();
                                        }),
                                    )
                                    .child(m)
                            }),
                        ))
                    })
                    .child(self.render_input_field(
                        "magpie-field-model",
                        AiProviderField::Model,
                        tr_str(lang, "默认模型", "Default Model"),
                        &self.draft_model,
                        "deepseek-chat",
                        false,
                        pal,
                        cx,
                    ))
                    .when(!self.draft_no_key, |el| {
                        let ph = if self.draft_editing_has_key {
                            tr_str(lang, "已配置 Key · 留空保持不变", "Key saved · leave blank to keep")
                                .to_string()
                        } else {
                            key_hint.clone()
                        };
                        el.child(self.render_input_field(
                            "magpie-field-api-key",
                            AiProviderField::ApiKey,
                            "API Key",
                            &self.draft_api_key,
                            &ph,
                            true,
                            pal,
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .pt(px(6.0))
                            .child(
                                div()
                                    .id("magpie-save-provider-btn")
                                    .cursor_pointer()
                                    .h(px(34.0))
                                    .px(px(16.0))
                                    .rounded(px(8.0))
                                    .bg(cta_bg)
                                    .flex()
                                    .items_center()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cta_fg)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.submit_provider_form();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "保存并启用", "Save & Activate")),
                            )
                            .when_some(keys_url, |row, kurl| {
                                let kurl_open = kurl.clone();
                                row.child(
                                    div()
                                        .id("magpie-open-keys-url-btn")
                                        .cursor_pointer()
                                        .h(px(34.0))
                                        .px(px(12.0))
                                        .rounded(px(8.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.5))
                                        .text_color(text_pri)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_event = Some(
                                                    SettingsAiProvidersEvent::OpenExternalUrl(
                                                        kurl_open.clone(),
                                                    ),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "打开密钥页面", "Open Key Console")),
                                )
                                .child(
                                    div()
                                        .id("magpie-copy-keys-url-btn")
                                        .cursor_pointer()
                                        .h(px(34.0))
                                        .px(px(12.0))
                                        .rounded(px(8.0))
                                        .bg(bg_control)
                                        .border_1()
                                        .border_color(border_strong)
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.5))
                                        .text_color(text_sec)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.pending_event =
                                                    Some(SettingsAiProvidersEvent::CopyText(
                                                        kurl.clone(),
                                                    ));
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "复制链接", "Copy URL")),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_routing_tab(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let strategies = [
            "smart", "order", "rotate", "usage", "pace", "cheapest", "drain",
        ];
        let active_strat = self
            .state
            .as_ref()
            .map(|s| s.routing_strategy.as_str())
            .unwrap_or("smart");
        let groups = self
            .state
            .as_ref()
            .map(|s| s.routing_groups.clone())
            .unwrap_or_default();
        let traces = self
            .state
            .as_ref()
            .map(|s| s.recent_route_traces.clone())
            .unwrap_or_default();

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                settings_card(pal)
                    .child(settings_subsection_title(
                        tr_str(lang, "全局智能路由策略", "Global Routing Strategy"),
                        pal,
                    ))
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(
                        strategies.into_iter().map(|s| {
                            let act = active_strat == s;
                            let strat = s.to_string();
                            Self::pill_btn(
                                "magpie-global-strategy-btn",
                                s,
                                if act { pal.accent } else { pal.input_bg },
                                if act {
                                    pal.active_button_fg
                                } else {
                                    pal.text_primary
                                },
                                move |this, _| {
                                    this.pending_event = Some(
                                        SettingsAiProvidersEvent::SetRoutingStrategy(strat.clone()),
                                    );
                                },
                                cx,
                            )
                        }),
                    )),
            )
            .child(
                settings_card(pal)
                    .child(settings_subsection_title(
                        tr_str(
                            lang,
                            "模型聚合组 (group/<id>)",
                            "Model Routing Groups (group/<id>)",
                        ),
                        pal,
                    ))
                    .children(groups.into_iter().map(|g| {
                        let gid = g.id.clone();
                        let targets = g
                            .members
                            .iter()
                            .map(|m| format!("{}@{}", m.target, m.weight))
                            .collect::<Vec<_>>()
                            .join(", ");
                        div()
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(format!(
                                                "group/{} · {} ({})",
                                                g.id, g.name, g.strategy
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(targets),
                                    ),
                            )
                            .child(Self::pill_btn(
                                "magpie-del-group-btn",
                                tr_str(lang, "删除", "Delete"),
                                pal.card_bg,
                                pal.danger,
                                move |this, _| {
                                    this.pending_event = Some(
                                        SettingsAiProvidersEvent::DeleteRoutingGroup(gid.clone()),
                                    );
                                },
                                cx,
                            ))
                    }))
                    .child(self.render_input_field(
                        "magpie-group-id-input",
                        AiProviderField::GroupId,
                        tr_str(lang, "分组 ID", "Group ID"),
                        &self.group_id_draft,
                        "coding",
                        false,
                        pal,
                        cx,
                    ))
                    .child(self.render_input_field(
                        "magpie-group-name-input",
                        AiProviderField::GroupName,
                        tr_str(lang, "分组名称", "Group Name"),
                        &self.group_name_draft,
                        "Coding Pool",
                        false,
                        pal,
                        cx,
                    ))
                    .child(self.render_input_field(
                        "magpie-group-targets-input",
                        AiProviderField::GroupTargets,
                        tr_str(
                            lang,
                            "成员目标 (逗号分隔)",
                            "Targets (comma-separated, optional @weight)",
                        ),
                        &self.group_targets_draft,
                        "deepseek/deepseek-chat@2, openai/gpt-4o-mini@1",
                        false,
                        pal,
                        cx,
                    ))
                    .child(
                        div().flex().flex_wrap().gap(px(6.0)).children(
                            ["smart", "order", "rotate", "cheapest"]
                                .into_iter()
                                .map(|s| {
                                    let act = self.group_strategy_draft == s;
                                    let val = s.to_string();
                                    Self::pill_btn(
                                        "magpie-group-strat-btn",
                                        s,
                                        if act { pal.accent } else { pal.input_bg },
                                        if act {
                                            pal.active_button_fg
                                        } else {
                                            pal.text_primary
                                        },
                                        move |this, _| this.group_strategy_draft = val.clone(),
                                        cx,
                                    )
                                }),
                        ),
                    )
                    .child(self.render_input_field(
                        "magpie-group-fast-input",
                        AiProviderField::GroupFastModel,
                        tr_str(lang, "快速意图模型 (可选)", "Fast Intent Model (optional)"),
                        &self.group_fast_model_draft,
                        "deepseek/deepseek-chat",
                        false,
                        pal,
                        cx,
                    ))
                    .child(self.render_input_field(
                        "magpie-group-deep-input",
                        AiProviderField::GroupDeepModel,
                        tr_str(lang, "深度推理模型 (可选)", "Deep Intent Model (optional)"),
                        &self.group_deep_model_draft,
                        "anthropic/claude-sonnet-4-6",
                        false,
                        pal,
                        cx,
                    ))
                    .child(Self::pill_btn(
                        "magpie-save-group-btn",
                        tr_str(lang, "保存路由组", "Save Routing Group"),
                        pal.accent,
                        pal.active_button_fg,
                        |this, _| {
                            this.submit_group_form();
                        },
                        cx,
                    )),
            )
            .child(
                settings_card(pal)
                    .child(settings_subsection_title(
                        tr_str(lang, "最近路由决策轨迹", "Recent Route Decision Traces"),
                        pal,
                    ))
                    .when(traces.is_empty(), |el| {
                        el.child(settings_empty_state(
                            IconName::TerminalMcp,
                            tr_str(lang, "暂无路由记录", "No route traces recorded yet"),
                            pal,
                        ))
                    })
                    .children(traces.into_iter().rev().take(6).map(|tr| {
                        div()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(format!(
                                "{} -> {}/{} [{}] ({}) · mask={}",
                                tr.requested_model,
                                tr.resolved_provider_id,
                                tr.resolved_model,
                                tr.strategy,
                                tr.reason,
                                tr.masking_hits
                            ))
                    })),
            )
            .into_any_element()
    }

    fn render_privacy_import_tab(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                settings_card(pal)
                    .child(settings_subsection_title(
                        tr_str(
                            lang,
                            "请求隐私脱敏 (MaskingEngine)",
                            "Prompt Privacy Masking",
                        ),
                        pal,
                    ))
                    .child(settings_toggle_row(
                        IconName::Lock,
                        tr_str(
                            lang,
                            "启用请求敏感信息自动脱敏",
                            "Enable Automatic Prompt Masking",
                        ),
                        Some(tr_str(
                            lang,
                            "外发给上游 LLM 前替换密钥、JWT、邮箱与银行卡并在回包恢复",
                            "Masks secrets/PII before upstream calls and unmasks responses locally",
                        )),
                        self.masking_draft.enabled,
                        pal,
                        |this| this.masking_draft.enabled = !this.masking_draft.enabled,
                        cx,
                    ))
                    .child(settings_toggle_row(
                        IconName::Lock,
                        tr_str(
                            lang,
                            "脱敏 API Key / Bearer / PEM",
                            "Mask Secrets (API Keys / JWT / PEM)",
                        ),
                        None,
                        self.masking_draft.mask_secrets,
                        pal,
                        |this| this.masking_draft.mask_secrets = !this.masking_draft.mask_secrets,
                        cx,
                    ))
                    .child(settings_toggle_row(
                        IconName::ContactsUsers,
                        tr_str(
                            lang,
                            "脱敏个人邮箱与银行卡",
                            "Mask Personal Info (Emails & Luhn Cards)",
                        ),
                        None,
                        self.masking_draft.mask_personal,
                        pal,
                        |this| this.masking_draft.mask_personal = !this.masking_draft.mask_personal,
                        cx,
                    ))
                    .child(div().flex().items_center().gap(px(6.0)).children(
                        ["mask", "warn", "block"].into_iter().map(|act| {
                            let is_sel = self.masking_draft.default_action == act;
                            let val = act.to_string();
                            Self::pill_btn(
                                "magpie-mask-action-btn",
                                act,
                                if is_sel { pal.accent } else { pal.input_bg },
                                if is_sel {
                                    pal.active_button_fg
                                } else {
                                    pal.text_primary
                                },
                                move |this, _| this.masking_draft.default_action = val.clone(),
                                cx,
                            )
                        }),
                    ))
                    .child(self.render_input_field(
                        "magpie-mask-custom-words",
                        AiProviderField::MaskCustomWords,
                        tr_str(
                            lang,
                            "自定义脱敏词 (逗号分隔)",
                            "Custom Words (comma-separated)",
                        ),
                        &self.mask_custom_words_draft,
                        "INTERNAL_CODENAME, ACME_CORP",
                        false,
                        pal,
                        cx,
                    ))
                    .child(self.render_input_field(
                        "magpie-mask-allow-list",
                        AiProviderField::MaskAllowList,
                        tr_str(
                            lang,
                            "白名单豁免 (逗号分隔)",
                            "Allow List (comma-separated)",
                        ),
                        &self.mask_allow_list_draft,
                        "support@example.com",
                        false,
                        pal,
                        cx,
                    ))
                    .child(Self::pill_btn(
                        "magpie-save-masking-btn",
                        tr_str(lang, "保存脱敏规则", "Save Masking Settings"),
                        pal.accent,
                        pal.active_button_fg,
                        |this, _| this.submit_masking_form(),
                        cx,
                    ))
                    .child(self.render_input_field(
                        "magpie-mask-preview-input",
                        AiProviderField::MaskPreviewText,
                        tr_str(lang, "脱敏效果实时试测", "Test Masking Preview"),
                        &self.mask_preview_draft,
                        "My key is sk-live-secret1234567890",
                        false,
                        pal,
                        cx,
                    ))
                    .child(Self::pill_btn(
                        "magpie-run-mask-preview-btn",
                        tr_str(lang, "预览脱敏结果", "Preview Masking"),
                        pal.input_bg,
                        pal.accent,
                        |this, _| {
                            let mut cfg = this.masking_draft.clone();
                            cfg.enabled = true;
                            cfg.custom_words = split_csv(&this.mask_custom_words_draft);
                            cfg.allow_list = split_csv(&this.mask_allow_list_draft);
                            this.pending_event = Some(SettingsAiProvidersEvent::PreviewMasking(
                                MagpieMaskingPreviewRequest {
                                    text: this.mask_preview_draft.clone(),
                                    config: Some(cfg),
                                },
                            ));
                        },
                        cx,
                    ))
                    .when_some(self.masking_preview_result.clone(), |el, res| {
                        el.child(
                            div()
                                .p(px(8.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .text_xs()
                                .text_color(rgb(pal.text_primary))
                                .child(format!(
                                    "hits={} blocked={} => {}",
                                    res.hit_count, res.blocked, res.masked_text
                                )),
                        )
                    }),
            )
            .child(
                settings_card(pal)
                    .child(settings_subsection_title(
                        tr_str(
                            lang,
                            "一键导入配置 (.env / 导入链接)",
                            "Import Config (.env / Import Link)",
                        ),
                        pal,
                    ))
                    .child(self.render_input_field(
                        "magpie-import-raw-input",
                        AiProviderField::ImportText,
                        tr_str(
                            lang,
                            "粘贴 .env 密钥或兼容导入链接",
                            "Paste .env keys or import link",
                        ),
                        &self.import_raw_draft,
                        "DEEPSEEK_API_KEY=sk-... / OPENAI_API_KEY=sk-...",
                        false,
                        pal,
                        cx,
                    ))
                    .child(Self::pill_btn(
                        "magpie-import-submit-btn",
                        tr_str(lang, "立即导入并激活", "Import & Activate"),
                        pal.accent,
                        pal.active_button_fg,
                        |this, _| {
                            if !this.import_raw_draft.trim().is_empty() {
                                this.pending_event = Some(SettingsAiProvidersEvent::ImportConfig(
                                    MagpieImportRequest {
                                        raw: this.import_raw_draft.clone(),
                                        activate: this.import_activate,
                                    },
                                ));
                            }
                        },
                        cx,
                    )),
            )
            .into_any_element()
    }
}

#[allow(dead_code)]
fn subs_is_empty(st: Option<&MagpieStateDto>) -> bool {
    st.is_none_or(|s| s.subscriptions.is_empty())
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_ime_controller(cx);
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();

        let text_pri = ob.text_primary();
        let text_muted = ob.text_muted();
        let hover_bg = ob.hover();

        let has_banners = self.error_message.is_some()
            || self.status_message.is_some()
            || self.probe_result.is_some();

        let detail_title: Option<String> = if self.tab != AiProvidersTab::Overview {
            None
        } else if self.custom_providers_page_open {
            Some(tr_str(&lang, "自定义服务商", "Custom provider").to_string())
        } else if let Some(ref bid) = self.selected_builtin_provider_id {
            Some(
                builtin_provider_def(bid)
                    .map(|d| d.display_name.to_string())
                    .unwrap_or_else(|| bid.clone()),
            )
        } else {
            None
        };

        let header = if let Some(sub_title) = detail_title {
            div()
                .w_full()
                .pb(px(2.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("openbot-providers-breadcrumb-root")
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(2.0))
                        .ml(px(-6.0))
                        .rounded(px(6.0))
                        .hover(move |s| s.bg(hover_bg))
                        .text_size(px(22.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_muted)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.close_detail_view();
                                cx.notify();
                            }),
                        )
                        .child(tr_str(&lang, "服务商", "Providers")),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::ChevronRight,
                    16.0,
                    text_muted,
                ))
                .child(
                    div()
                        .text_size(px(22.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(text_pri)
                        .child(sub_title),
                )
        } else {
            let acct_count = self.connect_credentials.len();
            div()
                .w_full()
                .pb(px(2.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(24.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(text_pri)
                        .child(tr_str(&lang, "服务商", "Providers")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("settings-ai-multi-account-btn")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(10.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_strong_hairline())
                                .flex()
                                .items_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_pri)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_connect_modal_on_tab(
                                            None,
                                            ConnectModalTab::Accounts,
                                            cx,
                                        );
                                    }),
                                )
                                .child(if lang.starts_with("zh") {
                                    format!("多账号 ({acct_count})")
                                } else {
                                    format!("Accounts ({acct_count})")
                                }),
                        )
                        .child(
                            div()
                                .id("settings-ai-connect-provider-btn")
                                .cursor_pointer()
                                .h(px(30.0))
                                .px(px(12.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .flex()
                                .items_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_connect_modal(None, cx);
                                    }),
                                )
                                .child(tr_str(&lang, "+ 连接服务商", "+ Connect Provider")),
                        ),
                )
        };

        let content = settings_container(pal)
            .child(header)
            .when(has_banners, |col| {
                col.child(self.render_status_banners(pal, &lang, cx))
            })
            .child(match self.tab {
                AiProvidersTab::Overview => self.render_overview_tab(pal, &lang, cx),
                AiProvidersTab::Routing => self.render_routing_tab(pal, &lang, cx),
                AiProvidersTab::PrivacyImport => self.render_privacy_import_tab(pal, &lang, cx),
            });

        let modal_overlay = if self.connect_modal_open {
            self.connect_modal.clone()
        } else {
            None
        };

        div()
            .relative()
            .size_full()
            .child(content)
            .when_some(modal_overlay, |root, modal| root.child(modal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::TdesktopThemeMode;
    use gpui_telegram_client::net::hermes_client::MagpiePresetRegionDto;

    fn sample_state() -> MagpieStateDto {
        MagpieStateDto {
            presets: vec![
                MagpiePresetDto {
                    id: "deepseek".to_string(),
                    name: "DeepSeek".to_string(),
                    kind: "vendor".to_string(),
                    chat_url: Some("https://api.deepseek.com/v1".to_string()),
                    default_protocol: "chat_completions".to_string(),
                    supported_protocols: vec![
                        "chat_completions".to_string(),
                        "anthropic_messages".to_string(),
                    ],
                    anthropic_url: Some("https://api.deepseek.com/anthropic".to_string()),
                    default_model: "deepseek-chat".to_string(),
                    suggested_models: vec![
                        "deepseek-chat".to_string(),
                        "deepseek-reasoner".to_string(),
                    ],
                    no_key: false,
                    ..Default::default()
                },
                MagpiePresetDto {
                    id: "zhipu".to_string(),
                    name: "Zhipu GLM".to_string(),
                    kind: "vendor".to_string(),
                    default_protocol: "chat_completions".to_string(),
                    default_model: "glm-5".to_string(),
                    regions: vec![
                        MagpiePresetRegionDto {
                            id: "payg".to_string(),
                            name: "Pay as you go".to_string(),
                            chat_url: Some("https://open.bigmodel.cn/api/paas/v4".to_string()),
                            models: vec!["glm-5".to_string()],
                            ..Default::default()
                        },
                        MagpiePresetRegionDto {
                            id: "coding".to_string(),
                            name: "Coding Plan".to_string(),
                            chat_url: Some(
                                "https://open.bigmodel.cn/api/coding/paas/v4".to_string(),
                            ),
                            models: vec!["glm-5-code".to_string()],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                MagpiePresetDto {
                    id: "ollama".to_string(),
                    name: "Ollama".to_string(),
                    kind: "local".to_string(),
                    chat_url: Some("http://127.0.0.1:11434/v1".to_string()),
                    default_protocol: "chat_completions".to_string(),
                    default_model: "qwen2.5-coder".to_string(),
                    no_key: true,
                    ..Default::default()
                },
            ],
            needs_provider_selection: true,
            routing_strategy: "smart".to_string(),
            ..Default::default()
        }
    }

    #[std::prelude::v1::test]
    fn preset_selection_region_protocol_and_validation_work() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");
        view.sync_state(sample_state());

        view.open_preset_editor("deepseek");
        assert!(view.editor_open);
        assert_eq!(view.draft_provider_id, "deepseek");
        assert_eq!(view.draft_base_url, "https://api.deepseek.com/v1");
        // Missing key fails cleanly for non-keyless preset
        assert!(!view.submit_provider_form());
        assert!(view.error_message.is_some());

        view.select_protocol("anthropic_messages");
        assert_eq!(view.draft_base_url, "https://api.deepseek.com/anthropic");

        view.draft_api_key = "sk-ds-test-123".to_string();
        assert!(view.submit_provider_form());
        match view.take_event() {
            Some(SettingsAiProvidersEvent::SaveProvider(req)) => {
                assert_eq!(req.preset_id.as_deref(), Some("deepseek"));
                assert_eq!(req.api_key.as_deref(), Some("sk-ds-test-123"));
                assert!(req.activate);
            }
            other => panic!("expected SaveProvider, got {other:?}"),
        }

        // Region switching updates URL & model
        view.open_preset_editor("zhipu");
        assert_eq!(view.selected_region_id.as_deref(), Some("payg"));
        view.select_region("coding");
        assert_eq!(
            view.draft_base_url,
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );
        assert_eq!(view.draft_model, "glm-5-code");

        // Keyless preset succeeds without API key
        view.open_preset_editor("ollama");
        assert!(view.draft_no_key);
        assert!(view.submit_provider_form());
        match view.take_event() {
            Some(SettingsAiProvidersEvent::SaveProvider(req)) => {
                assert_eq!(req.provider_id.as_deref(), Some("ollama"));
                assert_eq!(req.no_key_required, Some(true));
                assert!(req.api_key.is_none());
            }
            other => panic!("expected keyless SaveProvider, got {other:?}"),
        }
    }

    #[std::prelude::v1::test]
    fn routing_group_and_masking_forms_parse_cleanly() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "en");
        view.sync_state(sample_state());

        view.group_id_draft = "coding".to_string();
        view.group_name_draft = "Code Pool".to_string();
        view.group_targets_draft = "deepseek/deepseek-chat@3, openai/gpt-4o-mini".to_string();
        view.group_fast_model_draft = "deepseek/deepseek-chat".to_string();
        assert!(view.submit_group_form());
        match view.take_event() {
            Some(SettingsAiProvidersEvent::UpsertRoutingGroup(g)) => {
                assert_eq!(g.id, "coding");
                assert_eq!(g.members.len(), 2);
                assert_eq!(g.members[0].weight, 3);
                assert_eq!(g.members[1].weight, 1);
                assert_eq!(
                    g.intent_fast_model.as_deref(),
                    Some("deepseek/deepseek-chat")
                );
            }
            other => panic!("expected UpsertRoutingGroup, got {other:?}"),
        }

        view.masking_draft.enabled = true;
        view.mask_custom_words_draft = "PROJECT_ZEUS, SECRET_TOKEN".to_string();
        view.mask_allow_list_draft = "help@example.com".to_string();
        view.submit_masking_form();
        match view.take_event() {
            Some(SettingsAiProvidersEvent::UpdateMasking(cfg)) => {
                assert!(cfg.enabled);
                assert_eq!(cfg.custom_words, vec!["PROJECT_ZEUS", "SECRET_TOKEN"]);
                assert_eq!(cfg.allow_list, vec!["help@example.com"]);
            }
            other => panic!("expected UpdateMasking, got {other:?}"),
        }
    }

    #[std::prelude::v1::test]
    fn discovered_ai_agents_cards_and_activation_event_work() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");
        let mut st = sample_state();
        st.subscriptions = vec![
            MagpieSubscriptionDto {
                id: "google-vertex".to_string(),
                kind: "google_vertex".to_string(),
                label: "Google Vertex AI (test@vertex.com)".to_string(),
                email: Some("test@vertex.com".to_string()),
                account_id: Some("test-project-123".to_string()),
                plan: Some("vertex_adc".to_string()),
                active: false,
                default_model: Some("gemini-2.5-flash".to_string()),
                ..Default::default()
            },
            MagpieSubscriptionDto {
                id: "codex".to_string(),
                kind: "codex_chatgpt".to_string(),
                label: "Codex / ChatGPT (Plus)".to_string(),
                email: Some("user@openai.com".to_string()),
                account_id: Some("chatgpt-sub-123".to_string()),
                plan: Some("plus".to_string()),
                active: false,
                default_model: Some("gpt-4o".to_string()),
                ..Default::default()
            },
        ];
        view.sync_state(st);

        let subs = view.effective_subscriptions();
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].id, "google-vertex");
        assert_eq!(subs[0].plan.as_deref(), Some("vertex_adc"));
        assert!(subs[0].models.contains(&"gemini-2.5-flash".to_string()));
        assert!(subs[0].models.contains(&"gemini-2.5-pro".to_string()));
        assert!(!subs[0].active);

        // Model selection
        view.select_subscription_model("google-vertex", "gemini-2.5-pro");
        assert_eq!(
            view.selected_subscription_models
                .get("google-vertex")
                .map(String::as_str),
            Some("gemini-2.5-pro")
        );

        // Click activate
        view.activate_subscription_action("google-vertex");
        match view.take_event() {
            Some(SettingsAiProvidersEvent::ActivateSubscription {
                subscription_id,
                model,
            }) => {
                assert_eq!(subscription_id, "google-vertex");
                assert_eq!(model.as_deref(), Some("gemini-2.5-pro"));
            }
            other => panic!("expected ActivateSubscription event, got {other:?}"),
        }

        // Test sync_subscriptions with server DTOs and active state reflection
        // When google-vertex is activated, server state active_provider is updated
        let mut st_act = view.state.clone().unwrap();
        st_act.active_provider = "google-vertex".to_string();
        view.sync_state(st_act);

        let server_subs = vec![
            SubscriptionAccountDto {
                id: "google-vertex".to_string(),
                account_id: Some("test-project-123".to_string()),
                kind: "google_vertex".to_string(),
                label: "Google Vertex AI (ADC)".to_string(),
                plan: Some("vertex_adc".to_string()),
                models: vec!["gemini-2.5-flash".to_string(), "gemini-2.5-pro".to_string()],
                active: true,
                ..Default::default()
            },
            SubscriptionAccountDto {
                id: "codex".to_string(),
                account_id: Some("user@openai.com".to_string()),
                kind: "codex_chatgpt".to_string(),
                label: "Codex / ChatGPT".to_string(),
                plan: Some("plus".to_string()),
                models: vec!["gpt-4o".to_string(), "codex-mini-latest".to_string()],
                active: false,
                ..Default::default()
            },
        ];
        view.sync_subscriptions(server_subs);
        let eff = view.effective_subscriptions();
        assert_eq!(eff.len(), 2);
        assert!(eff[0].active);
        assert!(!eff[1].active);

        // Switch active provider to codex: codex becomes active, google-vertex becomes inactive
        let mut st_codex = view.state.clone().unwrap();
        st_codex.active_provider = "codex".to_string();
        view.sync_state(st_codex);
        let eff_switched = view.effective_subscriptions();
        assert_eq!(eff_switched.len(), 2);
        assert!(!eff_switched[0].active);
        assert!(eff_switched[1].active);
    }

    #[std::prelude::v1::test]
    fn sync_state_reconciles_added_and_removed_subscriptions_while_preserving_server_metadata() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "en");

        let sub_vertex = MagpieSubscriptionDto {
            id: "google_vertex:a".to_string(),
            kind: "google_vertex".to_string(),
            label: "Google Vertex A".to_string(),
            email: Some("a@vertex.internal".to_string()),
            account_id: Some("acct-a".to_string()),
            plan: Some("vertex_adc".to_string()),
            active: true,
            default_model: Some("gemini-2.5-flash".to_string()),
            ..Default::default()
        };
        let sub_codex = MagpieSubscriptionDto {
            id: "codex:b".to_string(),
            kind: "codex_chatgpt".to_string(),
            label: "Codex B".to_string(),
            email: Some("b@example.com".to_string()),
            account_id: Some("acct-b".to_string()),
            plan: Some("plus".to_string()),
            active: false,
            default_model: Some("gpt-4o".to_string()),
            ..Default::default()
        };

        // 1. Initial sync_state + sync_subscriptions with server-enriched metadata
        let mut st1 = sample_state();
        st1.active_provider = "google_vertex:a".to_string();
        st1.subscriptions = vec![sub_vertex.clone()];
        view.sync_state(st1.clone());
        view.sync_subscriptions(vec![SubscriptionAccountDto {
            id: "google_vertex:a".to_string(),
            account_id: Some("acct-a".to_string()),
            kind: "google_vertex".to_string(),
            label: "Server Label Vertex A".to_string(),
            plan: Some("vertex_adc".to_string()),
            models: vec!["gemini-2.5-pro-server-custom".to_string()],
            active: true,
            ..Default::default()
        }]);
        assert_eq!(view.effective_subscriptions().len(), 1);

        // 2. Subsequent sync_state adds codex:b and switches active_provider to codex:b (without sync_subscriptions)
        let mut st2 = sample_state();
        st2.active_provider = "codex:b".to_string();
        st2.subscriptions = vec![sub_vertex.clone(), sub_codex.clone()];
        view.sync_state(st2);

        let eff2 = view.effective_subscriptions();
        assert_eq!(
            eff2.len(),
            2,
            "newly added subscription must appear after sync_state"
        );
        let v_after_add = eff2.iter().find(|s| s.id == "google_vertex:a").unwrap();
        let c_after_add = eff2.iter().find(|s| s.id == "codex:b").unwrap();
        assert_eq!(
            v_after_add.label, "Server Label Vertex A",
            "existing server-fetched metadata must be preserved"
        );
        assert_eq!(
            v_after_add.models,
            vec!["gemini-2.5-pro-server-custom".to_string()]
        );
        assert!(!v_after_add.active);
        assert!(c_after_add.active);

        // 3. Subsequent sync_state removes google_vertex:a
        let mut st3 = sample_state();
        st3.active_provider = "codex:b".to_string();
        st3.subscriptions = vec![sub_codex];
        view.sync_state(st3);

        let eff3 = view.effective_subscriptions();
        assert_eq!(eff3.len(), 1, "removed subscription must be pruned");
        assert_eq!(eff3[0].id, "codex:b");
        assert!(eff3[0].active);

        // 4. Subsequent sync_state clears all subscriptions
        let mut st4 = sample_state();
        st4.active_provider = "local_hermes".to_string();
        st4.subscriptions = Vec::new();
        view.sync_state(st4);

        assert!(
            view.effective_subscriptions().is_empty(),
            "all subscriptions must be pruned when state.subscriptions becomes empty"
        );

        // 5. Client-side locally discovered subscriptions remain visible when remote server
        // returns empty state.subscriptions (legacy v1.3.0 server compatibility)
        view.sync_local_subscriptions(vec![SubscriptionAccountDto {
            id: "google_vertex:local@mac".to_string(),
            account_id: Some("proj-local".to_string()),
            kind: "google_vertex".to_string(),
            label: "Google Vertex AI (local@mac)".to_string(),
            plan: Some("vertex_adc".to_string()),
            models: vec!["gemini-2.5-flash".to_string(), "gemini-2.5-pro".to_string()],
            active: false,
            ..Default::default()
        }]);
        let mut st5 = sample_state();
        st5.active_provider = "google_vertex:local@mac".to_string();
        st5.subscriptions = Vec::new();
        view.sync_state(st5);

        let eff5 = view.effective_subscriptions();
        assert_eq!(eff5.len(), 1);
        assert_eq!(eff5[0].id, "google_vertex:local@mac");
        assert!(
            eff5[0].active,
            "local subscription must reflect active_provider from server state"
        );
    }

    #[std::prelude::v1::test]
    fn openbot_providers_connected_entries_detail_and_escape_flow_work() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");
        let mut st = sample_state();
        st.active_provider = "codex:1".to_string();
        st.needs_provider_selection = false;
        st.subscriptions = vec![
            MagpieSubscriptionDto {
                id: "codex:1".to_string(),
                kind: "codex_chatgpt".to_string(),
                label: "Codex / ChatGPT".to_string(),
                email: Some("dev@openai.com".to_string()),
                account_id: Some("dev@openai.com".to_string()),
                active: true,
                default_model: Some("gpt-6-luna".to_string()),
                ..Default::default()
            },
            MagpieSubscriptionDto {
                id: "claude:1".to_string(),
                kind: "claude_code".to_string(),
                label: "Claude Code".to_string(),
                email: None,
                account_id: None,
                active: false,
                default_model: Some("claude-sonnet-4-6".to_string()),
                ..Default::default()
            },
        ];
        st.providers = vec![MagpieProviderDto {
            provider_id: "deepseek".to_string(),
            preset_id: Some("deepseek".to_string()),
            name: "DeepSeek".to_string(),
            default_model: "deepseek-chat".to_string(),
            masked_key: Some("sk-***1234".to_string()),
            is_active: false,
            ..Default::default()
        }];
        view.sync_state(st);

        let entries = view.connected_provider_entries("zh-CN");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, "codex:1");
        assert_eq!(entries[0].display_name, "ChatGPT");
        assert_eq!(entries[0].subtitle, "dev@openai.com");
        assert!(entries[0].is_active);
        assert!(entries[0].usable);
        assert_eq!(entries[1].display_name, "Claude");
        assert_eq!(entries[1].subtitle, "在这台电脑上可用");
        assert!(entries[1].usable);
        assert_eq!(entries[2].id, "deepseek");
        assert_eq!(entries[2].display_name, "DeepSeek");
        assert!(entries[2].usable);

        // Progressive Escape cascade: dropdown -> subscription detail -> search
        view.default_provider_dropdown_open = true;
        assert!(view.handle_escape_key());
        assert!(!view.default_provider_dropdown_open);

        view.open_subscription_detail("codex:1");
        assert_eq!(
            view.selected_subscription_detail_id.as_deref(),
            Some("codex:1")
        );
        assert!(view.handle_escape_key());
        assert!(view.selected_subscription_detail_id.is_none());

        // Clicking an OpenBot "其他服务商" row opens matching preset or prefilled custom editor
        view.open_other_provider_editor("deepseek", "DeepSeek", Some("deepseek"));
        assert!(view.editor_open);
        assert_eq!(view.selected_preset_id.as_deref(), Some("deepseek"));
        assert!(view.handle_escape_key());
        assert!(!view.editor_open);

        view.open_other_provider_editor("grok", "Grok", Some("xai"));
        assert!(view.editor_open);
        assert_eq!(view.draft_provider_id, "grok");
        assert_eq!(view.draft_name, "Grok");
        view.close_detail_view();
        assert!(!view.editor_open);

        view.preset_search = "claude".to_string();
        assert!(view.handle_escape_key());
        assert!(view.preset_search.is_empty());
        assert!(!view.handle_escape_key());
    }

    #[std::prelude::v1::test]
    fn unavailable_vertex_subscription_cannot_be_activated_and_shows_reason() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");
        let mut st = sample_state();
        st.active_provider = "deepseek".to_string();
        st.needs_provider_selection = false;
        st.subscriptions = vec![MagpieSubscriptionDto {
            id: "google_vertex:dead@example.com".to_string(),
            kind: "google_vertex".to_string(),
            label: "Google Vertex AI (dead@example.com)".to_string(),
            email: Some("dead@example.com".to_string()),
            account_id: Some("proj-dead".to_string()),
            plan: Some("vertex_adc".to_string()),
            active: false,
            default_model: Some("gemini-2.5-flash".to_string()),
            usable: false,
            unavailable_reason: Some(
                "Google Vertex AI OAuth 授权已失效 (invalid_grant)，请重新登录".to_string(),
            ),
            ..Default::default()
        }];
        st.providers = vec![MagpieProviderDto {
            provider_id: "deepseek".to_string(),
            preset_id: Some("deepseek".to_string()),
            name: "DeepSeek".to_string(),
            default_model: "deepseek-chat".to_string(),
            masked_key: Some("sk-***1234".to_string()),
            is_active: true,
            usable: true,
            unavailable_reason: None,
            ..Default::default()
        }];
        view.sync_state(st);

        // Usable providers sort before unavailable entries, and unavailable displays reason
        let entries = view.connected_provider_entries("zh-CN");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "deepseek");
        assert!(entries[0].usable);
        assert_eq!(entries[1].id, "google_vertex:dead@example.com");
        assert!(!entries[1].usable);
        assert!(!entries[1].is_active);
        assert!(entries[1].subtitle.contains("invalid_grant"));

        // Attempting to activate the unavailable Vertex subscription MUST NOT emit an event
        view.activate_subscription_action("google_vertex:dead@example.com");
        assert!(view.take_event().is_none());
        assert!(
            view.error_message
                .as_deref()
                .is_some_and(|m| m.contains("invalid_grant"))
        );
    }

    #[std::prelude::v1::test]
    fn expired_subscription_emits_reauth_refresh_and_cancel_events_while_staying_unselectable() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");
        let mut st = sample_state();
        st.active_provider = "local_hermes".to_string();
        st.needs_provider_selection = true;
        st.subscriptions = vec![MagpieSubscriptionDto {
            id: "codex:expired@example.com".to_string(),
            kind: "codex_chatgpt".to_string(),
            label: "Codex / ChatGPT (expired@example.com)".to_string(),
            email: Some("expired@example.com".to_string()),
            active: false,
            default_model: Some("gpt-6-luna".to_string()),
            usable: false,
            unavailable_code: Some("oauth_invalid_grant".to_string()),
            unavailable_reason: Some("Codex / ChatGPT 授权已过期 (invalid_grant)".to_string()),
            ..Default::default()
        }];
        view.sync_state(st);

        // Selecting expired subscription for inference stays strictly blocked
        view.activate_subscription_action("codex:expired@example.com");
        assert!(view.take_event().is_none());

        // Clicking Re-login emits ReauthenticateProvider
        view.trigger_reauthenticate_provider("codex:expired@example.com", Some("codex_chatgpt"));
        assert!(matches!(
            view.take_event(),
            Some(SettingsAiProvidersEvent::ReauthenticateProvider {
                ref provider_id,
                ref kind_hint,
            }) if provider_id == "codex:expired@example.com"
                && kind_hint.as_deref() == Some("codex_chatgpt")
        ));

        // Live progress state syncs cleanly
        let mut refreshing = std::collections::HashSet::new();
        refreshing.insert("codex:expired@example.com".to_string());
        view.sync_recovery_progress(
            Some("codex:expired@example.com".to_string()),
            Some("正在浏览器中登录…".to_string()),
            refreshing,
        );
        assert!(view.is_provider_reauthing("codex:expired@example.com"));
        assert!(view.is_provider_refreshing("codex:expired@example.com"));

        // Clicking Cancel emits CancelReauthenticate
        view.trigger_cancel_reauthenticate();
        assert!(matches!(
            view.take_event(),
            Some(SettingsAiProvidersEvent::CancelReauthenticate)
        ));

        // Clicking Refresh & Reactivate emits RefreshAndActivateProvider
        view.trigger_refresh_and_activate(
            "codex:expired@example.com",
            Some("gpt-6-luna".to_string()),
        );
        assert!(matches!(
            view.take_event(),
            Some(SettingsAiProvidersEvent::RefreshAndActivateProvider {
                ref provider_id,
                ref model,
            }) if provider_id == "codex:expired@example.com"
                && model.as_deref() == Some("gpt-6-luna")
        ));

        // open_provider_for_recovery focuses directly on the subscription detail card
        view.open_provider_for_recovery("codex:expired@example.com");
        assert_eq!(
            view.selected_subscription_detail_id.as_deref(),
            Some("codex:expired@example.com")
        );
    }

    #[std::prelude::v1::test]
    fn banner_refresh_action_targets_active_detail_and_clears_stale_error() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");

        // 1. On a subscription detail page, banner refresh emits RefreshAndActivateProvider
        // for that subscription (preserving chosen model) and clears the stale error banner.
        view.open_subscription_detail("google_vertex:user@gmail.com");
        view.select_subscription_model("google_vertex:user@gmail.com", "gemini-2.5-pro");
        view.set_status(
            None,
            Some("无法连接 Google 认证服务器 (oauth2.googleapis.com)".to_string()),
        );
        assert!(view.error_message.is_some());

        view.trigger_banner_refresh_action();
        assert!(view.error_message.is_none());
        assert!(matches!(
            view.take_event(),
            Some(SettingsAiProvidersEvent::RefreshAndActivateProvider {
                ref provider_id,
                ref model,
            }) if provider_id == "google_vertex:user@gmail.com"
                && model.as_deref() == Some("gemini-2.5-pro")
        ));

        // 2. Switching to another subscription or closing detail view clears stale error_message,
        // while re-opening the same subscription preserves its error context.
        view.set_status(None, Some("old vertex error".to_string()));
        view.open_subscription_detail("google_vertex:user@gmail.com");
        assert_eq!(view.error_message.as_deref(), Some("old vertex error"));

        view.open_subscription_detail("codex:user@example.com");
        assert!(view.error_message.is_none());

        view.set_status(None, Some("codex error".to_string()));
        view.close_detail_view();
        assert!(view.error_message.is_none());

        // 3. On overview (no detail open), banner refresh triggers ScanSubscriptions
        view.set_status(None, Some("network error".to_string()));
        view.trigger_banner_refresh_action();
        assert!(view.error_message.is_none());
        assert!(matches!(
            view.take_event(),
            Some(SettingsAiProvidersEvent::ScanSubscriptions)
        ));

        // 4. clear_status resets status, error, and probe_result
        view.set_status(Some("ok".to_string()), Some("err".to_string()));
        view.clear_status();
        assert!(view.status_message.is_none());
        assert!(view.error_message.is_none());
        assert!(view.probe_result.is_none());
    }

    #[std::prelude::v1::test]
    fn openbot_providers_catalog_grouping_runtimes_visibility_and_custom_presets() {
        use crate::views::settings::sections::openbot_providers_catalog::{
            CUSTOM_API_KEY_PRESETS, OPENBOT_BUILTIN_PROVIDERS, canonical_builtin_provider_id,
        };

        assert_eq!(OPENBOT_BUILTIN_PROVIDERS.len(), 18);
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[0].id, "fabushi");
        assert_eq!(
            OPENBOT_BUILTIN_PROVIDERS[0].display_name,
            "Fabushi Cloud / Go"
        );
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[0].icon_key, "fabushi");
        assert!(!OPENBOT_BUILTIN_PROVIDERS[0].requires_download);
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[1].id, "codex");
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[1].display_name, "ChatGPT");
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[2].id, "claude");
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[3].id, "grok");
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[4].id, "opencode");
        assert_eq!(OPENBOT_BUILTIN_PROVIDERS[5].id, "antigravity");

        assert_eq!(canonical_builtin_provider_id("fabushi"), Some("fabushi"));
        assert_eq!(canonical_builtin_provider_id("openai"), Some("codex"));
        assert_eq!(
            canonical_builtin_provider_id("codex_chatgpt"),
            Some("codex")
        );
        assert_eq!(
            canonical_builtin_provider_id("codex:alice@example.com"),
            Some("codex")
        );
        assert_eq!(canonical_builtin_provider_id("anthropic"), Some("claude"));
        assert_eq!(
            canonical_builtin_provider_id("claude-agent"),
            Some("claude")
        );
        assert_eq!(canonical_builtin_provider_id("claude_code"), Some("claude"));
        assert_eq!(canonical_builtin_provider_id("xai"), Some("grok"));
        assert_eq!(
            canonical_builtin_provider_id("google-ai-plan"),
            Some("antigravity")
        );
        assert_eq!(
            canonical_builtin_provider_id("gemini_code_assist"),
            Some("antigravity")
        );
        assert_eq!(
            canonical_builtin_provider_id("github-copilot"),
            Some("copilot")
        );
        assert_eq!(
            canonical_builtin_provider_id("opencode-go"),
            Some("opencode")
        );
        assert_eq!(canonical_builtin_provider_id("custom-endpoint"), None);

        // Custom API-key presets include OpenAI, Anthropic, Gemini, DeepSeek, OpenRouter, Ollama, LM Studio
        for expected in [
            "openai-api",
            "anthropic-api",
            "gemini-api",
            "deepseek",
            "openrouter",
            "ollama",
            "lmstudio",
        ] {
            assert!(
                CUSTOM_API_KEY_PRESETS.iter().any(|p| p.id == expected),
                "missing custom API-key preset {expected}"
            );
        }

        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");
        view.sync_local_subscriptions(vec![
            SubscriptionAccountDto {
                id: "codex:acct_1".to_string(),
                kind: "codex_chatgpt".to_string(),
                label: "ChatGPT (alice@example.com)".to_string(),
                account_id: Some("alice@example.com".to_string()),
                active: true,
                usable: true,
                models: vec!["gpt-5.4".to_string(), "gpt-4o".to_string()],
                ..Default::default()
            },
            SubscriptionAccountDto {
                id: "codex:acct_2".to_string(),
                kind: "codex_chatgpt".to_string(),
                label: "ChatGPT (bob@example.com)".to_string(),
                account_id: Some("bob@example.com".to_string()),
                active: false,
                usable: true,
                models: vec!["gpt-5.4".to_string()],
                ..Default::default()
            },
        ]);

        // Drill into built-in provider detail -> custom providers -> close
        view.open_builtin_provider_detail("codex");
        assert_eq!(view.selected_builtin_provider_id.as_deref(), Some("codex"));
        assert!(!view.custom_providers_page_open);

        view.close_detail_view();
        assert!(view.selected_builtin_provider_id.is_none());

        view.open_custom_providers_page();
        assert!(view.custom_providers_page_open);
        assert!(view.selected_builtin_provider_id.is_none());

        view.close_detail_view();
        assert!(!view.custom_providers_page_open);

        // Model visibility & local prefs round-trip into Settings view
        let mut vis = fabushi_harness::runtime_downloads::ProviderModelVisibilityStore::default();
        vis.set_model_visible("codex", "gpt-4o", false);
        view.sync_model_visibility(vis);
        assert!(!view.model_visibility.is_model_visible("codex", "gpt-4o"));
        assert!(view.model_visibility.is_model_visible("codex", "gpt-5.4"));

        let mut prefs = fabushi_harness::runtime_downloads::LocalProviderPrefsStore::default();
        prefs.default_provider = "claude".to_string();
        prefs.disabled_providers.insert("grok".to_string());
        view.sync_provider_prefs(prefs);
        assert_eq!(view.provider_prefs.default_provider, "claude");
        assert!(!view.provider_prefs.is_enabled("grok"));
    }

    #[std::prelude::v1::test]
    fn openbot_provider_discovery_email_opencode_and_multi_account_alignment() {
        use crate::views::settings::sections::openbot_providers_catalog::{
            builtin_provider_def, canonical_builtin_provider_id,
        };
        use fabushi_harness::runtime_downloads::{ProviderRuntimeProbeState, RuntimeInstallPhase};

        // 1. Canonical provider mapping includes isolated multi-account prefixes
        assert_eq!(
            canonical_builtin_provider_id("codex_acct:a1b2c3d4e5f60708"),
            Some("codex")
        );
        assert_eq!(
            canonical_builtin_provider_id("claude_acct:a1b2c3d4e5f60708"),
            Some("claude")
        );
        assert_eq!(
            canonical_builtin_provider_id("grok_acct:a1b2c3d4e5f60708"),
            Some("grok")
        );
        assert_eq!(
            canonical_builtin_provider_id("antigravity_acct:a1b2c3d4e5f60708"),
            Some("antigravity")
        );
        assert_eq!(
            canonical_builtin_provider_id("gemini_acct:a1b2c3d4e5f60708"),
            Some("antigravity")
        );

        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");

        // 2. ChatGPT with workspace UUID in account_id + email in `email` must display email,
        //    NOT the UUID or plan ("team").
        let chatgpt_primary = SubscriptionAccountDto {
            id: "codex:db161389-24cc-422f-9768-4f6fb962e001".to_string(),
            email: Some("bhrumom@gmail.com".to_string()),
            account_id: Some("db161389-24cc-422f-9768-4f6fb962e001".to_string()),
            kind: "codex_chatgpt".to_string(),
            label: "Codex (bhrumom@gmail.com · team)".to_string(),
            plan: Some("team".to_string()),
            models: vec!["gpt-5.4".to_string()],
            active: true,
            usable: true,
            ..Default::default()
        };
        assert_eq!(chatgpt_primary.display_email(), Some("bhrumom@gmail.com"));
        assert!(!chatgpt_primary.is_removable_isolated_account());

        let claude_no_email = SubscriptionAccountDto {
            id: "claude_code:keychain".to_string(),
            email: None,
            account_id: None,
            kind: "claude_code".to_string(),
            label: "Claude Code".to_string(),
            plan: Some("max".to_string()),
            models: vec!["claude-sonnet-4-6".to_string()],
            active: false,
            usable: true,
            ..Default::default()
        };
        assert_eq!(claude_no_email.display_email(), None);

        view.sync_local_subscriptions(vec![chatgpt_primary.clone(), claude_no_email]);

        // 3. OpenCode becomes connected ("在这台电脑上可用") when its runtime probe is Ready
        let mut probes = std::collections::BTreeMap::new();
        probes.insert(
            "opencode".to_string(),
            ProviderRuntimeProbeState {
                provider_id: "opencode".to_string(),
                requires_download: true,
                phase: RuntimeInstallPhase::Ready,
                installed_version: Some("1.2.0".to_string()),
                locked_version: Some("1.2.0".to_string()),
                available_version: Some("1.3.0".to_string()),
                has_update: true,
                executable_path: Some(std::path::PathBuf::from("/usr/local/bin/opencode")),
                is_managed_copy: false,
                managed_size_bytes: 0,
                download_bytes: 0,
                progress_percent: 100,
                downloaded_bytes: 0,
                error: None,
            },
        );
        view.sync_runtime_probes(probes);

        let codex_def = builtin_provider_def("codex").unwrap();
        let claude_def = builtin_provider_def("claude").unwrap();
        let opencode_def = builtin_provider_def("opencode").unwrap();
        let cline_def = builtin_provider_def("cline").unwrap();

        assert!(view.is_builtin_connected(codex_def));
        assert!(view.is_builtin_connected(claude_def));
        assert!(view.is_builtin_connected(opencode_def));
        assert!(!view.is_builtin_connected(cline_def));

        assert_eq!(
            view.builtin_row_summary(codex_def, "zh-CN"),
            "bhrumom@gmail.com"
        );
        assert_eq!(
            view.builtin_row_summary(claude_def, "zh-CN"),
            "在这台电脑上可用"
        );
        assert_eq!(
            view.builtin_row_summary(opencode_def, "zh-CN"),
            "在这台电脑上可用"
        );

        // 4. Adding a second isolated ChatGPT account updates summary to "2 个账号"
        //    and marks only the isolated slot removable (not external OpenBot mirror or default).
        let chatgpt_second = SubscriptionAccountDto {
            id: "codex_acct:a1b2c3d4e5f60708".to_string(),
            email: Some("rickloveharry@gmail.com".to_string()),
            account_id: Some("7ad129d0-1111-2222-3333-444455556666".to_string()),
            kind: "codex_chatgpt".to_string(),
            label: "Codex (rickloveharry@gmail.com · plus)".to_string(),
            plan: Some("plus".to_string()),
            models: vec!["gpt-5.4".to_string()],
            active: false,
            usable: true,
            ..Default::default()
        };
        let chatgpt_external_openbot = SubscriptionAccountDto {
            id: "codex_acct:openbot_acc_1".to_string(),
            email: Some("mirror@example.com".to_string()),
            kind: "codex_chatgpt".to_string(),
            ..Default::default()
        };
        assert_eq!(
            chatgpt_second.display_email(),
            Some("rickloveharry@gmail.com")
        );
        assert!(chatgpt_second.is_removable_isolated_account());
        assert!(!chatgpt_external_openbot.is_removable_isolated_account());

        view.sync_local_subscriptions(vec![chatgpt_primary, chatgpt_second]);
        assert_eq!(view.builtin_accounts_for("codex").len(), 2);
        assert_eq!(view.builtin_row_summary(codex_def, "zh-CN"), "2 个账号");
        assert_eq!(view.builtin_row_summary(codex_def, "en"), "2 accounts");
    }

    #[std::prelude::v1::test]
    fn unified_connect_credentials_merge_into_builtin_and_external_lists() {
        let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
        let mut view = SettingsAiProvidersSections::new_live(pal, "zh-CN");
        view.connect_credentials = vec![
            CredentialSummaryDto {
                id: "cred_fab".to_string(),
                credential_id: "cred_fab".to_string(),
                integration_id: "fabushi".to_string(),
                label: "Fabushi Go".to_string(),
                value_kind: "oauth".to_string(),
                method_id: "device".to_string(),
                active: true,
                metadata: BTreeMap::new(),
                email: Some("owner@fabushi.ai".to_string()),
                account_id: None,
                expires_at_ms: None,
                has_refresh_token: true,
                has_dpop_key: false,
                created_at_ms: 100,
                updated_at_ms: 100,
            },
            CredentialSummaryDto {
                id: "cred_oai".to_string(),
                credential_id: "cred_oai".to_string(),
                integration_id: "openai".to_string(),
                label: "Work OpenAI".to_string(),
                value_kind: "oauth".to_string(),
                method_id: "chatgpt-browser".to_string(),
                active: true,
                metadata: BTreeMap::new(),
                email: Some("work@openai.test".to_string()),
                account_id: None,
                expires_at_ms: None,
                has_refresh_token: true,
                has_dpop_key: false,
                created_at_ms: 200,
                updated_at_ms: 200,
            },
            CredentialSummaryDto {
                id: "cred_gl".to_string(),
                credential_id: "cred_gl".to_string(),
                integration_id: "gitlab".to_string(),
                label: "GitLab Duo Corp".to_string(),
                value_kind: "oauth".to_string(),
                method_id: "oauth".to_string(),
                active: true,
                metadata: BTreeMap::new(),
                email: None,
                account_id: None,
                expires_at_ms: None,
                has_refresh_token: true,
                has_dpop_key: false,
                created_at_ms: 300,
                updated_at_ms: 300,
            },
        ];

        let fab_def = builtin_provider_def("fabushi").expect("fabushi def");
        let codex_def = builtin_provider_def("codex").expect("codex def");
        assert!(view.is_builtin_connected(fab_def));
        assert!(view.is_builtin_connected(codex_def));
        assert_eq!(view.connect_credentials_for_builtin("fabushi").len(), 1);
        assert_eq!(view.connect_credentials_for_builtin("codex").len(), 1);
        assert_eq!(
            view.builtin_row_summary(codex_def, "zh-CN"),
            "work@openai.test"
        );

        let ext_only = view.linked_external_only_credentials();
        assert_eq!(ext_only.len(), 1);
        assert_eq!(ext_only[0].integration_id, "gitlab");
    }
}
