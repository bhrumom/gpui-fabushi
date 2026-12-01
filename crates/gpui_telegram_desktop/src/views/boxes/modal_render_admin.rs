//! Group/Channel Admin Suite, Invite Links, Join Requests, Admin Log, Discussion Link,
//! Ownership Transfer, and Forum Topic modal renderers (`TD-F18`, `TD-F19`, `TD-F49`..`TD-F52`).

use crate::i18n::tr_str;
use crate::theme::assets::IconName;
use crate::views::boxes::modal_theme::{
    modal_card, modal_error_banner, modal_field, modal_footer_cancel, modal_header,
    modal_toggle_chip, DialogClose, DialogMut,
};
use crate::views::boxes::modal_types::{ActiveTextField, ModalActionOutcome, ModalDialogKind};
use crate::views::modal_boxes_suite::ActiveModalDialog;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::m2_dtos::{
    AdminLogEntryDto, JoinRequestDto, UpdateChatSettingsExtendedRequest,
};
use gpui_telegram_proto::contracts::InviteLinkDto;

// --- Exact 20 Server Admin Rights Bitflags (`messaging/permissions.rs:10-31`) ---
pub const ADMIN_RIGHTS_CHANGE_INFO: u32 = 1 << 0;
pub const ADMIN_RIGHTS_POST_MESSAGES: u32 = 1 << 1;
pub const ADMIN_RIGHTS_EDIT_MESSAGES: u32 = 1 << 2;
pub const ADMIN_RIGHTS_DELETE_MESSAGES: u32 = 1 << 3;
pub const ADMIN_RIGHTS_BAN_USERS: u32 = 1 << 4;
pub const ADMIN_RIGHTS_INVITE_USERS: u32 = 1 << 5;
pub const ADMIN_RIGHTS_POST_STORIES: u32 = 1 << 6;
pub const ADMIN_RIGHTS_PIN_MESSAGES: u32 = 1 << 7;
pub const ADMIN_RIGHTS_EDIT_STORIES: u32 = 1 << 8;
pub const ADMIN_RIGHTS_ADD_ADMINS: u32 = 1 << 9;
pub const ADMIN_RIGHTS_ANONYMOUS: u32 = 1 << 10;
pub const ADMIN_RIGHTS_MANAGE_CALL: u32 = 1 << 11;
pub const ADMIN_RIGHTS_OTHER: u32 = 1 << 12;
pub const ADMIN_RIGHTS_MANAGE_TOPICS: u32 = 1 << 13;
pub const ADMIN_RIGHTS_DELETE_STORIES: u32 = 1 << 14;
pub const ADMIN_RIGHTS_MANAGE_DIRECT: u32 = 1 << 15;
pub const ADMIN_RIGHTS_MANAGE_RANKS: u32 = 1 << 16;
pub const ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS: u32 = 1 << 17;
pub const ADMIN_RIGHTS_MANAGE_LINKED_PEERS: u32 = 1 << 18;
pub const ADMIN_RIGHTS_MANAGE_WELCOME_MESSAGES: u32 = 1 << 19;
pub const ADMIN_RIGHTS_ALL_20: u32 = 0x000F_FFFF;

// --- Exact 18 Server Member Restriction / Banned Rights Bitflags (`permissions.rs:34-52`) ---
// Bit = 1 means RESTRICTED / BANNED.
pub const RESTRICT_SEND_MESSAGES: u32 = 1 << 0;
pub const RESTRICT_VIEW_MESSAGES: u32 = 1 << 1;
pub const RESTRICT_SEND_PHOTOS: u32 = 1 << 2;
pub const RESTRICT_SEND_VIDEOS: u32 = 1 << 3;
pub const RESTRICT_SEND_VIDEO_NOTES: u32 = 1 << 4;
pub const RESTRICT_SEND_AUDIO: u32 = 1 << 5;
pub const RESTRICT_SEND_VOICE: u32 = 1 << 6;
pub const RESTRICT_SEND_FILES: u32 = 1 << 7;
pub const RESTRICT_SEND_STICKERS: u32 = 1 << 8;
pub const RESTRICT_SEND_GIFS: u32 = 1 << 9;
pub const RESTRICT_SEND_GAMES: u32 = 1 << 10;
pub const RESTRICT_SEND_INLINE: u32 = 1 << 11;
pub const RESTRICT_SEND_POLLS: u32 = 1 << 12;
pub const RESTRICT_EMBED_LINKS: u32 = 1 << 13;
pub const RESTRICT_CHANGE_INFO: u32 = 1 << 14;
pub const RESTRICT_ADD_PARTICIPANTS: u32 = 1 << 15;
pub const RESTRICT_PIN_MESSAGES: u32 = 1 << 16;
pub const RESTRICT_CREATE_TOPICS: u32 = 1 << 17;
pub const RESTRICT_ALL_18: u32 = 0x0003_FFFF;

pub const SLOWMODE_PRESETS: &[u32] = &[0, 10, 30, 60, 300, 900, 3600];
pub const FORUM_TOPIC_ICON_COLORS: &[i32] = &[
    0x6FB9F0, 0xFFD67E, 0xCB86DB, 0x8EEE98, 0xFF93B2, 0xFB6F5F,
];

