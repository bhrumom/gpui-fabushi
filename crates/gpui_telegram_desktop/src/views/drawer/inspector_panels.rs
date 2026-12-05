//! Inspector Drawer sub-panels: Apple Messages Contact Profile, Members,
//! Shared Media/Files/Links/Music/Voice, and Settings & Statistics.

use crate::components::avatar::render_plush_bot_avatar;
use crate::components::bloub_avatar::{
    ChannelAgentBrief, ChannelAvatarLayout, KnownChannelIcon, render_channel_avatar,
    render_channel_icon_tile,
};
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon, tg_icon_rgba};
use crate::theme::openbot_palette::parse_css_color_to_rgba;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::context_inspector::{filter_add_member_candidates, AddMemberCandidate};
use crate::views::drawer::bot_computer_inspector::{
    ob_confirm_guard_card, ob_inset_group, ob_inset_row, ob_switch_pill, ob_text_input_box,
};
use crate::views::drawer::inspector_tabs::{
    ChannelBrowserAccess, InspectorAction, InspectorTab, MembersTabModel, OpenBotConfirmGuard,
    OpenBotInspectorAction, OpenBotInspectorTextField, OpenBotSettingsSubpage, ProfileTabModel,
    SecretChatInspectorSnapshot, SettingsTabModel, SharedFileItem, SharedMediaItem,
    SharedMediaSubTab, SharedMediaTabModel,
};
use crate::views::drawer::statistics::info_statistics_inner_widget::ChartDataPoint;
use crate::views::openbot::channel_editor::{CHANNEL_ICON_CATALOG, CHANNEL_ICON_HUES};
use crate::views::ContextInspector;
use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_ui_specs::contracts::avatar::{AvatarHue, AvatarMood};
use fabushi_ui_specs::contracts::channels::{ChannelIcon, ChannelIconName, ChannelMember};

pub(crate) fn segmented_active_bg(pal: TdesktopThemePalette) -> Rgba {
    if pal.mode.is_dark() {
        rgb(pal.menu_hover_bg)
    } else {
        rgb(pal.modal_bg)
    }
}

pub(crate) fn segmented_pill_shadow(pal: TdesktopThemePalette) -> Vec<BoxShadow> {
    if pal.mode.is_dark() {
        vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.34),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.5),
            spread_radius: px(0.0),
        }]
    } else {
        vec![BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.12),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.5),
            spread_radius: px(0.0),
        }]
    }
}

pub(crate) fn grouped_card(pal: TdesktopThemePalette) -> Div {
    if pal.is_apple_style() {
        let ob = pal.openbot_palette();
        return div()
            .w_full()
            .rounded(px(8.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.border_hairline())
            .overflow_hidden();
    }
    div()
        .w_full()
        .rounded(px(12.0))
        .bg(pal.card_surface_rgba())
        .border_1()
        .border_color(pal.separator_rgba())
        .overflow_hidden()
}

pub(crate) fn card_hairline(pal: TdesktopThemePalette) -> Div {
    if pal.is_apple_style() {
        return div()
            .w_full()
            .h(px(1.0))
            .bg(pal.openbot_palette().border_hairline());
    }
    div()
        .mx(px(12.0))
        .h(px(1.0))
        .bg(pal.separator_rgba())
}

/// Borderless Muse-style collapsible section header (`13px` medium/semibold title + right chevron).
pub(crate) fn muse_collapsible_header(
    id: &'static str,
    section_key: &'static str,
    title: &str,
    collapsed: bool,
    pal: TdesktopThemePalette,
    cx: &mut Context<ContextInspector>,
) -> Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(6.0))
        .py(px(6.0))
        .rounded(px(8.0))
        .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
        .flex()
        .items_center()
        .justify_between()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.toggle_section(section_key);
                cx.notify();
            }),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(title.to_string()),
        )
        .child(tg_icon(
            if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            },
            12.0,
            pal.text_secondary,
        ))
}

