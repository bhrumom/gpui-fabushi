//! Observer bindings for lazily materialized settings sections inside `SettingsRouter`.
//! Translates section state mutations into `SettingsRouterEvent` notifications and keeps
//! cross-section state synchronized on demand via `ensure_*`.

use super::settings_router::{SettingsRouter, SettingsRouterEvent};
use crate::i18n::tr_str;
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::settings::sections::{
    settings_notifications::BadgeCountType,
    settings_notifications_reactions::ReactionsNotifySource,
    SettingsActiveSessionsSections, SettingsAdvancedSections, SettingsAiProvidersSections,
    SettingsBillingSections, SettingsBlockedPeersSections, SettingsBrowserEvent,
    SettingsBrowserSections, SettingsBusinessSections, SettingsCallsSections, SettingsChatSections,
    SettingsComputersSections, SettingsCreditsSections, SettingsFoldersSections,
    SettingsGlobalTtlSections, SettingsInformationSections, SettingsLocalPasscodeSections,
    SettingsLocalStorageSections, SettingsMainSections, SettingsNotificationsReactionsSections,
    SettingsNotificationsSections, SettingsNotificationsTypeSections, SettingsPasskeysSections,
    SettingsPluginsEvent, SettingsPluginsSections, SettingsPremiumSections,
    SettingsPrivacySecuritySections, SettingsShortcutsSections, SettingsWebsitesSections,
    BillingCenterEvent,
};
use crate::views::settings::settings_power_saving::SettingsPowerSaving;
use crate::views::settings::settings_search::SettingsSearch;
use crate::views::settings::settings_type::SettingsSectionType;
use gpui::{Context, Entity};