pub const ADMIN_RIGHTS_DEFS: &[(&str, &str, u32)] = &[
    ("修改群组/频道信息", "Change Info", ADMIN_RIGHTS_CHANGE_INFO),
    ("发布消息", "Post Messages", ADMIN_RIGHTS_POST_MESSAGES),
    ("编辑他人消息", "Edit Messages", ADMIN_RIGHTS_EDIT_MESSAGES),
    ("删除消息", "Delete Messages", ADMIN_RIGHTS_DELETE_MESSAGES),
    ("封禁/限制成员", "Ban Users", ADMIN_RIGHTS_BAN_USERS),
    ("邀请新成员", "Invite Users", ADMIN_RIGHTS_INVITE_USERS),
    ("发布动态", "Post Stories", ADMIN_RIGHTS_POST_STORIES),
    ("置顶消息", "Pin Messages", ADMIN_RIGHTS_PIN_MESSAGES),
    ("编辑动态", "Edit Stories", ADMIN_RIGHTS_EDIT_STORIES),
    ("添加管理员", "Add New Admins", ADMIN_RIGHTS_ADD_ADMINS),
    ("保持匿名", "Remain Anonymous", ADMIN_RIGHTS_ANONYMOUS),
    ("管理语音/视频通话", "Manage Calls", ADMIN_RIGHTS_MANAGE_CALL),
    ("其他管理权限", "Other Admin Actions", ADMIN_RIGHTS_OTHER),
    ("管理论坛话题", "Manage Topics", ADMIN_RIGHTS_MANAGE_TOPICS),
    ("删除动态", "Delete Stories", ADMIN_RIGHTS_DELETE_STORIES),
    ("管理私信渠道", "Manage Direct Messages", ADMIN_RIGHTS_MANAGE_DIRECT),
    ("管理成员头衔", "Manage Ranks", ADMIN_RIGHTS_MANAGE_RANKS),
    ("审批入群申请", "Process Join Requests", ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS),
    ("管理关联讨论组", "Manage Linked Peers", ADMIN_RIGHTS_MANAGE_LINKED_PEERS),
    ("管理欢迎语", "Manage Welcome Messages", ADMIN_RIGHTS_MANAGE_WELCOME_MESSAGES),
];

pub const RESTRICT_RIGHTS_DEFS: &[(&str, &str, u32)] = &[
    ("发送文本消息", "Send Messages", RESTRICT_SEND_MESSAGES),
    ("查看消息(完全封禁)", "View Messages (Full Ban)", RESTRICT_VIEW_MESSAGES),
    ("发送照片", "Send Photos", RESTRICT_SEND_PHOTOS),
    ("发送视频", "Send Videos", RESTRICT_SEND_VIDEOS),
    ("发送圆形视频", "Send Video Notes", RESTRICT_SEND_VIDEO_NOTES),
    ("发送音乐/音频", "Send Audio", RESTRICT_SEND_AUDIO),
    ("发送语音消息", "Send Voice", RESTRICT_SEND_VOICE),
    ("发送文件", "Send Files", RESTRICT_SEND_FILES),
    ("发送贴纸", "Send Stickers", RESTRICT_SEND_STICKERS),
    ("发送 GIF", "Send GIFs", RESTRICT_SEND_GIFS),
    ("发送小游戏", "Send Games", RESTRICT_SEND_GAMES),
    ("使用内联机器人", "Use Inline Bots", RESTRICT_SEND_INLINE),
    ("发起投票", "Send Polls", RESTRICT_SEND_POLLS),
    ("嵌入链接预览", "Embed Links", RESTRICT_EMBED_LINKS),
    ("修改群组信息", "Change Info", RESTRICT_CHANGE_INFO),
    ("邀请其他成员", "Add Participants", RESTRICT_ADD_PARTICIPANTS),
    ("置顶消息", "Pin Messages", RESTRICT_PIN_MESSAGES),
    ("创建论坛话题", "Create Topics", RESTRICT_CREATE_TOPICS),
];

/// Returns `true` when the given restriction bit is NOT banned (i.e. Allowed in Default Permissions UI).
pub fn is_permission_allowed(default_banned_rights: u32, restrict_bit: u32) -> bool {
    (default_banned_rights & restrict_bit) == 0
}

/// Applies an Allowed toggle onto a `default_banned_rights` bitmask (bit=1 means banned).
pub fn set_permission_allowed(default_banned_rights: u32, restrict_bit: u32, allowed: bool) -> u32 {
    if allowed {
        default_banned_rights & !restrict_bit
    } else {
        default_banned_rights | restrict_bit
    }
}

/// Builds the wire request to unlink a channel's discussion group (`linked_chat_id: Some(0)`).
pub fn build_unlink_discussion_request() -> UpdateChatSettingsExtendedRequest {
    UpdateChatSettingsExtendedRequest {
        linked_chat_id: Some(0),
        ..Default::default()
    }
}