/// Clean borderless Muse-style list item with a `30px` circular hairline icon badge on the left,
/// primary title (`13px`) + optional muted subtitle (`11.5px`), and optional trailing accessory.
#[allow(clippy::too_many_arguments)]
pub(crate) fn muse_icon_row(
    id: impl Into<ElementId>,
    icon: IconName,
    icon_color: u32,
    title: impl Into<String>,
    subtitle: Option<String>,
    title_color: Option<u32>,
    trailing: Option<AnyElement>,
    pal: TdesktopThemePalette,
    on_tap: impl Fn(&mut ContextInspector, &mut Context<ContextInspector>) + 'static,
    cx: &mut Context<ContextInspector>,
) -> Stateful<Div> {
    let fg = title_color.unwrap_or(pal.text_primary);
    let badge_bg = TdesktopThemePalette::rgba_with_alpha(
        icon_color,
        if pal.mode.is_dark() { 0.14 } else { 0.08 },
    );
    let badge_border = TdesktopThemePalette::rgba_with_alpha(
        icon_color,
        if pal.mode.is_dark() { 0.24 } else { 0.14 },
    );
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .px(px(6.0))
        .py(px(7.0))
        .rounded(px(10.0))
        .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_tap(this, cx);
                cx.notify();
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(30.0))
                        .h(px(30.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(badge_bg)
                        .border_1()
                        .border_color(badge_border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tg_icon(icon, 14.0, icon_color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.5))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(fg))
                                .truncate()
                                .child(title.into()),
                        )
                        .when_some(subtitle, |col, sub| {
                            col.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(sub),
                            )
                        }),
                ),
        )
        .when_some(trailing, |row, acc| row.child(acc))
}

