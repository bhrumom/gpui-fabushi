//! GPUI rendering for the Multi-Account Manager tab (switch/activate, rename, confirm-revoke
//! with fallback, `+ Add`) and the Well-Known / `magpie://import` / `auth.json` Import tab (`OC-F28`).

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::openbot_model_picker::render_provider_icon;
use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

use super::accounts::{parse_import_input, ImportPayloadPreview};
use super::catalog::provider_icon_key;
use super::modal::{ConnectInputField, ConnectProviderModal};

impl ConnectProviderModal {
    pub(super) fn render_accounts_tab(&self, pal: TdesktopThemePalette, lang: &str, cx: &mut Context<Self>) -> Div {
        let ob = pal.openbot_palette();
        let items = self
            .accounts
            .accounts_for_integration(self.accounts.filter_integration_id.as_deref());
        let mut col = div()
            .id("connect-accounts-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.0));

        if let Some(ref confirm_id) = self.accounts.pending_remove_credential_id {
            let label = self
                .accounts
                .find_credential(confirm_id)
                .map(|c| c.label.clone())
                .unwrap_or_else(|| confirm_id.clone());
            col = col.child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.35))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(if self.accounts.confirming_remove_is_active {
                                format!(
                                    "{} ({label})",
                                    tr_str(
                                        lang,
                                        "确认撤销当前激活账号？将自动切换到下一个备用账号",
                                        "Confirm revoking active account? Remaining account will become active fallback",
                                    )
                                )
                            } else {
                                format!(
                                    "{} ({label})",
                                    tr_str(lang, "确认撤销并移除此账号？", "Confirm revoking & removing account?")
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("connect-confirm-remove-account-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(pal.danger))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.confirm_and_remove_account(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "确认撤销", "Confirm revoke")),
                            )
                            .child(
                                div()
                                    .id("connect-cancel-remove-account-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(12.0))
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.accounts.cancel_remove_account();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "取消", "Cancel")),
                            ),
                    ),
            );
        }

