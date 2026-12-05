//! Stateful GPUI Connect Provider Modal controller driven by `opencode_core::ConnectMachine`
//! and wired to `gpui_telegram_client::IntegrationsClient` (`OC-F28`).

use std::collections::BTreeMap;

use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, WeakEntity};
use gpui_telegram_client::{
    CredentialSummaryDto, IntegrationConnectMethod, IntegrationConnectMethodKind,
    IntegrationViewDto, IntegrationsClient,
};
use opencode_core::{ConnectEffect, ConnectEvent, ConnectMachine, ConnectState, DialogSize};
use serde_json::Value;

use crate::components::ui::{
    delete_prev_word, pop_last_char, sanitize_paste_text, TextInputController,
};
use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;

use super::accounts::MultiAccountState;
use super::catalog::{
    is_remote_environment, normalize_integration_view_list, ConnectCatalogTab, ConnectModalTab,
};
use super::forms::{
    method_requires_form, seed_form_defaults, string_map_from_form_values, validate_dynamic_form,
};

/// Request payload emitted when a section asks a host container to open `ConnectProviderModal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectModalOpenRequest {
    pub initial_provider_id: Option<String>,
    pub tab: ConnectModalTab,
}

/// Outbound events emitted by [`ConnectProviderModal`] to parent views (`SettingsAiProvidersSections`,
/// `SettingsRouter`, or `AppShell`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectModalEvent {
    Closed,
    Connected {
        provider_id: String,
        credential_id: String,
    },
    CredentialsChanged,
    OpenExternalUrl(String),
    CopyText(String),
}

/// Focused text input inside [`ConnectProviderModal`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectInputField {
    #[default]
    None,
    Search,
    ManualEntry,
    PasteRedirect,
    FormField(String),
    AccountLabel,
    RenameAccount,
    WellKnownUrl,
    ImportPayload,
}

/// Unified GPUI Connect Provider Modal & Multi-Account Manager (`OC-F28`).
pub struct ConnectProviderModal {
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub dialog_size: DialogSize,
    pub machine: ConnectMachine,
    pub active_tab: ConnectModalTab,
    pub catalog_tab: ConnectCatalogTab,
    pub search_query: String,
    pub integrations: Vec<IntegrationViewDto>,
    pub selected_provider_id: Option<String>,
    pub selected_method_id: Option<String>,
    pub form_answers: BTreeMap<String, Value>,
    pub form_error: Option<String>,
    pub account_label_draft: String,
    pub manual_input_draft: String,
    pub paste_redirect_draft: String,
    pub paste_drawer_expanded: bool,
    pub waiting_instructions: String,
    pub waiting_verification_uri: Option<String>,
    pub waiting_is_command: bool,
    pub command_output_lines: Vec<String>,
    pub accounts: MultiAccountState,
    pub wellknown_url_draft: String,
    pub wellknown_loading: bool,
    pub import_payload_draft: String,
    pub import_loading: bool,
    pub status_banner: Option<String>,
    pub error_banner: Option<String>,
    pub is_remote_server: bool,
    pub active_input: ConnectInputField,
    pub ime_controller: Option<Entity<TextInputController>>,
    pub pending_event: Option<ConnectModalEvent>,
    pub(super) client: Option<IntegrationsClient>,
    pub(super) poll_generation: u64,
}

impl ConnectProviderModal {
    /// Creates a new modal initially in `ConnectState::Loading` sized with `DialogSize::Large`.
    pub fn new(palette: TdesktopThemePalette, lang: &str) -> Self {
        Self {
            palette,
            language_id: lang.to_string(),
            dialog_size: DialogSize::Large,
            machine: ConnectMachine::new(),
            active_tab: ConnectModalTab::Providers,
            catalog_tab: ConnectCatalogTab::Popular,
            search_query: String::new(),
            integrations: Vec::new(),
            selected_provider_id: None,
            selected_method_id: None,
            form_answers: BTreeMap::new(),
            form_error: None,
            account_label_draft: String::new(),
            manual_input_draft: String::new(),
            paste_redirect_draft: String::new(),
            paste_drawer_expanded: false,
            waiting_instructions: String::new(),
            waiting_verification_uri: None,
            waiting_is_command: false,
            command_output_lines: Vec::new(),
            accounts: MultiAccountState::default(),
            wellknown_url_draft: String::new(),
            wellknown_loading: false,
            import_payload_draft: String::new(),
            import_loading: false,
            status_banner: None,
            error_banner: None,
            is_remote_server: false,
            active_input: ConnectInputField::None,
            ime_controller: None,
            pending_event: None,
            client: None,
            poll_generation: 0,
        }
    }