/// Extracts slowmode wait seconds from an HTTP 429 error JSON body or message string.
pub fn parse_slowmode_retry_after_secs(message: &str) -> Option<u32> {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(message.trim()) {
        if let Some(secs) = val
            .get("retry_after_seconds")
            .or_else(|| val.get("retry_after"))
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0)
        {
            return Some(secs.min(u32::MAX as u64) as u32);
        }
    }
    let low = message.to_ascii_lowercase();
    for marker in ["retry_after_seconds", "retry_after", "wait "] {
        if let Some(pos) = low.find(marker) {
            let tail = &low[pos + marker.len()..];
            let digits: String = tail
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn render_edit_member_rights<V: 'static>(
    dlg: &ActiveModalDialog,
    chat_id: u64,
    user_id: u64,
    member_name: String,
    current_role: String,
    is_channel: bool,
    can_add_admins: bool,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let is_zh = lang.starts_with("zh");
    let is_restrict_tab = dlg.admin_member_tab == 1;
    let title = format!("{} · {}", tr_str(lang, "成员权限", "Member Rights"), member_name);

    let tab_btn = |idx: u8, lbl: &str, active: bool, cx: &mut Context<V>| {
        div()
            .id(("admin-member-tab", idx as usize))
            .flex_1()
            .py(px(6.0))
            .rounded(px(7.0))
            .cursor_pointer()
            .bg(rgb(if active { pal.accent } else { pal.input_bg }))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    access(this).admin_member_tab = idx;
                    cx.notify();
                }),
            )
            .child(lbl.to_string())
    };

    let body: AnyElement = if !is_restrict_tab {
        let mask = dlg.admin_rights_mask;
        let is_anon = (mask & ADMIN_RIGHTS_ANONYMOUS) != 0;
        let mut list = div()
            .id("admin-rights-scroll")
            .max_h(px(230.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0));
        for &(zh, en, bit) in ADMIN_RIGHTS_DEFS {
            if !can_add_admins && bit == ADMIN_RIGHTS_ADD_ADMINS {
                continue;
            }
            if !is_channel && bit == ADMIN_RIGHTS_POST_MESSAGES {
                continue;
            }
            let enabled = (mask & bit) != 0;
            list = list.child(modal_toggle_chip(
                tr_str(lang, zh, en),
                enabled,
                pal,
                move |this| {
                    let d = access(this);
                    d.admin_rights_mask ^= bit;
                },
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(modal_field(
                tr_str(lang, "自定义头衔 (最多16字符)", "Custom Title (max 16 chars)"),
                &dlg.primary_input,
                tr_str(lang, "管理员", "Admin"),
                ActiveTextField::Primary,
                dlg.active_field == ActiveTextField::Primary,
                pal,
                access,
                cx,
            ))
            .child(list)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("admin-demote-member-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(12.0))
                            .text_color(rgb(pal.danger))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).pending_outcome =
                                        Some(ModalActionOutcome::SaveMemberAdminRights {
                                            chat_id,
                                            user_id,
                                            role: "member".to_string(),
                                            admin_rights: 0,
                                            admin_title: String::new(),
                                            is_anonymous: false,
                                        });
                                    on_close(this);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "撤销管理员", "Demote")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(modal_footer_cancel(lang, pal, on_close, cx))
                            .child(
                                div()
                                    .id("admin-save-rights-btn")
                                    .cursor_pointer()
                                    .px(px(14.0))
                                    .py(px(7.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.accent))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.active_button_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let d = access(this);
                                            let rights = d.admin_rights_mask & ADMIN_RIGHTS_ALL_20;
                                            let title: String =
                                                d.primary_input.trim().chars().take(16).collect();
                                            let role = if rights != 0 {
                                                "admin".to_string()
                                            } else if current_role.eq_ignore_ascii_case("owner") {
                                                "owner".to_string()
                                            } else {
                                                "member".to_string()
                                            };
                                            d.pending_outcome =
                                                Some(ModalActionOutcome::SaveMemberAdminRights {
                                                    chat_id,
                                                    user_id,
                                                    role,
                                                    admin_rights: rights,
                                                    admin_title: title,
                                                    is_anonymous: is_anon
                                                        || (rights & ADMIN_RIGHTS_ANONYMOUS) != 0,
                                                });
                                            on_close(this);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "保存权限", "Save Admin")),
                            ),
                    ),
            )
            .into_any_element()
    } else {
        let mask = dlg.admin_banned_mask;
        let durations: &[(&str, &str, Option<i64>)] = &[
            ("永久", "Forever", None),
            ("1小时", "1h", Some(3600)),
            ("24小时", "24h", Some(86_400)),
            ("7天", "7d", Some(7 * 86_400)),
            ("30天", "30d", Some(30 * 86_400)),
        ];
        let mut list = div()
            .id("restrict-rights-scroll")
            .max_h(px(210.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.0));
        for &(zh, en, bit) in RESTRICT_RIGHTS_DEFS {
            let restricted = (mask & bit) != 0;
            list = list.child(modal_toggle_chip(
                tr_str(lang, zh, en),
                restricted,
                pal,
                move |this| {
                    access(this).admin_banned_mask ^= bit;
                },
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(pal.text_secondary))
                    .child(if is_zh {
                        "勾选表示禁止该成员执行对应操作（勾选「查看消息」即封禁）"
                    } else {
                        "Checked = Restricted / Banned (checking View Messages bans from chat)"
                    }),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(durations.iter().map(|&(zh, en, secs)| {
                        let active = dlg.admin_restrict_duration_secs == secs;
                        div()
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                            .text_size(px(11.5))
                            .text_color(rgb(if active {
                                pal.active_button_fg
                            } else {
                                pal.text_primary
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).admin_restrict_duration_secs = secs;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, zh, en))
                    })),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("admin-kick-member-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.danger))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).pending_outcome =
                                        Some(ModalActionOutcome::KickChatMember {
                                            chat_id,
                                            user_id,
                                        });
                                    on_close(this);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "移出群聊", "Kick")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(modal_footer_cancel(lang, pal, on_close, cx))
                            .child(
                                div()
                                    .id("admin-apply-restrict-btn")
                                    .cursor_pointer()
                                    .px(px(14.0))
                                    .py(px(7.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.accent))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.active_button_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let d = access(this);
                                            let banned = d.admin_banned_mask & RESTRICT_ALL_18;
                                            let now_ms = chrono::Utc::now().timestamp_millis();
                                            let until = d
                                                .admin_restrict_duration_secs
                                                .map(|s| now_ms + s * 1000);
                                            d.pending_outcome =
                                                Some(ModalActionOutcome::SaveMemberRestriction {
                                                    chat_id,
                                                    user_id,
                                                    banned_rights: banned,
                                                    until_date_ms: until,
                                                });
                                            on_close(this);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "应用限制", "Apply")),
                            ),
                    ),
            )
            .into_any_element()
    };

    modal_card(460.0, pal)
        .child(modal_header(IconName::SettingsGear, &title, pal, on_close, cx))
        .child(
            div()
                .flex()
                .gap(px(6.0))
                .child(tab_btn(0, tr_str(lang, "管理员权限", "Admin Rights"), !is_restrict_tab, cx))
                .child(tab_btn(1, tr_str(lang, "限制 / 封禁", "Restrict / Ban"), is_restrict_tab, cx)),
        )
        .child(body)
        .into_any_element()
}

