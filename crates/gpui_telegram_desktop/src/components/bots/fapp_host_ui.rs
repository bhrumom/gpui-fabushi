#![forbid(unsafe_code)]

//! GPUI UI components for Desktop `.fapp` Host management:
//! - Permission Diff Gate upgrade confirmation modal
//! - Installed `.fapp` management row (Launch Offline, A/B Rollback, Re-enable, Uninstall/Purge)
//! - Context Inspector `Apps` section rendering L1 `MiniAppUiSchema` widgets

use std::sync::Arc;

use fabushi_harness::apps::{AppTrustTier, InstalledAppRecord, InstalledAppStatus};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_auth_payments_contracts::{MiniAppGoodsType, MiniAppPaymentRail};
use gpui_telegram_proto::miniapp_contracts::{MiniAppUiWidget, MiniAppWidgetType};

use super::fapp_host::{
    PendingAuthScopeConsentModal, PendingNativePaymentSheet, PendingPermissionDiffGate,
    ProjectedContextInspectorSection, format_minor_currency,
};
use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;

/// Actions emitted by Desktop `.fapp` management and Context Inspector UI surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FappManageAction {
    LaunchOffline {
        app_id: String,
    },
    LaunchOfflineNewTab {
        app_id: String,
    },
    LaunchOnline {
        bot_username: String,
        short_name: String,
        web_url: Option<String>,
    },
    Rollback {
        app_id: String,
    },
    Reenable {
        app_id: String,
    },
    Disable {
        app_id: String,
    },
    Uninstall {
        app_id: String,
        purge_data: bool,
    },
    ApprovePermissionDiff,
    RejectPermissionDiff,
    TriggerInspectorAction {
        app_id: String,
        action_id: String,
    },
}

/// Localized label and accent color for an app's trust tier badge.
pub fn trust_tier_badge(tier: AppTrustTier, lang: &str) -> (&'static str, u32) {
    match tier {
        AppTrustTier::Official => (tr_str(lang, "官方", "Official"), 0xD4AF37),
        AppTrustTier::Verified => (tr_str(lang, "已验证", "Verified"), 0x22C55E),
        AppTrustTier::Community => (tr_str(lang, "社区", "Community"), 0x3B82F6),
        AppTrustTier::LocalDev => (tr_str(lang, "本地开发", "Local Dev"), 0xA855F7),
    }
}

/// Localized label and color for an installed `.fapp`'s lifecycle status badge.
pub fn status_badge(status: InstalledAppStatus, lang: &str) -> (&'static str, u32) {
    match status {
        InstalledAppStatus::Active => (tr_str(lang, "插件就绪", "Plugin Ready"), 0x22C55E),
        InstalledAppStatus::Disabled => (tr_str(lang, "已禁用", "Disabled"), 0x94A3B8),
        InstalledAppStatus::Quarantined => (tr_str(lang, "已隔离", "Quarantined"), 0xEF4444),
        InstalledAppStatus::SafeDisabled => (tr_str(lang, "安全停用", "Safe Disabled"), 0xF59E0B),
    }
}

