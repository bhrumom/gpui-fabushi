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
        let ob = pal.openbot_palette();
        let filtered = filter_integrations(&self.integrations, self.catalog_tab, &self.search_query);
        let mut list = div()
            .id("connect-providers-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.0));

        if filtered.is_empty() {
            list = list.child(
                div()
                    .w_full()
                    .py(px(28.0))
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        lang,
                        "未找到匹配的服务商，请尝试切换「全部」或修改关键词。",
                        "No matching providers. Try switching to All or adjusting your search.",
                    )),
            );
        } else {
            for (idx, item) in filtered.iter().enumerate() {
                list = list.child(self.render_provider_row(item, idx, pal, lang, cx));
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
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .p(px(3.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .child(
                                div()
                                    .id("connect-catalog-popular")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(if self.catalog_tab == ConnectCatalogTab::Popular {
                                        ob.bg_surface()
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.catalog_tab = ConnectCatalogTab::Popular;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "热门", "Popular")),
                            )
                            .child(
                                div()
                                    .id("connect-catalog-all")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(if self.catalog_tab == ConnectCatalogTab::All {
                                        ob.bg_surface()
                                    } else {
                                        rgba(0x00000000)
                                    })
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.catalog_tab = ConnectCatalogTab::All;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "全部", "All")),
                            ),
                    )
                    .child(div().flex_1().child(self.render_text_box(
                        "connect-provider-search",
                        ConnectInputField::Search,
                        &self.search_query,
                        tr_str(
                            lang,
                            "搜索 Fabushi、ChatGPT、Codex、Claude、Copilot、Google Ultra、Ollama…",
                            "Search Fabushi, ChatGPT, Codex, Claude, Copilot, Google Ultra, Ollama…",
                        ),
                        false,
                        false,
                        pal,
                        cx,
                    ))),
            )
            .child(list)
    }

    pub(super) fn render_dynamic_form(
        &self,
        provider_id: &str,
        method_id: &str,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let ob = pal.openbot_palette();
        let Some(method) = self.current_method(provider_id, method_id) else {
            return div().child(tr_str(lang, "未找到连接方式", "Connection method not found"));
        };
        let visible = visible_form_fields(&method.fields, &self.form_answers);
        let mut form_col = div()
            .id("connect-form-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(method.label.clone()),
            );

        for (idx, field) in visible.iter().enumerate() {
            let fid = field.id.clone();
            let mut field_block = div().flex().flex_col().gap(px(5.0)).child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .child(if field.required {
                        format!("{} *", field.label)
                    } else {
                        field.label.clone()
                    }),
            );
            if let Some(ref desc) = field.description {
                field_block = field_block.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(desc.clone()),
                );
            }
            match field.field_type {
                IntegrationFormFieldType::Text | IntegrationFormFieldType::Secret => {
                    let val = form_field_display_string(&self.form_answers, &fid);
                    let ph = field.placeholder.as_deref().unwrap_or("");
                    field_block = field_block.child(self.render_text_box(
                        SharedString::from(format!("connect-form-field-{idx}")),
                        ConnectInputField::FormField(fid),
                        &val,
                        ph,
                        field.field_type == IntegrationFormFieldType::Secret,
                        false,
                        pal,
                        cx,
                    ));
                }
                IntegrationFormFieldType::Select => {
                    let current = form_field_display_string(&self.form_answers, &fid);
                    let mut chips = div().flex().flex_wrap().gap(px(6.0));
                    for (opt_idx, opt) in field.options.iter().enumerate() {
                        let active = current == opt.value;
                        let fid_c = fid.clone();
                        let val_c = opt.value.clone();
                        chips = chips.child(
                            div()
                                .id(SharedString::from(format!("connect-form-opt-{idx}-{opt_idx}")))
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .bg(if active {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                                } else {
                                    ob.bg_control()
                                })
                                .border_1()
                                .border_color(if active {
                                    rgb(pal.accent)
                                } else {
                                    ob.border_strong_hairline()
                                })
                                .text_size(px(12.0))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.form_answers
                                            .insert(fid_c.clone(), Value::String(val_c.clone()));
                                        cx.notify();
                                    }),
                                )
                                .child(opt.label.clone()),
                        );
                    }
                    field_block = field_block.child(chips);
                }
                IntegrationFormFieldType::Boolean => {
                    let checked = form_field_bool(&self.form_answers, &fid);
                    let fid_b = fid.clone();
                    field_block = field_block.child(
                        div()
                            .id(SharedString::from(format!("connect-form-bool-{idx}")))
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_strong_hairline())
                            .text_size(px(12.0))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let cur = form_field_bool(&this.form_answers, &fid_b);
                                    this.form_answers.insert(fid_b.clone(), Value::Bool(!cur));
                                    cx.notify();
                                }),
                            )
                            .child(if checked { "✓ Enabled" } else { "○ Disabled" }),
                    );
                }
            }
            form_col = form_col.child(field_block);
        }

        // Optional account label field for multi-account organization
        form_col = form_col
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_secondary())
                            .child(tr_str(lang, "账号备注名称（可选）", "Account label (optional)")),
                    )
                    .child(self.render_text_box(
                        "connect-form-account-label",
                        ConnectInputField::AccountLabel,
                        &self.account_label_draft,
                        tr_str(lang, "例如：Work Pro / 个人账号", "e.g. Work Pro / Personal"),
                        false,
                        false,
                        pal,
                        cx,
                    )),
            )
            .when_some(self.form_error.clone(), |c, err| {
                c.child(
                    div()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.danger))
                        .child(err),
                )
            })
            .child(
                div()
                    .id("connect-form-submit-btn")
                    .cursor_pointer()
                    .px(px(14.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.accent))
                    .text_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.submit_form(cx);
                        }),
                    )
                    .child(tr_str(lang, "继续连接", "Continue")),
            );
        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(form_col)
    }

}