pub fn render_edit_chat_permissions<V: 'static>(
    dlg: &ActiveModalDialog,
    chat_id: u64,
    is_channel: bool,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let banned_mask = dlg.admin_banned_mask;
    let mut perm_list = div()
        .id("chat-perms-scroll")
        .max_h(px(210.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.0));
    for &(zh, en, bit) in RESTRICT_RIGHTS_DEFS {
        if bit == RESTRICT_VIEW_MESSAGES {
            continue;
        }
        let allowed = is_permission_allowed(banned_mask, bit);
        perm_list = perm_list.child(modal_toggle_chip(
            tr_str(lang, zh, en),
            allowed,
            pal,
            move |this| {
                let d = access(this);
                let now_allowed = !is_permission_allowed(d.admin_banned_mask, bit);
                d.admin_banned_mask = set_permission_allowed(d.admin_banned_mask, bit, now_allowed);
            },
            cx,
        ));
    }

    let slow_chips = div()
        .flex()
        .flex_wrap()
        .gap(px(5.0))
        .children(SLOWMODE_PRESETS.iter().copied().map(|secs| {
            let active = dlg.admin_slowmode_seconds == secs;
            let lbl = match secs {
                0 => tr_str(lang, "关闭", "Off").to_string(),
                s if s < 60 => format!("{s}s"),
                s if s < 3600 => format!("{}m", s / 60),
                s => format!("{}h", s / 3600),
            };
            div()
                .cursor_pointer()
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                .text_size(px(11.5))
                .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        access(this).admin_slowmode_seconds = secs;
                        cx.notify();
                    }),
                )
                .child(lbl)
        }));

    modal_card(460.0, pal)
        .child(modal_header(
            IconName::SettingsGear,
            tr_str(lang, "群组权限与慢速模式", "Permissions & Slow Mode"),
            pal,
            on_close,
            cx,
        ))
        .when(!is_channel, |el| el.child(perm_list))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "慢速模式间隔", "Slow Mode Interval")),
                )
                .child(slow_chips),
        )
        .child(modal_toggle_chip(
            tr_str(lang, "保护内容（禁止转发与复制）", "Protect Content (No Forwards / Copy)"),
            dlg.admin_no_forwards,
            pal,
            move |this| {
                let d = access(this);
                d.admin_no_forwards = !d.admin_no_forwards;
            },
            cx,
        ))
        .when(!is_channel, |el| {
            el.child(modal_toggle_chip(
                tr_str(lang, "启用论坛话题模式", "Enable Forum Topics"),
                dlg.admin_is_forum,
                pal,
                move |this| {
                    let d = access(this);
                    d.admin_is_forum = !d.admin_is_forum;
                },
                cx,
            ))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .id("save-chat-permissions-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                d.pending_outcome =
                                    Some(ModalActionOutcome::SaveChatPermissionsAndSettings {
                                        chat_id,
                                        default_banned_rights: d.admin_banned_mask & RESTRICT_ALL_18,
                                        slowmode_seconds: d.admin_slowmode_seconds,
                                        no_forwards: d.admin_no_forwards,
                                        is_forum: (!is_channel).then_some(d.admin_is_forum),
                                    });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "保存设置", "Save")),
                ),
        )
        .into_any_element()
}

