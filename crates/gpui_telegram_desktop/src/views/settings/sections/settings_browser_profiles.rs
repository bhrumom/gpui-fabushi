//! Native `Settings > Browser` section for **Fabushi Fingerprint Browser Profiles** (`v2.57.0`).
//!
//! Renders inside `SettingsBrowserSections` using `settings_section_block` + `settings_group_card`
//! with strictly redacted proxy summaries (never plaintext credentials), live semantic status dots,
//! audit score pills, Bot/AI accessibility indicators, and 1-click curated template chips.

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::openbot_palette::OpenBotPalette;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::browser::fingerprint_state::{
    score_badge_rgb, FP_STATUS_GREEN_RGB, QUICK_TEMPLATE_PRESETS,
};
use crate::views::browser::openbot_browser_chrome::browser_profile_hue_color;
use crate::views::settings::sections::settings_browser::{
    SettingsBrowserEvent, SettingsBrowserSections,
};
use crate::views::settings::settings_theme_ui::{settings_group_card, settings_section_block};

fn rgb_alpha(hex: u32, alpha: f32) -> Rgba {
    TdesktopThemePalette::rgba_with_alpha(hex, alpha)
}

impl SettingsBrowserSections {
    /// Renders the `指纹浏览器环境 / Fingerprint Profiles` grouped-card section in `Settings > Browser`.
    pub(crate) fn render_fingerprint_profiles_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");

        let profiles = &self.snapshot.fingerprint_profiles;
        let default_id = self.snapshot.default_fingerprint_profile_id.as_deref();
        let total_count = profiles.len();
        let synced_count = profiles.iter().filter(|p| p.e2ee_synced).count();
        let bot_ready_count = profiles.iter().filter(|p| p.bot_accessible).count();

        let mut rows: Vec<AnyElement> = Vec::new();

