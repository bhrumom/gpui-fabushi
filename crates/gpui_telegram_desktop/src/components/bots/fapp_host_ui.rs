#![forbid(unsafe_code)]

//! GPUI UI components for Desktop `.fapp` Host management:
//! - Permission Diff Gate upgrade confirmation modal
//! - Installed `.fapp` management row (Launch Offline, A/B Rollback, Re-enable, Uninstall/Purge)
//! - Context Inspector `Apps` section rendering L1 `MiniAppUiSchema` widgets

use std::sync::Arc;

use fabushi_harness::apps::{AppTrustTier, InstalledAppRecord, InstalledAppStatus};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_contracts::{MiniAppUiWidget, MiniAppWidgetType};

use super::fapp_host::{PendingPermissionDiffGate, ProjectedContextInspectorSection};
use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;

/// Actions emitted by Desktop `.fapp` management and Context Inspector UI surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FappManageAction {
    LaunchOffline {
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
        InstalledAppStatus::Active => (tr_str(lang, "离线就绪", "Offline Ready"), 0x22C55E),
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
    let app_id_rollback = rec.app_id.clone();
    let app_id_reenable = rec.app_id.clone();
    let app_id_uninstall = rec.app_id.clone();
    let app_id_purge = rec.app_id.clone();

    let cb_launch = Arc::clone(&cb);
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
                        tr_str(lang, "离线启动", "Launch Offline"),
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
                })
                .when_some(online_target, |row, (bot_un, short_name, web_url)| {
                    row.child(action_chip(
                        format!("fapp-launch-online-{}", rec.slug),
                        tr_str(lang, "在线打开", "Open Online"),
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