pub fn render_manage_invite_links<V: 'static>(
    dlg: &ActiveModalDialog,
    chat_id: u64,
    invites: Vec<InviteLinkDto>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let limits: &[(&str, Option<u32>)] = &[
        ("∞", None),
        ("1", Some(1)),
        ("10", Some(10)),
        ("50", Some(50)),
        ("100", Some(100)),
    ];
    let expires: &[(&str, &str, Option<i64>)] = &[
        ("永不", "Never", None),
        ("1小时", "1h", Some(3600)),
        ("24小时", "24h", Some(86_400)),
        ("7天", "7d", Some(7 * 86_400)),
    ];

    let mut list = div()
        .id("invites-list-scroll")
        .max_h(px(180.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(6.0));

    if invites.is_empty() {
        list = list.child(
            div()
                .py(px(12.0))
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(lang, "暂无邀请链接，可在下方创建", "No invite links yet. Create one below.")),
        );
    } else {
        for inv in invites {
            let link_url = inv.link.clone();
            let link_copy = inv.link.clone();
            let invite_id = inv.invite_id.clone();
            let usage_lbl = match inv.usage_limit {
                Some(lim) => format!("{}/{}", inv.usage_count, lim),
                None => format!("{} uses", inv.usage_count),
            };
            let title_lbl = inv
                .title
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| inv.code.clone());
            list = list.child(
                div()
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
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
                                    .truncate()
                                    .child(title_lbl),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .when(inv.request_needed, |el| {
                                        el.child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(rgb(pal.accent))
                                                .text_size(px(10.0))
                                                .text_color(rgb(0xFFFFFF))
                                                .child(tr_str(lang, "需审批", "Approval")),
                                        )
                                    })
                                    .when(inv.is_revoked, |el| {
                                        el.child(
                                            div()
                                                .px(px(5.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(rgb(pal.danger))
                                                .text_size(px(10.0))
                                                .text_color(rgb(0xFFFFFF))
                                                .child(tr_str(lang, "已撤销", "Revoked")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(usage_lbl),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_link))
                                    .truncate()
                                    .child(link_url),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .cursor_pointer()
                                            .px(px(7.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .bg(rgb(pal.card_bg))
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_primary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    access(this).pending_outcome = Some(
                                                        ModalActionOutcome::CopyToClipboard(
                                                            link_copy.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "复制", "Copy")),
                                    )
                                    .when(!inv.is_revoked, |el| {
                                        el.child(
                                            div()
                                                .cursor_pointer()
                                                .px(px(7.0))
                                                .py(px(3.0))
                                                .rounded(px(5.0))
                                                .bg(rgb(pal.card_bg))
                                                .text_size(px(11.0))
                                                .text_color(rgb(pal.danger))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        access(this).pending_outcome = Some(
                                                            ModalActionOutcome::RevokeInviteById {
                                                                chat_id,
                                                                invite_id: invite_id.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "撤销", "Revoke")),
                                        )
                                    }),
                            ),
                    ),
            );
        }
    }

    modal_card(470.0, pal)
        .child(modal_header(
            IconName::Forward,
            tr_str(lang, "管理邀请链接", "Manage Invite Links"),
            pal,
            on_close,
            cx,
        ))
        .child(list)
        .child(modal_field(
            tr_str(lang, "新链接名称 (可选)", "New Link Label (optional)"),
            &dlg.primary_input,
            tr_str(lang, "例如：公开活动链接", "e.g. Community Launch"),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .flex_wrap()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "人数上限:", "Limit:")),
                )
                .children(limits.iter().map(|&(lbl, lim)| {
                    let active = dlg.invite_usage_limit == lim;
                    let lim_val = lim;
                    div()
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(11.0))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).invite_usage_limit = lim_val;
                                cx.notify();
                            }),
                        )
                        .child(lbl)
                })),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .flex_wrap()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "有效期:", "Expires:")),
                )
                .children(expires.iter().map(|&(zh, en, secs)| {
                    let active = dlg.invite_expire_secs == secs;
                    let secs_val = secs;
                    div()
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(11.0))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).invite_expire_secs = secs_val;
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, zh, en))
                })),
        )
        .child(modal_toggle_chip(
            tr_str(lang, "需要管理员审批入群申请", "Require Admin Approval"),
            dlg.invite_request_needed,
            pal,
            move |this| {
                let d = access(this);
                d.invite_request_needed = !d.invite_request_needed;
            },
            cx,
        ))
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_link))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let targets = access(this).forward_targets.clone();
                                access(this).open(ModalDialogKind::JoinByInviteLink, targets);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "通过链接加入…", "Join via Link…")),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(modal_footer_cancel(lang, pal, on_close, cx))
                        .child(
                            div()
                                .id("create-invite-link-btn")
                                .cursor_pointer()
                                .px(px(13.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let d = access(this);
                                        let title = Some(d.primary_input.trim().to_string())
                                            .filter(|s| !s.is_empty());
                                        let now_ms = chrono::Utc::now().timestamp_millis();
                                        let expire_date_ms =
                                            d.invite_expire_secs.map(|s| now_ms + s * 1000);
                                        d.pending_outcome = Some(
                                            ModalActionOutcome::CreateInviteLinkSubmitted {
                                                chat_id,
                                                title,
                                                usage_limit: d.invite_usage_limit,
                                                expire_date_ms,
                                                request_needed: d.invite_request_needed,
                                            },
                                        );
                                        d.primary_input.clear();
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "创建链接", "Create Link")),
                        ),
                ),
        )
        .into_any_element()
}