    /// Attaches a live [`IntegrationsClient`] before mounting the GPUI entity.
    pub fn with_client(mut self, client: IntegrationsClient) -> Self {
        self.is_remote_server = is_remote_environment(&client.http().base_url);
        self.client = Some(client);
        self
    }

    /// Replaces the live [`IntegrationsClient`] and triggers a fresh backend catalog load.
    pub fn set_client(&mut self, client: IntegrationsClient, cx: &mut Context<Self>) {
        self.is_remote_server = is_remote_environment(&client.http().base_url);
        self.client = Some(client);
        self.refresh_catalog(cx);
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, lang: &str) {
        self.language_id = lang.to_string();
    }

    /// Returns `(width_px, height_px)` derived strictly from `opencode_core::DialogSize`.
    pub fn dialog_dimensions(&self) -> (f32, f32) {
        let (w, h) = self
            .dialog_size
            .dimensions()
            .or_else(|| DialogSize::Large.dimensions())
            .unwrap_or((680, 600));
        (w as f32, h as f32)
    }

    pub fn take_event(&mut self) -> Option<ConnectModalEvent> {
        self.pending_event.take()
    }

    /// Returns `true` when an authorization attempt is actively in flight (blocking backdrop close).
    pub fn is_authorizing(&self) -> bool {
        self.machine.authorizing()
    }

    /// Resolves a requested provider/built-in ID (e.g. `codex`, `claude`, `grok`, `antigravity`,
    /// `copilot`, or exact integration ID) against the loaded `/api/v1/integrations` catalog.
    fn resolve_target_integration_id(&self, raw_id: &str) -> String {
        let trimmed = raw_id.trim();
        if self
            .integrations
            .iter()
            .any(|i| i.id.eq_ignore_ascii_case(trimmed))
        {
            return trimmed.to_string();
        }
        for candidate in super::catalog::builtin_id_to_integration_ids(trimmed) {
            if let Some(found) = self
                .integrations
                .iter()
                .find(|i| i.id.eq_ignore_ascii_case(candidate))
            {
                return found.id.clone();
            }
        }
        super::catalog::builtin_id_to_primary_integration_id(trimmed)
            .unwrap_or(trimmed)
            .to_string()
    }

    /// Opens or focuses the modal on a specific provider/tab and refreshes live backend data.
    pub fn open_for_provider(
        &mut self,
        provider_id: Option<String>,
        tab: ConnectModalTab,
        cx: &mut Context<Self>,
    ) {
        self.active_tab = tab;
        self.error_banner = None;
        self.status_banner = None;
        if let Some(pid) = provider_id {
            let trimmed = pid.trim();
            if !trimmed.is_empty() {
                let resolved = self.resolve_target_integration_id(trimmed);
                self.selected_provider_id = Some(resolved.clone());
                self.accounts.filter_integration_id = if tab == ConnectModalTab::Accounts {
                    Some(resolved)
                } else {
                    None
                };
            }
        } else if tab == ConnectModalTab::Accounts {
            self.accounts.filter_integration_id = None;
        }
        if self.client.is_some() {
            self.refresh_catalog(cx);
        } else {
            let _ = self.machine.step(ConnectEvent::CatalogLoaded);
        }
        cx.notify();
    }

    /// Hydrates live integration & credential snapshots directly into modal state.
    pub fn hydrate_catalog(
        &mut self,
        integrations: Vec<IntegrationViewDto>,
        credentials: Vec<CredentialSummaryDto>,
    ) {
        self.integrations = normalize_integration_view_list(integrations);
        self.accounts.sync_credentials(credentials);
        if let Some(sel) = self.selected_provider_id.clone() {
            let resolved = self.resolve_target_integration_id(&sel);
            self.selected_provider_id = Some(resolved);
        }
        let _ = self.machine.step(ConnectEvent::CatalogLoaded);
    }