impl SettingsRouter {
    /// Subscribes to main settings actions (navigation, clipboard copy, interface scale, inline language switch).
    pub(super) fn observe_main(ent: &Entity<SettingsMainSections>, cx: &mut Context<Self>) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             main: Entity<SettingsMainSections>,
             cx: &mut Context<SettingsRouter>| {
                let (target, copied, scale, lang_code, keep_awake) = main.update(cx, |m, _| {
                    (
                        m.active_section.take(),
                        m.pending_copy_text.take(),
                        m.pending_scale_change.take(),
                        m.pending_language_code.take(),
                        m.pending_keep_awake_change.take(),
                    )
                });
                if let Some(txt) = copied {
                    cx.emit(SettingsRouterEvent::CopyClipboard(txt));
                }
                if let Some(pct) = scale {
                    router.preferences.interface_scale_pct = pct;
                    cx.emit(SettingsRouterEvent::UpdateInterfaceScale(pct));
                }
                if let Some(code) = lang_code {
                    router.select_language_code(code, cx);
                }
                if let Some(enabled) = keep_awake {
                    router.preferences.keep_awake_when_locked = enabled;
                    if let Some(ref sa) = router.settings_advanced {
                        sa.update(cx, |s, scx| {
                            if s.keep_awake_when_locked != enabled {
                                s.keep_awake_when_locked = enabled;
                                scx.notify();
                            }
                        });
                    }
                    cx.emit(SettingsRouterEvent::UpdateKeepAwakeWhenLocked(enabled));
                }
                if let Some(target) = target {
                    if target.is_top_level_nav_tab() {
                        router.select_nav_tab(target, cx);
                    } else {
                        router.navigate_to(target, false, cx);
                    }
                }
            },
        )
        .detach();
    }

    /// Subscribes to profile editor saves, clipboard copy, membership drill-down, guest sign-in, and logout triggers.
    pub(super) fn observe_information(
        ent: &Entity<SettingsInformationSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             si: Entity<SettingsInformationSections>,
             cx: &mut Context<SettingsRouter>| {
                let (
                    do_save,
                    do_logout,
                    do_upload_avatar,
                    do_open_qr,
                    login_reason,
                    nav_target,
                    copy_text,
                    first_name,
                    last_name,
                    uname,
                    phone,
                    bio,
                ) = si.update(cx, |s, _| {
                    let save = std::mem::take(&mut s.pending_save_profile);
                    let logout = std::mem::take(&mut s.pending_logout);
                    let upload_avatar = std::mem::take(&mut s.pending_upload_avatar);
                    let open_qr = std::mem::take(&mut s.pending_open_qr_card);
                    let open_login = s.pending_open_login_reason.take();
                    let nav = s.pending_nav_section.take();
                    let copy = s.pending_copy_text.take();
                    (
                        save,
                        logout,
                        upload_avatar,
                        open_qr,
                        open_login,
                        nav,
                        copy,
                        s.first_name.clone(),
                        s.last_name.clone(),
                        s.username.clone(),
                        s.phone.clone(),
                        s.bio.clone(),
                    )
                });
                if let Some(reason) = login_reason {
                    cx.emit(SettingsRouterEvent::OpenLoginModal {
                        reason: (!reason.trim().is_empty()).then_some(reason),
                    });
                    return;
                }
                if let Some(txt) = copy_text {
                    cx.emit(SettingsRouterEvent::CopyClipboard(txt));
                }
                if do_upload_avatar {
                    if !router.is_authenticated {
                        cx.emit(SettingsRouterEvent::OpenLoginModal {
                            reason: Some(
                                tr_str(
                                    router.lang_id,
                                    "登录后即可更换个人头像",
                                    "Sign in to upload a profile photo",
                                )
                                .to_string(),
                            ),
                        });
                        return;
                    }
                    cx.emit(SettingsRouterEvent::UploadProfileAvatar);
                }
                if do_open_qr {
                    if !router.is_authenticated {
                        cx.emit(SettingsRouterEvent::OpenLoginModal {
                            reason: Some(
                                tr_str(
                                    router.lang_id,
                                    "登录后即可查看个人二维码",
                                    "Sign in to view your QR code",
                                )
                                .to_string(),
                            ),
                        });
                        return;
                    }
                    cx.emit(SettingsRouterEvent::OpenProfileQrCard);
                }
                if let Some(target) = nav_target {
                    if router.prompt_billing_login_if_unauthenticated(target, cx) {
                        return;
                    }
                    router.navigate_to(target, false, cx);
                    return;
                }
                if do_logout {
                    if !router.is_authenticated {
                        cx.emit(SettingsRouterEvent::OpenLoginModal { reason: None });
                    } else {
                        cx.emit(SettingsRouterEvent::LogoutRequested);
                    }
                    return;
                }
                router.sync_active_input_key(cx);
                if do_save {
                    if !router.is_authenticated {
                        cx.emit(SettingsRouterEvent::OpenLoginModal {
                            reason: Some(
                                tr_str(
                                    router.lang_id,
                                    "登录后即可编辑个人资料",
                                    "Sign in to edit your profile",
                                )
                                .to_string(),
                            ),
                        });
                        return;
                    }
                    let username = (!uname.trim().is_empty()).then_some(uname);
                    cx.emit(SettingsRouterEvent::SaveProfile {
                        first_name,
                        last_name,
                        username,
                        phone,
                        bio,
                    });
                }
            },
        )
        .detach();
    }

    /// Subscribes to notification preference toggles and emits synced preference events.
    pub(super) fn observe_notifications(
        ent: &Entity<SettingsNotificationsSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sn: Entity<SettingsNotificationsSections>,
             cx: &mut Context<SettingsRouter>| {
                let (nav_sec, sync_opt) = sn.update(cx, |s, _| {
                    let nav = s.pending_nav_section.take();
                    let sync = if !s.pending_sync {
                        None
                    } else {
                        s.pending_sync = false;
                        Some((
                            s.private_chats_enabled,
                            s.groups_enabled,
                            s.channels_enabled,
                            s.sound_enabled,
                            s.flash_taskbar_icon,
                            s.include_muted_in_badge,
                            s.badge_count_type == BadgeCountType::CountMessages,
                        ))
                    };
                    (nav, sync)
                });
                if let Some(sec) = nav_sec {
                    router.navigate_to(sec, false, cx);
                }
                if let Some((
                    private_chats,
                    groups,
                    channels,
                    sound_enabled,
                    flash_taskbar,
                    include_muted_in_badge,
                    badge_count_messages,
                )) = sync_opt
                {
                    let notif = &mut router.preferences.notifications;
                    notif.private_chats = private_chats;
                    notif.groups = groups;
                    notif.channels = channels;
                    notif.sound_enabled = sound_enabled;
                    notif.flash_taskbar = flash_taskbar;
                    notif.include_muted_in_badge = include_muted_in_badge;
                    notif.badge_count_messages = badge_count_messages;
                    cx.emit(SettingsRouterEvent::UpdateNotificationPrefs {
                        private_chats,
                        groups,
                        channels,
                        sound_enabled,
                        flash_taskbar,
                        include_muted_in_badge,
                        badge_count_messages,
                    });
                }
            },
        )
        .detach();
    }

    /// Subscribes to reaction notification preferences.
    pub(super) fn observe_notif_reactions(
        ent: &Entity<SettingsNotificationsReactionsSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sr: Entity<SettingsNotificationsReactionsSections>,
             cx: &mut Context<SettingsRouter>| {
                let sync_opt = sr.update(cx, |s, _| {
                    if !s.pending_sync {
                        return None;
                    }
                    s.pending_sync = false;
                    Some((
                        s.notify_reactions,
                        s.notify_stories,
                        s.source == ReactionsNotifySource::Contacts,
                        s.sound_enabled,
                    ))
                });
                if let Some((notify_reactions, notify_stories, contacts_only, sound_enabled)) =
                    sync_opt
                {
                    let notif = &mut router.preferences.notifications;
                    notif.reaction_notifications = notify_reactions;
                    notif.story_reaction_notifications = notify_stories;
                    notif.reaction_contacts_only = contacts_only;
                    notif.reaction_sound_enabled = sound_enabled;
                    cx.emit(SettingsRouterEvent::UpdateNotificationReactionsPrefs {
                        notify_reactions,
                        notify_stories,
                        contacts_only,
                        sound_enabled,
                    });
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to chat-type notification overrides.
    pub(super) fn observe_notif_type(
        ent: &Entity<SettingsNotificationsTypeSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             st: Entity<SettingsNotificationsTypeSections>,
             cx: &mut Context<SettingsRouter>| {
                let sync_opt = st.update(cx, |s, _| {
                    if !s.pending_sync {
                        return None;
                    }
                    s.pending_sync = false;
                    Some((s.alerts_enabled, s.message_preview, s.sound_enabled))
                });
                if let Some((alerts_enabled, preview_enabled, sound_enabled)) = sync_opt {
                    let notif = &mut router.preferences.notifications;
                    notif.type_alerts_enabled = alerts_enabled;
                    notif.type_preview_enabled = preview_enabled;
                    notif.type_sound_enabled = sound_enabled;
                    cx.emit(SettingsRouterEvent::UpdateNotificationTypePrefs {
                        alerts_enabled,
                        preview_enabled,
                        sound_enabled,
                    });
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to privacy/security navigation, modal opening, 2FA mutations, and settings pushes.
    pub(super) fn observe_privacy(
        ent: &Entity<SettingsPrivacySecuritySections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sp: Entity<SettingsPrivacySecuritySections>,
             cx: &mut Context<SettingsRouter>| {
                let (nav_sec, edit_cat, twofa_act, save_cfg, vault_act) = sp.update(cx, |s, _| {
                    (
                        s.pending_nav_section.take(),
                        s.pending_edit_privacy_category.take(),
                        s.pending_2fa_action.take(),
                        std::mem::take(&mut s.pending_save_settings),
                        s.pending_vault_action.take(),
                    )
                });
                router.sync_active_input_key(cx);
                if let Some(sec) = nav_sec {
                    router.navigate_to(sec, false, cx);
                }
                if let Some(cat) = edit_cat {
                    cx.emit(SettingsRouterEvent::OpenModal {
                        title: cat.clone(),
                        kind: ModalDialogKind::EditPrivacy { category: cat },
                        width: 420.0,
                        height: 500.0,
                    });
                }
                if let Some(pw_opt) = twofa_act {
                    cx.emit(SettingsRouterEvent::TwoFactorMutation(pw_opt));
                }
                if save_cfg {
                    cx.emit(SettingsRouterEvent::PushUserSettings);
                }
                if let Some(act) = vault_act {
                    cx.emit(SettingsRouterEvent::VaultCustody(act));
                }
            },
        )
        .detach();
    }

    /// Subscribes to blocked peer unblocking and synchronizes `SettingsPrivacySecuritySections` count.
    pub(super) fn observe_blocked_peers(
        ent: &Entity<SettingsBlockedPeersSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sbp: Entity<SettingsBlockedPeersSections>,
             cx: &mut Context<SettingsRouter>| {
                let (unblock_uid, remaining) = sbp.update(cx, |s, _| {
                    (s.pending_unblock_user_id.take(), s.blocked_list.len())
                });
                if let Some(user_id) = unblock_uid {
                    let priv_ent = router.ensure_privacy(cx);
                    priv_ent.update(cx, |priv_s, p_cx| {
                        priv_s.set_blocked_count(remaining);
                        p_cx.notify();
                    });
                    cx.emit(SettingsRouterEvent::UnblockPeer { user_id, remaining });
                }
            },
        )
        .detach();
    }

    /// Subscribes to active session termination and QR pairing approval actions.
    pub(super) fn observe_active_sessions(
        ent: &Entity<SettingsActiveSessionsSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sas: Entity<SettingsActiveSessionsSections>,
             cx: &mut Context<SettingsRouter>| {
                let (term_one, term_all, approve_qr) = sas.update(cx, |s, _| {
                    (
                        s.pending_terminate_session_id.take(),
                        std::mem::take(&mut s.pending_terminate_all_other),
                        s.pending_approve_qr_token.take(),
                    )
                });
                router.sync_active_input_key(cx);
                if let Some(sid) = term_one {
                    cx.emit(SettingsRouterEvent::RevokeSession(sid));
                }
                if term_all {
                    cx.emit(SettingsRouterEvent::RevokeOtherSessions);
                }
                if let Some(tok) = approve_qr {
                    cx.emit(SettingsRouterEvent::ApproveQrPairing(tok));
                }
            },
        )
        .detach();
    }

    /// Subscribes to local passcode changes and keeps `SettingsPrivacySecuritySections` synchronized.
    pub(super) fn observe_local_passcode(
        ent: &Entity<SettingsLocalPasscodeSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             slp: Entity<SettingsLocalPasscodeSections>,
             cx: &mut Context<SettingsRouter>| {
                let (open_box, disable_pass, lock_now, prefs_sync, auto_lock_now) =
                    slp.update(cx, |s, _| {
                        let prefs_sync = if s.pending_prefs_sync {
                            s.pending_prefs_sync = false;
                            Some((s.passcode_hash.clone(), s.auto_lock.as_seconds()))
                        } else {
                            None
                        };
                        (
                            std::mem::take(&mut s.pending_open_passcode_box),
                            std::mem::take(&mut s.pending_disable_passcode),
                            std::mem::take(&mut s.pending_lock_now),
                            prefs_sync,
                            s.auto_lock.as_seconds(),
                        )
                    });
                if open_box {
                    cx.emit(SettingsRouterEvent::OpenModal {
                        title: tr_str(router.lang_id, "本地密码锁", "Local Passcode").to_string(),
                        kind: ModalDialogKind::PasscodeSetup,
                        width: 380.0,
                        height: 360.0,
                    });
                }
                if disable_pass {
                    let priv_ent = router.ensure_privacy(cx);
                    priv_ent.update(cx, |priv_s, p_cx| {
                        priv_s.set_passcode_enabled(false);
                        p_cx.notify();
                    });
                    router.preferences.local_passcode_hash = None;
                    cx.emit(SettingsRouterEvent::UpdateLocalPasscode {
                        disable: true,
                        hash: None,
                        auto_lock_seconds: auto_lock_now as u32,
                    });
                    cx.notify();
                } else if let Some((hash, auto_lock_secs)) = prefs_sync {
                    let has_passcode = hash.as_deref().is_some_and(|h| !h.is_empty());
                    let priv_ent = router.ensure_privacy(cx);
                    priv_ent.update(cx, |priv_s, p_cx| {
                        priv_s.set_passcode_enabled(has_passcode);
                        p_cx.notify();
                    });
                    router.preferences.local_passcode_hash = hash.clone();
                    router.preferences.auto_lock_seconds = auto_lock_secs;
                    cx.emit(SettingsRouterEvent::UpdateLocalPasscode {
                        disable: false,
                        hash,
                        auto_lock_seconds: auto_lock_secs as u32,
                    });
                }
                if lock_now {
                    cx.emit(SettingsRouterEvent::LockAppNow);
                }
            },
        )
        .detach();
    }

    /// Subscribes to global auto-delete TTL updates and mirrors them into privacy settings.
    pub(super) fn observe_global_ttl(
        ent: &Entity<SettingsGlobalTtlSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sgt: Entity<SettingsGlobalTtlSections>,
             cx: &mut Context<SettingsRouter>| {
                let (saved_ttl, apply_existing_ttl) = sgt.update(cx, |s, _| {
                    (
                        s.pending_save_global_ttl.take(),
                        s.pending_apply_to_existing.take(),
                    )
                });
                if let Some(ttl) = saved_ttl {
                    let priv_ent = router.ensure_privacy(cx);
                    priv_ent.update(cx, |priv_s, p_cx| {
                        priv_s.global_ttl_seconds = ttl;
                        p_cx.notify();
                    });
                    cx.emit(SettingsRouterEvent::UpdateGlobalTtl(ttl));
                    cx.notify();
                }
                if let Some(ttl) = apply_existing_ttl {
                    cx.emit(SettingsRouterEvent::ApplyGlobalTtlToExistingChats(ttl));
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to theme and chat appearance changes.
    pub(super) fn observe_chat(ent: &Entity<SettingsChatSections>, cx: &mut Context<Self>) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sc: Entity<SettingsChatSections>,
             cx: &mut Context<SettingsRouter>| {
                let (theme_chg, prefs_chg) =
                    sc.update(cx, |s, _| (s.take_theme_change(), s.take_chat_prefs_change()));
                if let Some((mode, accent, wallpaper)) = theme_chg {
                    cx.emit(SettingsRouterEvent::ApplyTheme {
                        mode,
                        accent,
                        wallpaper,
                    });
                }
                if let Some((
                    font_size,
                    bubble_radius,
                    send_on_enter,
                    suggest_stickers,
                    loop_animated_stickers,
                    blur_wallpaper,
                )) = prefs_chg
                {
                    let app = &mut router.preferences.appearance;
                    app.font_size = font_size;
                    app.bubble_radius = bubble_radius;
                    app.send_on_enter = send_on_enter;
                    app.suggest_stickers_by_emoji = suggest_stickers;
                    app.loop_animated_stickers = loop_animated_stickers;
                    app.blur_wallpaper = blur_wallpaper;
                    cx.emit(SettingsRouterEvent::UpdateChatPrefs {
                        font_size,
                        bubble_radius,
                        send_on_enter,
                        suggest_stickers,
                        loop_animated_stickers,
                        blur_wallpaper,
                    });
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to chat folder creation, editing, reordering, deletion, share links, and tags toggles.
    pub(super) fn observe_folders(
        ent: &Entity<SettingsFoldersSections>,
        cx: &mut Context<Self>,
    ) {
        let mut last_selected_fid: Option<i32> = None;
        cx.observe(
            ent,
            move |router: &mut SettingsRouter,
                  sf: Entity<SettingsFoldersSections>,
                  cx: &mut Context<SettingsRouter>| {
                let (
                    created,
                    updated,
                    reordered,
                    deleted,
                    create_link,
                    delete_link,
                    import_link,
                    copy_text,
                    sel_fid,
                    prefs_sync,
                ) = sf.update(cx, |s, _| {
                    (
                        s.pending_created_folder.take(),
                        s.pending_update_folder.take(),
                        s.pending_reorder_folders.take(),
                        s.pending_deleted_folder_id.take(),
                        s.pending_create_folder_link.take(),
                        s.pending_delete_folder_link.take(),
                        s.pending_import_folder_link.take(),
                        s.pending_copy_text.take(),
                        s.selected_folder_id,
                        if s.pending_prefs_sync {
                            s.pending_prefs_sync = false;
                            Some(s.tags_enabled)
                        } else {
                            None
                        },
                    )
                });
                router.sync_active_input_key(cx);
                if let Some(txt) = copy_text {
                    cx.emit(SettingsRouterEvent::CopyClipboard(txt));
                }
                if let Some(tags_enabled) = prefs_sync {
                    router.preferences.folder_tags_enabled = tags_enabled;
                    cx.emit(SettingsRouterEvent::UpdateFolderTags(tags_enabled));
                }
                if let Some((fid, title)) = created {
                    cx.emit(SettingsRouterEvent::CreateFolder {
                        id: fid as u32,
                        title,
                    });
                }
                if let Some(dto) = updated {
                    cx.emit(SettingsRouterEvent::UpdateFolder(dto));
                }
                if let Some(dtos) = reordered {
                    cx.emit(SettingsRouterEvent::ReorderFolders(dtos));
                }
                if let Some(fid) = deleted {
                    cx.emit(SettingsRouterEvent::DeleteFolder(fid as u32));
                }
                if let Some(fid) = create_link {
                    cx.emit(SettingsRouterEvent::CreateFolderLink(fid));
                }
                if let Some((folder_id, slug)) = delete_link {
                    cx.emit(SettingsRouterEvent::DeleteFolderLink { folder_id, slug });
                }
                if let Some(slug) = import_link {
                    cx.emit(SettingsRouterEvent::ImportFolderLink(slug));
                }
                if sel_fid != last_selected_fid {
                    last_selected_fid = sel_fid;
                    if let Some(fid) = sel_fid {
                        cx.emit(SettingsRouterEvent::RefreshFolderLinks(i64::from(fid)));
                    }
                }
            },
        )
        .detach();
    }

    /// Subscribes to advanced settings preferences and subpage/modal triggers.
    pub(super) fn observe_advanced(
        ent: &Entity<SettingsAdvancedSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sa: Entity<SettingsAdvancedSections>,
             cx: &mut Context<SettingsRouter>| {
                let (
                    open_ls,
                    open_ps,
                    open_conn,
                    open_exp,
                    check_upd,
                    apply_upd,
                    open_whats_new,
                    pick_dl_path,
                    prefs_sync,
                ) =
                    sa.update(cx, |s, _| {
                        let prefs_sync = if s.pending_prefs_sync {
                            s.pending_prefs_sync = false;
                            Some((
                                s.ask_download_path,
                                s.opengl_enabled,
                                s.native_window_frame,
                                s.tray_icon_enabled,
                                s.auto_update_enabled,
                                s.keep_awake_when_locked,
                            ))
                        } else {
                            None
                        };
                        (
                            std::mem::take(&mut s.pending_open_local_storage),
                            std::mem::take(&mut s.pending_open_power_saving),
                            std::mem::take(&mut s.pending_open_connection_box),
                            std::mem::take(&mut s.pending_open_export_box),
                            std::mem::take(&mut s.pending_check_updates),
                            std::mem::take(&mut s.pending_apply_update),
                            std::mem::take(&mut s.pending_open_whats_new),
                            std::mem::take(&mut s.pending_pick_download_path),
                            prefs_sync,
                        )
                    });
                if let Some((
                    ask_download_path,
                    opengl_enabled,
                    native_window_frame,
                    tray_icon_enabled,
                    auto_update_enabled,
                    keep_awake_when_locked,
                )) = prefs_sync
                {
                    router.preferences.ask_download_path = ask_download_path;
                    router.preferences.opengl_enabled = opengl_enabled;
                    router.preferences.native_window_frame = native_window_frame;
                    router.preferences.tray_icon_enabled = tray_icon_enabled;
                    router.preferences.auto_update_enabled = auto_update_enabled;
                    router.preferences.keep_awake_when_locked = keep_awake_when_locked;
                    if let Some(ref sm) = router.settings_main {
                        sm.update(cx, |m, mcx| {
                            if m.keep_awake_when_locked != keep_awake_when_locked {
                                m.keep_awake_when_locked = keep_awake_when_locked;
                                mcx.notify();
                            }
                        });
                    }
                    cx.emit(SettingsRouterEvent::UpdateAdvancedPrefs {
                        ask_download_path,
                        opengl_enabled,
                        native_window_frame,
                        tray_icon_enabled,
                        auto_update_enabled,
                        keep_awake_when_locked,
                    });
                }
                if pick_dl_path {
                    cx.emit(SettingsRouterEvent::PickDownloadPath);
                }
                if check_upd {
                    cx.emit(SettingsRouterEvent::CheckForUpdates);
                }
                if apply_upd {
                    cx.emit(SettingsRouterEvent::TriggerOneClickUpdate);
                }
                if open_whats_new {
                    cx.emit(SettingsRouterEvent::OpenWhatsNew);
                }
                if open_ls {
                    router.navigate_to(SettingsSectionType::LocalStorage, false, cx);
                }
                if open_ps {
                    router.navigate_to(SettingsSectionType::PowerSaving, false, cx);
                }
                if open_conn {
                    cx.emit(SettingsRouterEvent::OpenModal {
                        title: tr_str(router.lang_id, "连接与代理设置", "Connection & Proxy")
                            .to_string(),
                        kind: ModalDialogKind::ConnectionProxy,
                        width: 420.0,
                        height: 440.0,
                    });
                }
                if open_exp {
                    cx.emit(SettingsRouterEvent::OpenExportDataModal);
                }
            },
        )
        .detach();
    }

    /// Subscribes to local storage limits, auto-download settings, and cache cleanup requests.
    pub(super) fn observe_local_storage(
        ent: &Entity<SettingsLocalStorageSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sls: Entity<SettingsLocalStorageSections>,
             cx: &mut Context<SettingsRouter>| {
                let (do_clear, prefs_sync) = sls.update(cx, |s, _| {
                    (
                        std::mem::take(&mut s.pending_clear_cache),
                        if s.pending_prefs_sync {
                            s.pending_prefs_sync = false;
                            Some((
                                s.max_cache_gb,
                                s.retention_weeks,
                                s.auto_download_photos,
                                s.auto_download_videos,
                                s.auto_download_files,
                                s.auto_download_max_mb,
                            ))
                        } else {
                            None
                        },
                    )
                });
                if let Some((max_gb, retention_weeks, photos, videos, files, max_file_size_mb)) =
                    prefs_sync
                {
                    router.preferences.max_cache_gb = max_gb;
                    router.preferences.retention_weeks = retention_weeks;
                    router.preferences.auto_download.photos = photos;
                    router.preferences.auto_download.videos = videos;
                    router.preferences.auto_download.files = files;
                    router.preferences.auto_download.max_file_size_mb = max_file_size_mb;
                    cx.emit(SettingsRouterEvent::UpdateLocalStoragePrefs {
                        max_cache_gb: max_gb as u32,
                        retention_weeks,
                    });
                    cx.emit(SettingsRouterEvent::UpdateAutoDownloadPrefs {
                        photos,
                        videos,
                        files,
                        max_file_size_mb,
                    });
                }
                if do_clear {
                    cx.emit(SettingsRouterEvent::ClearLocalCache);
                }
            },
        )
        .detach();
    }

    /// Subscribes to power saving toggles and animation limits.
    pub(super) fn observe_power_saving(
        ent: &Entity<SettingsPowerSaving>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sps: Entity<SettingsPowerSaving>,
             cx: &mut Context<SettingsRouter>| {
                let sync_val = sps.update(cx, |s, _| {
                    if !s.pending_sync {
                        return None;
                    }
                    s.pending_sync = false;
                    Some((
                        s.battery_saver_enabled,
                        s.battery_threshold_percent,
                        s.animate_stickers_in_chat,
                        s.animate_stickers_in_panel,
                        s.animate_emoji_in_panel,
                        s.autoplay_gifs,
                        s.autoplay_videos,
                    ))
                });
                if let Some((
                    enabled,
                    threshold_pct,
                    animate_stickers_chat,
                    animate_stickers_panel,
                    animate_emoji_panel,
                    autoplay_gifs,
                    autoplay_videos,
                )) = sync_val
                {
                    router.preferences.power_saving_enabled = enabled;
                    router.preferences.power_saving_threshold_pct = threshold_pct;
                    router.preferences.animate_stickers_chat = animate_stickers_chat;
                    router.preferences.animate_stickers_panel = animate_stickers_panel;
                    router.preferences.animate_emoji_panel = animate_emoji_panel;
                    router.preferences.autoplay_gifs = autoplay_gifs;
                    router.preferences.autoplay_videos = autoplay_videos;
                    cx.emit(SettingsRouterEvent::UpdatePowerSavingPrefs {
                        enabled,
                        threshold_pct,
                        animate_stickers_chat,
                        animate_stickers_panel,
                        animate_emoji_panel,
                        autoplay_gifs,
                        autoplay_videos,
                    });
                }
            },
        )
        .detach();
    }

    /// Subscribes to call device selection, mic test toggles, and call settings saves.
    pub(super) fn observe_calls(ent: &Entity<SettingsCallsSections>, cx: &mut Context<Self>) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sc: Entity<SettingsCallsSections>,
             cx: &mut Context<SettingsRouter>| {
                let (do_save, mic_test_chg, prefs_sync) = sc.update(cx, |s, _| {
                    (
                        std::mem::take(&mut s.pending_save_settings),
                        s.pending_mic_test_change.take(),
                        if s.pending_prefs_sync {
                            s.pending_prefs_sync = false;
                            Some((
                                s.input_device.clone(),
                                s.output_device.clone(),
                                s.camera_device.clone(),
                            ))
                        } else {
                            None
                        },
                    )
                });
                if let Some((input_device, output_device, camera_device)) = prefs_sync {
                    router.preferences.audio_input_device = input_device.clone();
                    router.preferences.audio_output_device = output_device.clone();
                    router.preferences.camera_device = camera_device.clone();
                    cx.emit(SettingsRouterEvent::UpdateCallPrefs {
                        input_device,
                        output_device,
                        camera_device,
                    });
                }
                if let Some(active) = mic_test_chg {
                    cx.emit(SettingsRouterEvent::ToggleMicTest(active));
                }
                if do_save {
                    cx.emit(SettingsRouterEvent::PushUserSettings);
                }
            },
        )
        .detach();
    }

    /// Subscribes to the unified Fabushi Subscription & Billing Center (`SettingsBillingSections`)
    /// and forwards clipboard, toast, live Usage Dialog, and server-verified summary updates.
    pub(super) fn observe_billing(
        ent: &Entity<SettingsBillingSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sb: Entity<SettingsBillingSections>,
             cx: &mut Context<SettingsRouter>| {
                let events = sb.update(cx, |s, _| s.drain_pending_events());
                router.sync_active_input_key(cx);
                for ev in events {
                    match ev {
                        BillingCenterEvent::SummaryUpdated {
                            plan_tier,
                            credit_balance_micros,
                            extra_usage_enabled,
                        } => {
                            let is_paid = plan_tier.is_go_plan();
                            if let Some(sm) = router.settings_main.clone() {
                                sm.update(cx, |m, mcx| {
                                    m.profile.is_premium = is_paid;
                                    mcx.notify();
                                });
                            }
                            if let Some(si) = router.settings_information.clone() {
                                si.update(cx, |info, icx| {
                                    info.is_premium = is_paid;
                                    icx.notify();
                                });
                            }
                            cx.emit(SettingsRouterEvent::BillingSummaryUpdated {
                                is_paid,
                                credit_balance_micros,
                                extra_usage_enabled,
                            });
                        }
                        BillingCenterEvent::CheckoutCreated {
                            order_id, rail, ..
                        } => {
                            let msg = if router.is_chinese_locale {
                                format!("已创建订单 {order_id}（{rail}），请在浏览器中完成支付")
                            } else {
                                format!("Checkout order {order_id} ({rail}) created")
                            };
                            cx.emit(SettingsRouterEvent::ShowToast(msg));
                        }
                        BillingCenterEvent::PortalOpened(_) => {
                            let msg = tr_str(
                                router.lang_id,
                                "已在浏览器中打开账单门户",
                                "Opened self-service Billing Portal",
                            )
                            .to_string();
                            cx.emit(SettingsRouterEvent::ShowToast(msg));
                        }
                        BillingCenterEvent::CopyToClipboard(txt) => {
                            cx.emit(SettingsRouterEvent::CopyClipboard(txt));
                        }
                        BillingCenterEvent::Toast(msg) => {
                            cx.emit(SettingsRouterEvent::ShowToast(msg));
                        }
                        BillingCenterEvent::OpenUsageDialog => {
                            cx.emit(SettingsRouterEvent::OpenUsageDialog);
                        }
                    }
                }
            },
        )
        .detach();
    }

    /// Subscribes to live Fabushi credit top-up, billing center events, and withdrawal requests.
    pub(super) fn observe_credits(
        ent: &Entity<SettingsCreditsSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sc: Entity<SettingsCreditsSections>,
             cx: &mut Context<SettingsRouter>| {
                let (topup, withdraw, billing_events) = sc.update(cx, |s, _| {
                    (
                        s.pending_topup_stars.take(),
                        std::mem::take(&mut s.pending_withdraw),
                        s.billing.drain_pending_events(),
                    )
                });
                if let Some(amount) = topup {
                    if router.prompt_billing_login_if_unauthenticated(
                        SettingsSectionType::Credits,
                        cx,
                    ) {
                        return;
                    }
                    cx.emit(SettingsRouterEvent::TopupStars(amount as u32));
                }
                if withdraw {
                    if router.prompt_billing_login_if_unauthenticated(
                        SettingsSectionType::Credits,
                        cx,
                    ) {
                        return;
                    }
                    cx.emit(SettingsRouterEvent::WithdrawStars);
                }
                for ev in billing_events {
                    match ev {
                        BillingCenterEvent::CopyToClipboard(txt) => {
                            cx.emit(SettingsRouterEvent::CopyClipboard(txt));
                        }
                        BillingCenterEvent::Toast(msg) => {
                            cx.emit(SettingsRouterEvent::ShowToast(msg));
                        }
                        BillingCenterEvent::OpenUsageDialog => {
                            cx.emit(SettingsRouterEvent::OpenUsageDialog);
                        }
                        _ => {}
                    }
                }
            },
        )
        .detach();
    }

    /// Subscribes to passkey registration, rename, protection upgrade, removal, cleanup, and refresh.
    pub(super) fn observe_passkeys(
        ent: &Entity<SettingsPasskeysSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sp: Entity<SettingsPasskeysSections>,
             cx: &mut Context<SettingsRouter>| {
                let (reg_req, rename_req, upgrade_req, del_cid, cleanup_orphans, refresh, names_opt) =
                    sp.update(cx, |s, _| {
                        let names = if s.pending_sync {
                            s.pending_sync = false;
                            Some(s.passkey_names())
                        } else {
                            None
                        };
                        (
                            s.pending_register_request.take(),
                            s.pending_rename_request.take(),
                            s.pending_upgrade_request.take(),
                            s.pending_delete_credential_id.take(),
                            std::mem::take(&mut s.pending_cleanup_orphans),
                            std::mem::take(&mut s.pending_refresh),
                            names,
                        )
                    });
                if let Some(req) = reg_req {
                    cx.emit(SettingsRouterEvent::RegisterPasskey(req));
                }
                if let Some((credential_id, new_name)) = rename_req {
                    cx.emit(SettingsRouterEvent::RenamePasskey {
                        credential_id,
                        new_name,
                    });
                }
                if let Some(req) = upgrade_req {
                    cx.emit(SettingsRouterEvent::UpgradePasskeyProtection(req));
                }
                if let Some(cid) = del_cid {
                    cx.emit(SettingsRouterEvent::DeletePasskey(cid));
                }
                if cleanup_orphans {
                    cx.emit(SettingsRouterEvent::CleanupOrphanLocalPasskeys);
                }
                if refresh {
                    cx.emit(SettingsRouterEvent::RefreshPasskeys);
                }
                if let Some(names) = names_opt {
                    router.preferences.passkey_names = names.clone();
                    cx.emit(SettingsRouterEvent::UpdatePasskeysPrefs(names));
                    cx.notify();
                }
                router.sync_active_input_key(cx);
            },
        )
        .detach();
    }

    /// Subscribes to connected website authorization/disconnection and persists to `AppPreferences`.
    pub(super) fn observe_websites(
        ent: &Entity<SettingsWebsitesSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sw: Entity<SettingsWebsitesSections>,
             cx: &mut Context<SettingsRouter>| {
                let domains_opt = sw.update(cx, |s, _| {
                    if !s.pending_sync {
                        return None;
                    }
                    s.pending_sync = false;
                    Some(s.connected_domains())
                });
                if let Some(domains) = domains_opt {
                    router.preferences.connected_website_domains = domains.clone();
                    cx.emit(SettingsRouterEvent::UpdateWebsitesPrefs(domains));
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to keyboard shortcuts and Point and Chat settings changes and persists to `AppPreferences`.
    pub(super) fn observe_shortcuts(
        ent: &Entity<SettingsShortcutsSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             ss: Entity<SettingsShortcutsSections>,
             cx: &mut Context<SettingsRouter>| {
                let (sync_opt, pt_events) = ss.update(cx, |s, _| {
                    let sync = if !s.pending_sync {
                        None
                    } else {
                        s.pending_sync = false;
                        Some((s.shortcuts_enabled, s.search_query.clone()))
                    };
                    let pt = s.drain_point_and_chat_events();
                    (sync, pt)
                });
                if let Some((enabled, filter)) = sync_opt {
                    router.preferences.shortcuts_enabled = enabled;
                    router.preferences.shortcuts_filter = filter.clone();
                    cx.emit(SettingsRouterEvent::UpdateShortcutsPrefs { enabled, filter });
                    cx.notify();
                }
                if !pt_events.is_empty() {
                    let mut forwarded = false;
                    for ev in pt_events {
                        match ev {
                            crate::views::settings::sections::PointAndChatSettingsEvent::CopyWaylandCliCommand => {
                                cx.emit(SettingsRouterEvent::CopyClipboard(
                                    "fabushi point-and-chat".to_string(),
                                ));
                                cx.emit(SettingsRouterEvent::ShowToast(
                                    tr_str(
                                        router.lang_id,
                                        "已复制命令行触发指令：fabushi point-and-chat",
                                        "Copied CLI command: fabushi point-and-chat",
                                    )
                                    .to_string(),
                                ));
                            }
                            crate::views::settings::sections::PointAndChatSettingsEvent::SetEnabled(v) => {
                                router.preferences.point_and_chat_enabled = v;
                                router.pending_point_and_chat_events.push(
                                    crate::views::settings::sections::PointAndChatSettingsEvent::SetEnabled(v),
                                );
                                forwarded = true;
                            }
                            crate::views::settings::sections::PointAndChatSettingsEvent::SetHotkey(h) => {
                                router.preferences.point_and_chat_hotkey = h.clone();
                                router.pending_point_and_chat_events.push(
                                    crate::views::settings::sections::PointAndChatSettingsEvent::SetHotkey(h),
                                );
                                forwarded = true;
                            }
                            crate::views::settings::sections::PointAndChatSettingsEvent::SetIncludeSurroundingContext(inc) => {
                                router.preferences.point_and_chat_include_context_image = inc;
                                router.pending_point_and_chat_events.push(
                                    crate::views::settings::sections::PointAndChatSettingsEvent::SetIncludeSurroundingContext(inc),
                                );
                                forwarded = true;
                            }
                            crate::views::settings::sections::PointAndChatSettingsEvent::SetEnableLocalOcr(ocr) => {
                                router.preferences.point_and_chat_enable_local_ocr = ocr;
                                router.pending_point_and_chat_events.push(
                                    crate::views::settings::sections::PointAndChatSettingsEvent::SetEnableLocalOcr(ocr),
                                );
                                forwarded = true;
                            }
                            crate::views::settings::sections::PointAndChatSettingsEvent::SetCapturePaddingPx(pad) => {
                                let clamped = pad.min(48);
                                router.preferences.point_and_chat_capture_padding_px = clamped;
                                router.pending_point_and_chat_events.push(
                                    crate::views::settings::sections::PointAndChatSettingsEvent::SetCapturePaddingPx(clamped),
                                );
                                forwarded = true;
                            }
                            crate::views::settings::sections::PointAndChatSettingsEvent::SetMaxLongEdgePx(edge) => {
                                let clamped = edge.clamp(512, 3072);
                                router.preferences.point_and_chat_max_long_edge_px = clamped;
                                router.pending_point_and_chat_events.push(
                                    crate::views::settings::sections::PointAndChatSettingsEvent::SetMaxLongEdgePx(clamped),
                                );
                                forwarded = true;
                            }
                            crate::views::settings::sections::PointAndChatSettingsEvent::SetPinPopoverByDefault(pin) => {
                                router.preferences.point_and_chat_pin_popover_by_default = pin;
                                router.pending_point_and_chat_events.push(
                                    crate::views::settings::sections::PointAndChatSettingsEvent::SetPinPopoverByDefault(pin),
                                );
                                forwarded = true;
                            }
                            other => {
                                router.pending_point_and_chat_events.push(other);
                                forwarded = true;
                            }
                        }
                    }
                    if forwarded {
                        cx.notify();
                    }
                }
            },
        )
        .detach();
    }

    /// Subscribes to Business tool toggles and persists to `AppPreferences`.
    pub(super) fn observe_business(
        ent: &Entity<SettingsBusinessSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sb: Entity<SettingsBusinessSections>,
             cx: &mut Context<SettingsRouter>| {
                let tools_opt = sb.update(cx, |s, _| {
                    if !s.pending_sync {
                        return None;
                    }
                    s.pending_sync = false;
                    Some(s.configured_tool_titles())
                });
                if let Some(tools) = tools_opt {
                    router.preferences.business_configured_tools = tools.clone();
                    cx.emit(SettingsRouterEvent::UpdateBusinessPrefs(tools));
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to subscription checkout intents and forwards live billing events to `AppShell`.
    /// Never self-escalates `is_premium` client-side; server-verified billing state updates profile badges.
    pub(super) fn observe_premium(
        ent: &Entity<SettingsPremiumSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sp: Entity<SettingsPremiumSections>,
             cx: &mut Context<SettingsRouter>| {
                let (months_opt, billing_events) = sp.update(cx, |s, _| {
                    (
                        s.pending_subscribe_months.take(),
                        s.billing.drain_pending_events(),
                    )
                });
                if let Some(months) = months_opt {
                    if router.prompt_billing_login_if_unauthenticated(
                        SettingsSectionType::Premium,
                        cx,
                    ) {
                        return;
                    }
                    cx.emit(SettingsRouterEvent::ActivatePremium(months));
                    cx.notify();
                }
                for ev in billing_events {
                    match ev {
                        crate::views::settings::sections::BillingCenterEvent::CopyToClipboard(txt) => {
                            cx.emit(SettingsRouterEvent::CopyClipboard(txt));
                        }
                        crate::views::settings::sections::BillingCenterEvent::Toast(msg) => {
                            cx.emit(SettingsRouterEvent::ShowToast(msg));
                        }
                        _ => {}
                    }
                }
            },
        )
        .detach();
    }

    /// Subscribes to computers & cloud server actions and forwards events to `AppShell`.
    pub(super) fn observe_computers(
        ent: &Entity<SettingsComputersSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sc: Entity<SettingsComputersSections>,
             cx: &mut Context<SettingsRouter>| {
                let ev = sc.update(cx, |s, _| s.take_event());
                router.sync_active_input_key(cx);
                if let Some(ev) = ev {
                    match ev {
                        crate::views::settings::sections::SettingsComputersEvent::CloseRequested => {
                            router.close(cx);
                        }
                        crate::views::settings::sections::SettingsComputersEvent::BackToSettings => {
                            router.navigate_back(cx);
                        }
                        other => {
                            cx.emit(SettingsRouterEvent::Computers(other));
                            cx.notify();
                        }
                    }
                }
            },
        )
        .detach();
    }

    /// Subscribes to AI subscription & Magpie provider actions and forwards events to `AppShell`.
    pub(super) fn observe_ai_providers(
        ent: &Entity<SettingsAiProvidersSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             ap: Entity<SettingsAiProvidersSections>,
             cx: &mut Context<SettingsRouter>| {
                let (ev, connect_req) = ap.update(cx, |s, _| {
                    (s.take_event(), s.take_connect_open_request())
                });
                if let Some(req) = connect_req {
                    ap.update(cx, |s, scx| {
                        s.open_connect_modal_on_tab(req.initial_provider_id, req.tab, scx);
                    });
                }
                router.sync_active_input_key(cx);
                if let Some(ev) = ev {
                    cx.emit(SettingsRouterEvent::AiProviders(ev));
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to Browser settings actions (engine lifecycle, prefs, imports, permissions, data)
    /// and forwards events to `AppShell`.
    pub(super) fn observe_browser(
        ent: &Entity<SettingsBrowserSections>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             sb: Entity<SettingsBrowserSections>,
             cx: &mut Context<SettingsRouter>| {
                let ev = sb.update(cx, |s, _| s.take_event());
                router.sync_active_input_key(cx);
                if let Some(ev) = ev {
                    if let SettingsBrowserEvent::UpdatePrefs(ref prefs) = ev {
                        router.preferences.browser = prefs.clone();
                    }
                    cx.emit(SettingsRouterEvent::Browser(ev));
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// Subscribes to `SettingsPluginsSections` events and keeps input focus synchronized with the router.
    pub(super) fn observe_plugins(
        ent: &Entity<SettingsPluginsSections>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(
            ent,
            |_router: &mut SettingsRouter,
             _,
             ev: &SettingsPluginsEvent,
             cx: &mut Context<SettingsRouter>| {
                cx.emit(SettingsRouterEvent::Plugins(ev.clone()));
                cx.notify();
            },
        )
        .detach();
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             _ent: Entity<SettingsPluginsSections>,
             cx: &mut Context<SettingsRouter>| {
                router.sync_active_input_key(cx);
            },
        )
        .detach();
    }

    /// Subscribes to settings search result selections and navigates to the chosen section.
    pub(super) fn observe_search(ent: &Entity<SettingsSearch>, cx: &mut Context<Self>) {
        cx.observe(
            ent,
            |router: &mut SettingsRouter,
             ss: Entity<SettingsSearch>,
             cx: &mut Context<SettingsRouter>| {
                let target = ss.update(cx, |s, _| s.take_selected_section());
                router.sync_active_input_key(cx);
                if let Some(target) = target {
                    router.navigate_to(target, false, cx);
                }
            },
        )
        .detach();
    }
}