pub fn render_join_by_invite_link<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let err_invite_empty =
        tr_str(lang, "请输入邀请链接或代码", "Invite link or code required").to_string();
    modal_card(420.0, pal)
        .child(modal_header(
            IconName::Forward,
            tr_str(lang, "通过邀请链接加入", "Join via Invite Link"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_field(
            tr_str(lang, "邀请链接或邀请码", "Invite Link or Code"),
            &dlg.primary_input,
            tr_str(lang, "粘贴服务器邀请链接或代码…", "Paste invite link or code…"),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .id("join-invite-submit-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let raw = d.primary_input.trim().to_string();
                                if raw.is_empty() {
                                    d.validation_error = Some(err_invite_empty.clone());
                                    cx.notify();
                                    return;
                                }
                                d.pending_outcome = Some(ModalActionOutcome::JoinInviteSubmitted {
                                    code_or_link: raw,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "加入", "Join")),
                ),
        )
        .into_any_element()
}

pub fn render_manage_join_requests<V: 'static>(
    dlg: &ActiveModalDialog,
    chat_id: u64,
    requests: Vec<JoinRequestDto>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let all_uids: Vec<u64> = requests.iter().map(|r| r.user_id).collect();
    let mut list = div()
        .id("join-requests-scroll")
        .max_h(px(280.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(6.0));

    if requests.is_empty() {
        list = list.child(
            div()
                .py(px(18.0))
                .text_size(px(12.5))
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(lang, "暂无待审批的入群申请", "No pending join requests.")),
        );
    } else {
        for req in requests {
            let uid = req.user_id;
            let full_name = format!(
                "{} {}",
                req.first_name.as_str(),
                req.last_name.as_deref().unwrap_or("")
            )
            .trim()
            .to_string();
            let display_name = if full_name.is_empty() {
                req.username
                    .as_deref()
                    .map(|u| format!("@{u}"))
                    .unwrap_or_else(|| format!("User #{uid}"))
            } else {
                full_name
            };
            let sub = req
                .bio
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .or_else(|| req.username.as_deref().map(|u| format!("@{u}")))
                .unwrap_or_else(|| req.status.clone());
            list = list.child(
                div()
                    .p(px(9.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(display_name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .truncate()
                                    .child(sub),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id(("join-req-approve", uid))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.accent))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.active_button_fg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            access(this).pending_outcome = Some(
                                                ModalActionOutcome::DecideJoinRequest {
                                                    chat_id,
                                                    user_id: uid,
                                                    approve: true,
                                                },
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "批准", "Approve")),
                            )
                            .child(
                                div()
                                    .id(("join-req-decline", uid))
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.card_bg))
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.danger))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            access(this).pending_outcome = Some(
                                                ModalActionOutcome::DecideJoinRequest {
                                                    chat_id,
                                                    user_id: uid,
                                                    approve: false,
                                                },
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "拒绝", "Decline")),
                            ),
                    ),
            );
        }
    }

    modal_card(460.0, pal)
        .child(modal_header(
            IconName::GroupUsers,
            tr_str(lang, "待审批入群申请", "Pending Join Requests"),
            pal,
            on_close,
            cx,
        ))
        .child(list)
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .when(!all_uids.is_empty(), |el| {
                    let uids = all_uids.clone();
                    el.child(
                        div()
                            .id("join-req-approve-all")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.accent))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).pending_outcome =
                                        Some(ModalActionOutcome::ApproveAllJoinRequests {
                                            chat_id,
                                            user_ids: uids.clone(),
                                        });
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "全部批准", "Approve All")),
                    )
                })
                .child(modal_footer_cancel(lang, pal, on_close, cx)),
        )
        .into_any_element()
}

