//! Secondary panel synchronization: folders, contacts, wallet credits, inspector, and sidebar actions.

use gpui::{AsyncApp, ClipboardItem, Context, WeakEntity};
use gpui_telegram_proto::miniapp_contracts::MiniAppLaunchMode;

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::app_shell::shell_actions::{
    contacts_to_modal_rows, map_chat_members_to_inspector, peer_avatar_color,
    resolve_active_target_chat_id,
};
use crate::views::app_shell::shell_settings_sync::{apply_folders_to_shell, apply_wallet_to_shell};
use crate::views::app_shell::shell_truth::derive_initials;
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::context_inspector::build_add_member_candidates;
use crate::views::drawer::inspector_tabs::InspectorAction;
use crate::views::shell::AppShell;
use crate::views::sidebar::dialogs_row_view::SidebarContextAction;

impl AppShell {
    /// Fetches chat folders from backend and updates navigation rail and folder settings.
    pub fn refresh_folders(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(folders) = fence
                .client
                .list_folders_with_token(&fence.token, fence.client_epoch)
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    shell.client.local_store.set_folders(folders.clone());
                    apply_folders_to_shell(shell, &folders, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Rebuilds the sidebar Stories tray from `session_sync.active_stories` (own user first, then unread, then newest).
    pub fn rebuild_stories_sidebar_tray(&mut self, cx: &mut Context<Self>) {
        use crate::views::sidebar::ui::dialogs_stories_list::StoryElement;
        let my_uid = self.session_sync.user_id.unwrap_or(0);
        let mut by_user: std::collections::HashMap<
            u64,
            Vec<&gpui_telegram_proto::contracts::StoryDto>,
        > = std::collections::HashMap::new();
        for st in &self.session_sync.active_stories {
            if st.expires_at_ms > 0 {
                by_user.entry(st.user_id).or_default().push(st);
            }
        }
        let mut grouped: Vec<(u64, i64, usize, StoryElement)> = Vec::with_capacity(by_user.len());
        for (uid, items) in by_user {
            let newest = items.iter().map(|s| s.created_at_ms).max().unwrap_or(0);
            let unread = items.iter().filter(|s| !s.is_viewed).count();
            let has_video = items.iter().any(|s| s.media_type == "video");
            let peer_name = items
                .first()
                .map(|s| {
                    if !s.first_name.trim().is_empty() {
                        s.first_name.clone()
                    } else if let Some(ref u) = s.username {
                        u.clone()
                    } else {
                        format!("User {}", uid)
                    }
                })
                .unwrap_or_else(|| format!("User {}", uid));
            let el = StoryElement {
                id: uid,
                peer_name: peer_name.clone(),
                avatar_initials: derive_initials(&peer_name),
                avatar_color: peer_avatar_color(uid),
                story_count: items.len() as u32,
                unread_count: unread as u32,
                has_video_stream: has_video,
            };
            grouped.push((uid, newest, unread, el));
        }
        grouped.sort_by(|a, b| {
            let a_mine = a.0 == my_uid;
            let b_mine = b.0 == my_uid;
            b_mine
                .cmp(&a_mine)
                .then_with(|| (b.2 > 0).cmp(&(a.2 > 0)))
                .then_with(|| b.1.cmp(&a.1))
        });
        let elements: Vec<StoryElement> = grouped.into_iter().map(|(_, _, _, el)| el).collect();
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.stories.set_elements(elements);
            sb.stories_tray_enabled = self.is_authenticated;
            sb_cx.notify();
        });
    }