        // 1. Summary Header Row
        rows.push(
            div()
                .w_full()
                .px(px(pal.scaled_px(16.0)))
                .py(px(pal.scaled_px(13.0)))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(pal.scaled_px(10.0)))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(pal.scaled_px(8.0)))
                        .child(
                            div()
                                .text_size(px(pal.scaled_px(13.5)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(if is_zh {
                                    format!("共 {total_count} 个隔离环境")
                                } else {
                                    format!("{total_count} Isolated Profiles")
                                }),
                        )
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(rgb_alpha(FP_STATUS_GREEN_RGB, 0.14))
                                .text_size(px(pal.scaled_px(11.0)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(FP_STATUS_GREEN_RGB))
                                .child(if is_zh {
                                    format!("E2EE 加密同步 {synced_count}/{total_count}")
                                } else {
                                    format!("E2EE Synced {synced_count}/{total_count}")
                                }),
                        )
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(ob.accent_soft())
                                .text_size(px(pal.scaled_px(11.0)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.accent_text())
                                .child(if is_zh {
                                    format!("Bot/AI 可用 {bot_ready_count}")
                                } else {
                                    format!("Bot/AI Ready {bot_ready_count}")
                                }),
                        ),
                )
                .child(
                    div()
                        .id("settings-browser-fp-open-studio")
                        .h(px(pal.scaled_px(28.0)))
                        .px(px(pal.scaled_px(11.0)))
                        .rounded(px(7.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(pal.scaled_px(12.0)))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.emit_event(SettingsBrowserEvent::OpenFingerprintStudio {
                                    profile_id: None,
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(&lang, "打开指纹工作台 ↗", "Open Studio ↗")),
                )
                .into_any_element(),
        );

        // 2. Compact Profile Rows
        if profiles.is_empty() {
            rows.push(
                div()
                    .w_full()
                    .px(px(pal.scaled_px(16.0)))
                    .py(px(pal.scaled_px(14.0)))
                    .text_size(px(pal.scaled_px(12.5)))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        &lang,
                        "尚未创建独立指纹环境。每个环境均拥有隔离的 Cookie/存储目录、256-bit 确定性硬件噪声种子、Vault 加密代理以及跨设备 E2EE 云端登录态同步。",
                        "No isolated fingerprint profiles yet. Each profile gets dedicated storage, a deterministic 256-bit noise seed, Vault-sealed proxy support, and E2EE cloud login sync.",
                    ))
                    .into_any_element(),
            );
        } else {
            for (idx, item) in profiles.iter().enumerate() {
                let is_default = default_id == Some(item.id.as_str());
                let hue_col = browser_profile_hue_color(item.color_hue, &ob);
                let proxy_dot = item.effective_proxy_dot_rgb();
                let proxy_line = if item.is_proxied() {
                    format!("{} · {}", item.os_badge, item.proxy_summary)
                } else {
                    item.pill_os_geo_summary(is_zh)
                };
                let profile_tracked_sites = self
                    .snapshot
                    .keepalive_sites
                    .iter()
                    .filter(|s| s.profile_id == item.id)
                    .count();
                let pid_new_tab = item.id.clone();
                let pid_open = item.id.clone();
                let pid_audit = item.id.clone();
                let pid_default = item.id.clone();
                let pid_del = item.id.clone();
                let bot_badge_text = if !item.bound_bot_ids.is_empty() {
                    Some(format!("Bot×{}", item.bound_bot_ids.len()))
                } else if item.bot_accessible {
                    Some(if is_zh { "AI 可调用" } else { "Bot Ready" }.to_string())
                } else {
                    None
                };

                rows.push(
                    div()
                        .id(SharedString::from(format!("settings-fp-profile-row-{idx}")))
                        .w_full()
                        .px(px(pal.scaled_px(16.0)))
                        .py(px(pal.scaled_px(11.0)))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(pal.scaled_px(10.0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.0))
                                .flex()
                                .items_center()
                                .gap(px(pal.scaled_px(10.0)))
                                .child(
                                    div()
                                        .w(px(9.0))
                                        .h(px(9.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(hue_col),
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
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(pal.scaled_px(13.5)))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.text_primary())
                                                        .child(item.name.clone()),
                                                )
                                                .when(is_default, |r| {
                                                    r.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.0))
                                                            .rounded_full()
                                                            .bg(ob.accent_soft())
                                                            .text_size(px(10.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(ob.accent_text())
                                                            .child(tr_str(&lang, "默认", "Default")),
                                                    )
                                                })
                                                .when(item.e2ee_synced, |r| {
                                                    r.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.0))
                                                            .rounded_full()
                                                            .bg(rgb_alpha(FP_STATUS_GREEN_RGB, 0.14))
                                                            .text_size(px(10.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(FP_STATUS_GREEN_RGB))
                                                            .child(if profile_tracked_sites > 0 {
                                                                if is_zh {
                                                                    format!("云端已同步 · {profile_tracked_sites} 个登录态")
                                                                } else {
                                                                    format!("Cloud Synced · {profile_tracked_sites} login(s)")
                                                                }
                                                            } else if is_zh {
                                                                "云端已同步".to_string()
                                                            } else {
                                                                "Cloud Synced".to_string()
                                                            }),
                                                    )
                                                })
                                                .when(!item.e2ee_synced && profile_tracked_sites > 0, |r| {
                                                    r.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.0))
                                                            .rounded_full()
                                                            .bg(ob.bg_control())
                                                            .border_1()
                                                            .border_color(ob.border_hairline())
                                                            .text_size(px(10.0))
                                                            .text_color(ob.text_secondary())
                                                            .child(if is_zh {
                                                                format!("{profile_tracked_sites} 个活跃登录态")
                                                            } else {
                                                                format!("{profile_tracked_sites} active login(s)")
                                                            }),
                                                    )
                                                })
                                                .when_some(item.audit_score, |r, score| {
                                                    let sc_rgb = score_badge_rgb(score);
                                                    r.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.0))
                                                            .rounded_full()
                                                            .bg(rgb_alpha(sc_rgb, 0.14))
                                                            .text_size(px(10.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(sc_rgb))
                                                            .child(format!("{score}/100")),
                                                    )
                                                })
                                                .when_some(bot_badge_text, |r, label| {
                                                    r.child(
                                                        div()
                                                            .px(px(6.0))
                                                            .py(px(1.0))
                                                            .rounded_full()
                                                            .bg(ob.bg_control())
                                                            .border_1()
                                                            .border_color(ob.border_hairline())
                                                            .text_size(px(10.0))
                                                            .text_color(ob.text_secondary())
                                                            .child(label),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .w(px(6.0))
                                                        .h(px(6.0))
                                                        .rounded_full()
                                                        .flex_shrink_0()
                                                        .bg(rgb(proxy_dot)),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(px(pal.scaled_px(11.5)))
                                                        .text_color(ob.text_muted())
                                                        .child(format!(
                                                            "{proxy_line} · {}",
                                                            item.seed_short
                                                        )),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(settings_fp_btn(
                                    SharedString::from(format!("settings-fp-new-tab-{idx}")),
                                    tr_str(&lang, "打开标签页", "Open Tab"),
                                    false,
                                    &ob,
                                    cx.listener(move |this, _, _, cx| {
                                        this.emit_event(
                                            SettingsBrowserEvent::OpenFingerprintProfileNewTab(
                                                pid_new_tab.clone(),
                                            ),
                                        );
                                        cx.notify();
                                    }),
                                ))
                                .child(settings_fp_btn(
                                    SharedString::from(format!("settings-fp-open-{idx}")),
                                    tr_str(&lang, "工作台 ↗", "Studio ↗"),
                                    false,
                                    &ob,
                                    cx.listener(move |this, _, _, cx| {
                                        this.emit_event(
                                            SettingsBrowserEvent::OpenFingerprintStudio {
                                                profile_id: Some(pid_open.clone()),
                                            },
                                        );
                                        cx.notify();
                                    }),
                                ))
                                .child(settings_fp_btn(
                                    SharedString::from(format!("settings-fp-audit-{idx}")),
                                    tr_str(&lang, "自检", "Audit"),
                                    false,
                                    &ob,
                                    cx.listener(move |this, _, _, cx| {
                                        this.emit_event(
                                            SettingsBrowserEvent::AuditFingerprintProfile(
                                                pid_audit.clone(),
                                            ),
                                        );
                                        cx.notify();
                                    }),
                                ))
                                .child(settings_fp_btn(
                                    SharedString::from(format!("settings-fp-default-{idx}")),
                                    if is_default {
                                        tr_str(&lang, "取消默认", "Unset Default")
                                    } else {
                                        tr_str(&lang, "设为默认", "Set Default")
                                    },
                                    false,
                                    &ob,
                                    cx.listener(move |this, _, _, cx| {
                                        let next = if is_default {
                                            None
                                        } else {
                                            Some(pid_default.clone())
                                        };
                                        this.emit_event(
                                            SettingsBrowserEvent::SelectDefaultFingerprintProfile(
                                                next,
                                            ),
                                        );
                                        cx.notify();
                                    }),
                                ))
                                .child(settings_fp_btn(
                                    SharedString::from(format!("settings-fp-delete-{idx}")),
                                    tr_str(&lang, "删除", "Delete"),
                                    true,
                                    &ob,
                                    cx.listener(move |this, _, _, cx| {
                                        this.emit_event(
                                            SettingsBrowserEvent::DeleteFingerprintProfile(
                                                pid_del.clone(),
                                            ),
                                        );
                                        cx.notify();
                                    }),
                                )),
                        )
                        .into_any_element(),
                );
            }
        }

        // 3. Quick-Create Curated Template Chips Row
        let quick_chips: Vec<AnyElement> = QUICK_TEMPLATE_PRESETS
            .iter()
            .enumerate()
            .map(|(i, &(tpl_id, zh_lbl, en_lbl))| {
                let tid = tpl_id.to_string();
                let label = format!("+ {}", if is_zh { zh_lbl } else { en_lbl });
                div()
                    .id(SharedString::from(format!("settings-fp-quick-tpl-{i}")))
                    .h(px(pal.scaled_px(26.0)))
                    .px(px(pal.scaled_px(10.0)))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .text_size(px(pal.scaled_px(11.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.emit_event(SettingsBrowserEvent::CreateFingerprintProfile {
                                template_id: tid.clone(),
                                name: None,
                            });
                            cx.notify();
                        }),
                    )
                    .child(label)
                    .into_any_element()
            })
            .collect();

        rows.push(
            div()
                .w_full()
                .px(px(pal.scaled_px(16.0)))
                .py(px(pal.scaled_px(12.0)))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(pal.scaled_px(8.0)))
                .child(
                    div()
                        .text_size(px(pal.scaled_px(12.0)))
                        .text_color(ob.text_muted())
                        .child(tr_str(&lang, "一键从真实设备模板新建", "Quick Create from Template")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(pal.scaled_px(6.0)))
                        .children(quick_chips),
                )
                .into_any_element(),
        );

        settings_section_block(
            tr_str(&lang, "指纹浏览器环境（多账号独立登录）", "Fingerprint Profiles (Multi-Account)"),
            Some(tr_str(
                &lang,
                "为多账号运营与 AI 自动化提供硬件/OS 一致性伪装、隔离 Cookie/本地存储、Vault 加密代理，并随账号 E2EE 同步环境配置与登录态到其他设备。",
                "Isolated multi-account environments with coherent OS/hardware fingerprints, dedicated cookies/storage, Vault-sealed proxies, and E2EE cloud sync of both profile configs and logins across devices.",
            )),
            pal,
            settings_group_card(pal, rows),
        )
    }
}

fn settings_fp_btn(
    id: SharedString,
    label: &str,
    danger: bool,
    ob: &OpenBotPalette,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let fg = if danger { ob.danger() } else { ob.text_secondary() };
    let border = if danger {
        Rgba {
            r: ob.danger().r,
            g: ob.danger().g,
            b: ob.danger().b,
            a: 0.35,
        }
    } else {
        ob.border_hairline()
    };
    div()
        .id(id)
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .bg(ob.bg_control())
        .border_1()
        .border_color(border)
        .hover(|s| s.bg(ob.bg_control_hover()))
        .cursor_pointer()
        .flex()
        .items_center()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .on_mouse_down(MouseButton::Left, on_click)
        .child(label.to_string())
}