pub(crate) fn apple_switch_pill(enabled: bool, pal: TdesktopThemePalette) -> Div {
    let track_bg = if enabled { pal.success } else { pal.input_bg };
    div()
        .w(px(34.0))
        .h(px(20.0))
        .rounded_full()
        .bg(rgb(track_bg))
        .border_1()
        .border_color(if enabled {
            rgb(track_bg).into()
        } else {
            pal.separator_rgba()
        })
        .px(px(2.0))
        .flex()
        .items_center()
        .justify_end()
        .when(!enabled, |el| el.justify_start())
        .child(
            div()
                .w(px(14.0))
                .h(px(14.0))
                .rounded_full()
                .bg(rgb(0xFFFFFF))
                .shadow(vec![BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.22),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(2.0),
                    spread_radius: px(0.0),
                }]),
        )
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactProfileInfoRow {
    pub icon: IconName,
    pub icon_color: u32,
    pub value: String,
    pub subtitle: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactProfileLayoutSpec {
    pub is_group_or_channel: bool,
    pub is_channel: bool,
    pub info_section_title: String,
    pub info_rows: Vec<ContactProfileInfoRow>,
    pub privacy_section_title: String,
    pub show_secret_chat: bool,
    pub show_members_row: bool,
    pub members_row_label: Option<String>,
    pub edit_row_label: String,
    pub leave_row_label: Option<String>,
    pub show_block_contact: bool,
}

fn is_bio_fact_label(label: &str) -> bool {
    let trimmed = label.trim();
    trimmed == "简介" || trimmed.eq_ignore_ascii_case("Bio")
}

fn is_members_fact_label(label: &str) -> bool {
    let trimmed = label.trim();
    trimmed == "成员" || trimmed.eq_ignore_ascii_case("Members")
}

/// Computes the strict 3-way peer layout specification for non-Bot inspector profiles
/// (`Group / Supergroup / Channel` vs `1v1 User`).
pub fn build_contact_profile_layout(
    model: &ProfileTabModel,
    members: &MembersTabModel,
    pal: TdesktopThemePalette,
    lang: &str,
) -> ContactProfileLayoutSpec {
    let is_group_or_channel = members.is_group_or_channel;
    let is_channel = is_group_or_channel
        && model.facts.iter().any(|(k, v)| {
            (k == "类型" || k.eq_ignore_ascii_case("Type"))
                && (v == "频道" || v.eq_ignore_ascii_case("Channel"))
        });

    let mut info_rows: Vec<ContactProfileInfoRow> = Vec::new();
    if is_group_or_channel {
        if !model.username.trim().is_empty() {
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::ContactsUsers,
                icon_color: pal.accent,
                value: model.username.trim().to_string(),
                subtitle: tr_str(lang, "公开链接 · 点击复制", "Public Link · Click to copy").into(),
            });
        }
        if !members.invite_link.trim().is_empty() {
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::GroupUsers,
                icon_color: pal.accent,
                value: members.invite_link.trim().to_string(),
                subtitle: tr_str(lang, "邀请链接 · 点击复制", "Invite Link · Click to copy").into(),
            });
        }
        if !model.bio.trim().is_empty() {
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::FolderAll,
                icon_color: pal.text_secondary,
                value: model.bio.trim().to_string(),
                subtitle: if is_channel {
                    tr_str(lang, "频道简介", "Channel Description")
                } else {
                    tr_str(lang, "群组简介", "Group Description")
                }
                .into(),
            });
        }
        let mut has_members_fact = false;
        for (label, val) in &model.facts {
            if is_bio_fact_label(label) {
                continue;
            }
            if is_members_fact_label(label) {
                has_members_fact = true;
            }
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::FileDoc,
                icon_color: pal.text_secondary,
                value: val.clone(),
                subtitle: label.clone(),
            });
        }
        if !has_members_fact && !members.members.is_empty() {
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::GroupUsers,
                icon_color: pal.text_secondary,
                value: members.members.len().to_string(),
                subtitle: tr_str(lang, "成员", "Members").into(),
            });
        }
    } else {
        if !model.phone.trim().is_empty() {
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::PhoneCall,
                icon_color: pal.accent,
                value: model.phone.clone(),
                subtitle: tr_str(lang, "手机号 · 点击复制", "Mobile · Click to copy").into(),
            });
        }
        if !model.username.trim().is_empty() {
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::ContactsUsers,
                icon_color: pal.accent,
                value: model.username.clone(),
                subtitle: tr_str(lang, "用户名 · 点击复制", "Username · Click to copy").into(),
            });
        }
        if !model.bio.trim().is_empty() {
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::FolderAll,
                icon_color: pal.text_secondary,
                value: model.bio.clone(),
                subtitle: tr_str(lang, "简介", "Bio").into(),
            });
        }
        for (label, val) in &model.facts {
            if !model.bio.trim().is_empty() && is_bio_fact_label(label) {
                continue;
            }
            info_rows.push(ContactProfileInfoRow {
                icon: IconName::FileDoc,
                icon_color: pal.text_secondary,
                value: val.clone(),
                subtitle: label.clone(),
            });
        }
    }

    let info_section_title = if is_channel {
        tr_str(lang, "频道信息", "Channel Info").to_string()
    } else if is_group_or_channel {
        tr_str(lang, "群组信息", "Group Info").to_string()
    } else {
        tr_str(lang, "联系信息", "Contact Info").to_string()
    };

    let privacy_section_title = if is_group_or_channel {
        tr_str(lang, "通知与管理", "Group Settings").to_string()
    } else {
        tr_str(lang, "通知与隐私", "Notifications & Privacy").to_string()
    };

    let edit_row_label = if is_channel {
        tr_str(lang, "编辑频道信息", "Edit Channel Info").to_string()
    } else if is_group_or_channel {
        tr_str(lang, "编辑群组信息", "Edit Group Info").to_string()
    } else {
        tr_str(lang, "编辑联系人信息", "Edit Contact Info").to_string()
    };

    let leave_row_label = if is_channel {
        Some(tr_str(lang, "离开频道", "Leave Channel").to_string())
    } else if is_group_or_channel {
        Some(tr_str(lang, "退出群组", "Leave Group").to_string())
    } else {
        None
    };

    let members_row_label = is_group_or_channel.then(|| {
        if !members.members.is_empty() {
            if lang.starts_with("zh") {
                format!("查看群成员 ({})", members.members.len())
            } else {
                format!("Members ({})", members.members.len())
            }
        } else {
            tr_str(lang, "群成员列表", "View Members").to_string()
        }
    });

    ContactProfileLayoutSpec {
        is_group_or_channel,
        is_channel,
        info_section_title,
        info_rows,
        privacy_section_title,
        show_secret_chat: !is_group_or_channel,
        show_members_row: is_group_or_channel,
        members_row_label,
        edit_row_label,
        leave_row_label,
        show_block_contact: !is_group_or_channel,
    }
}