/// Renders the Upgrade Permission Diff Gate confirmation modal when upgrading an installed
/// `.fapp` requests new capabilities, new network hosts, or changes trust tier.
pub fn render_permission_diff_gate_modal<T: 'static>(
    gate: &PendingPermissionDiffGate,
    pal: TdesktopThemePalette,
    lang: &str,
    on_approve: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_cancel: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    let on_cancel_backdrop = Arc::new(on_cancel);
    let on_cancel_btn = Arc::clone(&on_cancel_backdrop);

    let title_text = tr_str(
        lang,
        "应用升级权限变更确认",
        "App Upgrade Permission Review",
    );
    let subtitle_text = format!(
        "{} ({})  v{} → v{}",
        gate.app_name, gate.app_id, gate.from_version, gate.to_version
    );

    let added_required = gate.diff.added_required.clone();
    let added_optional = gate.diff.added_optional.clone();
    let added_hosts = gate.diff.added_hosts.clone();
    let trust_change_msg = gate.diff.trust_tier_changed.as_ref().map(|tc| {
        if tc.downgraded {
            format!(
                "{}: {:?} → {:?}",
                tr_str(lang, "警告：信任等级降级", "Warning: Trust tier downgraded"),
                tc.from,
                tc.to
            )
        } else {
            format!(
                "{}: {:?} → {:?}",
                tr_str(lang, "信任等级变更", "Trust tier changed"),
                tc.from,
                tc.to
            )
        }
    });

    div()
        .id("fapp-permission-diff-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                (on_cancel_backdrop)(this, cx);
            }),
        )
        .child(
            div()
                .id("fapp-permission-diff-modal")
                .w(px(420.0))
                .max_w(px(460.0))
                .p(px(20.0))
                .rounded(px(14.0))
                .bg(rgb(pal.modal_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(title_text),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(subtitle_text),
                        ),
                )
                .when_some(trust_change_msg, |col, msg| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xEF444424))
                            .border_1()
                            .border_color(rgb(0xEF4444))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xEF4444))
                            .child(msg),
                    )
                })
                .when(!added_required.is_empty(), |col| {
                    col.child(render_diff_pill_group(
                        tr_str(lang, "新增必需权限", "Added Required Capabilities"),
                        &added_required,
                        0xEF4444,
                        pal,
                    ))
                })
                .when(!added_optional.is_empty(), |col| {
                    col.child(render_diff_pill_group(
                        tr_str(lang, "新增可选权限", "Added Optional Capabilities"),
                        &added_optional,
                        0xF59E0B,
                        pal,
                    ))
                })
                .when(!added_hosts.is_empty(), |col| {
                    col.child(render_diff_pill_group(
                        tr_str(lang, "新增网络域名白名单", "Added Network Allowlist Hosts"),
                        &added_hosts,
                        pal.accent,
                        pal,
                    ))
                })
                .child(
                    div()
                        .pt(px(6.0))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("fapp-diff-cancel-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.card_bg))
                                .border_1()
                                .border_color(rgb(pal.border_fg))
                                .text_size(px(12.5))
                                .text_color(rgb(pal.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        (on_cancel_btn)(this, cx);
                                    }),
                                )
                                .child(tr_str(lang, "取消升级", "Cancel")),
                        )
                        .child(
                            div()
                                .id("fapp-diff-approve-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        on_approve(this, cx);
                                    }),
                                )
                                .child(tr_str(lang, "确认授权并升级", "Approve & Upgrade")),
                        ),
                ),
        )
        .into_any_element()
}

fn render_diff_pill_group(
    heading: &str,
    items: &[String],
    accent_color: u32,
    pal: TdesktopThemePalette,
) -> AnyElement {
    div()
        .w_full()
        .p(px(10.0))
        .rounded(px(10.0))
        .bg(rgb(pal.card_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_secondary))
                .child(heading.to_string()),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(items.iter().cloned().map(|item| {
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .bg(rgb(pal.composer_bg))
                        .border_1()
                        .border_color(rgb(accent_color))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text_primary))
                        .child(item)
                })),
        )
        .into_any_element()
}