    /// Fetches `/api/v1/integrations` and `/api/v1/credentials` live via `IntegrationsClient`.
    pub fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            let _ = self.machine.step(ConnectEvent::CatalogLoaded);
            cx.notify();
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let integ_res = client.list_integrations().await;
            let cred_res = client.list_credentials(None).await;
            let _ = weak.update(app, |this, cx| {
                match integ_res {
                    Ok(resp) => {
                        this.integrations = normalize_integration_view_list(resp.integrations);
                        if let Some(sel) = this.selected_provider_id.clone() {
                            this.selected_provider_id =
                                Some(this.resolve_target_integration_id(&sel));
                        }
                        this.error_banner = None;
                    }
                    Err(err) => {
                        this.error_banner = Some(format!(
                            "{}: {}",
                            tr_str(&this.language_id, "加载服务商列表失败", "Failed to load providers"),
                            err
                        ));
                    }
                }
                if let Ok(creds) = cred_res {
                    this.accounts.sync_credentials(creds.credentials);
                }
                let _ = this.machine.step(ConnectEvent::CatalogLoaded);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn current_integration(&self, provider_id: &str) -> Option<&IntegrationViewDto> {
        self.integrations
            .iter()
            .find(|i| i.id.eq_ignore_ascii_case(provider_id))
            .or_else(|| {
                self.integrations.iter().find(|i| {
                    super::catalog::integration_matches_builtin(&i.id, provider_id)
                })
            })
    }

    pub fn current_method(
        &self,
        provider_id: &str,
        method_id: &str,
    ) -> Option<&IntegrationConnectMethod> {
        self.current_integration(provider_id)?
            .methods
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(method_id))
    }

    /// Expands a provider card to show its available connection methods (`oauth|key|external|command|env`).
    pub fn select_provider(&mut self, provider_id: &str, cx: &mut Context<Self>) {
        self.selected_provider_id = Some(provider_id.to_string());
        self.selected_method_id = None;
        self.form_error = None;
        self.error_banner = None;
        cx.notify();
    }

    /// Selects a connection method (`oauth|key|external|command|env`) and drives `ConnectMachine`.
    pub fn select_method(&mut self, provider_id: &str, method_id: &str, cx: &mut Context<Self>) {
        let Some(method) = self.current_method(provider_id, method_id).cloned() else {
            return;
        };
        self.selected_provider_id = Some(provider_id.to_string());
        self.selected_method_id = Some(method_id.to_string());
        self.form_error = None;
        self.error_banner = None;
        self.status_banner = None;
        self.paste_redirect_draft.clear();
        self.manual_input_draft.clear();
        self.command_output_lines.clear();

        if method.kind == IntegrationConnectMethodKind::Env {
            let effects = self.machine.step(ConnectEvent::StartRefresh {
                provider_id: provider_id.to_string(),
            });
            self.execute_effects(effects, cx);
            cx.notify();
            return;
        }

        self.form_answers = seed_form_defaults(&method.fields);
        let requires_form = method_requires_form(&method);
        let effects = self.machine.step(ConnectEvent::SelectMethod {
            provider_id: provider_id.to_string(),
            method_id: method_id.to_string(),
            requires_form,
        });
        self.execute_effects(effects, cx);
        cx.notify();
    }

    /// Validates conditional `FormField` answers and advances `ConnectMachine` via `SubmitForm`.
    pub fn submit_form(&mut self, cx: &mut Context<Self>) {
        let ConnectState::Form {
            provider_id,
            method_id,
        } = self.machine.state().clone()
        else {
            return;
        };
        let Some(method) = self.current_method(&provider_id, &method_id).cloned() else {
            return;
        };
        match validate_dynamic_form(&method.fields, &self.form_answers) {
            Ok(validated) => {
                self.form_answers = validated.clone();
                self.form_error = None;
                let effects = self.machine.step(ConnectEvent::SubmitForm {
                    values: string_map_from_form_values(&validated),
                });
                self.execute_effects(effects, cx);
            }
            Err(msg) => {
                self.form_error = Some(msg);
            }
        }
        cx.notify();
    }

    /// Submits an API key or manual input during `ConnectState::Entering`.
    pub fn submit_manual_input(&mut self, cx: &mut Context<Self>) {
        let value = self.manual_input_draft.trim().to_string();
        if value.is_empty() {
            self.error_banner = Some(
                tr_str(
                    &self.language_id,
                    "请输入 API 密钥或授权码",
                    "Please enter an API key or code",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        self.error_banner = None;
        let effects = self
            .machine
            .step(ConnectEvent::SubmitEnteredInput { value });
        self.execute_effects(effects, cx);
        cx.notify();
    }

    /// Submits a pasted redirect callback URL while in `ConnectState::Waiting`, invoking
    /// `IntegrationsClient::complete_oauth` (`complete_oauth_paste`). Wrong-state or invalid pastes
    /// feed `ConnectEvent::PasteRedirectRejected` so `Waiting` stays open with an inline error.
    pub fn submit_pasted_redirect(&mut self, cx: &mut Context<Self>) {
        let redirect_url = self.paste_redirect_draft.trim().to_string();
        if redirect_url.is_empty() {
            let attempt = self.machine.current_attempt();
            let effects = self.machine.step(ConnectEvent::PasteRedirectRejected {
                attempt,
                message: tr_str(
                    &self.language_id,
                    "请粘贴完整的浏览器回调 URL 或授权码",
                    "Paste the full callback redirect URL or authorization code",
                )
                .to_string(),
            });
            self.execute_effects(effects, cx);
            cx.notify();
            return;
        }
        let effects = self
            .machine
            .step(ConnectEvent::SubmitPastedRedirect { redirect_url });
        self.execute_effects(effects, cx);
        cx.notify();
    }

    /// Handles clicking the modal backdrop. Strictly ignored while `machine.authorizing()` is true.
    pub fn handle_backdrop_click(&mut self, cx: &mut Context<Self>) -> bool {
        let effects = self.machine.step(ConnectEvent::BackdropClicked);
        let closed = effects
            .iter()
            .any(|e| matches!(e, ConnectEffect::CloseModal));
        self.execute_effects(effects, cx);
        cx.notify();
        closed
    }

    /// Navigates back to provider choosing, cancelling any in-flight OAuth/Command attempt.
    pub fn navigate_back(&mut self, cx: &mut Context<Self>) {
        self.poll_generation = self.poll_generation.wrapping_add(1);
        self.form_error = None;
        self.error_banner = None;
        self.waiting_is_command = false;
        self.paste_drawer_expanded = false;
        let effects = self.machine.step(ConnectEvent::NavigateBack);
        self.execute_effects(effects, cx);
        cx.notify();
    }

    /// Closes the modal cleanly, cancelling any orphaned attempt first.
    pub fn request_close(&mut self, cx: &mut Context<Self>) {
        self.poll_generation = self.poll_generation.wrapping_add(1);
        let effects = self.machine.step(ConnectEvent::RequestClose);
        self.execute_effects(effects, cx);
        cx.notify();
    }

    pub(super) fn execute_effects(&mut self, effects: Vec<ConnectEffect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                ConnectEffect::BeginConnect {
                    attempt,
                    provider_id,
                    method_id,
                    form_values,
                } => self.dispatch_begin_connect(attempt, provider_id, method_id, form_values, cx),
                ConnectEffect::SubmitManualInput {
                    attempt,
                    provider_id,
                    method_id,
                    value,
                } => self.dispatch_connect_key(attempt, provider_id, method_id, value, cx),
                ConnectEffect::SubmitPastedRedirect {
                    attempt,
                    provider_id,
                    attempt_id,
                    redirect_url,
                } => self.complete_oauth_paste(attempt, provider_id, attempt_id, redirect_url, cx),
                ConnectEffect::OpenBrowserUrl(url) => {
                    if let Err(err) = open_external_url_in_system_browser(&url) {
                        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                        self.status_banner = Some(format!(
                            "{}: {err}",
                            tr_str(
                                &self.language_id,
                                "已复制授权链接，请手动在浏览器打开",
                                "Authorization URL copied — open it in your browser"
                            )
                        ));
                    }
                    self.pending_event = Some(ConnectModalEvent::OpenExternalUrl(url));
                }
                ConnectEffect::CancelOrphanAttempt {
                    provider_id,
                    attempt_id,
                } => self.dispatch_cancel_attempt(provider_id, attempt_id, cx),
                ConnectEffect::BeginRefresh {
                    attempt,
                    provider_id,
                } => self.dispatch_env_refresh(attempt, provider_id, cx),
                ConnectEffect::ShowPasteError(_msg) => {
                    self.paste_drawer_expanded = true;
                }
                ConnectEffect::CloseModal => {
                    self.pending_event = Some(ConnectModalEvent::Closed);
                }
                ConnectEffect::StaleAttemptIgnored { .. } => {}
            }
        }
    }


    // --- Keyboard & IME Input Routing ---

    pub(super) fn ensure_ime_controller(&mut self, cx: &mut Context<Self>) {
        if self.ime_controller.is_none() {
            let ctrl = cx.new(|_| TextInputController::new());
            self.ime_controller = Some(ctrl);
        }
    }

    pub fn is_input_active(&self) -> bool {
        self.active_input != ConnectInputField::None
    }

    pub fn active_input_text(&self) -> String {
        match &self.active_input {
            ConnectInputField::None => String::new(),
            ConnectInputField::Search => self.search_query.clone(),
            ConnectInputField::ManualEntry => self.manual_input_draft.clone(),
            ConnectInputField::PasteRedirect => self.paste_redirect_draft.clone(),
            ConnectInputField::FormField(fid) => self
                .form_answers
                .get(fid)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            ConnectInputField::AccountLabel => self.account_label_draft.clone(),
            ConnectInputField::RenameAccount => self.accounts.rename_draft.clone(),
            ConnectInputField::WellKnownUrl => self.wellknown_url_draft.clone(),
            ConnectInputField::ImportPayload => self.import_payload_draft.clone(),
        }
    }

    pub fn active_input_text_and_preedit(&self, cx: &App) -> (String, Option<String>) {
        let committed = self.active_input_text();
        if let Some(ref ctrl) = self.ime_controller {
            ctrl.read(cx).text_and_preedit(committed)
        } else {
            (committed, None)
        }
    }

    fn mutate_active_text(&mut self, f: impl FnOnce(&mut String)) {
        match self.active_input.clone() {
            ConnectInputField::None => {}
            ConnectInputField::Search => f(&mut self.search_query),
            ConnectInputField::ManualEntry => f(&mut self.manual_input_draft),
            ConnectInputField::PasteRedirect => f(&mut self.paste_redirect_draft),
            ConnectInputField::FormField(fid) => {
                let mut cur = self
                    .form_answers
                    .get(&fid)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                f(&mut cur);
                self.form_answers.insert(fid, Value::String(cur));
            }
            ConnectInputField::AccountLabel => f(&mut self.account_label_draft),
            ConnectInputField::RenameAccount => f(&mut self.accounts.rename_draft),
            ConnectInputField::WellKnownUrl => f(&mut self.wellknown_url_draft),
            ConnectInputField::ImportPayload => f(&mut self.import_payload_draft),
        }
    }

    pub fn push_input_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let allow_nl = matches!(self.active_input, ConnectInputField::ImportPayload);
        let clean = sanitize_paste_text(text, allow_nl);
        if clean.is_empty() {
            return;
        }
        if let Some(ctrl) = self.ime_controller.clone() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        self.mutate_active_text(|dst| dst.push_str(&clean));
        cx.notify();
    }

    pub fn handle_escape_key(&mut self, cx: &mut Context<Self>) -> bool {
        if self.accounts.pending_remove_credential_id.is_some() {
            self.accounts.cancel_remove_account();
            cx.notify();
            return true;
        }
        if self.accounts.renaming_credential_id.is_some() {
            self.accounts.cancel_rename();
            self.active_input = ConnectInputField::None;
            cx.notify();
            return true;
        }
        if !matches!(
            self.machine.state(),
            ConnectState::Choosing | ConnectState::Loading
        ) {
            self.navigate_back(cx);
            return true;
        }
        self.request_close(cx);
        true
    }

    pub fn handle_non_char_key(
        &mut self,
        key: &str,
        _is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if key == "escape" {
            return self.handle_escape_key(cx);
        }
        if !self.is_input_active() {
            return false;
        }
        match key {
            "backspace" | "delete" => {
                let mut changed = false;
                self.mutate_active_text(|dst| {
                    changed = if is_alt {
                        delete_prev_word(dst)
                    } else {
                        pop_last_char(dst)
                    };
                });
                if changed {
                    cx.notify();
                }
                true
            }
            "enter" => {
                match self.active_input.clone() {
                    ConnectInputField::ManualEntry => self.submit_manual_input(cx),
                    ConnectInputField::PasteRedirect => self.submit_pasted_redirect(cx),
                    ConnectInputField::FormField(_) | ConnectInputField::AccountLabel => {
                        self.submit_form(cx);
                    }
                    ConnectInputField::RenameAccount => self.submit_rename_account(cx),
                    ConnectInputField::WellKnownUrl => self.submit_wellknown_origin(cx),
                    ConnectInputField::ImportPayload => self.submit_import_payload(cx),
                    ConnectInputField::Search | ConnectInputField::None => {}
                }
                true
            }
            _ => false,
        }
    }
}
