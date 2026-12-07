//! Cloud PC creation & edit form and shared detail back navigation bar.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::CloudAuthMethod;

use crate::components::ui::TextInputController;
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::render_ime_text_preview;
use crate::views::settings::sections::settings_computers::{
    CloudFormField, SettingsComputersEvent, SettingsComputersSections,
};
use crate::views::settings::settings_theme_ui::{settings_card, settings_container};

impl SettingsComputersSections {
    pub(crate) fn detail_back_bar(
        &self,
        title: Option<&str>,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("sc-detail-back-bar")
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(13.5))
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(pal.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.open_overview();
                    this.pending_event = Some(SettingsComputersEvent::BackToOverview);
                    cx.notify();
                }),
            )
            .child(tg_icon(IconName::BackArrow, 15.0, pal.accent))
            .child(
                title
                    .unwrap_or_else(|| tr_str(lang, "返回设备列表", "Back to Devices"))
                    .to_string(),
            )
            .into_any_element()
    }

    /// Renders the Cloud PC creation/edit form.
    pub(crate) fn render_cloud_form(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let auth_choices = [
            (
                CloudAuthMethod::SshPassword,
                tr_str(lang, "SSH 密码", "SSH Password"),
            ),
            (
                CloudAuthMethod::SshPrivateKey,
                tr_str(lang, "SSH 私钥", "SSH Private Key"),
            ),
            (
                CloudAuthMethod::AgentHttpToken,
                tr_str(lang, "Agent HTTP Token", "Agent HTTP Token"),
            ),
        ];

        settings_container(pal)
            .child(self.detail_back_bar(
                Some(tr_str(lang, "配置云服务器", "Configure Cloud Server")),
                pal,
                lang,
                cx,
            ))
            .when_some(self.status_message.as_ref(), |col, msg| {
                col.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.danger))
                        .child(msg.clone()),
                )
            })
            .child(
                settings_card(pal)
                    .p(px(16.0))
                    .gap(px(12.0))
                    .child(self.form_field_box(
                        "sc-f-name",
                        tr_str(lang, "名称", "Display Name"),
                        &self.form_name,
                        self.input_name.as_ref(),
                        CloudFormField::DisplayName,
                        "prod-cloud-01",
                        false,
                        pal,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div().flex_1().child(self.form_field_box(
                                    "sc-f-host",
                                    tr_str(lang, "主机地址 / IP", "Host / IP"),
                                    &self.form_host,
                                    self.input_host.as_ref(),
                                    CloudFormField::Host,
                                    "203.0.113.10",
                                    false,
                                    pal,
                                    cx,
                                )),
                            )
                            .child(
                                div().w(px(110.0)).child(self.form_field_box(
                                    "sc-f-port",
                                    tr_str(lang, "端口", "Port"),
                                    &self.form_port,
                                    self.input_port.as_ref(),
                                    CloudFormField::Port,
                                    "22",
                                    false,
                                    pal,
                                    cx,
                                )),
                            ),
                    )
                    .child(self.form_field_box(
                        "sc-f-user",
                        tr_str(lang, "用户名", "Username"),
                        &self.form_username,
                        self.input_username.as_ref(),
                        CloudFormField::Username,
                        "root",
                        false,
                        pal,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(lang, "认证方式", "Auth Method")),
                            )
                            .child(div().flex().flex_wrap().gap(px(6.0)).children(
                                auth_choices.into_iter().enumerate().map(|(i, (method, label))| {
                                    let active = self.form_auth_method == method;
                                    div()
                                        .id(("sc-auth-method", i))
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(8.0))
                                        .bg(if active {
                                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                                        } else {
                                            rgb(pal.input_bg).into()
                                        })
                                        .border_1()
                                        .border_color(rgb(if active {
                                            pal.accent
                                        } else {
                                            pal.border_fg
                                        }))
                                        .text_size(px(12.0))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(if active {
                                            pal.accent
                                        } else {
                                            pal.text_primary
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.form_auth_method = method;
                                                cx.notify();
                                            }),
                                        )
                                        .child(label.to_string())
                                }),
                            )),
                    )
                    .child(self.form_field_box(
                        "sc-f-cred",
                        tr_str(lang, "密码 / 私钥 / Token", "Password / Private Key / Token"),
                        &self.form_credential,
                        self.input_credential.as_ref(),
                        CloudFormField::Credential,
                        if self.form_auth_method == CloudAuthMethod::SshPrivateKey {
                            "-----BEGIN OPENSSH PRIVATE KEY-----"
                        } else {
                            "••••••••"
                        },
                        self.form_auth_method == CloudAuthMethod::SshPassword,
                        pal,
                        cx,
                    ))
                    .child(self.form_field_box(
                        "sc-f-agent-url",
                        tr_str(lang, "Agent URL (可选)", "Agent URL (Optional)"),
                        &self.form_agent_url,
                        self.input_agent_url.as_ref(),
                        CloudFormField::AgentUrl,
                        "http://203.0.113.10:8787",
                        false,
                        pal,
                        cx,
                    ))
                    .child(self.form_field_box(
                        "sc-f-workdir",
                        tr_str(lang, "工作目录", "Workdir"),
                        &self.form_workdir,
                        self.input_workdir.as_ref(),
                        CloudFormField::Workdir,
                        "/workspace",
                        false,
                        pal,
                        cx,
                    ))
                    .child(
                        div()
                            .id("sc-f-bind-bot-toggle")
                            .cursor_pointer()
                            .py(px(6.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.form_bind_to_current_bot = !this.form_bind_to_current_bot;
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(pal.text_primary))
                                            .child(tr_str(
                                                lang,
                                                "绑定到当前 Bot",
                                                "Bind to Current Bot",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(match self.current_bot_id {
                                                Some(bid) => format!("Bot #{bid}"),
                                                None => tr_str(
                                                    lang,
                                                    "当前未在 Bot 对话中打开",
                                                    "No active Bot selected",
                                                )
                                                .to_string(),
                                            }),
                                    ),
                            )
                            .child(super::render_toggle_pill(self.form_bind_to_current_bot, pal)),
                    )
                    .child(
                        div()
                            .pt(px(6.0))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("sc-f-cancel-btn")
                                    .cursor_pointer()
                                    .px(px(14.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(rgb(pal.border_fg))
                                    .text_size(px(12.5))
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.open_overview();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "取消", "Cancel")),
                            )
                            .child(
                                div()
                                    .id("sc-f-save-btn")
                                    .cursor_pointer()
                                    .px(px(16.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.accent))
                                    .hover(|s| s.bg(rgb(pal.accent_hover)))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.active_button_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.submit_cloud_form();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(
                                        lang,
                                        "测试连接并保存到云端",
                                        "Test & Save to Cloud",
                                    )),
                            ),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn form_field_box(
        &self,
        id: &'static str,
        label: &str,
        value: &str,
        ctrl: Option<&Entity<TextInputController>>,
        field: CloudFormField,
        placeholder: &str,
        masked: bool,
        pal: TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let focused = self.form_focus == field;
        let (committed, preedit) = ctrl
            .map(|c| c.read(cx).text_and_preedit(value.to_string()))
            .unwrap_or_else(|| (value.to_string(), None));

        div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_secondary))
                    .child(label.to_string()),
            )
            .child(
                div()
                    .id(id)
                    .cursor_text()
                    .min_h(px(36.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(rgb(if focused { pal.accent } else { pal.border_fg }))
                    .flex()
                    .items_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.ensure_form_inputs(cx);
                            this.form_focus = field;
                            cx.notify();
                        }),
                    )
                    .child(render_ime_text_preview(
                        &committed,
                        preedit.as_deref(),
                        placeholder,
                        focused,
                        masked,
                        pal.text_primary,
                        pal,
                    )),
            )
    }
}