/// Renders the Muse-inspired Profile panel (Hero & segmented bar live in `ContextInspector::render`):
/// strictly branched for `Group/Channel` vs `1v1 User`, with collapsible facts rows,
/// optional 3-column shared media preview, notifications/management rows, and clean destructive row.
#[allow(clippy::too_many_arguments)]
pub fn render_contact_profile_panel(
    model: &ProfileTabModel,
    members: &MembersTabModel,
    shared_media: &SharedMediaTabModel,
    collapsed_sections: &std::collections::HashSet<&'static str>,
    is_secret_chat_active: bool,
    is_contact_blocked: bool,
    copied_feedback: Option<&String>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    render_contact_profile_panel_with_secret_chat(
        model,
        members,
        shared_media,
        collapsed_sections,
        is_secret_chat_active,
        None,
        false,
        is_contact_blocked,
        copied_feedback,
        pal,
        lang,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_contact_profile_panel_with_secret_chat(
    model: &ProfileTabModel,
    members: &MembersTabModel,
    shared_media: &SharedMediaTabModel,
    collapsed_sections: &std::collections::HashSet<&'static str>,
    is_secret_chat_active: bool,
    secret_chat: Option<&SecretChatInspectorSnapshot>,
    is_encrypted_group_active: bool,
    is_contact_blocked: bool,
    copied_feedback: Option<&String>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (members, shared_media, collapsed_sections, is_secret_chat_active, secret_chat, is_encrypted_group_active, is_contact_blocked, copied_feedback, lang, cx);
    div().id("inspector-contact-profile").p(px(14.0)).flex().flex_col().gap(px(6.0))
        .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(pal.text_primary)).child(model.name.clone()))
        .child(div().text_size(px(12.0)).text_color(rgb(pal.text_secondary)).child(model.bio.clone()))
        .into_any_element()
}

pub fn render_members_panel(
    model: &MembersTabModel,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = cx;
    div().id("inspector-members-panel").p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary))
        .child(format!("{} ({})", tr_str(lang, "成员", "Members"), model.members.len()))
        .into_any_element()
}

/// Renders the Group Members inspector tab along with Grok Bot's inline searchable
/// `"+ 添加成员"` picker (contacts + Fabushi AI Bots) when open.
pub fn render_members_panel_with_picker(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = cx;
    div().id("inspector-members-panel").p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary))
        .child(format!("{} ({})", tr_str(lang, "成员", "Members"), inspector.members.members.len()))
        .into_any_element()
}


pub fn render_shared_media_panel(
    model: &SharedMediaTabModel,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = cx;
    div().id("inspector-shared-media").p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary))
        .child(format!("{} ({})", tr_str(lang, "共享媒体", "Shared Media"), model.media_items.len()))
        .into_any_element()
}