/// Renders an installed `.fapp` management row with Launch Offline, A/B Rollback,
/// Circuit Breaker Re-enable, and Uninstall (with optional purge data) controls.
pub fn render_installed_fapp_row<T: 'static>(
    rec: &InstalledAppRecord,
    pal: TdesktopThemePalette,
    lang: &str,
    on_action: impl Fn(&mut T, FappManageAction, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    let cb = Arc::new(on_action);
    let (tier_label, tier_color) = trust_tier_badge(rec.trust_tier, lang);
    let (status_label, status_color) = status_badge(rec.status, lang);
    let can_rollback = rec.previous_slot.is_some();
    let is_quarantined = rec.status == InstalledAppStatus::Quarantined
        || rec.status == InstalledAppStatus::SafeDisabled;
    let is_active = rec.status == InstalledAppStatus::Active;

    let online_target = super::fapp_host::fapp_record_online_target(rec);

    let app_id_launch = rec.app_id.clone();
    let app_id_new_tab = rec.app_id.clone();
    let app_id_rollback = rec.app_id.clone();
    let app_id_reenable = rec.app_id.clone();
    let app_id_uninstall = rec.app_id.clone();
    let app_id_purge = rec.app_id.clone();

    let cb_launch = Arc::clone(&cb);
    let cb_new_tab = Arc::clone(&cb);
    let cb_online = Arc::clone(&cb);
    let cb_rollback = Arc::clone(&cb);
    let cb_reenable = Arc::clone(&cb);
    let cb_uninstall = Arc::clone(&cb);
    let cb_purge = Arc::clone(&cb);

    div()
        .id(SharedString::from(format!("fapp-row-{}", rec.app_id)))
        .w_full()
        .p(px(12.0))
        .rounded(px(10.0))
        .bg(rgb(pal.card_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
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
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(format!("{} v{}", rec.name, rec.version)),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(rec.app_id.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(small_pill(tier_label, tier_color, pal))
                        .child(small_pill(status_label, status_color, pal)),
                ),
        )
        .when_some(rec.quarantine_reason.clone(), |col, reason| {
            col.child(
                div()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(rgba(0xEF44441F))
                    .text_size(px(11.0))
                    .text_color(rgb(0xEF4444))
                    .child(reason),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .when(is_active, |row| {
                    row.child(action_chip(
                        format!("fapp-launch-{}", rec.slug),
                        tr_str(lang, "打开插件", "Open Plugin"),
                        pal.accent,
                        true,
                        pal,
                        move |this, cx| {
                            cb_launch(
                                this,
                                FappManageAction::LaunchOffline {
                                    app_id: app_id_launch.clone(),
                                },
                                cx,
                            );
                        },
                        cx,
                    ))
                    .child(action_chip(
                        format!("fapp-launch-new-tab-{}", rec.slug),
                        tr_str(lang, "新标签打开", "New Tab"),
                        0x22C55E,
                        false,
                        pal,
                        move |this, cx| {
                            cb_new_tab(
                                this,
                                FappManageAction::LaunchOfflineNewTab {
                                    app_id: app_id_new_tab.clone(),
                                },
                                cx,
                            );
                        },
                        cx,
                    ))
                })
                .when_some(online_target, |row, (bot_un, short_name, web_url)| {
                    row.child(action_chip(
                        format!("fapp-launch-online-{}", rec.slug),
                        tr_str(lang, "打开在线小程序", "Open Online Mini App"),
                        pal.accent,
                        false,
                        pal,
                        move |this, cx| {
                            cb_online(
                                this,
                                FappManageAction::LaunchOnline {
                                    bot_username: bot_un.clone(),
                                    short_name: short_name.clone(),
                                    web_url: web_url.clone(),
                                },
                                cx,
                            );
                        },
                        cx,
                    ))
                })
                .when(is_quarantined, |row| {
                    row.child(action_chip(
                        format!("fapp-reenable-{}", rec.slug),
                        tr_str(lang, "重新启用", "Re-enable"),
                        0x22C55E,
                        true,
                        pal,
                        move |this, cx| {
                            cb_reenable(
                                this,
                                FappManageAction::Reenable {
                                    app_id: app_id_reenable.clone(),
                                },
                                cx,
                            );
                        },
                        cx,
                    ))
                })
                .when(can_rollback, |row| {
                    row.child(action_chip(
                        format!("fapp-rollback-{}", rec.slug),
                        tr_str(lang, "回滚上一版本", "A/B Rollback"),
                        0xF59E0B,
                        false,
                        pal,
                        move |this, cx| {
                            cb_rollback(
                                this,
                                FappManageAction::Rollback {
                                    app_id: app_id_rollback.clone(),
                                },
                                cx,
                            );
                        },
                        cx,
                    ))
                })
                .child(action_chip(
                    format!("fapp-uninstall-{}", rec.slug),
                    tr_str(lang, "卸载", "Uninstall"),
                    0x94A3B8,
                    false,
                    pal,
                    move |this, cx| {
                        cb_uninstall(
                            this,
                            FappManageAction::Uninstall {
                                app_id: app_id_uninstall.clone(),
                                purge_data: false,
                            },
                            cx,
                        );
                    },
                    cx,
                ))
                .child(action_chip(
                    format!("fapp-purge-{}", rec.slug),
                    tr_str(lang, "卸载并清除数据", "Uninstall + Purge"),
                    0xEF4444,
                    false,
                    pal,
                    move |this, cx| {
                        cb_purge(
                            this,
                            FappManageAction::Uninstall {
                                app_id: app_id_purge.clone(),
                                purge_data: true,
                            },
                            cx,
                        );
                    },
                    cx,
                )),
        )
        .into_any_element()
}

/// Renders the Context Inspector `Apps` section displaying L1 `MiniAppUiSchema` widgets
/// contributed by installed `.fapp` packages.
pub fn render_context_inspector_fapp_sections<T: 'static>(
    sections: &[ProjectedContextInspectorSection],
    pal: TdesktopThemePalette,
    lang: &str,
    on_open_app: impl Fn(&mut T, String, &mut Context<T>) + 'static,
    on_widget_action: impl Fn(&mut T, String, String, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    if sections.is_empty() {
        return div().into_any_element();
    }
    let open_cb = Arc::new(on_open_app);
    let act_cb: Arc<dyn Fn(&mut T, String, String, &mut Context<T>)> = Arc::new(on_widget_action);

    div()
        .id("inspector-fapp-apps-section")
        .w_full()
        .mt(px(10.0))
        .pt(px(10.0))
        .border_t_1()
        .border_color(rgb(pal.border_fg))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .px(px(2.0))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "已安装应用 · Apps", "Installed Apps")),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(pal.msg_in_date_fg))
                        .child(format!("{}", sections.len())),
                ),
        )
        .children(sections.iter().map(|sec| {
            let app_id_open = sec.app_id.clone();
            let open_fn = Arc::clone(&open_cb);
            let act_fn = Arc::clone(&act_cb);
            let app_id_act = sec.app_id.clone();

            div()
                .id(SharedString::from(format!(
                    "inspector-fapp-{}-{}",
                    sec.app_id, sec.section_id
                )))
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(rgb(pal.card_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(sec.title.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "inspector-fapp-open-{}-{}",
                                    sec.app_id, sec.section_id
                                )))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(rgb(pal.composer_bg))
                                .border_1()
                                .border_color(rgb(pal.accent))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        open_fn(this, app_id_open.clone(), cx);
                                    }),
                                )
                                .child(tr_str(lang, "打开", "Open")),
                        ),
                )
                .children(sec.ui_schema.widgets.iter().map(|w| {
                    render_inspector_l1_widget(
                        &app_id_act,
                        &sec.section_id,
                        w,
                        pal,
                        Arc::clone(&act_fn),
                        cx,
                    )
                }))
        }))
        .into_any_element()
}

