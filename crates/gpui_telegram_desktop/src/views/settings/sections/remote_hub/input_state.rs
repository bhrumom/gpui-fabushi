//! TextInputController lifecycle, IME preedit, smart invite paste, and form submission handlers.

use gpui::*;
use gpui_telegram_proto::{CloudAuthMethod, UpsertCloudComputerRequest};

use super::parse_assist_invite_paste;
use crate::components::ui::{
    TextInputController, delete_prev_word, pop_last_char, sanitize_paste_text,
};
use crate::i18n::tr_str;
use crate::views::settings::sections::settings_computers::{
    AssistInputField, CloudFormField, SettingsComputersEvent, SettingsComputersPage,
    SettingsComputersSections, SettingsComputersTab, format_assist_id_display,
};

impl SettingsComputersSections {
    pub(crate) fn ensure_form_inputs(&mut self, cx: &mut Context<Self>) {
        if self.input_name.is_none() {
            self.input_name = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_host.is_none() {
            self.input_host = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_port.is_none() {
            self.input_port = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_username.is_none() {
            self.input_username = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_credential.is_none() {
            self.input_credential = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_agent_url.is_none() {
            self.input_agent_url = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_workdir.is_none() {
            self.input_workdir = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_assist_custom_code.is_none() {
            self.input_assist_custom_code = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_assist_target_id.is_none() {
            self.input_assist_target_id = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_assist_target_code.is_none() {
            self.input_assist_target_code = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_hub_search.is_none() {
            self.input_hub_search = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_quick_connect.is_none() {
            self.input_quick_connect = Some(cx.new(|_| TextInputController::new()));
        }
    }

    pub fn is_input_active(&self) -> bool {
        (self.page == SettingsComputersPage::CloudForm && self.form_focus != CloudFormField::None)
            || (self.page == SettingsComputersPage::Overview
                && self.assist_focus != AssistInputField::None)
    }

    fn active_controller(&self) -> Option<&Entity<TextInputController>> {
        if self.page == SettingsComputersPage::CloudForm {
            return match self.form_focus {
                CloudFormField::DisplayName => self.input_name.as_ref(),
                CloudFormField::Host => self.input_host.as_ref(),
                CloudFormField::Port => self.input_port.as_ref(),
                CloudFormField::Username => self.input_username.as_ref(),
                CloudFormField::Credential => self.input_credential.as_ref(),
                CloudFormField::AgentUrl => self.input_agent_url.as_ref(),
                CloudFormField::Workdir => self.input_workdir.as_ref(),
                CloudFormField::None => None,
            };
        }
        if self.page == SettingsComputersPage::Overview {
            return match self.assist_focus {
                AssistInputField::CustomCode => self.input_assist_custom_code.as_ref(),
                AssistInputField::TargetAssistId => self.input_assist_target_id.as_ref(),
                AssistInputField::TargetAccessCode => self.input_assist_target_code.as_ref(),
                AssistInputField::HubSearch => self.input_hub_search.as_ref(),
                AssistInputField::QuickConnectId => self.input_quick_connect.as_ref(),
                AssistInputField::None => None,
            };
        }
        None
    }

    pub fn active_field_text(&self) -> &str {
        if self.page == SettingsComputersPage::CloudForm {
            return match self.form_focus {
                CloudFormField::DisplayName => &self.form_name,
                CloudFormField::Host => &self.form_host,
                CloudFormField::Port => &self.form_port,
                CloudFormField::Username => &self.form_username,
                CloudFormField::Credential => &self.form_credential,
                CloudFormField::AgentUrl => &self.form_agent_url,
                CloudFormField::Workdir => &self.form_workdir,
                CloudFormField::None => "",
            };
        }
        if self.page == SettingsComputersPage::Overview {
            return match self.assist_focus {
                AssistInputField::CustomCode => &self.assist_custom_code_draft,
                AssistInputField::TargetAssistId => &self.assist_target_id_draft,
                AssistInputField::TargetAccessCode => &self.assist_target_code_draft,
                AssistInputField::HubSearch => &self.hub_search_query,
                AssistInputField::QuickConnectId => &self.quick_connect_draft,
                AssistInputField::None => "",
            };
        }
        ""
    }

    fn active_field_mut(&mut self) -> Option<&mut String> {
        if self.page == SettingsComputersPage::CloudForm {
            return match self.form_focus {
                CloudFormField::DisplayName => Some(&mut self.form_name),
                CloudFormField::Host => Some(&mut self.form_host),
                CloudFormField::Port => Some(&mut self.form_port),
                CloudFormField::Username => Some(&mut self.form_username),
                CloudFormField::Credential => Some(&mut self.form_credential),
                CloudFormField::AgentUrl => Some(&mut self.form_agent_url),
                CloudFormField::Workdir => Some(&mut self.form_workdir),
                CloudFormField::None => None,
            };
        }
        if self.page == SettingsComputersPage::Overview {
            return match self.assist_focus {
                AssistInputField::CustomCode => Some(&mut self.assist_custom_code_draft),
                AssistInputField::TargetAssistId => Some(&mut self.assist_target_id_draft),
                AssistInputField::TargetAccessCode => Some(&mut self.assist_target_code_draft),
                AssistInputField::HubSearch => Some(&mut self.hub_search_query),
                AssistInputField::QuickConnectId => Some(&mut self.quick_connect_draft),
                AssistInputField::None => None,
            };
        }
        None
    }

    pub fn active_input_text_and_preedit(&self, cx: &App) -> (String, Option<String>) {
        let committed = self.active_field_text().to_string();
        if let Some(ctrl) = self.active_controller() {
            ctrl.read(cx).text_and_preedit(committed)
        } else {
            (committed, None)
        }
    }

    pub fn clear_active_input(&mut self, cx: &mut Context<Self>) {
        if let Some(ctrl) = self.active_controller().cloned() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_field_mut() {
            dst.clear();
        }
        cx.notify();
    }

    /// Pushes typed or pasted text into the active input, with smart invite auto-split
    /// on Partner Assist ID and Quick-Connect fields.
    pub fn push_input_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let allow_nl = self.page == SettingsComputersPage::CloudForm
            && self.form_focus == CloudFormField::Credential
            && self.form_auth_method == CloudAuthMethod::SshPrivateKey;
        let clean = sanitize_paste_text(text, allow_nl);
        if clean.is_empty() {
            return;
        }
        if let Some(ctrl) = self.active_controller().cloned() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }

        // Smart invite paste: auto-extract 9-digit ID + access code from full invite text.
        if self.page == SettingsComputersPage::Overview
            && matches!(
                self.assist_focus,
                AssistInputField::TargetAssistId | AssistInputField::QuickConnectId
            )
            && clean.chars().count() >= 9
        {
            if let Some((id_digits, maybe_code)) = parse_assist_invite_paste(&clean) {
                let formatted_id = format_assist_id_display(&id_digits);
                if let Some(code) = maybe_code {
                    self.assist_target_id_draft = formatted_id.clone();
                    self.assist_target_code_draft = code;
                    if self.assist_focus == AssistInputField::QuickConnectId {
                        self.quick_connect_draft = formatted_id;
                        self.overview_tab = SettingsComputersTab::RemoteAssist;
                    }
                    self.status_message = Some(
                        tr_str(
                            &self.language_id,
                            "已自动识别并填入 9 位协助码与验证码",
                            "Auto-filled 9-digit Assist ID and access code",
                        )
                        .to_string(),
                    );
                    cx.notify();
                    return;
                } else if clean.chars().any(|c| c.is_alphabetic() || c == ':' || c == '：') {
                    if let Some(dst) = self.active_field_mut() {
                        *dst = formatted_id;
                    }
                    cx.notify();
                    return;
                }
            }
        }

        if let Some(dst) = self.active_field_mut() {
            dst.push_str(&clean);
        }
        cx.notify();
    }

    pub fn handle_non_char_key(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_input_active() {
            return false;
        }
        match key {
            "escape" => {
                self.form_focus = CloudFormField::None;
                self.assist_focus = AssistInputField::None;
                cx.notify();
                true
            }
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
                if self.page == SettingsComputersPage::CloudForm {
                    let order = [
                        CloudFormField::DisplayName,
                        CloudFormField::Host,
                        CloudFormField::Port,
                        CloudFormField::Username,
                        CloudFormField::Credential,
                        CloudFormField::AgentUrl,
                        CloudFormField::Workdir,
                    ];
                    if let Some(pos) = order.iter().position(|f| *f == self.form_focus) {
                        let next = if is_shift {
                            (pos + order.len() - 1) % order.len()
                        } else {
                            (pos + 1) % order.len()
                        };
                        self.form_focus = order[next];
                        cx.notify();
                    }
                    return true;
                }
                if self.overview_tab == SettingsComputersTab::RemoteAssist {
                    self.assist_focus = match self.assist_focus {
                        AssistInputField::TargetAssistId => AssistInputField::TargetAccessCode,
                        AssistInputField::TargetAccessCode => AssistInputField::TargetAssistId,
                        other => other,
                    };
                    cx.notify();
                }
                true
            }
            "enter" => {
                if self.page == SettingsComputersPage::CloudForm {
                    self.submit_cloud_form();
                } else if self.page == SettingsComputersPage::Overview {
                    match self.assist_focus {
                        AssistInputField::CustomCode => {
                            self.submit_assist_custom_code();
                        }
                        AssistInputField::TargetAssistId | AssistInputField::TargetAccessCode => {
                            self.submit_assist_connect();
                        }
                        AssistInputField::QuickConnectId => {
                            self.submit_quick_connect();
                        }
                        AssistInputField::HubSearch | AssistInputField::None => {}
                    }
                }
                cx.notify();
                true
            }
            _ => false,
        }
    }

    pub fn replace_and_mark_input(
        &mut self,
        new_text: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.ensure_form_inputs(cx);
        let commit = self
            .active_controller()
            .cloned()
            .and_then(|c| c.update(cx, |ctrl, _| ctrl.handle_replace_and_mark(new_text)));
        if let Some(txt) = commit.as_ref() {
            if let Some(dst) = self.active_field_mut() {
                dst.push_str(txt);
            }
        }
        cx.notify();
        commit
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<&str>, cx: &mut Context<Self>) {
        self.ensure_form_inputs(cx);
        if let Some(ctrl) = self.active_controller().cloned() {
            ctrl.update(cx, |c, _| {
                c.ime_preedit = preedit.filter(|s| !s.is_empty()).map(str::to_string);
            });
            cx.notify();
        }
    }

    pub fn clear_all_preedits(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        let controllers = [
            self.input_name.clone(),
            self.input_host.clone(),
            self.input_port.clone(),
            self.input_username.clone(),
            self.input_credential.clone(),
            self.input_agent_url.clone(),
            self.input_workdir.clone(),
            self.input_assist_custom_code.clone(),
            self.input_assist_target_id.clone(),
            self.input_assist_target_code.clone(),
            self.input_hub_search.clone(),
            self.input_quick_connect.clone(),
        ];
        for ctrl in controllers.into_iter().flatten() {
            let needs_clear = {
                let r = ctrl.read(cx);
                r.ime_preedit.is_some() || r.just_committed_ime || r.last_ime_commit_at.is_some()
            };
            if needs_clear {
                ctrl.update(cx, |c, _| {
                    c.clear_ime_state();
                });
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
        changed
    }

    pub fn submit_cloud_form(&mut self) -> bool {
        let host = self.form_host.trim().to_string();
        if host.is_empty() {
            self.status_message = Some(
                tr_str(
                    &self.language_id,
                    "请填写云服务器的主机地址或 IP",
                    "Please enter a cloud host or IP address",
                )
                .to_string(),
            );
            return false;
        }
        let port = self.form_port.trim().parse::<u16>().unwrap_or(22);
        let display_name = if self.form_name.trim().is_empty() {
            host.clone()
        } else {
            self.form_name.trim().to_string()
        };
        let username = if self.form_username.trim().is_empty() {
            "root".to_string()
        } else {
            self.form_username.trim().to_string()
        };
        let secret = (!self.form_credential.trim().is_empty())
            .then(|| self.form_credential.trim().to_string());
        let agent_endpoint_url = (!self.form_agent_url.trim().is_empty())
            .then(|| self.form_agent_url.trim().to_string());
        let workdir = (!self.form_workdir.trim().is_empty())
            .then(|| self.form_workdir.trim().to_string());
        let bind_bot_id = if self.form_bind_to_current_bot {
            self.current_bot_id
        } else {
            None
        };

        self.form_focus = CloudFormField::None;
        self.status_message = None;
        self.pending_event = Some(SettingsComputersEvent::SaveCloudServer(
            UpsertCloudComputerRequest {
                node_id: self.editing_node_id.clone(),
                display_name,
                host,
                port,
                username,
                auth_method: self.form_auth_method,
                secret,
                agent_endpoint_url,
                workdir,
                bind_bot_id,
                verify_connection: true,
            },
        ));
        true
    }

}
