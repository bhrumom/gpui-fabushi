//! Official MCP OAuth 2.1 Hub and `fabushi CLI` local IPC installer view.

use gpui::*;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    McpClientPreset, SettingsComputersEvent, SettingsComputersSections,
};
use crate::views::settings::settings_theme_ui::{settings_card, settings_subsection_title};

impl SettingsComputersSections {
    /// Renders the AI & Official MCP OAuth 2.1 Hub + `fabushi CLI` installer tab.
    pub(crate) fn render_ai_mcp_hub_tab(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cli = self.cli_status.as_ref();
        let cli_installed = cli.is_some_and(|c| c.installed);
        let cli_on_path = cli.is_some_and(|c| c.on_path);
        let cli_path_str = cli
            .map(|c| c.display_path())
            .unwrap_or_else(|| "~/.local/bin/fabushi".to_string());
        let cli_msg = cli
            .map(|c| c.status_message.clone())
            .unwrap_or_else(|| {
                tr_str(lang, "点击刷新检测 CLI 状态", "Click refresh to inspect CLI status")
                    .to_string()
            });

        let mut grants_col = settings_card(pal);
        if self.mcp_grants.is_empty() {
            grants_col = grants_col.child(
                div()
                    .p(px(16.0))
                    .text_size(px(12.5))
                    .text_color(rgb(pal.text_secondary))
                    .child(tr_str(
                        lang,
                        "当前没有已授权的官方 MCP AI 客户端令牌。在 Antigravity / Claude / Cursor 中配置上方 MCP 地址并通过 OAuth 授权后，可在此实时查看与吊销权限。",
                        "No active OAuth 2.1 MCP grants yet. Authorized AI clients appear here for inspection and revocation.",
                    )),
            );
        } else {
            for (idx, grant) in self.mcp_grants.iter().enumerate() {
                let fid = grant.family_id.clone();
                let client_label = if grant.client_name.trim().is_empty() {
                    grant.client_id.clone()
                } else {
                    grant.client_name.clone()
                };
                let scopes = grant.scopes.join(", ");
                let btn_id = SharedString::from(format!("sc-revoke-mcp-grant-{idx}"));
                grants_col = grants_col.child(
                    div()
                        .px(px(16.0))
                        .py(px(12.0))
                        .border_b_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.text_primary))
                                        .child(client_label),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(format!(
                                            "scopes: [{}] · devices: {} · connectors: {}",
                                            scopes,
                                            if grant.allowed_node_ids.iter().any(|n| n == "*") {
                                                "all".to_string()
                                            } else if grant.allowed_node_ids.is_empty()
                                                || grant
                                                    .allowed_node_ids
                                                    .iter()
                                                    .any(|n| n == "__none__")
                                            {
                                                "0".to_string()
                                            } else {
                                                grant.allowed_node_ids.len().to_string()
                                            },
                                            if grant.allowed_connector_ids.iter().any(|c| c == "*")
                                            {
                                                "all".to_string()
                                            } else if grant.allowed_connector_ids.is_empty()
                                                || grant
                                                    .allowed_connector_ids
                                                    .iter()
                                                    .any(|c| c == "__none__")
                                            {
                                                "0".to_string()
                                            } else {
                                                grant.allowed_connector_ids.len().to_string()
                                            }
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .id(btn_id)
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(rgb(pal.danger))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_event = Some(
                                            SettingsComputersEvent::RevokeMcpGrant(fid.clone()),
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "吊销授权", "Revoke")),
                        ),
                );
            }
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(settings_subsection_title(
                tr_str(
                    lang,
                    "官方 MCP Remote URL 与一键配置",
                    "Official MCP Endpoint & One-Click Setup",
                ),
                pal,
            ))
            .child(
                settings_card(pal).child(
                    div()
                        .p(px(16.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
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
                                                .text_size(px(11.5))
                                                .text_color(rgb(pal.text_secondary))
                                                .child(tr_str(
                                                    lang,
                                                    "官方 Streamable HTTP + OAuth 2.1 MCP 地址（一次登录，统一连接本账号设备与已连接的 MCP 连接器）",
                                                    "Official Streamable HTTP + OAuth 2.1 MCP URL (devices + connected MCP connectors)",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(pal.accent))
                                                .child(self.mcp_endpoint_url.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .id("sc-mcp-copy-url-btn")
                                                .cursor_pointer()
                                                .px(px(10.0))
                                                .py(px(6.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(pal.accent))
                                                .hover(|s| s.bg(rgb(pal.accent_hover)))
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(pal.active_button_fg))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.pending_event = Some(
                                                            SettingsComputersEvent::CopyMcpClientConfig {
                                                                client_name: "Fabushi MCP URL"
                                                                    .to_string(),
                                                                config_json: this
                                                                    .mcp_endpoint_url
                                                                    .clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "复制 URL", "Copy URL")),
                                        )
                                        .child(
                                            div()
                                                .id("sc-mcp-refresh-grants-btn")
                                                .cursor_pointer()
                                                .px(px(10.0))
                                                .py(px(6.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(pal.input_bg))
                                                .border_1()
                                                .border_color(rgb(pal.border_fg))
                                                .text_size(px(12.0))
                                                .text_color(rgb(pal.text_primary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.pending_event = Some(
                                                            SettingsComputersEvent::RefreshMcpGrants,
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "刷新授权", "Refresh Grants")),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .children(
                                    [
                                        (McpClientPreset::Antigravity, "sc-mcp-copy-antigravity"),
                                        (McpClientPreset::Claude, "sc-mcp-copy-claude"),
                                        (McpClientPreset::Cursor, "sc-mcp-copy-cursor"),
                                        (McpClientPreset::VsCode, "sc-mcp-copy-vscode"),
                                    ]
                                    .into_iter()
                                    .map(|(preset, id)| {
                                        div()
                                            .id(id)
                                            .cursor_pointer()
                                            .px(px(11.0))
                                            .py(px(6.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(pal.accent))
                                            .hover(|s| s.bg(rgb(pal.accent_hover)))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.active_button_fg))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.trigger_copy_mcp_preset(preset);
                                                    cx.notify();
                                                }),
                                            )
                                            .child(format!(
                                                "{} {}",
                                                tr_str(lang, "复制配置:", "Copy"),
                                                preset.display_name()
                                            ))
                                    }),
                                ),
                        ),
                ),
            )
            .child(settings_subsection_title(
                tr_str(lang, "已授权的 AI MCP 客户端 (OAuth 2.1)", "Authorized MCP Clients"),
                pal,
            ))
            .child(grants_col)
            .child(settings_subsection_title(
                tr_str(lang, "fabushi CLI 与本地 IPC 守护通道", "fabushi CLI & Local IPC Host"),
                pal,
            ))
            .child(
                settings_card(pal).child(
                    div()
                        .p(px(16.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(pal.text_primary))
                                        .child(format!(
                                            "fabushi CLI · {} · {}",
                                            if cli_installed {
                                                tr_str(lang, "已安装", "Installed")
                                            } else {
                                                tr_str(lang, "未安装到系统路径", "Not Installed")
                                            },
                                            if cli_on_path {
                                                "PATH OK"
                                            } else {
                                                tr_str(lang, "未在 PATH 中", "Not in PATH")
                                            }
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(format!("{cli_path_str} · {cli_msg}")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("sc-cli-refresh-btn")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(8.0))
                                        .bg(rgb(pal.input_bg))
                                        .border_1()
                                        .border_color(rgb(pal.border_fg))
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.pending_event =
                                                    Some(SettingsComputersEvent::RefreshCliStatus);
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "检测状态", "Check PATH")),
                                )
                                .child(
                                    div()
                                        .id("sc-cli-install-btn")
                                        .cursor_pointer()
                                        .px(px(12.0))
                                        .py(px(6.0))
                                        .rounded(px(8.0))
                                        .bg(rgb(pal.accent))
                                        .hover(|s| s.bg(rgb(pal.accent_hover)))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.pending_event =
                                                    Some(SettingsComputersEvent::InstallFabushiCli);
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "一键安装 CLI 到 PATH", "Install CLI")),
                                ),
                        ),
                ),
            )
            .into_any_element()
    }
}