pub fn render_admin_log_viewer<V: 'static>(
    dlg: &ActiveModalDialog,
    chat_id: u64,
    entries: Vec<AdminLogEntryDto>,
    has_more: bool,
    active_filter: String,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let filters: &[(&str, &str, &str)] = &[
        ("全部", "All", ""),
        ("消息", "Messages", "messages"),
        ("成员", "Members", "members"),
        ("信息", "Info", "info"),
        ("置顶", "Pins", "pins"),
        ("邀请", "Invites", "invites"),
        ("申请", "Join Req", "join_requests"),
    ];
    let last_entry_id = entries.last().map(|e| e.entry_id);
    let cur_filter = active_filter.clone();
    let cur_filter_more = active_filter.clone();

    let mut list = div()
        .id("admin-log-scroll")
        .max_h(px(260.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(6.0));
    if entries.is_empty() {
        list = list.child(
            div()
                .py(px(18.0))
                .text_size(px(12.5))
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(lang, "暂无近期管理操作记录", "No recent admin actions found.")),
        );
    } else {
        for e in entries {
            let actor = e
                .actor_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("User #{}", e.actor_user_id));
            let target = e
                .target_user_id
                .map(|u| format!(" -> User #{u}"))
                .or_else(|| e.target_message_id.map(|m| format!(" -> Msg #{m}")))
                .unwrap_or_default();
            let diff = match (e.before.as_ref(), e.after.as_ref()) {
                (Some(prev), Some(next)) => Some(format!(
                    "{} -> {}",
                    prev.to_string().chars().take(48).collect::<String>(),
                    next.to_string().chars().take(48).collect::<String>()
                )),
                (None, Some(next)) => Some(next.to_string().chars().take(72).collect::<String>()),
                _ => None,
            };
            let ts = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(e.created_at_ms)
                .map(|dt| dt.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
                .unwrap_or_default();
            list = list.child(
                div()
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(format!("{actor} · {}{target}", e.action)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(ts),
                            ),
                    )
                    .when_some(diff, |el, d| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(pal.text_secondary))
                                .truncate()
                                .child(d),
                        )
                    }),
            );
        }
    }

    modal_card(500.0, pal)
        .child(modal_header(
            IconName::FileDoc,
            tr_str(lang, "近期管理操作日志", "Recent Actions (Admin Log)"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(5.0))
                .children(filters.iter().map(|&(zh, en, key)| {
                    let active = active_filter == key;
                    let key_s = key.to_string();
                    div()
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(11.5))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let q = d.primary_input.trim().to_string();
                                d.pending_outcome = Some(ModalActionOutcome::ReloadAdminLog {
                                    chat_id,
                                    filter: key_s.clone(),
                                    query: q,
                                    before_id: None,
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, zh, en))
                })),
        )
        .child(
            div()
                .flex()
                .items_end()
                .gap(px(6.0))
                .child(div().flex_1().child(modal_field(
                    tr_str(lang, "搜索操作日志", "Search Log"),
                    &dlg.primary_input,
                    tr_str(lang, "关键词…", "Filter query…"),
                    ActiveTextField::Primary,
                    dlg.active_field == ActiveTextField::Primary,
                    pal,
                    access,
                    cx,
                )))
                .child(
                    div()
                        .id("admin-log-search-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let q = d.primary_input.trim().to_string();
                                d.pending_outcome = Some(ModalActionOutcome::ReloadAdminLog {
                                    chat_id,
                                    filter: cur_filter.clone(),
                                    query: q,
                                    before_id: None,
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "搜索", "Search")),
                ),
        )
        .child(list)
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .when(has_more && last_entry_id.is_some(), |el| {
                    el.child(
                        div()
                            .id("admin-log-load-more")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(12.0))
                            .text_color(rgb(pal.accent))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    let d = access(this);
                                    let q = d.primary_input.trim().to_string();
                                    d.pending_outcome = Some(ModalActionOutcome::ReloadAdminLog {
                                        chat_id,
                                        filter: cur_filter_more.clone(),
                                        query: q,
                                        before_id: last_entry_id,
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "加载更早记录", "Load More")),
                    )
                })
                .child(modal_footer_cancel(lang, pal, on_close, cx)),
        )
        .into_any_element()
}

pub fn render_link_discussion_group<V: 'static>(
    dlg: &ActiveModalDialog,
    channel_id: u64,
    current_linked_chat_id: Option<i64>,
    candidate_groups: Vec<(u64, String)>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let mut list = div()
        .id("link-discussion-scroll")
        .max_h(px(250.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(5.0));

    if candidate_groups.is_empty() {
        list = list.child(
            div()
                .py(px(14.0))
                .text_size(px(12.5))
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(lang, "暂无可绑定的群组，请先创建一个群组", "No eligible groups found. Create a group first.")),
        );
    } else {
        for (gid, gtitle) in candidate_groups {
            let is_linked = current_linked_chat_id == Some(gid as i64);
            list = list.child(
                div()
                    .id(("link-disc-group", gid))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(if is_linked { pal.accent } else { pal.input_bg }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            access(this).pending_outcome =
                                Some(ModalActionOutcome::SaveDiscussionLink {
                                    channel_id,
                                    linked_chat_id: gid as i64,
                                });
                            on_close(this);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if is_linked { pal.active_button_fg } else { pal.text_primary }))
                            .child(gtitle),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(if is_linked { pal.active_button_fg } else { pal.text_secondary }))
                            .child(if is_linked {
                                tr_str(lang, "已关联", "Linked")
                            } else {
                                tr_str(lang, "选择", "Link")
                            }),
                    ),
            );
        }
    }

    modal_card(430.0, pal)
        .child(modal_header(
            IconName::FolderChat,
            tr_str(lang, "关联频道讨论组", "Link Discussion Group"),
            pal,
            on_close,
            cx,
        ))
        .child(list)
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .when(current_linked_chat_id.filter(|&id| id > 0).is_some(), |el| {
                    el.child(
                        div()
                            .id("unlink-discussion-group-btn")
                            .cursor_pointer()
                            .px(px(11.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(12.0))
                            .text_color(rgb(pal.danger))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).pending_outcome =
                                        Some(ModalActionOutcome::SaveDiscussionLink {
                                            channel_id,
                                            linked_chat_id: 0,
                                        });
                                    on_close(this);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "解除关联讨论组", "Unlink Discussion Group")),
                    )
                })
                .child(modal_footer_cancel(lang, pal, on_close, cx)),
        )
        .into_any_element()
}