    /// Fetches active stories from backend, caches them in `session_sync.active_stories`, and updates sidebar tray.
    pub fn refresh_stories(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(stories) = fence
                .client
                .list_stories_with_token(&fence.token, fence.client_epoch)
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    shell.session_sync.active_stories = stories;
                    shell.rebuild_stories_sidebar_tray(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens the Stories Viewer modal for a clicked peer, marking slide 0 viewed and lazily fetching uncached story media.
    pub fn open_stories_viewer_for_peer(
        &mut self,
        clicked_user_id: Option<u64>,
        peer_name: String,
        cx: &mut Context<Self>,
    ) {
        let my_uid = self.session_sync.user_id.unwrap_or(0);
        let matching: Vec<gpui_telegram_proto::contracts::StoryDto> = self
            .session_sync
            .active_stories
            .iter()
            .filter(|s| {
                if let Some(uid) = clicked_user_id {
                    s.user_id == uid
                } else {
                    s.first_name == peer_name
                }
            })
            .cloned()
            .collect();

        let mut slides = Vec::with_capacity(matching.len());
        let mut to_fetch: Vec<(String, String, String)> = Vec::new();
        for st in &matching {
            let local_media_path = st
                .media_id
                .as_deref()
                .and_then(crate::views::stage::rich_meta::lookup_local_media_path)
                .map(|p| p.display().to_string());
            if local_media_path.is_none() {
                if let Some(ref mid) = st.media_id {
                    if !mid.trim().is_empty() {
                        to_fetch.push((st.story_id.clone(), mid.clone(), st.media_type.clone()));
                    }
                }
            }
            slides.push(crate::views::boxes::modal_types::StorySlideEntry {
                story_id: st.story_id.clone(),
                user_id: st.user_id,
                peer_name: if st.first_name.trim().is_empty() {
                    peer_name.clone()
                } else {
                    st.first_name.clone()
                },
                media_id: st.media_id.clone(),
                local_media_path,
                media_type: st.media_type.clone(),
                caption: st.caption.clone().unwrap_or_default(),
                privacy: st.privacy.clone(),
                views_count: st.views_count,
                is_viewed: st.is_viewed,
                created_at_ms: st.created_at_ms,
                expires_at_ms: st.expires_at_ms,
                is_mine: my_uid > 0 && st.user_id == my_uid,
                my_reaction: None,
                bg_color: peer_avatar_color(st.user_id),
            });
        }

        let first_unviewed_id = slides
            .first()
            .filter(|s| !s.is_viewed)
            .map(|s| s.story_id.clone());

        self.modal_container.update(cx, |m, mcx| {
            m.dialog.sync_stories(slides);
            mcx.notify();
        });
        self.open_modal_dialog(
            peer_name.clone(),
            ModalDialogKind::StoriesViewer { peer_name },
            440.0,
            640.0,
            cx,
        );

        if let Some(sid) = first_unviewed_id {
            self.mark_story_viewed_or_reacted(sid, None, cx);
        }
        for (story_id, media_id, media_type) in to_fetch {
            self.fetch_story_media_if_needed(story_id, media_id, media_type, cx);
        }
    }

    pub fn mark_story_viewed_or_reacted(
        &mut self,
        story_id: String,
        reaction: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(views_count) = fence
                .client
                .view_story_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &story_id,
                    reaction.as_deref(),
                )
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    for st in &mut shell.session_sync.active_stories {
                        if st.story_id == story_id {
                            st.is_viewed = true;
                            st.views_count = views_count;
                        }
                    }
                    shell.modal_container.update(cx, |m, mcx| {
                        for sl in &mut m.dialog.stories {
                            if sl.story_id == story_id {
                                sl.is_viewed = true;
                                sl.views_count = views_count;
                                if reaction.is_some() {
                                    sl.my_reaction = reaction.clone();
                                }
                            }
                        }
                        mcx.notify();
                    });
                    shell.rebuild_stories_sidebar_tray(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn fetch_story_media_if_needed(
        &mut self,
        story_id: String,
        media_id: String,
        media_type: String,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let cache_dir = self.preferences_dir.join("fabushi_media_cache");
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(bytes) = fence
                .client
                .get_media_bytes_with_token(&fence.token, fence.client_epoch, &media_id)
                .await
            {
                if bytes.is_empty() {
                    return;
                }
                let ext = if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
                    "png"
                } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
                    "webp"
                } else if media_type == "video" {
                    "mp4"
                } else {
                    "jpg"
                };
                let _ = std::fs::create_dir_all(&cache_dir);
                let safe_id: String = media_id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let target = cache_dir.join(format!("story_{}.{}", safe_id, ext));
                if std::fs::write(&target, &bytes).is_ok() {
                    crate::views::stage::rich_meta::register_local_media_path(
                        &media_id,
                        target.clone(),
                    );
                    let path_str = target.display().to_string();
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        shell.modal_container.update(cx, |m, mcx| {
                            for sl in &mut m.dialog.stories {
                                if sl.story_id == story_id {
                                    sl.local_media_path = Some(path_str.clone());
                                }
                            }
                            mcx.notify();
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Fetches user contacts from backend and syncs both shell cache and contacts modal.
    pub fn refresh_contacts(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            if let Ok(list) = fence
                .client
                .list_contacts_with_token(&fence.token, fence.client_epoch)
                .await
            {
                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    let rows = contacts_to_modal_rows(&list);
                    let contact_cids: std::collections::HashSet<u64> = list
                        .iter()
                        .filter(|c| !c.is_bot)
                        .filter_map(|c| c.chat_id.map(|cid| cid as u64))
                        .collect();
                    shell.client.local_store.replace_cached_contacts(&list);
                    shell.session_sync.contacts_list = list.clone();
                    shell.sidebar.update(cx, |sb, sb_cx| {
                        sb.contact_chat_ids = contact_cids;
                        sb.recompute_folder_badges();
                        sb_cx.notify();
                    });
                    shell.modal_container.update(cx, |m, _| {
                        m.dialog.sync_contacts(rows);
                        m.dialog.sync_contacts_rich(&list);
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Fetches Stars and TON wallet balance/transactions and lazily updates credits settings.
    pub fn refresh_wallet(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let uname = self.session_sync.username.clone().unwrap_or_default();
        self.settings_router.update(cx, |sr, scx| {
            if let Some(ref sm) = sr.settings_main {
                sm.update(scx, |sm, _| {
                    if sm.profile.name.is_empty() && sm.profile.username.is_empty() {
                        sm.sync_profile(
                            uname.clone(),
                            String::new(),
                            uname,
                            String::new(),
                            false,
                            false,
                        );
                    }
                });
            }
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let bal = fence
                .client
                .wallet_balance_with_token(&fence.token, fence.client_epoch)
                .await
                .ok();
            let txs = if fence.preflight_ui(&weak, app).await {
                fence
                    .client
                    .wallet_transactions_with_token(&fence.token, fence.client_epoch)
                    .await
                    .unwrap_or_default()
            } else {
                return;
            };
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Some(b) = bal {
                    apply_wallet_to_shell(shell, &b, &txs, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Routes actions emitted by the right-side `ContextInspector` drawer.
    pub fn handle_inspector_action(&mut self, action: InspectorAction, cx: &mut Context<Self>) {
        let lang = self.active_lang_id();
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        match action {
            InspectorAction::StartVoiceCall(name) => {
                if self.is_active_chat_bot(cx) {
                    self.start_ai_talk_mode_session(false, cx);
                } else if let Some(pid) = self.current_peer_user_id(cx) {
                    self.start_webrtc_call(pid, name, false, cx);
                } else if let Some(cid) =
                    active_chat.filter(|&c| self.is_chat_group_or_channel(c, cx))
                {
                    self.start_or_join_group_call(cid, name, false, cx);
                } else {
                    let msg = tr_str(
                        lang,
                        "请选择私聊、群组或机器人对话",
                        "Select a direct peer, group, or bot chat",
                    );
                    if let Some(cid) = active_chat {
                        self.show_chat_toast(cid, msg, 2600, cx);
                    } else {
                        self.show_non_chat_toast(msg, 2600, cx);
                    }
                }
            }
            InspectorAction::StartVideoCall(name) => {
                if self.is_active_chat_bot(cx) {
                    self.start_ai_talk_mode_session(true, cx);
                } else if let Some(pid) = self.current_peer_user_id(cx) {
                    self.start_webrtc_call(pid, name, true, cx);
                } else if let Some(cid) =
                    active_chat.filter(|&c| self.is_chat_group_or_channel(c, cx))
                {
                    self.start_or_join_group_call(cid, name, true, cx);
                } else {
                    let msg = tr_str(
                        lang,
                        "请选择私聊、群组或机器人对话",
                        "Select a direct peer, group, or bot chat",
                    );
                    if let Some(cid) = active_chat {
                        self.show_chat_toast(cid, msg, 2600, cx);
                    } else {
                        self.show_non_chat_toast(msg, 2600, cx);
                    }
                }
            }
            InspectorAction::CopyText(txt) => cx.write_to_clipboard(ClipboardItem::new_string(txt)),
            InspectorAction::ToggleNotifications(enabled) => {
                if let (Some(cid), Some(fence)) = (active_chat, self.capture_client_fence()) {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .set_chat_muted_with_token(
                                &fence.token,
                                fence.client_epoch,
                                cid as i64,
                                !enabled,
                                None,
                            )
                            .await;
                    })
                    .detach();
                }
            }
            InspectorAction::OpenMedia { url, is_video } => {
                let chat_no_forwards = self.stage.read(cx).no_forwards;
                self.show_media_viewer_with_no_forwards(url, is_video, chat_no_forwards, cx);
            }
            InspectorAction::OpenEditPeer => {
                let is_channel = active_chat.is_some_and(|cid| {
                    self.session_sync
                        .rich_chats_by_id
                        .get(&cid)
                        .is_some_and(|rc| rc.is_channel || rc.chat_type == 3)
                        || self.sidebar.read(cx).channel_chat_ids.contains(&cid)
                });
                let prof = &self.inspector.read(cx).profile;
                self.open_modal_dialog(
                    tr_str(lang, "编辑资料", "Edit Info"),
                    ModalDialogKind::EditPeer {
                        peer_title: prof.name.clone(),
                        peer_username: prof.username.clone(),
                        peer_bio: prof.bio.clone(),
                        is_channel,
                    },
                    420.0,
                    380.0,
                    cx,
                );
            }
            InspectorAction::RevokeInviteLink => {
                if let (Some(cid), Some(fence)) = (active_chat, self.capture_client_fence()) {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        if let Ok(invs) = fence
                            .client
                            .list_invites_with_token(&fence.token, fence.client_epoch, cid as i64)
                            .await
                        {
                            if let Some(first) = invs.first() {
                                if !fence.preflight_ui(&weak, app).await {
                                    return;
                                }
                                let _ = fence
                                    .client
                                    .revoke_invite_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                        cid as i64,
                                        &first.invite_id,
                                    )
                                    .await;
                            }
                        }
                    })
                    .detach();
                }
            }
            InspectorAction::OpenAddMember => {
                let pending_add_uid = self
                    .inspector
                    .update(cx, |i, _| i.take_pending_add_member_user_id());
                if let Some(target_uid) = pending_add_uid {
                    let Some(cid) = active_chat else {
                        return;
                    };
                    let Some(fence) = self.capture_client_fence() else {
                        return;
                    };
                    let lang_owned = lang.to_string();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let add_res = fence
                            .client
                            .add_chat_members_with_token(
                                &fence.token,
                                fence.client_epoch,
                                cid as i64,
                                &[target_uid],
                            )
                            .await;
                        let refreshed_members =
                            if add_res.is_ok() && fence.preflight_ui(&weak, app).await {
                                fence
                                    .client
                                    .get_chat_members_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                        cid as i64,
                                    )
                                    .await
                                    .ok()
                            } else {
                                None
                            };
                        let _ = weak.update(app, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            match add_res {
                                Ok(_) => {
                                    if let Some(ref mems) = refreshed_members {
                                        shell
                                            .session_sync
                                            .chat_members_by_chat
                                            .insert(cid, mems.clone());
                                        if let Some(lead_uid) = mems.iter().find_map(|m| {
                                            m.admin_title
                                                .as_deref()
                                                .is_some_and(|t| {
                                                    t.trim().eq_ignore_ascii_case("lead")
                                                })
                                                .then_some(m.user_id)
                                        }) {
                                            shell
                                                .session_sync
                                                .channel_lead_by_chat
                                                .insert(cid, lead_uid);
                                            shell
                                                .bot_browser
                                                .group_orchestrator
                                                .configs
                                                .entry(cid)
                                                .or_default()
                                                .lead_user_id = Some(lead_uid);
                                        }
                                        let mut mapped = map_chat_members_to_inspector(
                                            mems,
                                            &shell.session_sync.contacts_list,
                                        );
                                        let is_dark = shell.theme_state.palette.mode.is_dark();
                                        for item in &mut mapped {
                                            if let Some(fb) = shell
                                                .miniapps
                                                .fabushi_bots
                                                .iter()
                                                .find(|b| {
                                                    b.bot_user_id > 0
                                                        && b.bot_user_id as u64 == item.id
                                                })
                                            {
                                                if !fb.display_name.trim().is_empty() {
                                                    item.name = fb.display_name.trim().to_string();
                                                    let init = derive_initials(&item.name);
                                                    if !init.is_empty() {
                                                        item.initials = init;
                                                    }
                                                }
                                                let hue = if TdesktopThemePalette::is_tinted_bot_hue(
                                                    &fb.avatar_color,
                                                ) {
                                                    fb.avatar_color.as_str()
                                                } else {
                                                    TdesktopThemePalette::bot_hue_name_for_id(
                                                        item.id,
                                                    )
                                                };
                                                item.color =
                                                    TdesktopThemePalette::bot_hue_colors(hue, is_dark)
                                                        .0;
                                                if !item.role.eq_ignore_ascii_case("Lead") {
                                                    item.role = "AI Bot".to_string();
                                                }
                                                item.is_online = true;
                                            }
                                        }
                                        let member_count = mapped.len();
                                        let invite_link = shell
                                            .inspector
                                            .read(cx)
                                            .members
                                            .invite_link
                                            .clone();
                                        shell.inspector.update(cx, |insp, icx| {
                                            insp.sync_members(mapped, invite_link, true);
                                            insp.remove_add_member_candidate(target_uid);
                                            icx.notify();
                                        });
                                        shell.stage.update(cx, |st, st_cx| {
                                            if st.active_chat_id == Some(cid) && member_count > 0 {
                                                st.chat_subtitle = if lang_owned.starts_with("zh") {
                                                    format!("{member_count} 位成员")
                                                } else {
                                                    format!("{member_count} members")
                                                };
                                                st_cx.notify();
                                            }
                                        });
                                        shell.sync_composer_mention_candidates(
                                            cid,
                                            Some(mems.as_slice()),
                                            cx,
                                        );
                                    } else {
                                        shell.inspector.update(cx, |insp, icx| {
                                            insp.remove_add_member_candidate(target_uid);
                                            icx.notify();
                                        });
                                        shell.sync_composer_mention_candidates(cid, None, cx);
                                    }
                                    if shell.stage.read(cx).active_chat_id == Some(cid) {
                                        shell.show_chat_toast(
                                            cid,
                                            tr_str(
                                                &lang_owned,
                                                "已添加成员到当前群聊",
                                                "Added member to group",
                                            ),
                                            2200,
                                            cx,
                                        );
                                    }
                                }
                                Err(e) => {
                                    if shell.stage.read(cx).active_chat_id == Some(cid) {
                                        shell.show_chat_toast(
                                            cid,
                                            format!(
                                                "{}: {}",
                                                tr_str(
                                                    &lang_owned,
                                                    "添加成员失败",
                                                    "Failed to add member"
                                                ),
                                                e
                                            ),
                                            2600,
                                            cx,
                                        );
                                    }
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                } else {
                    if self.session_sync.contacts_list.is_empty() {
                        self.refresh_contacts(cx);
                    }
                    let mut existing_ids: Vec<u64> = self
                        .inspector
                        .read(cx)
                        .members
                        .members
                        .iter()
                        .map(|m| m.id)
                        .collect();
                    if let Some(me) = self.session_sync.user_id {
                        existing_ids.push(me);
                    }
                    let candidates = build_add_member_candidates(
                        &existing_ids,
                        &self.session_sync.contacts_list,
                        &self.miniapps.fabushi_bots,
                    );
                    self.inspector.update(cx, |insp, icx| {
                        insp.open_add_member_picker(candidates);
                        icx.notify();
                    });
                }
            }
            InspectorAction::ChangeAutoDelete(secs) => {
                if let Some(cid) = active_chat {
                    let ttl_u32 = match secs.trim() {
                        "24 Hours" | "1d" => 86_400,
                        "7 Days" | "1w" => 604_800,
                        "30 Days" | "1m" => 2_592_000,
                        "Off" | "0" | "" => 0,
                        other => other.parse::<u32>().unwrap_or(0),
                    };
                    self.stage.update(cx, |st, st_cx| {
                        st.message_ttl_seconds = ttl_u32;
                        st_cx.notify();
                    });
                    if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&cid) {
                        rc.message_ttl_seconds = ttl_u32;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let _ = fence
                                .client
                                .set_chat_ttl_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    cid as i64,
                                    ttl_u32,
                                )
                                .await;
                        })
                        .detach();
                    }
                }
            }
            InspectorAction::CycleMemberRole(member_uid)
            | InspectorAction::OpenEditMemberPermissions {
                user_id: member_uid,
            } => {
                if let Some(cid) = active_chat {
                    let (member_opt, is_channel, can_add_admins) = {
                        let insp = self.inspector.read(cx);
                        let m = insp
                            .members
                            .members
                            .iter()
                            .find(|m| m.id == member_uid)
                            .cloned();
                        let can_add = insp.viewer_is_owner
                            || (insp.viewer_admin_rights
                                & crate::views::boxes::modal_render_admin::ADMIN_RIGHTS_ADD_ADMINS)
                                != 0;
                        (m, insp.chat_type == 3, can_add)
                    };
                    if let Some(m) = member_opt {
                        self.open_modal_dialog(
                            tr_str(lang, "成员权限", "Member Rights"),
                            ModalDialogKind::EditMemberRights {
                                chat_id: cid,
                                user_id: m.id,
                                member_name: m.name,
                                current_role: m.role,
                                current_admin_title: m.admin_title.unwrap_or_default(),
                                current_admin_rights: m.admin_rights,
                                current_banned_rights: m.banned_rights,
                                current_until_date_ms: m.until_date_ms,
                                is_channel,
                                can_add_admins,
                            },
                            460.0,
                            540.0,
                            cx,
                        );
                    }
                }
            }
            InspectorAction::LaunchMiniApp(url) => {
                if !self.launch_miniapp_from_uri(
                    &url,
                    active_chat,
                    MiniAppLaunchMode::MenuButton,
                    cx,
                ) {
                    if let Some(cid) = active_chat {
                        let peer_uid = self
                            .session_sync
                            .rich_chats_by_id
                            .get(&cid)
                            .and_then(|rc| rc.peer_user_id)
                            .or_else(|| self.session_sync.chat_peer_user_ids.get(&cid).copied());
                        if let Some(app) = self
                            .miniapps
                            .catalog_miniapps
                            .iter()
                            .chain(self.miniapps.installed_miniapps.iter())
                            .find(|a| {
                                a.direct_chat_id == Some(cid as i64)
                                    || peer_uid.is_some_and(|pid| a.bot_user_id == pid as i64)
                            })
                            .cloned()
                        {
                            self.request_launch_miniapp_with_confirm(
                                &app.bot_username,
                                &app.short_name,
                                Some(cid),
                                MiniAppLaunchMode::MenuButton,
                                None,
                                cx,
                            );
                        }
                    }
                }
            }
            InspectorAction::ToggleAttachMenuBot(bot_id) => {
                let in_attach_now = self.inspector.read(cx).profile.in_attach_menu;
                let target_app = self
                    .miniapps
                    .installed_miniapps
                    .iter()
                    .chain(self.miniapps.catalog_miniapps.iter())
                    .find(|a| {
                        (bot_id > 0 && a.bot_user_id == bot_id as i64)
                            || active_chat.is_some_and(|cid| a.direct_chat_id == Some(cid as i64))
                    })
                    .cloned();
                if let Some(app) = target_app {
                    let Some(fence) = self.capture_client_fence() else {
                        return;
                    };
                    let bot_un = app.bot_username.clone();
                    let short = app.short_name.clone();
                    let target_cid = app
                        .direct_chat_id
                        .and_then(|v| u64::try_from(v).ok())
                        .filter(|&id| id > 0)
                        .or(active_chat);
                    let captured_active_chat = active_chat;
                    let captured_panel = self.active_panel;
                    cx.spawn(async move |weak: WeakEntity<Self>, app_cx: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app_cx).await {
                            return;
                        }
                        let res = if in_attach_now {
                            fence
                                .client
                                .uninstall_mini_app_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    &bot_un,
                                    &short,
                                )
                                .await
                        } else {
                            fence
                                .client
                                .install_mini_app_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    &bot_un,
                                    &short,
                                    true,
                                )
                                .await
                        };
                        let _ = weak.update(app_cx, |shell, cx| {
                            if !fence.is_valid(shell) {
                                return;
                            }
                            if let Ok(r) = res {
                                if let Some(t) = r.toast {
                                    if let Some(cid) = target_cid {
                                        if shell.stage.read(cx).active_chat_id == Some(cid) {
                                            shell.show_chat_toast(cid, t, 2200, cx);
                                        }
                                    } else {
                                        let cur_active = resolve_active_target_chat_id(
                                            shell.stage.read(cx).active_chat_id,
                                            shell.sidebar.read(cx).active_chat_id,
                                        );
                                        if shell.active_panel == captured_panel
                                            && cur_active == captured_active_chat
                                        {
                                            if let Some(cid) = captured_active_chat {
                                                shell.show_chat_toast(cid, t, 2200, cx);
                                            } else {
                                                shell.show_non_chat_toast(t, 2200, cx);
                                            }
                                        }
                                    }
                                }
                                shell.refresh_miniapps_catalog(None, cx);
                            }
                        });
                    })
                    .detach();
                } else {
                    let msg = tr_str(
                        lang,
                        "该机器人暂未绑定可安装的小程序",
                        "No Mini App available for this bot",
                    );
                    if let Some(cid) = active_chat {
                        self.show_chat_toast(cid, msg, 2200, cx);
                    } else {
                        self.show_non_chat_toast(msg, 2200, cx);
                    }
                }
            }
            InspectorAction::RunBotCommand(cmd) => {
                let trimmed = cmd.trim();
                if !trimmed.is_empty() {
                    let slash = if trimmed.starts_with('/') {
                        trimmed.to_string()
                    } else {
                        format!("/{trimmed}")
                    };
                    self.append_non_composer_outgoing_text(slash, cx);
                }
            }
            InspectorAction::FocusBotComposer => {
                let focus_composer = self.can_focus_chat_composer(cx);
                self.composer.update(cx, |c, c_cx| {
                    c.is_input_focused = focus_composer;
                    c_cx.notify();
                });
            }
            InspectorAction::OpenMiniAppTos => {
                self.occlude_browser_for_overlay(cx);
                self.prepare_for_lower_z_overlay_open(cx);
                self.miniapps.miniapp_tos_modal_open = true;
                self.reconcile_chat_scoped_toasts(cx);
            }
            InspectorAction::OpenBotPrivacyPolicy(url) => {
                self.open_external_url_with_toast(&url, cx);
            }
            InspectorAction::OpenBotSettings(_bot_id) => {
                if active_chat.is_some() {
                    self.append_non_composer_outgoing_text("/settings".to_string(), cx);
                } else {
                    self.enqueue_localized_toast(
                        "请先点击下方开始或打开机器人对话以配置设置",
                        "Start or open the bot chat first to manage settings",
                        2200,
                        cx,
                    );
                }
            }
            InspectorAction::OpenAiProvidersSettings => {
                self.open_ai_providers_settings(cx);
            }
            InspectorAction::OpenAddBotToGroup(bot_id) => {
                let is_dark = self.theme_state.palette.mode.is_dark();
                let fab_bot = self
                    .miniapps
                    .fabushi_bots
                    .iter()
                    .find(|b| bot_id > 0 && b.bot_user_id > 0 && b.bot_user_id as u64 == bot_id)
                    .cloned()
                    .or_else(|| self.inspector.read(cx).active_fabushi_bot.clone());

                let (user_id, display_name, username, agent_id, avatar_color) =
                    if let Some(fb) = fab_bot {
                        let uid = fb.bot_user_id.max(0) as u64;
                        let uname = fb.username.trim().trim_start_matches('@').to_string();
                        let name = if fb.display_name.trim().is_empty() {
                            if !uname.is_empty() {
                                uname.clone()
                            } else {
                                fb.agent_id.clone()
                            }
                        } else {
                            fb.display_name.trim().to_string()
                        };
                        let hue = if TdesktopThemePalette::is_tinted_bot_hue(&fb.avatar_color) {
                            fb.avatar_color.as_str()
                        } else {
                            TdesktopThemePalette::bot_hue_name_for_id(uid)
                        };
                        let (fill, _, _) = TdesktopThemePalette::bot_hue_colors(hue, is_dark);
                        (
                            if uid > 0 { uid } else { bot_id },
                            name,
                            (!uname.is_empty()).then_some(uname),
                            (!fb.agent_id.trim().is_empty()).then_some(fb.agent_id),
                            fill,
                        )
                    } else {
                        let prof = &self.inspector.read(cx).profile;
                        let uid = if bot_id > 0 { bot_id } else { prof.bot_id };
                        let uname = prof.username.trim().trim_start_matches('@').to_string();
                        let name = if prof.name.trim().is_empty() {
                            if !uname.is_empty() {
                                uname.clone()
                            } else {
                                format!("Bot {uid}")
                            }
                        } else {
                            prof.name.trim().to_string()
                        };
                        let col = if prof.avatar_color != 0 {
                            prof.avatar_color
                        } else {
                            peer_avatar_color(uid)
                        };
                        (uid, name, (!uname.is_empty()).then_some(uname), None, col)
                    };

                if user_id > 0 {
                    self.inspector.update(cx, |i, icx| {
                        i.close();
                        icx.notify();
                    });
                    self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                    if self.theme_state.palette.is_apple_style() {
                        self.enter_compose_or_modal_isolation(cx);
                        self.blur_composer_and_cancel_ime(cx);
                        self.sidebar.update(cx, |sb, sb_cx| {
                            sb.open_compose_with_seed_recipient(
                                user_id,
                                display_name,
                                username,
                                true,
                                agent_id,
                                avatar_color,
                            );
                            sb_cx.notify();
                        });
                        self.sync_compose_state_to_composer(true, cx);
                    } else {
                        let member_seed = username
                            .as_deref()
                            .map(|u| format!("@{u}"))
                            .unwrap_or_else(|| user_id.to_string());
                        self.sidebar.update(cx, |sb, sb_cx| {
                            sb.open_create_group_modal();
                            sb.creation_secondary_input = member_seed;
                            sb_cx.notify();
                        });
                        self.enter_compose_or_modal_isolation(cx);
                        self.blur_composer_and_cancel_ime(cx);
                    }
                } else {
                    let msg = tr_str(
                        lang,
                        "未能识别该 Bot 信息",
                        "Unable to resolve bot identity",
                    );
                    if let Some(cid) = active_chat {
                        self.show_chat_toast(cid, msg, 2200, cx);
                    } else {
                        self.show_non_chat_toast(msg, 2200, cx);
                    }
                }
            }
            InspectorAction::ReportBot(_bot_id) => {
                let peer_name = self.inspector.read(cx).profile.name.clone();
                let title = tr_str(lang, "举报机器人", "Report Bot").to_string();
                self.open_modal_dialog(
                    title,
                    ModalDialogKind::ReportMessage {
                        message_ids: Vec::new(),
                        peer_name,
                    },
                    420.0,
                    440.0,
                    cx,
                );
            }
            InspectorAction::ToggleBlockBot(bot_id) => {
                self.toggle_bot_block_status(bot_id, cx);
            }
            InspectorAction::OpenBotDeveloperConsole(bot_id) => {
                self.open_bot_developer_console(bot_id, cx);
            }
            act @ (InspectorAction::OpenBotComputersSubpage
            | InspectorAction::CloseBotComputersSubpage
            | InspectorAction::OpenRemoteWorkbench { .. }
            | InspectorAction::OpenComputerDetailInSettings { .. }
            | InspectorAction::OpenCreateCloudComputerModal { .. }
            | InspectorAction::BindBotToComputer { .. }
            | InspectorAction::SaveBotComputerConfig { .. }) => {
                let _ = self.handle_computer_inspector_action(act, cx);
            }
            act @ (InspectorAction::AddBotMemory(_)
            | InspectorAction::DeleteBotMemory(_)
            | InspectorAction::TidyBotMemories
            | InspectorAction::InstallBotSkill { .. }
            | InspectorAction::ToggleBotSkill { .. }
            | InspectorAction::CreatePresetRoutine { .. }
            | InspectorAction::ToggleBotRoutine { .. }
            | InspectorAction::RunBotRoutineNow { .. }
            | InspectorAction::DeleteBotRoutine { .. }
            | InspectorAction::CreateStarterWorkflow
            | InspectorAction::RunBotWorkflow { .. }
            | InspectorAction::DecideBotWorkflowApproval { .. }
            | InspectorAction::OpenBotCompanion(_)
            | InspectorAction::OpenMarketplaceApps) => {
                let _ = self.handle_bot_fusion_inspector_action(act, cx);
            }
            InspectorAction::PatchFabushiBot { bot_id, req } => {
                self.patch_fabushi_bot_from_ui(bot_id, req, active_chat, cx);
            }
            act @ (InspectorAction::StartSecretChat { .. }
            | InspectorAction::AcceptSecretChat(_)
            | InspectorAction::RekeySecretChat(_)
            | InspectorAction::DestroySecretChat(_)
            | InspectorAction::SetSecretChatTtl { .. }
            | InspectorAction::ToggleEncryptedGroup(_)) => {
                let _ = self.handle_e2ee_inspector_action(act, active_chat, cx);
            }
            InspectorAction::OpenChatPermissionsModal => {
                if let Some(cid) = active_chat {
                    let insp = self.inspector.read(cx);
                    let kind = ModalDialogKind::EditChatPermissions {
                        chat_id: cid,
                        is_channel: insp.chat_type == 3,
                        default_banned_rights: insp.default_banned_rights,
                        slowmode_seconds: insp.slowmode_seconds,
                        no_forwards: insp.no_forwards,
                        is_forum: insp.is_forum,
                    };
                    self.open_modal_dialog(
                        tr_str(lang, "权限与慢速模式", "Permissions & Slow Mode"),
                        kind,
                        460.0,
                        560.0,
                        cx,
                    );
                }
            }
            InspectorAction::OpenManageInvitesModal => {
                if let Some(cid) = active_chat {
                    self.open_modal_dialog(
                        tr_str(lang, "管理邀请链接", "Manage Invite Links"),
                        ModalDialogKind::ManageInviteLinks {
                            chat_id: cid,
                            invites: Vec::new(),
                        },
                        470.0,
                        560.0,
                        cx,
                    );
                    self.spawn_authed_shell_fut(
                        cx,
                        move |f| async move {
                            f.client
                                .list_invites_with_token(&f.token, f.client_epoch, cid as i64)
                                .await
                        },
                        move |s, res, cx| {
                            if let Ok(invites) = res {
                                let active_cnt = invites.iter().filter(|i| !i.is_revoked).count();
                                s.inspector.update(cx, |insp, icx| {
                                    insp.active_invites_count = active_cnt;
                                    icx.notify();
                                });
                                s.modal_container.update(cx, |m, mcx| {
                                    if matches!(
                                        m.dialog.kind,
                                        Some(ModalDialogKind::ManageInviteLinks { chat_id: c, .. }) if c == cid
                                    ) {
                                        m.dialog.kind = Some(ModalDialogKind::ManageInviteLinks {
                                            chat_id: cid,
                                            invites,
                                        });
                                        mcx.notify();
                                    }
                                });
                            }
                        },
                    );
                }
            }
            InspectorAction::OpenJoinRequestsModal => {
                if let Some(cid) = active_chat {
                    self.open_modal_dialog(
                        tr_str(lang, "入群申请", "Pending Join Requests"),
                        ModalDialogKind::ManageJoinRequests {
                            chat_id: cid,
                            requests: Vec::new(),
                        },
                        460.0,
                        480.0,
                        cx,
                    );
                    self.spawn_authed_shell_fut(
                        cx,
                        move |f| async move { f.client.list_join_requests(cid as i64, Some("pending")).await },
                        move |s, res, cx| {
                            if let Ok(requests) = res {
                                let pending_cnt = requests.len();
                                s.inspector.update(cx, |insp, icx| {
                                    insp.pending_join_requests_count = pending_cnt;
                                    icx.notify();
                                });
                                s.modal_container.update(cx, |m, mcx| {
                                    if matches!(
                                        m.dialog.kind,
                                        Some(ModalDialogKind::ManageJoinRequests { chat_id: c, .. }) if c == cid
                                    ) {
                                        m.dialog.kind = Some(ModalDialogKind::ManageJoinRequests {
                                            chat_id: cid,
                                            requests,
                                        });
                                        mcx.notify();
                                    }
                                });
                            }
                        },
                    );
                }
            }
            InspectorAction::OpenAdminLogModal => {
                if let Some(cid) = active_chat {
                    self.open_modal_dialog(
                        tr_str(lang, "近期管理操作日志", "Recent Actions"),
                        ModalDialogKind::AdminLogViewer {
                            chat_id: cid,
                            entries: Vec::new(),
                            has_more: false,
                            active_filter: String::new(),
                            search_query: String::new(),
                        },
                        500.0,
                        560.0,
                        cx,
                    );
                    let query = gpui_telegram_client::net::m2_dtos::AdminLogQuery {
                        limit: Some(40),
                        ..Default::default()
                    };
                    self.spawn_authed_shell_fut(
                        cx,
                        move |f| async move { f.client.get_chat_admin_log(cid as i64, &query).await },
                        move |s, res, cx| {
                            if let Ok(page) = res {
                                s.modal_container.update(cx, |m, mcx| {
                                    if matches!(
                                        m.dialog.kind,
                                        Some(ModalDialogKind::AdminLogViewer { chat_id: c, .. }) if c == cid
                                    ) {
                                        m.dialog.kind = Some(ModalDialogKind::AdminLogViewer {
                                            chat_id: cid,
                                            entries: page.entries,
                                            has_more: page.has_more,
                                            active_filter: String::new(),
                                            search_query: String::new(),
                                        });
                                        mcx.notify();
                                    }
                                });
                            }
                        },
                    );
                }
            }
            InspectorAction::OpenLinkDiscussionModal => {
                if let Some(cid) = active_chat {
                    let current_linked_chat_id = self.inspector.read(cx).linked_chat_id;
                    let candidate_groups: Vec<(u64, String)> = {
                        let sb = self.sidebar.read(cx);
                        sb.dialogs
                            .iter()
                            .filter(|d| d.id != cid && sb.group_chat_ids.contains(&d.id))
                            .map(|d| (d.id, d.peer_name.clone()))
                            .collect()
                    };
                    self.open_modal_dialog(
                        tr_str(lang, "关联频道讨论组", "Link Discussion Group"),
                        ModalDialogKind::LinkDiscussionGroup {
                            channel_id: cid,
                            current_linked_chat_id,
                            candidate_groups,
                        },
                        430.0,
                        460.0,
                        cx,
                    );
                }
            }
            InspectorAction::OpenTransferOwnershipModal => {
                if let Some(cid) = active_chat {
                    let viewer_uid = self.session_sync.user_id.unwrap_or(0);
                    let candidates: Vec<(u64, String)> = self
                        .inspector
                        .read(cx)
                        .members
                        .members
                        .iter()
                        .filter(|m| m.id != viewer_uid && !m.is_bot)
                        .map(|m| (m.id, m.name.clone()))
                        .collect();
                    self.open_modal_dialog(
                        tr_str(lang, "转让所有权", "Transfer Ownership"),
                        ModalDialogKind::TransferOwnership {
                            chat_id: cid,
                            candidates,
                        },
                        430.0,
                        480.0,
                        cx,
                    );
                }
            }
            InspectorAction::OpenCreateForumTopicModal => {
                if let Some(cid) = active_chat {
                    self.open_modal_dialog(
                        tr_str(lang, "新建论坛话题", "New Forum Topic"),
                        ModalDialogKind::ManageForumTopic {
                            chat_id: cid,
                            topic_id: None,
                            initial_title: String::new(),
                            icon_color: 0x6FB9F0,
                            is_pinned: false,
                            is_closed: false,
                        },
                        420.0,
                        360.0,
                        cx,
                    );
                }
            }
            InspectorAction::BoostActiveChannel => {
                if let Some(cid) = active_chat {
                    self.spawn_authed_shell_fut(
                        cx,
                        move |f| async move { f.client.boost_chat(cid as i64, 1).await },
                        move |s, res, cx| match res {
                            Ok(status) => {
                                s.inspector.update(cx, |insp, icx| {
                                    insp.channel_boost_level = status.level;
                                    insp.channel_boosts_current = status.boost_count;
                                    insp.channel_boosts_target = status.next_level_boosts.max(1);
                                    insp.my_boosts_count = status.my_boosts;
                                    icx.notify();
                                });
                                let msg = if s.active_lang_id().starts_with("zh") {
                                    format!(
                                        "助力成功！当前 Lv.{} ({}/{})",
                                        status.level, status.boost_count, status.next_level_boosts
                                    )
                                } else {
                                    format!(
                                        "Boost applied! Lv.{} ({}/{})",
                                        status.level, status.boost_count, status.next_level_boosts
                                    )
                                };
                                s.show_chat_toast(cid, msg, 2400, cx);
                            }
                            Err(e) => {
                                s.show_chat_toast(cid, format!("Boost failed: {e}"), 2600, cx);
                            }
                        },
                    );
                }
            }
            InspectorAction::LoadSharedMediaTab {
                media_type,
                offset_id,
            } => {
                if let Some(cid) = active_chat {
                    let append = offset_id.is_some();
                    let query = gpui_telegram_client::net::m2_dtos::SharedMediaQuery {
                        media_type: media_type.clone(),
                        limit: Some(30),
                        offset_id,
                        topic_id: self.active_topic_id_for_chat(cid),
                    };
                    self.spawn_authed_shell_fut(
                        cx,
                        move |f| async move { f.client.list_shared_media(cid as i64, &query).await },
                        move |s, res, cx| {
                            if s.stage.read(cx).active_chat_id != Some(cid) {
                                return;
                            }
                            if let Ok(page) = res {
                                s.inspector.update(cx, |insp, icx| {
                                    insp.sync_shared_media_page(page, append);
                                    icx.notify();
                                });
                            } else {
                                s.inspector.update(cx, |insp, icx| {
                                    insp.shared_media.loading_tab = None;
                                    icx.notify();
                                });
                            }
                        },
                    );
                }
            }
            InspectorAction::OpenCommonGroup(group_cid) => {
                if let Ok(cid) = u64::try_from(group_cid) {
                    if cid > 0 {
                        self.open_or_select_chat(cid, None, false, cx);
                    }
                }
            }
            InspectorAction::JumpToSharedMessage(msg_id) => {
                if let Some(cid) = active_chat {
                    self.jump_to_chat_message(cid, msg_id, None, false, cx);
                }
            }
            InspectorAction::OpenPeerQrCard => {
                let (title, username, invite_link) = {
                    let insp = self.inspector.read(cx);
                    (
                        insp.profile.name.clone(),
                        insp.profile
                            .username
                            .trim()
                            .trim_start_matches('@')
                            .to_string(),
                        insp.members.invite_link.trim().to_string(),
                    )
                };
                let base_url = self.client.http_client.base_url.trim_end_matches('/');
                let cid = active_chat.unwrap_or(0);
                let link_url = if !invite_link.is_empty() {
                    invite_link
                } else if !username.is_empty() {
                    format!("{base_url}/{username}")
                } else {
                    format!("{base_url}/c/{cid}")
                };
                let subtitle = if !username.is_empty() {
                    format!("@{username}")
                } else {
                    String::new()
                };
                self.open_modal_dialog(
                    tr_str(lang, "二维码名片", "QR Card"),
                    ModalDialogKind::QrCard {
                        title,
                        subtitle,
                        link_url,
                    },
                    380.0,
                    440.0,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Compares two avatar color strings semantically (case-insensitive hex / empty Auto / named hue).
    pub(crate) fn avatar_colors_equivalent(a: &str, b: &str) -> bool {
        let ta = a.trim();
        let tb = b.trim();
        if ta.is_empty() && tb.is_empty() {
            return true;
        }
        if ta.is_empty() || tb.is_empty() {
            return false;
        }
        if ta.eq_ignore_ascii_case(tb) {
            return true;
        }
        match (
            crate::components::avatar::parse_fabushi_hex_color(ta),
            crate::components::avatar::parse_fabushi_hex_color(tb),
        ) {
            (Some(ra), Some(rb)) => (ra & 0x00FF_FFFF) == (rb & 0x00FF_FFFF),
            _ => false,
        }
    }

    /// Compares two avatar shape specs case-insensitively after trimming.
    pub(crate) fn avatar_shapes_equivalent(a: &str, b: &str) -> bool {
        a.trim().eq_ignore_ascii_case(b.trim())
    }

    /// Loads persisted per-bot local OpenBot avatar overrides from SQLite `local_store`.
    pub fn load_bot_avatar_overrides(
        &self,
    ) -> std::collections::HashMap<u64, crate::views::app_shell::shell_state::BotAvatarLocalOverride>
    {
        let Some(raw) = self
            .client
            .local_store
            .get_cache_meta(crate::views::app_shell::shell_state::BOT_AVATAR_OVERRIDES_META_KEY)
        else {
            return std::collections::HashMap::new();
        };
        let Ok(by_str) = serde_json::from_str::<
            std::collections::HashMap<
                String,
                crate::views::app_shell::shell_state::BotAvatarLocalOverride,
            >,
        >(&raw) else {
            return std::collections::HashMap::new();
        };
        by_str
            .into_iter()
            .filter_map(|(k, v)| k.parse::<u64>().ok().filter(|&id| id > 0).map(|id| (id, v)))
            .collect()
    }

    /// Persists per-bot local OpenBot avatar overrides into SQLite `local_store`.
    pub fn save_bot_avatar_overrides(
        &self,
        map: &std::collections::HashMap<
            u64,
            crate::views::app_shell::shell_state::BotAvatarLocalOverride,
        >,
    ) {
        let mut by_str: std::collections::BTreeMap<
            String,
            &crate::views::app_shell::shell_state::BotAvatarLocalOverride,
        > = std::collections::BTreeMap::new();
        for (&bot_id, ov) in map {
            if bot_id > 0 && (ov.avatar_shape.is_some() || ov.avatar_color.is_some()) {
                by_str.insert(bot_id.to_string(), ov);
            }
        }
        if by_str.is_empty() {
            self.client.local_store.delete_cache_meta(
                crate::views::app_shell::shell_state::BOT_AVATAR_OVERRIDES_META_KEY,
            );
            return;
        }
        if let Ok(json) = serde_json::to_string(&by_str) {
            self.client.local_store.set_cache_meta(
                crate::views::app_shell::shell_state::BOT_AVATAR_OVERRIDES_META_KEY,
                &json,
            );
        }
    }

    fn apply_override_fields_to_pair(
        shape: &mut String,
        color: &mut String,
        ov: &crate::views::app_shell::shell_state::BotAvatarLocalOverride,
    ) {
        if let Some(ref ov_shape) = ov.avatar_shape {
            let srv = shape.trim();
            let srv_lower = srv.to_ascii_lowercase();
            let matches_saved_server = ov
                .server_shape_at_save
                .as_deref()
                .is_some_and(|saved| saved.trim().eq_ignore_ascii_case(srv));
            let is_newer_openbot_shape =
                gpui_telegram_proto::miniapp_contracts::is_valid_openbot_avatar_shape(&srv_lower)
                    && !matches_saved_server;
            if srv.is_empty() || matches_saved_server || !is_newer_openbot_shape {
                *shape = ov_shape.clone();
            }
        }
        if let Some(ref ov_color) = ov.avatar_color {
            let srv = color.trim();
            let matches_saved_server = ov
                .server_color_at_save
                .as_deref()
                .is_some_and(|saved| Self::avatar_colors_equivalent(saved, srv));
            if srv.is_empty() || matches_saved_server {
                *color = ov_color.clone();
            }
        }
    }

    /// Reconciles a saved/created `FabushiBotSummaryDto` returned by the server against the
    /// requested OpenBot avatar shape and color. When an older backend strips `plush:*`/`bloub:*`
    /// back to a legacy hash shape or ignores explicit Auto (`""`) color resets, persists a
    /// local compatibility override so the user's saved appearance never jumps back across
    /// responses, refreshes, or app restarts.
    pub fn reconcile_bot_avatar_after_save(
        &self,
        bot: &mut gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto,
        requested_shape: Option<&str>,
        requested_color: Option<&str>,
    ) {
        let bot_id = bot.bot_user_id.max(0) as u64;
        if bot_id == 0 {
            return;
        }
        let mut overrides = self.load_bot_avatar_overrides();
        let mut entry = overrides.get(&bot_id).cloned().unwrap_or_default();

        if let Some(req_shape) = requested_shape.map(str::trim).filter(|s| !s.is_empty()) {
            if Self::avatar_shapes_equivalent(req_shape, &bot.avatar_shape) {
                entry.avatar_shape = None;
                entry.server_shape_at_save = None;
            } else {
                entry.avatar_shape = Some(req_shape.to_string());
                entry.server_shape_at_save = Some(bot.avatar_shape.trim().to_string());
                bot.avatar_shape = req_shape.to_string();
            }
        } else if entry.avatar_shape.is_some() {
            let mut dummy_col = String::new();
            let shape_only = crate::views::app_shell::shell_state::BotAvatarLocalOverride {
                avatar_shape: entry.avatar_shape.clone(),
                avatar_color: None,
                server_shape_at_save: entry.server_shape_at_save.clone(),
                server_color_at_save: None,
            };
            Self::apply_override_fields_to_pair(&mut bot.avatar_shape, &mut dummy_col, &shape_only);
        }

        if let Some(req_color_raw) = requested_color {
            let req_color = req_color_raw.trim();
            if Self::avatar_colors_equivalent(req_color, &bot.avatar_color) {
                entry.avatar_color = None;
                entry.server_color_at_save = None;
            } else {
                entry.avatar_color = Some(req_color.to_string());
                entry.server_color_at_save = Some(bot.avatar_color.trim().to_string());
                bot.avatar_color = req_color.to_string();
            }
        } else if entry.avatar_color.is_some() {
            let mut dummy_shape = String::new();
            let color_only = crate::views::app_shell::shell_state::BotAvatarLocalOverride {
                avatar_shape: None,
                avatar_color: entry.avatar_color.clone(),
                server_shape_at_save: None,
                server_color_at_save: entry.server_color_at_save.clone(),
            };
            Self::apply_override_fields_to_pair(
                &mut dummy_shape,
                &mut bot.avatar_color,
                &color_only,
            );
        }

        if entry.avatar_shape.is_none() && entry.avatar_color.is_none() {
            overrides.remove(&bot_id);
        } else {
            overrides.insert(bot_id, entry);
        }
        self.save_bot_avatar_overrides(&overrides);
    }

    /// Resolves the canonical display title for a 1:1 bot chat from live bot metadata,
    /// preserving the default `"Telegram Official Bot"` title until the official bot is renamed.
    pub fn resolve_canonical_bot_chat_title(
        chat_id: u64,
        current_title: &str,
        peer_display_name: Option<&str>,
        fab_display_name: Option<&str>,
    ) -> Option<String> {
        let candidate = fab_display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| peer_display_name.map(str::trim).filter(|s| !s.is_empty()))?;
        let is_default_welcome = (700_000_000..750_000_000).contains(&chat_id)
            && current_title == "Telegram Official Bot"
            && candidate == "Fabushi AI";
        if is_default_welcome {
            None
        } else {
            Some(candidate.to_string())
        }
    }

    /// Applies persisted and in-flight bot identity/avatar overrides onto incoming `FabushiBotSummaryDto` rows.
    pub fn apply_bot_avatar_overrides_to_fabushi_bots(
        &self,
        bots: &mut [gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto],
    ) {
        let overrides = self.load_bot_avatar_overrides();
        if overrides.is_empty() && self.miniapps.in_flight_bot_avatar_patches.is_empty() {
            return;
        }
        for bot in bots {
            let bid = bot.bot_user_id.max(0) as u64;
            if bid == 0 {
                continue;
            }
            if let Some(ov) = overrides.get(&bid) {
                Self::apply_override_fields_to_pair(
                    &mut bot.avatar_shape,
                    &mut bot.avatar_color,
                    ov,
                );
            }
            if let Some(inflight) = self.miniapps.in_flight_bot_avatar_patches.get(&bid) {
                if let Some(ref name) = inflight.display_name {
                    if !name.trim().is_empty() {
                        bot.display_name = name.trim().to_string();
                    }
                }
                if let Some(ref sh) = inflight.avatar_shape {
                    bot.avatar_shape = sh.clone();
                }
                if let Some(ref col) = inflight.avatar_color {
                    bot.avatar_color = col.clone();
                }
            }
        }
    }

    /// Applies persisted and in-flight bot identity/avatar overrides onto incoming `HermesRichChatDto` rows.
    pub fn apply_bot_avatar_overrides_to_rich_chats(
        &self,
        rich_chats: &mut [gpui_telegram_client::net::hermes_client::HermesRichChatDto],
    ) {
        let overrides = self.load_bot_avatar_overrides();
        let has_overrides_or_inflight =
            !overrides.is_empty() || !self.miniapps.in_flight_bot_avatar_patches.is_empty();
        for rc in rich_chats {
            if !rc.is_bot || rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3 | 5) {
                continue;
            }
            let cid = rc.chat_id.max(0) as u64;
            let bid_opt = rc.peer_user_id.filter(|&p| p > 0);
            let fab_name = bid_opt
                .and_then(|bid| {
                    self.miniapps
                        .fabushi_bots
                        .iter()
                        .find(|fb| fb.bot_user_id > 0 && fb.bot_user_id as u64 == bid)
                })
                .or_else(|| {
                    self.miniapps
                        .fabushi_bots
                        .iter()
                        .find(|fb| cid > 0 && fb.companion_chat_id == Some(cid as i64))
                })
                .map(|fb| fb.display_name.as_str());
            let inflight_name = bid_opt
                .and_then(|bid| self.miniapps.in_flight_bot_avatar_patches.get(&bid))
                .and_then(|p| p.display_name.as_deref());
            if let Some(canonical_title) = Self::resolve_canonical_bot_chat_title(
                cid,
                &rc.title,
                rc.peer_display_name.as_deref(),
                inflight_name.or(fab_name),
            ) {
                rc.title = canonical_title.clone();
                rc.peer_display_name = Some(canonical_title);
            }
            if !has_overrides_or_inflight {
                continue;
            }
            let Some(bid) = bid_opt else {
                continue;
            };
            let ov_opt = overrides.get(&bid);
            let inflight_opt = self.miniapps.in_flight_bot_avatar_patches.get(&bid);
            if ov_opt.is_none() && inflight_opt.is_none() {
                continue;
            }
            let mut sh = rc.peer_avatar_shape.clone().unwrap_or_default();
            let mut col = rc.peer_avatar_color.clone().unwrap_or_default();
            if let Some(ov) = ov_opt {
                Self::apply_override_fields_to_pair(&mut sh, &mut col, ov);
            }
            if let Some(inflight) = inflight_opt {
                if let Some(ref ish) = inflight.avatar_shape {
                    sh = ish.clone();
                }
                if let Some(ref icol) = inflight.avatar_color {
                    col = icol.clone();
                }
            }
            rc.peer_avatar_shape = Some(sh);
            rc.peer_avatar_color = Some(col);
        }
    }

    /// Propagates a bot's updated display name, title, description, and avatar visuals
    /// immediately to cached `rich_chats_by_id`, `LocalStore` dialog summaries, `ChatSidebar`
    /// dialog rows, active `ConversationStage`, message histories, group members, contacts,
    /// Mini App caches, mention candidates, `GlobalSearch`, and `ContextInspector`.
    pub fn apply_fabushi_bot_identity_to_views(
        &mut self,
        bot: &gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto,
        cx: &mut Context<Self>,
    ) {
        let bot_uid = bot.bot_user_id.max(0) as u64;
        let display_name = bot.display_name.trim();
        let bot_username_clean = bot.username.trim().trim_start_matches('@');
        let mut affected_cids: Vec<u64> = Vec::new();
        if let Some(cid) = bot.companion_chat_id.filter(|&c| c > 0) {
            affected_cids.push(cid as u64);
        }
        if bot_uid > 0 {
            for (&cid, &peer_uid) in &self.session_sync.chat_peer_user_ids {
                if peer_uid == bot_uid {
                    let is_direct = self
                        .session_sync
                        .rich_chats_by_id
                        .get(&cid)
                        .map(|rc| {
                            !rc.is_group
                                && !rc.is_channel
                                && !matches!(rc.chat_type, 1 | 2 | 3 | 5)
                        })
                        .unwrap_or(true);
                    if is_direct && !affected_cids.contains(&cid) {
                        affected_cids.push(cid);
                    }
                }
            }
            for (&cid, rc) in &self.session_sync.rich_chats_by_id {
                let is_direct_bot = rc.is_bot
                    && !rc.is_group
                    && !rc.is_channel
                    && !matches!(rc.chat_type, 1 | 2 | 3 | 5);
                let matches_uid = rc.peer_user_id == Some(bot_uid);
                let matches_username = !bot_username_clean.is_empty()
                    && rc
                        .peer_username
                        .as_deref()
                        .or(rc.username.as_deref())
                        .map(|u| u.trim().trim_start_matches('@'))
                        .is_some_and(|u| u.eq_ignore_ascii_case(bot_username_clean));
                if is_direct_bot && (matches_uid || matches_username) && !affected_cids.contains(&cid)
                {
                    affected_cids.push(cid);
                }
            }
        }
        let active_stage_bot_cid = {
            let st = self.stage.read(cx);
            let insp = self.inspector.read(cx);
            let matches_active = st
                .active_fabushi_bot
                .as_ref()
                .is_some_and(|b| b.bot_user_id == bot.bot_user_id)
                || insp
                    .active_fabushi_bot
                    .as_ref()
                    .is_some_and(|b| b.bot_user_id == bot.bot_user_id);
            if matches_active && !st.is_group_chat && !st.is_channel_chat && !st.is_saved_messages {
                st.active_chat_id
            } else {
                None
            }
        };
        if let Some(cid) = active_stage_bot_cid {
            if !affected_cids.contains(&cid) {
                affected_cids.push(cid);
            }
        }

        for &cid in &affected_cids {
            if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&cid) {
                if !display_name.is_empty() {
                    rc.title = display_name.to_string();
                    rc.peer_display_name = Some(display_name.to_string());
                }
                rc.peer_avatar_shape = Some(bot.avatar_shape.clone());
                rc.peer_avatar_color = Some(bot.avatar_color.clone());
                self.client.local_store.upsert_cached_rich_chat(rc.clone());
            }
            if !display_name.is_empty() {
                self.client
                    .local_store
                    .update_cached_dialog_title(cid, display_name.to_string());
                if let Some(det) = self.session_sync.chat_details_by_id.get_mut(&cid) {
                    det.title = display_name.to_string();
                }
            }
        }

        let avatar_rgb = crate::components::avatar::parse_fabushi_hex_color(&bot.avatar_color);
        let avatar_initials = if !display_name.is_empty() {
            let derived = derive_initials(display_name);
            if derived.is_empty() {
                "AI".to_string()
            } else {
                derived
            }
        } else {
            String::new()
        };

        if !display_name.is_empty() {
            let next_name = display_name.to_string();
            // 1. Update cached bot registries, miniapps, contacts, and group member rosters.
            for mb in self
                .miniapps
                .my_bots
                .iter_mut()
                .chain(self.miniapps.attach_menu_bots.iter_mut())
            {
                if mb.bot_user_id == bot.bot_user_id {
                    mb.display_name = next_name.clone();
                    mb.avatar_shape = bot.avatar_shape.clone();
                    mb.avatar_color = bot.avatar_color.clone();
                }
            }
            for app in self
                .miniapps
                .catalog_miniapps
                .iter_mut()
                .chain(self.miniapps.installed_miniapps.iter_mut())
                .chain(self.miniapps.recent_mini_apps.iter_mut())
            {
                if app.bot_user_id == bot.bot_user_id {
                    app.bot_display_name = next_name.clone();
                }
            }
            if let Some(ref mut pre) = self.miniapps.pending_prestart_bot {
                if pre.bot_id == bot_uid {
                    pre.display_name = next_name.clone();
                    if !bot.description.trim().is_empty() {
                        pre.description = bot.description.clone();
                    }
                }
            }
            if let Some(ref box_ent) = self.miniapps.bot_profile_box {
                box_ent.update(cx, |bx, bx_cx| {
                    if bx.profile.bot.bot_user_id == bot.bot_user_id {
                        bx.profile.bot.display_name = next_name.clone();
                        bx.profile.bot.description = bot.description.clone();
                        bx.profile.bot.about = bot.title.clone();
                        bx.profile.bot.avatar_shape = bot.avatar_shape.clone();
                        bx.profile.bot.avatar_color = bot.avatar_color.clone();
                        bx_cx.notify();
                    }
                });
            }
            if bot_uid > 0 {
                let mut contacts_changed = false;
                for c in &mut self.session_sync.contacts_list {
                    if c.user_id == bot_uid {
                        c.first_name = next_name.clone();
                        c.last_name = None;
                        contacts_changed = true;
                    }
                }
                if contacts_changed {
                    let rows = contacts_to_modal_rows(&self.session_sync.contacts_list);
                    self.modal_container
                        .update(cx, |m, _| m.dialog.sync_contacts(rows));
                }
                for members in self.session_sync.chat_members_by_chat.values_mut() {
                    for m in members.iter_mut() {
                        if m.user_id == bot_uid {
                            m.first_name = Some(next_name.clone());
                            m.last_name = None;
                            m.avatar_shape = Some(bot.avatar_shape.clone());
                            m.avatar_color = Some(bot.avatar_color.clone());
                        }
                    }
                }
            }

            // 2. Update sidebar dialogs immediately.
            self.sidebar.update(cx, |sb, sbcx| {
                let mut changed = false;
                for dlg in &mut sb.dialogs {
                    if affected_cids.contains(&dlg.id) {
                        dlg.peer_name = next_name.clone();
                        dlg.avatar_initials = avatar_initials.clone();
                        if let Some(rgb) = avatar_rgb {
                            dlg.avatar_color = rgb;
                        }
                        changed = true;
                    }
                }
                if changed {
                    sbcx.notify();
                }
            });

            // 3. Update Stage title, initials, message sender labels, and sender search filters.
            let active_chat_matches = self
                .stage
                .read(cx)
                .active_chat_id
                .is_some_and(|cid| affected_cids.contains(&cid))
                || self
                    .stage
                    .read(cx)
                    .active_fabushi_bot
                    .as_ref()
                    .is_some_and(|b| b.bot_user_id == bot.bot_user_id);
            self.stage.update(cx, |st, stcx| {
                let mut changed = false;
                if active_chat_matches && !st.is_group_chat {
                    st.chat_title = next_name.clone();
                    st.chat_avatar_initials = avatar_initials.clone();
                    changed = true;
                }
                for (uid, lbl) in &mut st.search_sender_candidates {
                    if bot_uid > 0 && *uid == bot_uid && *lbl != next_name {
                        *lbl = next_name.clone();
                        changed = true;
                    }
                }
                let active_is_affected = st
                    .active_chat_id
                    .is_some_and(|cid| affected_cids.contains(&cid));
                for m in &mut st.messages {
                    let is_target_bot_msg = (bot_uid > 0 && m.sender_id == bot_uid)
                        || (active_is_affected && !m.is_outgoing());
                    if is_target_bot_msg && m.sender_name != next_name {
                        m.sender_name = next_name.clone();
                        m.avatar_initials = avatar_initials.clone();
                        changed = true;
                    }
                }
                for (&cid, hist) in &mut st.chat_histories {
                    let cid_is_affected = affected_cids.contains(&cid);
                    for m in hist.iter_mut() {
                        let is_target_bot_msg = (bot_uid > 0 && m.sender_id == bot_uid)
                            || (cid_is_affected && !m.is_outgoing());
                        if is_target_bot_msg && m.sender_name != next_name {
                            m.sender_name = next_name.clone();
                            m.avatar_initials = avatar_initials.clone();
                            changed = true;
                        }
                    }
                }
                if changed {
                    stcx.notify();
                }
            });

            // 4. Update Inspector profile + group member roster if visible.
            self.inspector.update(cx, |insp, icx| {
                let mut changed = false;
                let matches_inspected_bot = insp
                    .active_fabushi_bot
                    .as_ref()
                    .is_some_and(|b| b.bot_user_id == bot.bot_user_id)
                    || (bot_uid > 0 && insp.profile.bot_id == bot_uid);
                if matches_inspected_bot {
                    insp.profile.name = next_name.clone();
                    insp.profile.avatar_initials = avatar_initials.clone();
                    changed = true;
                }
                if bot_uid > 0 {
                    for mem in &mut insp.members.members {
                        if mem.id == bot_uid {
                            mem.name = next_name.clone();
                            mem.initials = avatar_initials.clone();
                            mem.avatar_shape = Some(bot.avatar_shape.clone());
                            mem.avatar_color = Some(bot.avatar_color.clone());
                            changed = true;
                        }
                    }
                }
                if changed {
                    icx.notify();
                }
            });

            // 5. Update active call overlay if currently calling this bot.
            if let Some(ref call_ent) = self.rtc_talk.talk_mode_overlay {
                if self
                    .rtc_talk
                    .active_call_peer_id
                    .is_some_and(|pid| (bot_uid > 0 && pid == bot_uid) || affected_cids.contains(&pid))
                {
                    call_ent.update(cx, |co, cocx| {
                        if co.peer_name != next_name {
                            co.peer_name = next_name.clone();
                            cocx.notify();
                        }
                    });
                }
            }

            // 6. Sync local OpenBot fusion runtime agent name if already provisioned.
            if let Some(ref rt) = self.bot_fusion.runtime {
                let foreign_title = if !bot.agent_id.trim().is_empty() {
                    format!("fabushi:{}", bot.agent_id.trim())
                } else {
                    format!("fabushi:bot-{}", bot.bot_user_id)
                };
                if let Some(agent) = rt
                    .agents()
                    .list_agents()
                    .into_iter()
                    .find(|a| a.title == foreign_title)
                {
                    let _ = rt
                        .agents()
                        .update_agent_identity(&agent.id, &next_name, &bot.description);
                }
            }
        } else if let Some(rgb) = avatar_rgb {
            self.sidebar.update(cx, |sb, sbcx| {
                let mut changed = false;
                for dlg in &mut sb.dialogs {
                    if affected_cids.contains(&dlg.id) {
                        dlg.avatar_color = rgb;
                        changed = true;
                    }
                }
                if changed {
                    sbcx.notify();
                }
            });
        }
        self.sync_fabushi_bots_to_views(cx);
        if let Some(active_cid) = self.stage.read(cx).active_chat_id {
            let active_has_bot = affected_cids.contains(&active_cid)
                || (bot_uid > 0
                    && self
                        .session_sync
                        .chat_members_by_chat
                        .get(&active_cid)
                        .is_some_and(|mems| mems.iter().any(|m| m.user_id == bot_uid)));
            if active_has_bot && !self.composer.read(cx).is_compose_isolated {
                self.sync_composer_mention_candidates(active_cid, None, cx);
            }
        }
        if let Some(ref gs) = self.global_search_modal.clone() {
            let items = self.collect_global_search_items(cx);
            gs.update(cx, |m, mcx| {
                m.set_items(items);
                mcx.notify();
            });
        }
        self.sync_local_miniapp_bridge_snapshot(cx);
        if let Some(ref harness) = self.fabushi_harness {
            let clean_display = if !display_name.is_empty() {
                display_name.to_string()
            } else if !bot.username.trim().is_empty() {
                bot.username.trim().to_string()
            } else {
                "Fabushi".to_string()
            };
            let identity = fabushi_harness::feed::FeedAuthorIdentity {
                bot_id: (bot.bot_user_id > 0).then_some(bot.bot_user_id),
                agent_id: (!bot.agent_id.trim().is_empty()).then(|| bot.agent_id.trim().to_string()),
                display_name: clean_display,
                handle: (!bot.username.trim().is_empty()).then(|| bot.username.trim().to_string()),
                avatar_shape: (!bot.avatar_shape.trim().is_empty())
                    .then(|| bot.avatar_shape.trim().to_string()),
                avatar_color: (!bot.avatar_color.trim().is_empty())
                    .then(|| bot.avatar_color.trim().to_string()),
                avatar_url: None,
            };
            let is_official_default =
                bot.bot_user_id == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
            let _ = harness
                .feed_service()
                .sync_author_bot_identity(&identity, is_official_default);
        }
        if self.community_workspace.is_some() {
            self.sync_community_identities(cx);
        } else {
            self.background_sync_community_identities_for_bots(cx);
        }
    }

    /// Patches a Fabushi Bot's live backend configuration (model, thinking effort, persona, etc.)
    /// with session fencing and full state synchronization across Inspector, Stage, and bot caches.
    pub(crate) fn patch_fabushi_bot_from_ui(
        &mut self,
        bot_id: u64,
        req: gpui_telegram_proto::miniapp_contracts::PatchFabushiBotRequest,
        target_cid: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let prev_bot_snapshot = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.bot_user_id.max(0) as u64 == bot_id)
            .cloned()
            .or_else(|| {
                self.inspector
                    .read(cx)
                    .active_fabushi_bot
                    .clone()
                    .filter(|b| b.bot_user_id.max(0) as u64 == bot_id)
            });
        let normalized_display_name = req
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let has_avatar_change = req.avatar_shape.is_some() || req.avatar_color.is_some();
        let has_fenced_identity_patch = has_avatar_change || normalized_display_name.is_some();
        let patch_gen = if has_fenced_identity_patch && bot_id > 0 {
            self.miniapps.bot_avatar_patch_gen =
                self.miniapps.bot_avatar_patch_gen.wrapping_add(1).max(1);
            let gen_id = self.miniapps.bot_avatar_patch_gen;
            let prev_inflight = self.miniapps.in_flight_bot_avatar_patches.get(&bot_id);
            self.miniapps.in_flight_bot_avatar_patches.insert(
                bot_id,
                crate::views::app_shell::shell_state::InFlightBotAvatarPatch {
                    generation: gen_id,
                    display_name: normalized_display_name
                        .clone()
                        .or_else(|| prev_inflight.and_then(|p| p.display_name.clone())),
                    avatar_shape: req
                        .avatar_shape
                        .clone()
                        .or_else(|| prev_inflight.and_then(|p| p.avatar_shape.clone())),
                    avatar_color: req
                        .avatar_color
                        .clone()
                        .or_else(|| prev_inflight.and_then(|p| p.avatar_color.clone())),
                },
            );
            Some(gen_id)
        } else {
            None
        };

        let mut optimistic_bot: Option<
            gpui_telegram_proto::miniapp_contracts::FabushiBotSummaryDto,
        > = None;
        let has_identity_change = normalized_display_name.is_some()
            || req.title.is_some()
            || req.description.is_some()
            || has_avatar_change;
        if has_identity_change {
            if let Some(slot) = self
                .miniapps
                .fabushi_bots
                .iter_mut()
                .find(|b| b.bot_user_id.max(0) as u64 == bot_id)
            {
                if let Some(ref name) = normalized_display_name {
                    slot.display_name = name.clone();
                }
                if let Some(ref title) = req.title {
                    slot.title = title.clone();
                }
                if let Some(ref desc) = req.description {
                    slot.description = desc.clone();
                }
                if let Some(ref shape) = req.avatar_shape {
                    slot.avatar_shape = shape.clone();
                }
                if let Some(ref color) = req.avatar_color {
                    slot.avatar_color = color.clone();
                }
                if slot.companion_chat_id.is_none() {
                    if let Some(cid) = target_cid {
                        let is_direct = self
                            .session_sync
                            .rich_chats_by_id
                            .get(&cid)
                            .map(|rc| !rc.is_group && !rc.is_channel && !matches!(rc.chat_type, 1 | 2 | 3 | 5))
                            .unwrap_or(true);
                        if is_direct {
                            slot.companion_chat_id = Some(cid as i64);
                        }
                    }
                }
                optimistic_bot = Some(slot.clone());
            } else if let Some(mut cur) = self.inspector.read(cx).active_fabushi_bot.clone() {
                if cur.bot_user_id.max(0) as u64 == bot_id {
                    if let Some(ref name) = normalized_display_name {
                        cur.display_name = name.clone();
                    }
                    if let Some(ref title) = req.title {
                        cur.title = title.clone();
                    }
                    if let Some(ref desc) = req.description {
                        cur.description = desc.clone();
                    }
                    if let Some(ref shape) = req.avatar_shape {
                        cur.avatar_shape = shape.clone();
                    }
                    if let Some(ref color) = req.avatar_color {
                        cur.avatar_color = color.clone();
                    }
                    if cur.companion_chat_id.is_none() {
                        if let Some(cid) = target_cid {
                            let is_direct = self
                                .session_sync
                                .rich_chats_by_id
                                .get(&cid)
                                .map(|rc| !rc.is_group && !rc.is_channel && !matches!(rc.chat_type, 1 | 2 | 3 | 5))
                                .unwrap_or(true);
                            if is_direct {
                                cur.companion_chat_id = Some(cid as i64);
                            }
                        }
                    }
                    self.miniapps.fabushi_bots.push(cur.clone());
                    optimistic_bot = Some(cur);
                }
            }
            if let Some(ref bot) = optimistic_bot {
                self.apply_fabushi_bot_identity_to_views(bot, cx);
            }
        }
        if bot_id > 0 {
            if let Some(ref raw_mode) = req.approval_mode {
                let mut policy = self.resolve_effective_bot_runtime_policy(bot_id as i64);
                policy.access_level = fabushi_harness::security::BotAccessLevel::parse(raw_mode);
                if let Ok(saved) = self
                    .ensure_fabushi_harness()
                    .bot_policies()
                    .save(bot_id, policy)
                {
                    self.apply_bot_runtime_policy_to_local_host(bot_id as i64, &saved, true);
                }
            }
        }

        let Some(fence) = self.capture_client_fence() else {
            if let Some(gen_id) = patch_gen {
                if self
                    .miniapps
                    .in_flight_bot_avatar_patches
                    .get(&bot_id)
                    .is_some_and(|p| p.generation == gen_id)
                {
                    self.miniapps.in_flight_bot_avatar_patches.remove(&bot_id);
                }
            }
            return;
        };
        let lang_owned = self.active_lang_id().to_string();
        let captured_panel = self.active_panel;
        let requested_shape = req.avatar_shape.clone();
        let requested_color = req.avatar_color.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .patch_fabushi_bot_with_token(&fence.token, fence.client_epoch, bot_id, &req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let show_patch_toast =
                    |shell: &mut Self, msg: String, duration_ms: u64, cx: &mut Context<Self>| {
                        if let Some(cid) = target_cid {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, msg, duration_ms, cx);
                            }
                        } else {
                            let cur_active = resolve_active_target_chat_id(
                                shell.stage.read(cx).active_chat_id,
                                shell.sidebar.read(cx).active_chat_id,
                            );
                            if shell.active_panel == captured_panel && cur_active.is_none() {
                                shell.show_non_chat_toast(msg, duration_ms, cx);
                            }
                        }
                    };
                match res {
                    Ok(mut updated) => {
                        let superseded = patch_gen.is_some_and(|gen_id| {
                            shell
                                .miniapps
                                .in_flight_bot_avatar_patches
                                .get(&bot_id)
                                .is_some_and(|p| p.generation != gen_id)
                        });
                        if superseded {
                            if let Some(newer) =
                                shell.miniapps.in_flight_bot_avatar_patches.get(&bot_id)
                            {
                                if let Some(ref nm) = newer.display_name {
                                    if !nm.trim().is_empty() {
                                        updated.display_name = nm.trim().to_string();
                                    }
                                }
                                if let Some(ref sh) = newer.avatar_shape {
                                    updated.avatar_shape = sh.clone();
                                }
                                if let Some(ref col) = newer.avatar_color {
                                    updated.avatar_color = col.clone();
                                }
                            }
                        } else {
                            if let Some(gen_id) = patch_gen {
                                if shell
                                    .miniapps
                                    .in_flight_bot_avatar_patches
                                    .get(&bot_id)
                                    .is_some_and(|p| p.generation == gen_id)
                                {
                                    shell.miniapps.in_flight_bot_avatar_patches.remove(&bot_id);
                                }
                            }
                            shell.reconcile_bot_avatar_after_save(
                                &mut updated,
                                requested_shape.as_deref(),
                                requested_color.as_deref(),
                            );
                            if patch_gen.is_none() {
                                if let Some(inflight) =
                                    shell.miniapps.in_flight_bot_avatar_patches.get(&bot_id)
                                {
                                    if let Some(ref nm) = inflight.display_name {
                                        if !nm.trim().is_empty() {
                                            updated.display_name = nm.trim().to_string();
                                        }
                                    }
                                    if let Some(ref sh) = inflight.avatar_shape {
                                        updated.avatar_shape = sh.clone();
                                    }
                                    if let Some(ref col) = inflight.avatar_color {
                                        updated.avatar_color = col.clone();
                                    }
                                }
                            }
                        }
                        if let Some(slot) = shell
                            .miniapps
                            .fabushi_bots
                            .iter_mut()
                            .find(|b| b.bot_user_id == updated.bot_user_id)
                        {
                            *slot = updated.clone();
                        } else {
                            shell.miniapps.fabushi_bots.push(updated.clone());
                        }
                        for prof in shell.miniapps.bot_profiles_cache.values_mut() {
                            if prof.bot.bot_user_id == updated.bot_user_id {
                                prof.bot.display_name = updated.display_name.clone();
                                prof.bot.description = updated.description.clone();
                                prof.bot.about = updated.title.clone();
                                prof.bot.avatar_shape = updated.avatar_shape.clone();
                                prof.bot.avatar_color = updated.avatar_color.clone();
                                prof.bot.coding_agent = updated.coding_agent.clone();
                                prof.bot.preferred_model = updated.preferred_model.clone();
                            }
                        }
                        if let Some(comp_prof) = shell
                            .computers
                            .bot_profiles
                            .get_mut(&(updated.bot_user_id.max(0) as u64))
                        {
                            comp_prof.preferred_model = updated.preferred_model.clone();
                            let synced_prof = comp_prof.clone();
                            if shell.inspector.read(cx).profile.bot_id
                                == updated.bot_user_id.max(0) as u64
                            {
                                shell.inspector.update(cx, |insp, icx| {
                                    insp.sync_bot_computer_profile(Some(synced_prof));
                                    icx.notify();
                                });
                            }
                        }
                        shell.apply_fabushi_bot_identity_to_views(&updated, cx);
                        shell.refresh_miniapps_catalog(None, cx);
                        let msg = tr_str(
                            &lang_owned,
                            "已更新 Fabushi 智能体配置",
                            "Updated Fabushi bot settings",
                        );
                        show_patch_toast(shell, msg.to_string(), 1800, cx);
                    }
                    Err(e) => {
                        let is_latest = patch_gen.is_none_or(|gen_id| {
                            shell
                                .miniapps
                                .in_flight_bot_avatar_patches
                                .get(&bot_id)
                                .is_some_and(|p| p.generation == gen_id)
                        });
                        if is_latest {
                            if patch_gen.is_some() {
                                shell.miniapps.in_flight_bot_avatar_patches.remove(&bot_id);
                            }
                            if let Some(prev) = prev_bot_snapshot.clone() {
                                if let Some(slot) = shell
                                    .miniapps
                                    .fabushi_bots
                                    .iter_mut()
                                    .find(|b| b.bot_user_id == prev.bot_user_id)
                                {
                                    *slot = prev.clone();
                                }
                                shell.apply_fabushi_bot_identity_to_views(&prev, cx);
                            }
                        }
                        shell.sync_model_picker_to_stage(cx);
                        let msg = format!(
                            "{}: {}",
                            tr_str(&lang_owned, "更新失败", "Update failed"),
                            e
                        );
                        show_patch_toast(shell, msg, 2600, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shared cleanup for leaving or deleting a chat across both modal confirmation and sidebar
    /// context-menu deletion so drafts, toasts, composer state, and inspector facts never leak.
    pub(crate) fn cleanup_deleted_or_left_chat_state(&mut self, cid: u64, cx: &mut Context<Self>) {
        let was_active_chat = self.stage.read(cx).active_chat_id == Some(cid)
            || self.sidebar.read(cx).active_chat_id == Some(cid);
        self.session_sync.rich_chats_by_id.remove(&cid);
        self.session_sync.chat_peer_user_ids.remove(&cid);
        self.session_sync.bump_draft_op_gen_and_clear_in_flight(cid);
        self.session_sync.last_draft_text_by_chat.remove(&cid);
        self.session_sync.last_saved_draft_by_chat.remove(&cid);
        self.client
            .local_store
            .set_draft(gpui_telegram_core::types::ChatId(cid as i64), None);

        let cid_i64 = cid as i64;
        for profile in self.miniapps.bot_profiles_cache.values_mut() {
            if profile.existing_chat_id == Some(cid_i64) {
                profile.existing_chat_id = None;
                profile.has_started_chat = false;
            }
            if let Some(ref mut main_app) = profile.main_app {
                if main_app.direct_chat_id == Some(cid_i64) {
                    main_app.direct_chat_id = None;
                }
            }
            for app in &mut profile.apps {
                if app.direct_chat_id == Some(cid_i64) {
                    app.direct_chat_id = None;
                }
            }
        }
        for fb in &mut self.miniapps.fabushi_bots {
            if fb.companion_chat_id == Some(cid_i64) {
                fb.companion_chat_id = None;
            }
        }
        for app in self
            .miniapps
            .catalog_miniapps
            .iter_mut()
            .chain(self.miniapps.installed_miniapps.iter_mut())
            .chain(self.miniapps.recent_mini_apps.iter_mut())
        {
            if app.direct_chat_id == Some(cid_i64) {
                app.direct_chat_id = None;
            }
        }
        if let Some(ref box_ent) = self.miniapps.bot_profile_box {
            box_ent.update(cx, |bx, bx_cx| {
                if bx.profile.existing_chat_id == Some(cid_i64) {
                    bx.profile.existing_chat_id = None;
                    bx.profile.has_started_chat = false;
                    bx_cx.notify();
                }
            });
        }
        self.miniapps
            .pending_webmcp_commands
            .retain(|cmd| cmd.chat_id != cid_i64);
        if self
            .miniapps
            .floating_pip_status
            .as_ref()
            .is_some_and(|pip| pip.chat_id == cid_i64)
        {
            self.miniapps.floating_pip_status = None;
        }
        if self.miniapps.miniapp_overlay.as_ref().is_some_and(|ov| {
            let w = ov.read(cx);
            w.companion_chat_id == Some(cid_i64) || w.source_chat_id == Some(cid_i64)
        }) {
            if let Some(ov) = self.miniapps.miniapp_overlay.take() {
                ov.update(cx, |w, _| w.close());
            }
            self.miniapps.is_miniapp_minimized = false;
            self.clear_ime_if_miniapp_unoccluded(cx);
        }

        let floating_ids_to_close: Vec<String> = self
            .floating_tabs
            .windows
            .iter()
            .filter(|w| w.bound_chat_id == cid)
            .map(|w| w.id.clone())
            .collect();
        for wid in floating_ids_to_close {
            self.close_floating_window(&wid, cx);
        }
        let removed_side_panel = if self.bot_fusion.active_side_panel_chat_id == Some(cid) {
            self.bot_fusion.active_side_panel_chat_id = None;
            Some(std::mem::take(&mut self.bot_fusion.side_panel))
        } else {
            self.bot_fusion.side_panel_by_chat.remove(&cid)
        };
        if let Some(mut sp) = removed_side_panel {
            for tab in &sp.custom_tabs {
                if let Some(mut handle) = self.bot_fusion.side_terminal_sessions.remove(&tab.id) {
                    handle.kill_pty();
                }
            }
            if !sp.browser_tab_ids.is_empty() {
                for tid in &sp.browser_tab_ids {
                    self.bot_browser.browser_registry.clear_tab_visibility(tid);
                }
                if let Some(ref bw) = self.browser_workspace {
                    let close_ids = sp.browser_tab_ids.clone();
                    bw.update(cx, |w, wcx| {
                        w.close_tabs(&close_ids, wcx);
                        for tid in &close_ids {
                            w.tab_text_snapshots.remove(tid);
                        }
                    });
                }
            }
            for tab in sp.miniapp_tabs.drain(..) {
                tab.webview.update(cx, |w, wcx| {
                    w.close();
                    wcx.notify();
                });
            }
            self.sync_floating_counts_to_sidebar(cx);
            self.sync_local_miniapp_bridge_snapshot(cx);
        }

        self.clear_persisted_local_messages_for_chat(cid);
        self.stage.update(cx, |st, _| {
            st.clear_side_chats_for_chat(cid);
            st.chat_histories.remove(&cid);
            st.chat_pinned_messages.remove(&cid);
            st.chat_pinned_entries.remove(&cid);
            st.chat_scroll_positions.remove(&cid);
        });

        let next_chat_id = self.sidebar.update(cx, |sb, sb_cx| {
            let needs_delete = sb.dialogs.iter().any(|d| d.id == cid)
                || sb.drafts.contains_key(&cid)
                || sb.active_chat_id == Some(cid);
            if needs_delete {
                sb.delete_dialog(cid);
                sb_cx.notify();
            }
            sb.dialogs.first().map(|d| d.id)
        });

        if self.window_runtime.controller.clear_toasts_for_chat(cid) {
            self.schedule_current_toast_dismiss(cx);
        }
        if was_active_chat || self.last_observed_toast_chat_id == Some(cid) {
            self.last_observed_toast_chat_id = None;
        }
        if was_active_chat
            || self
                .compose_isolation_snapshot
                .as_ref()
                .is_some_and(|s| s.chat_id == Some(cid))
        {
            self.clear_compose_isolation_snapshot();
        }
        if was_active_chat {
            self.miniapps.pending_prestart_bot = None;
            self.stage.update(cx, |st, _| {
                st.active_chat_id = None;
            });
            if let Some(next_id) = next_chat_id {
                self.composer.update(cx, |comp, c_cx| {
                    if !comp.is_compose_isolated {
                        comp.cancel_reply_or_edit();
                        comp.editor.attachments.clear();
                        comp.submitted_attachment = None;
                        comp.pending_attached_files = None;
                        comp.clear_bot_reply_keyboard();
                        c_cx.notify();
                    }
                });
                self.sidebar.update(cx, |sb, _| sb.select_dialog(next_id));
                self.sync_selected_chat_inspector_and_stage(next_id, cx);
            } else {
                self.stage.update(cx, |st, st_cx| {
                    st.clear_selection();
                    st_cx.notify();
                });
                let still_isolated = self.is_compose_or_creation_modal_active(cx);
                self.composer.update(cx, |comp, c_cx| {
                    if !still_isolated {
                        comp.clear();
                        comp.clear_bot_menu(Some(c_cx));
                        comp.set_bot_slash_commands(Vec::new());
                        comp.set_hermes_slash_enabled(false);
                        comp.clear_bot_reply_keyboard();
                        comp.cancel_reply_or_edit();
                        comp.editor.attachments.clear();
                        comp.submitted_attachment = None;
                        comp.pending_attached_files = None;
                        comp.set_send_as_options(Vec::new(), None);
                        comp.is_compose_isolated = false;
                        c_cx.notify();
                    }
                });
                self.inspector.update(cx, |insp, insp_cx| {
                    insp.clear_peer_facts();
                    insp_cx.notify();
                });
                self.set_inspector_open(false, cx);
                self.sync_composer_and_inspector_miniapp_state(cx);
            }
        }
    }

    /// Handles pin, mute, archive, clear history, and delete context-menu actions drained from
    /// `ChatSidebar::pending_context_action`.
    ///
    /// `ChatSidebar::apply_context_action` has already applied the local state mutation before
    /// `observe_sidebar_entity` drains `pending_context_action`, so this handler must NOT re-apply
    /// or re-queue the action onto `self.sidebar`.
    pub fn handle_sidebar_context_action(
        &mut self,
        action: SidebarContextAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            SidebarContextAction::TogglePin(id) => {
                let pinned = self
                    .sidebar
                    .read(cx)
                    .dialogs
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.is_pinned)
                    .unwrap_or(false);
                if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&id) {
                    rc.is_pinned = pinned;
                }
                if self.stage.read(cx).active_chat_id == Some(id) {
                    self.stage.update(cx, |st, st_cx| {
                        st.is_pinned_chat = pinned;
                        st_cx.notify();
                    });
                }
                if let Some(fence) = self.capture_client_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .set_chat_pinned_with_token(
                                &fence.token,
                                fence.client_epoch,
                                id as i64,
                                pinned,
                            )
                            .await;
                    })
                    .detach();
                }
            }
            SidebarContextAction::ToggleMute(id) => {
                let muted = self
                    .sidebar
                    .read(cx)
                    .dialogs
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.is_muted)
                    .unwrap_or(false);
                if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&id) {
                    rc.is_muted = muted;
                }
                if self.stage.read(cx).active_chat_id == Some(id) {
                    self.stage.update(cx, |st, st_cx| {
                        st.is_muted_chat = muted;
                        st_cx.notify();
                    });
                }
                if let Some(fence) = self.capture_client_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .set_chat_muted_with_token(
                                &fence.token,
                                fence.client_epoch,
                                id as i64,
                                muted,
                                None,
                            )
                            .await;
                    })
                    .detach();
                }
            }
            SidebarContextAction::ToggleArchive(id) => {
                let arch = self.sidebar.read(cx).archived_ids.contains(&id);
                if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&id) {
                    rc.is_archived = arch;
                }
                if let Some(fence) = self.capture_client_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .set_chat_archived_with_token(
                                &fence.token,
                                fence.client_epoch,
                                id as i64,
                                arch,
                            )
                            .await;
                    })
                    .detach();
                }
            }
            SidebarContextAction::DeleteChat(id) => {
                let fence = self.capture_client_fence();
                self.cleanup_deleted_or_left_chat_state(id, cx);
                if let Some(fence) = fence {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .leave_or_delete_chat_with_token(
                                &fence.token,
                                fence.client_epoch,
                                id as i64,
                            )
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                s.refresh_chats(cx);
                            }
                        });
                    })
                    .detach();
                }
            }
            SidebarContextAction::ClearHistory(id) => {
                let fence = self.capture_client_fence();
                self.clear_persisted_local_messages_for_chat(id);
                self.stage.update(cx, |st, st_cx| {
                    st.clear_side_chats_for_chat(id);
                    st.chat_histories.insert(id, Vec::new());
                    if st.active_chat_id == Some(id) {
                        st.messages.clear();
                        st.row_height_cache.rebuild_prefix_sums(&st.messages);
                        st_cx.notify();
                    }
                });
                if let Some(fence) = fence {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .clear_chat_history_with_token(
                                &fence.token,
                                fence.client_epoch,
                                id as i64,
                            )
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                s.refresh_chats(cx);
                            }
                        });
                    })
                    .detach();
                }
            }
            SidebarContextAction::ToggleUnread(id) => {
                let marked_unread = self.sidebar.read(cx).unread_marked_ids.contains(&id);
                if let Some(fence) = self.capture_client_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let task_client = fence.client.clone();
                        let tok = fence.token.clone();
                        let res = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                task_client
                                    .http_client
                                    .mark_chat_unread(&tok, id as i64, marked_unread)
                                    .await
                            })
                            .await
                            .ok()
                            .and_then(Result::ok);
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            if let Some(resp) = res {
                                s.sidebar.update(cx, |sb, scx| {
                                    if resp.marked_unread {
                                        sb.unread_marked_ids.insert(id);
                                    } else {
                                        sb.unread_marked_ids.remove(&id);
                                        if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == id)
                                        {
                                            d.unread_count = resp.unread_count;
                                        }
                                    }
                                    sb.recompute_folder_badges();
                                    scx.notify();
                                });
                            }
                        });
                    })
                    .detach();
                }
            }
            SidebarContextAction::MoveToFolder(_) => {
                self.navigate_settings_to(
                    crate::views::settings::settings_type::SettingsSectionType::Folders,
                    cx,
                );
            }
            SidebarContextAction::ToggleHide(id) => {
                let arch = self.sidebar.read(cx).archived_ids.contains(&id);
                if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&id) {
                    rc.is_archived = arch;
                }
                if let Some(fence) = self.capture_client_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client.clone();
                        let tok = fence.token.clone();
                        let ep = fence.client_epoch;
                        let _ = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                let _ = c
                                    .set_chat_archived_with_token(&tok, ep, id as i64, arch)
                                    .await;
                            })
                            .await;
                    })
                    .detach();
                }
            }
            SidebarContextAction::OpenSettings(id) => {
                if self.stage.read(cx).active_chat_id != Some(id) {
                    self.sidebar.update(cx, |sb, scx| {
                        sb.select_dialog_from_user(id);
                        scx.notify();
                    });
                }
                self.open_unified_side_panel_pane(
                    crate::views::openbot::side_panel::SidePanelPaneKind::Settings,
                    cx,
                );
            }
        }
        cx.notify();
    }
}