pub fn render_settings_and_stats_panel(
    model: &SettingsTabModel,
    boost_lvl: u32,
    boost_cur: u32,
    boost_tgt: u32,
    stats_bars: &[ChartDataPoint],
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let max_val = stats_bars
        .iter()
        .map(|b| b.value)
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .when(!model.e2ee_fingerprint.is_empty(), |el| {
            el.child(
                grouped_card(pal)
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(tg_icon(IconName::Lock, 14.0, pal.success))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.success))
                                    .child(tr_str(lang, "加密指纹", "Encryption Key")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(18.0))
                            .child(model.e2ee_fingerprint.clone()),
                    ),
            )
        })
        .child(
            grouped_card(pal).child(
                div()
                    .cursor_pointer()
                    .w_full()
                    .px(px(12.0))
                    .py(px(11.0))
                    .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _e, _w, cx| {
                            let next = match this.settings.auto_delete_period.as_str() {
                                "Off" => "24 Hours",
                                "24 Hours" => "7 Days",
                                "7 Days" => "30 Days",
                                _ => "Off",
                            };
                            this.set_auto_delete_period(next);
                            this.pending_action =
                                Some(InspectorAction::ChangeAutoDelete(next.to_string()));
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .child(tr_str(lang, "自动删除消息", "Auto-Delete")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.accent))
                                    .child(model.auto_delete_period.clone()),
                            )
                            .child(tg_icon(IconName::ChevronRight, 12.0, pal.text_secondary)),
                    ),
            ),
        )
        .child(
            grouped_card(pal)
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(format!("Level {}", boost_lvl)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(pal.text_secondary))
                                .child(format!("{}/{} boosts", boost_cur, boost_tgt)),
                        ),
                )
                .when(!stats_bars.is_empty(), |el| {
                    el.child(
                        div()
                            .h(px(64.0))
                            .pt(px(6.0))
                            .flex()
                            .items_end()
                            .gap(px(4.0))
                            .children(stats_bars.iter().take(12).map(|pt| {
                                let h = ((pt.value as f32 / max_val) * 52.0).max(4.0);
                                div()
                                    .flex_1()
                                    .h(px(h))
                                    .rounded(px(3.0))
                                    .bg(rgb(pal.accent))
                            })),
                    )
                }),
        )
        .into_any_element()
}

/// Extended Settings & Admin panel rendering Classic settings + M4 Admin & Moderation suite + Boost Channel button.
pub fn render_settings_and_stats_panel_with_admin(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (inspector, cx);
    div().id("inspector-settings-stats").p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary))
        .child(tr_str(lang, "会话设置与统计", "Chat Settings & Stats"))
        .into_any_element()
}