fn render_inspector_l1_widget<T: 'static>(
    app_id: &str,
    section_id: &str,
    w: &MiniAppUiWidget,
    pal: TdesktopThemePalette,
    on_action: Arc<dyn Fn(&mut T, String, String, &mut Context<T>)>,
    cx: &mut Context<T>,
) -> AnyElement {
    match w.kind {
        MiniAppWidgetType::Header => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(if !w.label.is_empty() {
                        w.label.clone()
                    } else {
                        w.value.clone()
                    }),
            )
            .when_some(w.subtitle.clone(), |col, sub| {
                col.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(sub),
                )
            })
            .into_any_element(),

        MiniAppWidgetType::Badge => small_pill(
            if w.value.is_empty() {
                w.label.clone()
            } else {
                format!("{}: {}", w.label, w.value)
            },
            pal.accent,
            pal,
        ),

        MiniAppWidgetType::MetricCard => div()
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(8.0))
            .bg(rgb(pal.composer_bg))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(w.label.clone()),
                    )
                    .when_some(w.subtitle.clone(), |col, sub| {
                        col.child(
                            div()
                                .text_size(px(9.5))
                                .text_color(rgb(pal.msg_in_date_fg))
                                .child(sub),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.accent))
                    .child(w.value.clone()),
            )
            .into_any_element(),

        MiniAppWidgetType::Button => {
            let aid = app_id.to_string();
            let act_id = w
                .action_id
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| w.id.clone());
            let is_primary = w.variant.as_deref() == Some("primary");
            div()
                .id(SharedString::from(format!(
                    "inspector-fapp-btn-{}-{}-{}",
                    app_id, section_id, w.id
                )))
                .cursor_pointer()
                .w_full()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .bg(rgb(if is_primary { pal.accent } else { pal.composer_bg }))
                .border_1()
                .border_color(rgb(if is_primary { pal.accent } else { pal.border_fg }))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if is_primary { 0xFFFFFF } else { pal.text_primary }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_action(this, aid.clone(), act_id.clone(), cx);
                    }),
                )
                .child(w.label.clone())
                .into_any_element()
        }

        MiniAppWidgetType::Text
        | MiniAppWidgetType::TextInput
        | MiniAppWidgetType::Select
        | MiniAppWidgetType::Toggle
        | MiniAppWidgetType::Counter
        | MiniAppWidgetType::ListItem => {
            let text = if !w.value.is_empty() && !w.label.is_empty() {
                format!("{}: {}", w.label, w.value)
            } else if !w.label.is_empty() {
                w.label.clone()
            } else {
                w.value.clone()
            };
            div()
                .w_full()
                .text_size(px(11.5))
                .text_color(rgb(pal.text_primary))
                .child(text)
                .into_any_element()
        }
    }
}

fn small_pill(label: impl Into<String>, accent: u32, pal: TdesktopThemePalette) -> AnyElement {
    div()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .bg(rgb(pal.composer_bg))
        .border_1()
        .border_color(rgb(accent))
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(accent))
        .child(label.into())
        .into_any_element()
}