pub fn render_transfer_ownership<V: 'static>(
    dlg: &ActiveModalDialog,
    chat_id: u64,
    candidates: Vec<(u64, String)>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let masked_pw: String = "•".repeat(dlg.primary_input.chars().count());
    let mut list = div()
        .id("transfer-candidates-scroll")
        .max_h(px(180.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(5.0));

    if candidates.is_empty() {
        list = list.child(
            div()
                .py(px(12.0))
                .text_size(px(12.0))
                .text_color(rgb(pal.text_secondary))
                .child(tr_str(lang, "暂无可转让的活跃人类成员", "No eligible active human members.")),
        );
    } else {
        for (uid, name) in candidates {
            let selected = dlg.selected_transfer_user_id == Some(uid);
            list = list.child(
                div()
                    .id(("transfer-cand", uid))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(7.0))
                    .bg(rgb(if selected { pal.accent } else { pal.input_bg }))
                    .text_size(px(12.5))
                    .text_color(rgb(if selected { pal.active_button_fg } else { pal.text_primary }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            access(this).selected_transfer_user_id = Some(uid);
                            cx.notify();
                        }),
                    )
                    .child(name),
            );
        }
    }

    let err_no_owner = tr_str(lang, "请先选择新群主", "Please select a new owner").to_string();
    let err_no_pw = tr_str(lang, "请输入两步验证密码", "2FA password is required").to_string();
    modal_card(430.0, pal)
        .child(modal_header(
            IconName::Lock,
            tr_str(lang, "转让群组/频道所有权", "Transfer Ownership"),
            pal,
            on_close,
            cx,
        ))
        .child(list)
        .child(modal_field(
            tr_str(lang, "两步验证云密码", "2FA Cloud Password"),
            &masked_pw,
            tr_str(lang, "输入您的 2FA 密码以确认转让", "Enter 2FA cloud password"),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .id("transfer-ownership-confirm-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.danger))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let d = access(this);
                                let Some(new_owner_user_id) = d.selected_transfer_user_id else {
                                    d.validation_error = Some(err_no_owner.clone());
                                    cx.notify();
                                    return;
                                };
                                let password = d.primary_input.clone();
                                if password.trim().is_empty() {
                                    d.validation_error = Some(err_no_pw.clone());
                                    cx.notify();
                                    return;
                                }
                                d.pending_outcome =
                                    Some(ModalActionOutcome::TransferOwnershipSubmitted {
                                        chat_id,
                                        new_owner_user_id,
                                        password,
                                    });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "确认转让", "Transfer")),
                ),
        )
        .into_any_element()
}

pub fn render_manage_forum_topic<V: 'static>(
    dlg: &ActiveModalDialog,
    chat_id: u64,
    topic_id: Option<i64>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let is_edit = topic_id.is_some();
    let heading = if is_edit {
        tr_str(lang, "编辑论坛话题", "Edit Forum Topic")
    } else {
        tr_str(lang, "新建论坛话题", "New Forum Topic")
    };

    let err_topic_empty =
        tr_str(lang, "话题名称不能为空", "Topic title cannot be empty").to_string();
    modal_card(420.0, pal)
        .child(modal_header(IconName::FolderChat, heading, pal, on_close, cx))
        .child(modal_field(
            tr_str(lang, "话题名称 (最多128字符)", "Topic Title (max 128 chars)"),
            &dlg.primary_input,
            tr_str(lang, "例如：公告 / 产品反馈", "e.g. Announcements / Feedback"),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "图标颜色:", "Color:")),
                )
                .children(FORUM_TOPIC_ICON_COLORS.iter().copied().map(|hex| {
                    let active = dlg.topic_icon_color == hex;
                    div()
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded_full()
                        .bg(rgb(hex as u32))
                        .when(active, |el| el.border_2().border_color(rgb(pal.text_primary)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                access(this).topic_icon_color = hex;
                                cx.notify();
                            }),
                        )
                })),
        )
        .when(is_edit, |el| {
            el.child(modal_toggle_chip(
                tr_str(lang, "置顶话题", "Pin Topic"),
                dlg.topic_is_pinned,
                pal,
                move |this| {
                    let d = access(this);
                    d.topic_is_pinned = !d.topic_is_pinned;
                },
                cx,
            ))
            .child(modal_toggle_chip(
                tr_str(lang, "关闭话题（仅管理员可发言）", "Close Topic (Admins Only)"),
                dlg.topic_is_closed,
                pal,
                move |this| {
                    let d = access(this);
                    d.topic_is_closed = !d.topic_is_closed;
                },
                cx,
            ))
        })
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .when_some(topic_id, |el, tid| {
                    el.child(
                        div()
                            .id("delete-forum-topic-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.input_bg))
                            .text_size(px(12.0))
                            .text_color(rgb(pal.danger))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    access(this).pending_outcome = Some(
                                        ModalActionOutcome::DeleteForumTopicSubmitted {
                                            chat_id,
                                            topic_id: tid,
                                        },
                                    );
                                    on_close(this);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "删除话题", "Delete Topic")),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(modal_footer_cancel(lang, pal, on_close, cx))
                        .child(
                            div()
                                .id("save-forum-topic-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let d = access(this);
                                        let title: String =
                                            d.primary_input.trim().chars().take(128).collect();
                                        if title.is_empty() {
                                            d.validation_error = Some(err_topic_empty.clone());
                                            cx.notify();
                                            return;
                                        }
                                        d.pending_outcome = Some(
                                            ModalActionOutcome::SaveForumTopicSubmitted {
                                                chat_id,
                                                topic_id,
                                                title,
                                                icon_color: d.topic_icon_color,
                                                is_pinned: d.topic_is_pinned,
                                                is_closed: d.topic_is_closed,
                                            },
                                        );
                                        on_close(this);
                                        cx.notify();
                                    }),
                                )
                                .child(if is_edit {
                                    tr_str(lang, "保存", "Save")
                                } else {
                                    tr_str(lang, "创建", "Create")
                                }),
                        ),
                ),
        )
        .into_any_element()
}