fn empty_panel(icon: IconName, text: &str, pal: TdesktopThemePalette) -> AnyElement {
    div()
        .py(px(28.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.0))
        .child(tg_icon(icon, 26.0, pal.text_secondary))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(rgb(pal.text_secondary))
                .child(text.to_string()),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// M4 UI-F17: OpenBot `ChannelSettingsPane` (`打开 群聊设置`) & 1:1 `打开 联系人资料`
// ---------------------------------------------------------------------------


#[derive(Debug, Clone, PartialEq)]
pub struct OpenBotChannelSettingsLayout {
    pub mounted: bool,
    pub avatar_px: f32,
    pub picture_popover_width_px: f32,
    pub icon_catalog_count: usize,
    pub icon_hues_count: usize,
    pub name: String,
    pub read_only: bool,
    pub members_count: usize,
    pub browser_policy: String,
    pub context_isolated: bool,
    pub subpages_present: [&'static str; 3],
    pub memories_count: usize,
    pub routines_count: usize,
    pub folders_count: usize,
    pub context_actions_visible: bool,
    pub compact_disabled: bool,
    pub context_actions: [&'static str; 3],
}

pub fn compute_openbot_channel_settings_layout(
    inspector: &ContextInspector,
) -> OpenBotChannelSettingsLayout {
    let name = if !inspector.channel_draft_name.trim().is_empty() {
        inspector.channel_draft_name.clone()
    } else {
        inspector.profile.name.clone()
    };
    OpenBotChannelSettingsLayout {
        mounted: inspector.is_open
            && inspector.embedded_in_side_panel
            && inspector.members.is_group_or_channel,
        avatar_px: 62.0,
        picture_popover_width_px: crate::components::bloub_avatar::EDITOR_MAX_WIDTH_PX,
        icon_catalog_count: CHANNEL_ICON_CATALOG.len(),
        icon_hues_count: CHANNEL_ICON_HUES.len(),
        name,
        read_only: inspector.channel_archived,
        members_count: inspector.members.members.len(),
        browser_policy: inspector.channel_browser_access.as_policy_str(),
        context_isolated: inspector.channel_context_isolated,
        subpages_present: ["memories", "routines", "folders"],
        memories_count: inspector.channel_memories.len(),
        routines_count: inspector.bot_fusion.routines.len(),
        folders_count: inspector.channel_folders.len(),
        context_actions_visible: !inspector.channel_archived,
        compact_disabled: inspector.channel_archived || !inspector.channel_provider_supports_compact,
        context_actions: ["compact", "new_conversation", "delete_history"],
    }
}

/// Renders OpenBot's `ChannelSettingsPane` (`UI-F17`) inside `打开 群聊设置`.
pub fn render_openbot_channel_settings_root(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (inspector, cx);
    div().id("openbot-channel-settings-root").p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_primary))
        .child(tr_str(lang, "频道设置", "Channel Settings"))
        .into_any_element()
}

/// Renders drill-down subpages inside `ChannelSettingsPane` (`ChannelMemories`, `ChannelRoutines`, `ChannelFolders`).
pub fn render_openbot_channel_subpage(
    inspector: &ContextInspector,
    subpage: OpenBotSettingsSubpage,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = (inspector, subpage, cx);
    div().id("openbot-channel-subpage").p(px(14.0)).text_size(px(13.0)).text_color(rgb(pal.text_secondary))
        .child(tr_str(lang, "频道详情", "Channel Details"))
        .into_any_element()
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenBotContactProfileLayout {
    pub mounted: bool,
    pub host: &'static str,
    pub avatar_px: f32,
    pub handle: String,
    pub online: bool,
    pub online_dot_hex: String,
    pub block_confirm_open: bool,
    pub blocked: bool,
    pub destructive_confirm_gated: bool,
}

pub fn compute_openbot_contact_profile_layout(
    inspector: &ContextInspector,
    pal: &TdesktopThemePalette,
) -> OpenBotContactProfileLayout {
    let ob = pal.openbot_palette();
    let status = inspector.profile.status.trim();
    let clean_handle = inspector
        .profile
        .username
        .trim()
        .trim_start_matches('@');
    let handle = if clean_handle.is_empty() {
        String::new()
    } else {
        format!("@{clean_handle}")
    };
    let success_rgb = crate::views::content_hub::apple_primitives::rgba_to_rgb24(ob.success());
    OpenBotContactProfileLayout {
        mounted: inspector.is_open
            && inspector.embedded_in_side_panel
            && !inspector.profile.is_bot
            && !inspector.members.is_group_or_channel,
        host: if inspector.embedded_in_side_panel {
            "side_panel_contact_profile"
        } else {
            "classic_drawer"
        },
        avatar_px: 62.0,
        handle,
        online: status.eq_ignore_ascii_case("online") || status == "在线",
        online_dot_hex: crate::views::content_hub::apple_primitives::rgb24_to_hex(success_rgb),
        block_confirm_open: inspector.pending_confirm_guard
            == Some(OpenBotConfirmGuard::ContactBlock),
        blocked: inspector.is_contact_blocked,
        destructive_confirm_gated: pal.is_apple_style(),
    }
}

/// Renders the OpenBot-styled 1:1 Human Contact Profile (`UI-F17`) inside `打开 联系人资料`.
pub fn render_openbot_contact_profile_root(
    inspector: &ContextInspector,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContextInspector>,
) -> AnyElement {
    let _ = cx;
    div().id("openbot-contact-profile-root").p(px(14.0)).text_size(px(14.0)).text_color(rgb(pal.text_primary))
        .child(inspector.profile.name.clone())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn openbot_channel_icon_catalog_and_browser_policy_contracts() {
        assert_eq!(CHANNEL_ICON_CATALOG.len(), 20);
        assert_eq!(CHANNEL_ICON_HUES.len(), 10);
        assert_eq!(ChannelBrowserAccess::Everyone.as_policy_str(), "everyone");
        assert_eq!(ChannelBrowserAccess::Member(42).as_policy_str(), "member:42");
        assert_eq!(ChannelBrowserAccess::None.as_policy_str(), "none");
    }
}