fn action_chip<T: 'static>(
    id: String,
    label: &str,
    accent: u32,
    filled: bool,
    pal: TdesktopThemePalette,
    on_click: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .cursor_pointer()
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(7.0))
        .bg(rgb(if filled { accent } else { pal.composer_bg }))
        .border_1()
        .border_color(rgb(accent))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(if filled { 0xFFFFFF } else { pal.text_primary }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this, cx);
            }),
        )
        .child(label.to_string())
        .into_any_element()
}

fn scope_display_label(scope: &str, lang: &str) -> (&'static str, bool) {
    match scope.trim().to_ascii_lowercase().as_str() {
        "openid" => (
            tr_str(
                lang,
                "应用内唯一身份标识 (OpenID)",
                "App-isolated user identifier (OpenID)",
            ),
            false,
        ),
        "profile" => (
            tr_str(lang, "基础资料（昵称与头像）", "Profile (display name & avatar)"),
            false,
        ),
        "email" => (
            tr_str(
                lang,
                "电子邮箱地址（高敏 · 单次确认）",
                "Email address (Sensitive · ApproveOnce)",
            ),
            true,
        ),
        "phone" => (
            tr_str(
                lang,
                "手机号码（高敏 · 单次确认）",
                "Phone number (Sensitive · ApproveOnce)",
            ),
            true,
        ),
        "write_to_pm" => (
            tr_str(
                lang,
                "允许通过私信发送服务通知",
                "Send service notifications via direct message",
            ),
            true,
        ),
        _ => (tr_str(lang, "扩展授权范围", "Extended permission scope"), true),
    }
}

fn payment_rail_label(rail: MiniAppPaymentRail, lang: &str) -> &'static str {
    match rail {
        MiniAppPaymentRail::Stars => tr_str(lang, "Fabushi Stars (XTR)", "Fabushi Stars (XTR)"),
        MiniAppPaymentRail::Alipay => tr_str(lang, "支付宝 · Alipay", "Alipay"),
        MiniAppPaymentRail::Wechat => tr_str(lang, "微信支付 · WeChat Pay", "WeChat Pay"),
        MiniAppPaymentRail::Stripe => tr_str(lang, "银行卡 · Stripe", "Card / Stripe"),
    }
}

fn goods_type_label(goods_type: MiniAppGoodsType, lang: &str) -> &'static str {
    match goods_type {
        MiniAppGoodsType::Digital => tr_str(lang, "数字商品", "Digital Goods"),
        MiniAppGoodsType::Physical => tr_str(lang, "实物商品", "Physical Goods"),
        MiniAppGoodsType::Service => tr_str(lang, "生活/线下服务", "Service"),
    }
}

fn render_payment_qr_matrix(payload: &str) -> Option<AnyElement> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return None;
    }
    let code = qrcode::QrCode::with_error_correction_level(trimmed.as_bytes(), qrcode::EcLevel::M)
        .ok()?;
    let n = code.width();
    let colors = code.into_colors();
    let module_px: f32 = if n <= 45 {
        3.5
    } else if n <= 65 {
        2.6
    } else {
        2.0
    };
    let grid_px = (n as f32) * module_px;

    let mut matrix = div()
        .relative()
        .w(px(grid_px))
        .h(px(grid_px))
        .bg(rgb(0xFFFFFF));
    for y in 0..n {
        let mut x = 0;
        while x < n {
            if matches!(colors[y * n + x], qrcode::Color::Dark) {
                let start_x = x;
                while x < n && matches!(colors[y * n + x], qrcode::Color::Dark) {
                    x += 1;
                }
                let span_w = ((x - start_x) as f32) * module_px;
                matrix = matrix.child(
                    div()
                        .absolute()
                        .left(px((start_x as f32) * module_px))
                        .top(px((y as f32) * module_px))
                        .w(px(span_w))
                        .h(px(module_px))
                        .bg(rgb(0x000000)),
                );
            } else {
                x += 1;
            }
        }
    }

    Some(
        div()
            .p(px(10.0))
            .rounded(px(10.0))
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(rgb(0xE2E8F0))
            .child(matrix)
            .into_any_element(),
    )
}