        if items.is_empty() {
            col = col.child(
                div()
                    .w_full()
                    .py(px(28.0))
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        lang,
                        "尚未连接任何账号，点击下方「+ 添加账号」开始连接。",
                        "No connected accounts yet. Click '+ Add account' to link a provider.",
                    )),
            );
        } else {
            for (idx, cred) in items.iter().enumerate() {
                let cid_act = cred.credential_id.clone();
                let cid_ren = cred.credential_id.clone();
                let cid_rem = cred.credential_id.clone();
                let is_renaming = self
                    .accounts
                    .renaming_credential_id
                    .as_deref()
                    == Some(cred.credential_id.as_str());
                col = col.child(
                    div()
                        .w_full()
                        .p(px(11.0))
                        .rounded(px(10.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(if cred.active {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(render_provider_icon(
                                            provider_icon_key(&cred.integration_id),
                                            16.0,
                                            ob.text_primary(),
                                            true,
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .flex()
                                                .flex_col()
                                                .child(
                                                    div()
                                                        .text_size(px(13.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.text_primary())
                                                        .child(cred.label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .text_color(ob.text_muted())
                                                        .child(format!(
                                                            "{} · {}{}",
                                                            cred.integration_id,
                                                            cred.value_kind,
                                                            cred.email
                                                                .as_deref()
                                                                .map(|e| format!(" · {e}"))
                                                                .unwrap_or_default()
                                                        )),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .when(!cred.active, |r| {
                                            r.child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "connect-acct-activate-{idx}"
                                                    )))
                                                    .cursor_pointer()
                                                    .px(px(9.0))
                                                    .py(px(5.0))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(pal.accent))
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.switch_activate_account(
                                                                cid_act.clone(),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "切换激活", "Activate")),
                                            )
                                        })
                                        .when(cred.active, |r| {
                                            r.child(
                                                div()
                                                    .px(px(8.0))
                                                    .py(px(4.0))
                                                    .rounded(px(999.0))
                                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                                        0x10B981, 0.16,
                                                    ))
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(0x10B981))
                                                    .child(tr_str(lang, "当前激活", "Active")),
                                            )
                                        })
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "connect-acct-rename-{idx}"
                                                )))
                                                .cursor_pointer()
                                                .px(px(8.0))
                                                .py(px(5.0))
                                                .rounded(px(7.0))
                                                .bg(ob.bg_control())
                                                .text_size(px(11.5))
                                                .text_color(ob.text_secondary())
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if this.accounts.begin_rename(&cid_ren) {
                                                            this.active_input =
                                                                ConnectInputField::RenameAccount;
                                                        }
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "重命名", "Rename")),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "connect-acct-revoke-{idx}"
                                                )))
                                                .cursor_pointer()
                                                .px(px(8.0))
                                                .py(px(5.0))
                                                .rounded(px(7.0))
                                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                                    pal.danger, 0.14,
                                                ))
                                                .text_size(px(11.5))
                                                .text_color(rgb(pal.danger))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.accounts
                                                            .request_remove_account(&cid_rem);
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "撤销", "Revoke")),
                                        ),
                                ),
                        )
                        .when(is_renaming, |card| {
                            card.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(div().flex_1().child(self.render_text_box(
                                        SharedString::from(format!("connect-rename-input-{idx}")),
                                        ConnectInputField::RenameAccount,
                                        &self.accounts.rename_draft,
                                        tr_str(lang, "输入新账号名称", "New account label"),
                                        false,
                                        false,
                                        pal,
                                        cx,
                                    )))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "connect-rename-save-{idx}"
                                            )))
                                            .cursor_pointer()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(pal.accent))
                                            .text_size(px(12.0))
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.submit_rename_account(cx);
                                                }),
                                            )
                                            .child(tr_str(lang, "保存", "Save")),
                                    ),
                            )
                        }),
                );
            }
        }

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(ob.text_secondary())
                            .child(tr_str(
                                lang,
                                "管理所有已连接的多账号凭据（切换、重命名、撤销回退）",
                                "Manage connected multi-account credentials (switch, rename, revoke)",
                            )),
                    )
                    .child(
                        div()
                            .id("connect-accounts-add-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.accent))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    let filter = this.accounts.filter_integration_id.clone();
                                    this.start_add_account(filter, cx);
                                }),
                            )
                            .child(tr_str(lang, "+ 添加账号", "+ Add account")),
                    ),
            )
            .child(col)
    }

    pub(super) fn render_import_tab(&self, pal: TdesktopThemePalette, lang: &str, cx: &mut Context<Self>) -> Div {
        let ob = pal.openbot_palette();
        let preview_text = (!self.import_payload_draft.trim().is_empty()).then(|| {
            match parse_import_input(&self.import_payload_draft) {
                Ok(ImportPayloadPreview::MagpieImportLink(spec)) => {
                    format!("magpie://import → {} ({})", spec.name, spec.id)
                }
                Ok(ImportPayloadPreview::OpenCodeCredentialsJson {
                    format_label,
                    credential_count,
                    ..
                }) => format!("{format_label} → {credential_count} credential(s)"),
                Err(err) => err,
            }
        });

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("connect-import-tab-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
            .child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(
                                lang,
                                "组织 Well-Known 发现 (/.well-known/opencode)",
                                "Organization Well-Known URL (/.well-known/opencode)",
                            )),
                    )
                    .child(self.render_text_box(
                        "connect-wellknown-url-input",
                        ConnectInputField::WellKnownUrl,
                        &self.wellknown_url_draft,
                        "https://ai.company.com",
                        false,
                        false,
                        pal,
                        cx,
                    ))
                    .child(
                        div()
                            .id("connect-wellknown-submit-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.accent))
                            .text_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_wellknown_origin(cx);
                                }),
                            )
                            .child(if self.wellknown_loading {
                                tr_str(lang, "发现中…", "Discovering…")
                            } else {
                                tr_str(lang, "发现并添加组织", "Discover & register")
                            }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(
                                lang,
                                "导入 Fabushi 凭据 JSON (兼容 OpenCode 格式) 或 magpie://import 链接",
                                "Import Fabushi Credentials JSON (OpenCode compat) or magpie://import link",
                            )),
                    )
                    .child(self.render_text_box(
                        "connect-import-payload-input",
                        ConnectInputField::ImportPayload,
                        &self.import_payload_draft,
                        "magpie://import?preset=... or {\"credentials\": [...]}",
                        false,
                        true,
                        pal,
                        cx,
                    ))
                    .when_some(preview_text, |c, txt| {
                        c.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_secondary())
                                .child(txt),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("connect-import-submit-btn")
                                    .cursor_pointer()
                                    .flex_1()
                                    .px(px(12.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(pal.accent))
                                    .text_center()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.submit_import_payload(cx);
                                        }),
                                    )
                                    .child(if self.import_loading {
                                        tr_str(lang, "导入中…", "Importing…")
                                    } else {
                                        tr_str(lang, "导入凭据", "Import credentials")
                                    }),
                            )
                            .child(
                                div()
                                    .id("connect-export-json-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .text_size(px(12.0))
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.export_credentials_to_clipboard(cx);
                                        }),
                                    )
                                    .child(tr_str(
                                        lang,
                                        "导出 Fabushi 凭据 JSON (兼容 OpenCode 格式)",
                                        "Export Fabushi JSON (OpenCode compat)",
                                    )),
                            ),
                    ),
            )
            )
    }

}
