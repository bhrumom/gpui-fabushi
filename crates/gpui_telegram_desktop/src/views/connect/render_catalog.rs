//! GPUI rendering for Popular/All provider search catalog, 5-method picker, and dynamic
//! conditional `FormFields` inside [`ConnectProviderModal`] (`OC-F28`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::{
    IntegrationConnectMethodKind, IntegrationFormFieldType, IntegrationViewDto,
};
use serde_json::Value;

use crate::components::openbot_model_picker::render_provider_icon;
use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::stage::openbot_stage_chrome::{openbot_stage_icon, OpenBotStageIcon};

use super::catalog::{
    catalog_hints_for, filter_integrations, method_kind_badge, provider_icon_key,
    ConnectCatalogTab,
};
use super::forms::{form_field_bool, form_field_display_string, visible_form_fields};
use super::modal::{ConnectInputField, ConnectProviderModal};

impl ConnectProviderModal {
    fn render_provider_row(
        &self,
        item: &IntegrationViewDto,
        idx: usize,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let ob = pal.openbot_palette();
        let expanded = self
            .selected_provider_id
            .as_deref()
            .is_some_and(|sel| sel.eq_ignore_ascii_case(&item.id));
        let pid_click = item.id.clone();
        let icon_key = provider_icon_key(&item.id);
        let is_first_party = super::catalog::is_first_party_integration(&item.id);
        let badge = catalog_hints_for(&item.id).map(|h| {
            if lang.starts_with("zh") {
                h.badge_zh
            } else {
                h.badge_en
            }
        });

        let mut card = div()
            .w_full()
            .rounded(px(10.0))
            .bg(if expanded {
                ob.bg_control()
            } else {
                ob.bg_surface()
            })
            .border_1()
            .border_color(if expanded {
                ob.accent()
            } else if is_first_party {
                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.36)
            } else {
                ob.border_hairline()
            })
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("connect-provider-row-{idx}")))
                    .cursor_pointer()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.select_provider(&pid_click, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(render_provider_icon(icon_key, 18.0, ob.text_primary(), true))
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
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ob.text_primary())
                                                    .child(item.name.clone()),
                                            )
                                            .when_some(badge, |r, b| {
                                                r.child(
                                                    div()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(5.0))
                                                        .bg(if is_first_party {
                                                            TdesktopThemePalette::rgba_with_alpha(
                                                                pal.accent, 0.16,
                                                            )
                                                        } else {
                                                            ob.bg_control_active()
                                                        })
                                                        .text_size(px(10.5))
                                                        .font_weight(if is_first_party {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(if is_first_party {
                                                            rgb(pal.accent)
                                                        } else {
                                                            ob.text_secondary()
                                                        })
                                                        .child(b),
                                                )
                                            }),
                                    )
                                    .when_some(item.description.clone(), |c, d| {
                                        c.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_muted())
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(d),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(item.connected_count > 0, |r| {
                                r.child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.16))
                                        .text_size(px(11.0))
                                        .text_color(rgb(0x10B981))
                                        .child(format!("{} ✓", item.connected_count)),
                                )
                            })
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::ChevronRight,
                                13.0,
                                ob.text_muted(),
                            )),
                    ),
            );

        if expanded {
            let mut methods_col = div()
                .w_full()
                .px(px(12.0))
                .pb(px(10.0))
                .pt(px(6.0))
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(6.0));
            for (m_idx, method) in item.methods.iter().enumerate() {
                let pid_m = item.id.clone();
                let mid_m = method.id.clone();
                let kind_badge = method_kind_badge(method.kind, lang);
                let is_oauth = method.kind == IntegrationConnectMethodKind::OAuth;
                methods_col = methods_col.child(
                    div()
                        .id(SharedString::from(format!("connect-method-{idx}-{m_idx}")))
                        .cursor_pointer()
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(if is_oauth {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12)
                        } else {
                            ob.bg_surface()
                        })
                        .border_1()
                        .border_color(if is_oauth {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.34)
                        } else {
                            ob.border_strong_hairline()
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.select_method(&pid_m, &mid_m, cx);
                            }),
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
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(method.label.clone()),
                                )
                                .when_some(method.description.clone(), |c, d| {
                                    c.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_muted())
                                            .child(d),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(ob.bg_control_active())
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_secondary())
                                .child(kind_badge),
                        ),
                );
            }
            card = card.child(methods_col);
        }

        card
    }

    pub(super) fn render_catalog_choosing(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Div {
    let _ = cx;
    div().p(px(16.0)).text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(tr_str(lang, "选择 AI 提供商", "Choose AI Provider"))
}

    pub(super) fn render_dynamic_form(
        &self,
        provider_id: &str,
        method_id: &str,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Div {
    let _ = (method_id, cx);
    div().p(px(16.0)).text_size(px(13.0)).text_color(rgb(pal.text_primary)).child(format!("{}: {provider_id}", tr_str(lang, "配置", "Configure")))
}

}