/// Renders the Native Auth Scope Consent modal before granting identity scopes (`profile`,
/// `email`, `phone`, `write_to_pm`) to a MiniApp.
pub fn render_auth_scope_consent_modal<T: 'static>(
    modal: &PendingAuthScopeConsentModal,
    pal: TdesktopThemePalette,
    lang: &str,
    on_approve: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_deny: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    let on_deny_backdrop = Arc::new(on_deny);
    let on_deny_btn = Arc::clone(&on_deny_backdrop);
    let in_flight = modal.in_flight;

    let title_text = tr_str(lang, "应用身份与权限授权", "MiniApp Scope Authorization");
    let subtitle_text = format!("{} ({})", modal.app_name, modal.app_id);
    let privacy_note = tr_str(
        lang,
        "Fabushi 仅向该应用提供隔离的 OpenID 与已勾选资料，绝不共享您的宿主会话凭证。",
        "Fabushi shares only an app-isolated OpenID and selected scopes. Your host session token is never exposed.",
    );

    let scope_rows: Vec<(String, String, bool)> = modal
        .requested_scopes
        .iter()
        .map(|s| {
            let (desc, high_risk) = scope_display_label(s, lang);
            (
                s.clone(),
                desc.to_string(),
                high_risk || modal.high_risk_scopes.iter().any(|h| h == s),
            )
        })
        .collect();

    let reason_text = modal.reason.clone();
    let err_text = modal.error_message.clone();

    div()
        .id("fapp-auth-scope-consent-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                (on_deny_backdrop)(this, cx);
            }),
        )
        .child(
            div()
                .id("fapp-auth-scope-consent-modal")
                .w(px(420.0))
                .max_w(px(460.0))
                .p(px(20.0))
                .rounded(px(14.0))
                .bg(rgb(pal.modal_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(title_text),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(subtitle_text),
                        ),
                )
                .child(
                    div()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.card_bg))
                        .border_1()
                        .border_color(rgb(pal.border_fg))
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(privacy_note),
                )
                .when_some(reason_text, |col, reason| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.composer_bg))
                            .text_size(px(11.5))
                            .text_color(rgb(pal.text_primary))
                            .child(format!(
                                "{}: {reason}",
                                tr_str(lang, "申请说明", "Reason")
                            )),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .p(px(10.0))
                        .rounded(px(10.0))
                        .bg(rgb(pal.card_bg))
                        .border_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_secondary))
                                .child(tr_str(lang, "请求的权限范围", "Requested Scopes")),
                        )
                        .children(scope_rows.into_iter().map(|(scope_key, desc, is_high_risk)| {
                            let badge_color = if is_high_risk { 0xEF4444 } else { pal.accent };
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.text_primary))
                                        .child(desc),
                                )
                                .child(small_pill(scope_key, badge_color, pal))
                        })),
                )
                .when_some(err_text, |col, err| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xEF444424))
                            .border_1()
                            .border_color(rgb(0xEF4444))
                            .text_size(px(11.5))
                            .text_color(rgb(0xEF4444))
                            .child(err),
                    )
                })
                .child(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("fapp-auth-scope-deny-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.card_bg))
                                .border_1()
                                .border_color(rgb(pal.border_fg))
                                .text_size(px(12.5))
                                .text_color(rgb(pal.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        (on_deny_btn)(this, cx);
                                    }),
                                )
                                .child(tr_str(lang, "拒绝", "Deny")),
                        )
                        .child(
                            div()
                                .id("fapp-auth-scope-allow-btn")
                                .when(!in_flight, |el| el.cursor_pointer())
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(if in_flight { pal.border_fg } else { pal.accent }))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if !in_flight {
                                            on_approve(this, cx);
                                        }
                                    }),
                                )
                                .child(if in_flight {
                                    tr_str(lang, "授权中...", "Authorizing...")
                                } else {
                                    tr_str(lang, "同意授权", "Allow Once")
                                }),
                        ),
                ),
        )
        .into_any_element()
}

/// Renders the Desktop Native Payment Sheet overlay with **authoritative server order details**,
/// compliant rail selector (`Stars` / `Alipay` / `WeChat` / `Stripe`), scannable QR / hosted
/// checkout launcher, and value-bound `ApproveOnce` confirm/cancel buttons.
#[allow(clippy::too_many_arguments)]
pub fn render_native_payment_sheet_modal<T: 'static>(
    sheet: &PendingNativePaymentSheet,
    pal: TdesktopThemePalette,
    lang: &str,
    on_select_rail: impl Fn(&mut T, MiniAppPaymentRail, &mut Context<T>) + 'static,
    on_confirm_pay: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_cancel: impl Fn(&mut T, &mut Context<T>) + 'static,
    on_open_checkout_url: impl Fn(&mut T, String, &mut Context<T>) + 'static,
    on_check_status: impl Fn(&mut T, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> AnyElement {
    let on_cancel_backdrop = Arc::new(on_cancel);
    let on_cancel_btn = Arc::clone(&on_cancel_backdrop);
    let on_select_cb = Arc::new(on_select_rail);
    let on_open_url_cb = Arc::new(on_open_checkout_url);
    let on_check_cb = Arc::new(on_check_status);

    let title_text = if sheet.is_subscription {
        tr_str(lang, "Fabushi 安全订阅确认", "Fabushi Subscription Checkout")
    } else {
        tr_str(lang, "Fabushi 安全收银台", "Fabushi Native Checkout")
    };
    let shield_note = tr_str(
        lang,
        "金额由服务端签名订单权威锁定 · 单次值绑定审批 (ApproveOnce)",
        "Authoritative server-verified order · Value-bound ApproveOnce",
    );

    let allowed_rails = sheet.compliant_allowed_rails();
    let selected_rail = sheet.selected_rail;
    let can_confirm = sheet.can_confirm();
    let amount_display = sheet.format_authoritative_amount();
    let insufficient_stars = !sheet.has_sufficient_stars_if_selected()
        && selected_rail == Some(MiniAppPaymentRail::Stars);
    let has_fiat_handoff = sheet.fiat_qr_code_url.is_some() || sheet.fiat_checkout_url.is_some();

    let order_opt = sheet.authoritative_order.clone();
    let loading = sheet.loading_order;
    let submitting = sheet.submitting_payment;
    let qr_url = sheet.fiat_qr_code_url.clone();
    let checkout_url = sheet.fiat_checkout_url.clone();
    let err_text = sheet.error_message.clone();
    let order_id_label = sheet.order_id.clone();
    let fallback_app_name = sheet.app_name.clone();

    let rail_selector_card: Option<AnyElement> =
        if order_opt.is_some() && !allowed_rails.is_empty() && !has_fiat_handoff {
            let mut chips = Vec::with_capacity(allowed_rails.len());
            for rail in allowed_rails.iter().copied() {
                let is_sel = selected_rail == Some(rail);
                let cb = Arc::clone(&on_select_cb);
                let label = payment_rail_label(rail, lang);
                chips.push(
                    div()
                        .id(SharedString::from(format!(
                            "fapp-pay-rail-{}",
                            rail.as_str()
                        )))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(if is_sel {
                            pal.accent
                        } else {
                            pal.composer_bg
                        }))
                        .border_1()
                        .border_color(rgb(if is_sel { pal.accent } else { pal.border_fg }))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if is_sel { 0xFFFFFF } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                cb(this, rail, cx);
                            }),
                        )
                        .child(label)
                        .into_any_element(),
                );
            }
            Some(
                div()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(10.0))
                    .bg(rgb(pal.card_bg))
                    .border_1()
                    .border_color(rgb(pal.border_fg))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(lang, "选择支付方式", "Payment Method")),
                    )
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(chips))
                    .into_any_element(),
            )
        } else {
            None
        };

    let fiat_handoff_card: Option<AnyElement> = if has_fiat_handoff {
        let qr_elem = qr_url.as_deref().and_then(render_payment_qr_matrix);
        let open_btn: Option<AnyElement> = checkout_url.map(|url| {
            let cb = Arc::clone(&on_open_url_cb);
            div()
                .id("fapp-pay-open-checkout-btn")
                .cursor_pointer()
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(rgb(pal.accent))
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xFFFFFF))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        cb(this, url.clone(), cx);
                    }),
                )
                .child(tr_str(lang, "在浏览器中支付", "Open Checkout"))
                .into_any_element()
        });
        let check_cb = Arc::clone(&on_check_cb);
        let check_btn = div()
            .id("fapp-pay-check-status-btn")
            .cursor_pointer()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(8.0))
            .bg(rgb(pal.composer_bg))
            .border_1()
            .border_color(rgb(pal.accent))
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(pal.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    check_cb(this, cx);
                }),
            )
            .child(tr_str(
                lang,
                "我已支付 · 刷新状态",
                "Refresh Payment Status",
            ));
        Some(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(10.0))
                .bg(rgb(pal.card_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(tr_str(
                            lang,
                            "请扫码或打开外部收银台完成支付",
                            "Scan the QR code or open checkout in your browser",
                        )),
                )
                .when_some(qr_elem, |inner, qr| inner.child(qr))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(px(8.0))
                        .when_some(open_btn, |row, btn| row.child(btn))
                        .child(check_btn),
                )
                .into_any_element(),
        )
    } else {
        None
    };

    let confirm_btn: Option<AnyElement> = if !has_fiat_handoff {
        let confirm_label = if submitting {
            tr_str(lang, "支付处理中...", "Processing...").to_string()
        } else {
            format!(
                "{} {}",
                tr_str(lang, "确认支付", "Confirm Pay"),
                amount_display
            )
        };
        Some(
            div()
                .id("fapp-pay-confirm-btn")
                .when(can_confirm, |el| el.cursor_pointer())
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(rgb(if can_confirm {
                    pal.accent
                } else {
                    pal.border_fg
                }))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xFFFFFF))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if can_confirm {
                            on_confirm_pay(this, cx);
                        }
                    }),
                )
                .child(confirm_label)
                .into_any_element(),
        )
    } else {
        None
    };

    div()
        .id("fapp-native-payment-sheet-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000090))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                (on_cancel_backdrop)(this, cx);
            }),
        )
        .child(
            div()
                .id("fapp-native-payment-sheet-modal")
                .w(px(440.0))
                .max_w(px(480.0))
                .p(px(20.0))
                .rounded(px(14.0))
                .bg(rgb(pal.modal_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.stop_propagation()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(title_text),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(0x22C55E))
                                .child(shield_note),
                        ),
                )
                .when(loading, |col| {
                    col.child(
                        div()
                            .w_full()
                            .p(px(16.0))
                            .rounded(px(10.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(
                                        lang,
                                        "正在从服务端核验权威订单金额...",
                                        "Verifying authoritative order with server...",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(format!("{fallback_app_name} · {order_id_label}")),
                            ),
                    )
                })
                .when_some(order_opt, |col, order| {
                    let goods_badge = goods_type_label(order.goods_type, lang);
                    let stars_balance_text = order.buyer_stars_balance.map(|bal| {
                        format!(
                            "{}: {} Stars",
                            tr_str(lang, "当前 Stars 余额", "Stars Balance"),
                            bal
                        )
                    });
                    let currency = order.currency.clone();
                    let line_items = order.line_items.clone();
                    col.child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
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
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(pal.text_primary))
                                                    .child(order.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(pal.text_secondary))
                                                    .child(format!(
                                                        "{} · {}",
                                                        order.merchant_name, order.app_name
                                                    )),
                                            ),
                                    )
                                    .child(small_pill(goods_badge, pal.accent, pal)),
                            )
                            .when_some(order.description.clone(), |inner, desc| {
                                inner.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(desc),
                                )
                            })
                            .when(!line_items.is_empty(), |inner| {
                                inner.child(
                                    div()
                                        .pt(px(4.0))
                                        .border_t_1()
                                        .border_color(rgb(pal.border_fg))
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .children(line_items.into_iter().map(|li| {
                                            let price =
                                                format_minor_currency(li.total_amount_minor, &currency);
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .text_size(px(11.5))
                                                .child(
                                                    div()
                                                        .text_color(rgb(pal.text_secondary))
                                                        .child(format!(
                                                            "{} × {}",
                                                            li.label, li.quantity
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(pal.text_primary))
                                                        .child(price),
                                                )
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(rgb(pal.border_fg))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.text_secondary))
                                            .child(tr_str(lang, "应付金额", "Total Due")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(18.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.accent))
                                            .child(amount_display.clone()),
                                    ),
                            )
                            .when_some(stars_balance_text, |inner, bal_text| {
                                inner.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(rgb(if insufficient_stars {
                                            0xEF4444
                                        } else {
                                            pal.text_secondary
                                        }))
                                        .child(bal_text),
                                )
                            }),
                    )
                })
                .when_some(rail_selector_card, |col, card| col.child(card))
                .when(insufficient_stars, |col| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xEF444424))
                            .border_1()
                            .border_color(rgb(0xEF4444))
                            .text_size(px(11.5))
                            .text_color(rgb(0xEF4444))
                            .child(tr_str(
                                lang,
                                "Fabushi Stars 余额不足，请先充值或选择其他支付方式。",
                                "Insufficient Fabushi Stars balance. Top up Stars or choose another rail.",
                            )),
                    )
                })
                .when_some(fiat_handoff_card, |col, card| col.child(card))
                .when_some(err_text, |col, err| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(rgba(0xEF444424))
                            .border_1()
                            .border_color(rgb(0xEF4444))
                            .text_size(px(11.5))
                            .text_color(rgb(0xEF4444))
                            .child(err),
                    )
                })
                .child(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("fapp-pay-cancel-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.card_bg))
                                .border_1()
                                .border_color(rgb(pal.border_fg))
                                .text_size(px(12.5))
                                .text_color(rgb(pal.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        (on_cancel_btn)(this, cx);
                                    }),
                                )
                                .child(tr_str(lang, "取消支付", "Cancel")),
                        )
                        .when_some(confirm_btn, |row, btn| row.child(btn)),
                ),
        )
        .into_any_element()
}
