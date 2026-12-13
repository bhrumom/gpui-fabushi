//! HTTP dialog/history fetch workflows, contact/group creation, categorized search,
//! and attachment dispatch helpers for `AppShell`.

use std::collections::HashSet;

use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_client::net::http_client::AddContactHttpRequest;

use crate::i18n::tr_str;
use crate::views::MessageContent;
use crate::views::app_shell::shell_actions::map_stage_media_to_gallery;
use crate::views::app_shell::shell_truth::{
    SessionRequestFence, apply_authoritative_chat_history_with_locals,
    apply_fenced_chat_list_response, apply_fenced_history_response_preserving_with_locals,
    build_cached_history_models, derive_initials, overlay_rich_message_metadata,
};
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::chat_sidebar::{
    BotGrokAvatarVisual, CategorizedSearchResult, DialogItemModel, PendingAddContactRequest,
    PendingCreateGroupRequest,
};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

impl AppShell {
    /// Dispatches `POST /api/v1/contacts/add` for adding a friend or creating an AI bot dialog.
    pub fn dispatch_add_contact(&mut self, req: PendingAddContactRequest, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let http_req = AddContactHttpRequest {
            first_name: req.first_name.clone(),
            last_name: req.last_name.clone(),
            username: req.username.clone(),
            phone: req.phone.clone(),
            is_bot: req.is_bot,
            bot_system_prompt: req.system_prompt.clone(),
        };
        let local_dialog_id = req.local_dialog_id;
        let is_bot = req.is_bot;
        let avatar_shape = req.avatar_shape.clone();
        let avatar_color = req.avatar_color.clone();

        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak_shell, app).await {
                    return;
                }
                let res = fence
                    .client
                    .http_client
                    .add_contact_with_avatar(&fence.token, http_req, avatar_shape, avatar_color)
                    .await;
                let _ = weak_shell.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    if let Ok(resp) = res {
                        let server_chat_id = resp.chat_id;
                        let mut selected_peer: Option<DialogItemModel> = None;
                        shell.sidebar.update(cx, |sb, sb_cx| {
                            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == local_dialog_id)
                            {
                                d.id = server_chat_id;
                                d.peer_name = resp.title.clone();
                                d.avatar_color = resp.avatar_color.unwrap_or(0x2AABEE);
                                selected_peer = Some(d.clone());
                            }
                            if sb.active_chat_id == Some(local_dialog_id) {
                                sb.active_chat_id = Some(server_chat_id);
                            }
                            if sb.bot_ids.remove(&local_dialog_id) {
                                sb.bot_ids.insert(server_chat_id);
                            }
                            if let Some(mut grok_vis) = sb.bot_grok_avatars.remove(&local_dialog_id)
                            {
                                if let Some(ref srv_shape) = resp.avatar_shape {
                                    grok_vis.shape = srv_shape.clone();
                                }
                                if let Some(ref srv_col) = resp.avatar_color_id {
                                    grok_vis.color = srv_col.clone();
                                }
                                if !resp.username.is_empty() {
                                    grok_vis.agent_id = resp.username.clone();
                                }
                                sb.bot_grok_avatars.insert(server_chat_id, grok_vis);
                            } else if let Some(ref srv_shape) = resp.avatar_shape {
                                if !srv_shape.eq_ignore_ascii_case("classic") {
                                    let color_str =
                                        resp.avatar_color_id.clone().unwrap_or_else(|| {
                                            resp.avatar_color
                                                .map(|c| format!("#{:06X}", c & 0xFF_FFFF))
                                                .unwrap_or_else(|| "blue".to_string())
                                        });
                                    sb.bot_grok_avatars.insert(
                                        server_chat_id,
                                        BotGrokAvatarVisual {
                                            agent_id: if resp.username.is_empty() {
                                                server_chat_id.to_string()
                                            } else {
                                                resp.username.clone()
                                            },
                                            shape: srv_shape.clone(),
                                            color: color_str,
                                            execution_state: "idle".to_string(),
                                        },
                                    );
                                } else {
                                    sb.bot_grok_avatars.remove(&server_chat_id);
                                }
                            }
                            if let Some(fab_vis) = sb.bot_fabushi_visuals.remove(&local_dialog_id) {
                                sb.bot_fabushi_visuals.insert(server_chat_id, fab_vis);
                            }
                            sb_cx.notify();
                        });
                        if let Some(d) = selected_peer {
                            shell.stage.update(cx, |st, st_cx| {
                                st.set_chat(
                                    server_chat_id,
                                    &d.peer_name,
                                    "online",
                                    &d.avatar_initials,
                                    d.avatar_color,
                                );
                                st_cx.notify();
                            });
                        }
                        shell.reconcile_chat_scoped_toasts(cx);
                        if shell.stage.read(cx).active_chat_id == Some(server_chat_id) {
                            shell.load_historical_messages(server_chat_id, cx);
                        }
                        if is_bot {
                            shell.refresh_miniapps_catalog(None, cx);
                        }
                        cx.notify();
                    } else if let Err(err) = res {
                        // Roll back the optimistic local dialog so non-existent/unverified contacts never appear as fake data.
                        shell.sidebar.update(cx, |sb, sb_cx| {
                            sb.dialogs.retain(|d| d.id != local_dialog_id);
                            sb.bot_ids.remove(&local_dialog_id);
                            sb.bot_grok_avatars.remove(&local_dialog_id);
                            sb.bot_fabushi_visuals.remove(&local_dialog_id);
                            if sb.active_chat_id == Some(local_dialog_id) {
                                sb.active_chat_id = sb.dialogs.first().map(|d| d.id);
                                sb.selection_revision = sb.selection_revision.wrapping_add(1);
                            }
                            sb_cx.notify();
                        });
                        let lang = shell.active_lang_id();
                        let msg = if !is_bot {
                            tr_str(
                                lang,
                                "未找到该注册用户，请核对对方的用户名或手机号",
                                "User not found. Please check the username or phone number.",
                            )
                            .to_string()
                        } else {
                            format!(
                                "{}: {}",
                                tr_str(lang, "添加联系人失败", "Failed to add contact"),
                                err
                            )
                        };
                        shell.show_non_chat_toast(msg, 3200, cx);
                        cx.notify();
                    }
                });
            },
        )
        .detach();
    }

    /// Dispatches `POST /api/v1/chats/create` to materialize a newly created group chat.
    pub fn dispatch_create_group(
        &mut self,
        req: PendingCreateGroupRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let title = req.title.clone();
        let member_ids = req.member_ids.clone();
        let member_ids_for_cache = member_ids.clone();
        let member_usernames = req.member_usernames.clone();
        let about = req.about.clone();
        let about_for_cache = about.clone();
        let lead_user_id = req.lead_user_id;
        let local_dialog_id = req.local_dialog_id;

        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak_shell, app).await {
                    return;
                }
                let res = fence
                    .client
                    .http_client
                    .create_group_with_options_token(
                        &fence.token,
                        &title,
                        member_ids,
                        member_usernames,
                        about,
                        lead_user_id,
                    )
                    .await;
                let _ = weak_shell.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    let lang = shell.active_lang_id().to_string();
                    match res {
                        Ok(resp) if resp.chat_id > 0 => {
                            let server_chat_id = resp.chat_id as u64;
                            let final_title = if resp.title.trim().is_empty() {
                                title.clone()
                            } else {
                                resp.title.trim().to_string()
                            };
                            let resolved_lead_uid = lead_user_id.or_else(|| {
                                member_ids_for_cache.iter().copied().find(|uid| {
                                    shell.miniapps.fabushi_bots.iter().any(|fb| {
                                        fb.bot_user_id > 0 && fb.bot_user_id as u64 == *uid
                                    })
                                })
                            });
                            if let Some(luid) = resolved_lead_uid {
                                shell
                                    .session_sync
                                    .channel_lead_by_chat
                                    .insert(server_chat_id, luid);
                                shell
                                    .bot_browser
                                    .group_orchestrator
                                    .configs
                                    .entry(server_chat_id)
                                    .or_default()
                                    .lead_user_id = Some(luid);
                            }
                            if let Some(instr) = about_for_cache
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                shell
                                    .bot_browser
                                    .group_orchestrator
                                    .configs
                                    .entry(server_chat_id)
                                    .or_default()
                                    .instructions = instr.to_string();
                            }
                            // Pre-seed cached members from selected IDs + local fabushi_bots so
                            // immediate first messages route cleanly before async get_chat_members returns.
                            let mut seeded_members: Vec<
                                gpui_telegram_client::net::http_client::ChatMemberItem,
                            > = Vec::new();
                            for uid in &member_ids_for_cache {
                                if let Some(fb) = shell
                                    .miniapps
                                    .fabushi_bots
                                    .iter()
                                    .find(|b| b.bot_user_id > 0 && b.bot_user_id as u64 == *uid)
                                {
                                    let is_lead = resolved_lead_uid == Some(*uid);
                                    seeded_members.push(
                                        gpui_telegram_client::net::http_client::ChatMemberItem {
                                            user_id: *uid,
                                            role: if is_lead {
                                                "admin".to_string()
                                            } else {
                                                "member".to_string()
                                            },
                                            admin_title: is_lead.then(|| "Lead".to_string()),
                                            username: Some(fb.username.clone()),
                                            first_name: Some(fb.display_name.clone()),
                                            is_bot: true,
                                            agent_id: (!fb.agent_id.trim().is_empty())
                                                .then(|| fb.agent_id.clone()),
                                            avatar_shape: (!fb.avatar_shape.trim().is_empty())
                                                .then(|| fb.avatar_shape.clone()),
                                            avatar_color: (!fb.avatar_color.trim().is_empty())
                                                .then(|| fb.avatar_color.clone()),
                                            ..Default::default()
                                        },
                                    );
                                }
                            }
                            if !seeded_members.is_empty() {
                                shell
                                    .session_sync
                                    .chat_members_by_chat
                                    .insert(server_chat_id, seeded_members);
                            }
                            let mut selected_peer: Option<DialogItemModel> = None;
                            let mut moved_briefs = None;
                            shell.sidebar.update(cx, |sb, sb_cx| {
                                sb.group_chat_ids.remove(&local_dialog_id);
                                sb.group_chat_ids.insert(server_chat_id);
                                if let Some(briefs) =
                                    sb.group_member_briefs.remove(&local_dialog_id)
                                {
                                    moved_briefs = Some(briefs.clone());
                                    sb.group_member_briefs.insert(server_chat_id, briefs);
                                }
                                if let Some(d) =
                                    sb.dialogs.iter_mut().find(|d| d.id == local_dialog_id)
                                {
                                    d.id = server_chat_id;
                                    d.peer_name = final_title.clone();
                                    d.last_message =
                                        tr_str(&lang, "群聊已创建", "Channel created").to_string();
                                    selected_peer = Some(d.clone());
                                } else if let Some(d) =
                                    sb.dialogs.iter_mut().find(|d| d.id == server_chat_id)
                                {
                                    d.peer_name = final_title.clone();
                                    selected_peer = Some(d.clone());
                                } else {
                                    let derived = derive_initials(&final_title);
                                    let initials = if derived.is_empty() {
                                        "G".to_string()
                                    } else {
                                        derived
                                    };
                                    let inserted = DialogItemModel {
                                    id: server_chat_id,
                                    peer_name: final_title.clone(),
                                    avatar_initials: initials,
                                    avatar_color:
                                        crate::views::app_shell::shell_actions::peer_avatar_color(
                                            server_chat_id,
                                        ),
                                    last_message:
                                        tr_str(&lang, "群聊已创建", "Channel created").to_string(),
                                    timestamp: tr_str(&lang, "刚刚", "Just now").to_string(),
                                    unread_count: 0,
                                    is_muted: false,
                                    is_pinned: false,
                                    is_online: false,
                                    typing_indicator: None,
                                    delivery_status:
                                        crate::views::chat_sidebar::DialogDeliveryStatus::Read,
                                    folder: "Groups".to_string(),
                                };
                                    selected_peer = Some(inserted.clone());
                                    sb.dialogs.insert(0, inserted);
                                }
                                sb.active_chat_id = Some(server_chat_id);
                                sb.recompute_folder_badges();
                                sb_cx.notify();
                            });
                            if let Some(d) = selected_peer {
                                shell.stage.update(cx, |st, st_cx| {
                                    st.set_chat(
                                        server_chat_id,
                                        &d.peer_name,
                                        "group",
                                        &d.avatar_initials,
                                        d.avatar_color,
                                    );
                                    st.is_group_chat = true;
                                    if let Some(briefs) = moved_briefs {
                                        st.set_group_member_briefs(briefs);
                                    }
                                    st_cx.notify();
                                });
                            }
                            let _ = shell.client.subscribe_chat(server_chat_id as i64);
                            shell.reconcile_chat_scoped_toasts(cx);
                            shell.sync_selected_chat_inspector_and_stage(server_chat_id, cx);
                            shell.load_historical_messages(server_chat_id, cx);
                            shell.refresh_chats(cx);
                            shell.show_chat_toast(
                                server_chat_id,
                                format!(
                                    "{}: {}",
                                    tr_str(&lang, "已创建群聊", "Created channel"),
                                    final_title
                                ),
                                2400,
                                cx,
                            );
                            cx.notify();
                        }
                        Ok(_) => {
                            shell.sidebar.update(cx, |sb, sb_cx| {
                                sb.dialogs.retain(|d| d.id != local_dialog_id);
                                sb.group_chat_ids.remove(&local_dialog_id);
                                sb.group_member_briefs.remove(&local_dialog_id);
                                if sb.active_chat_id == Some(local_dialog_id) {
                                    sb.active_chat_id = sb.dialogs.first().map(|d| d.id);
                                }
                                sb.recompute_folder_badges();
                                sb_cx.notify();
                            });
                            shell.show_non_chat_toast(
                                tr_str(
                                    &lang,
                                    "创建群聊失败：服务器未返回有效群聊 ID",
                                    "Failed to create channel: invalid server chat ID",
                                )
                                .to_string(),
                                3200,
                                cx,
                            );
                            cx.notify();
                        }
                        Err(err) => {
                            shell.sidebar.update(cx, |sb, sb_cx| {
                                sb.dialogs.retain(|d| d.id != local_dialog_id);
                                sb.group_chat_ids.remove(&local_dialog_id);
                                sb.group_member_briefs.remove(&local_dialog_id);
                                if sb.active_chat_id == Some(local_dialog_id) {
                                    sb.active_chat_id = sb.dialogs.first().map(|d| d.id);
                                }
                                sb.recompute_folder_badges();
                                sb_cx.notify();
                            });
                            shell.show_non_chat_toast(
                                format!(
                                    "{}: {err}",
                                    tr_str(&lang, "创建群聊失败", "Failed to create channel")
                                ),
                                3600,
                                cx,
                            );
                            cx.notify();
                        }
                    }
                });
            },
        )
        .detach();
    }

    /// Dispatches `GET /api/v1/search/messages?q=...&category=...` for categorized sidebar search.
    pub fn dispatch_categorized_search(
        &mut self,
        query: String,
        category: String,
        search_seq: u64,
        cx: &mut Context<Self>,
    ) {
        self.session_sync.last_dispatched_search_seq = search_seq;
        if category.eq_ignore_ascii_case("Apps") {
            let q_opt = (!query.trim().is_empty()).then(|| query.clone());
            self.refresh_miniapps_catalog(q_opt, cx);
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };

        cx.spawn(
            async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak_shell, app).await {
                    return;
                }
                let cat_opt = (!category.trim().is_empty()
                    && !category.eq_ignore_ascii_case("All"))
                .then(|| category.clone());
                let trimmed_q = query.trim();
                let hashtag_opt = trimmed_q
                    .strip_prefix('#')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let search_req = gpui_telegram_client::net::m2_dtos::UnifiedSearchQuery {
                    q: if hashtag_opt.is_some() {
                        String::new()
                    } else {
                        query.clone()
                    },
                    category: cat_opt,
                    hashtag: hashtag_opt,
                    include_public: true,
                    limit: Some(40),
                    ..Default::default()
                };
                let res = fence.client.search_unified_extended(&search_req).await;
                let _ = weak_shell.update(app, |shell, cx| {
                    if !fence.is_valid(shell)
                        || shell.sidebar.read(cx).search_request_seq != search_seq
                    {
                        return;
                    }
                    if let Ok(resp) = res {
                        let mut mapped: Vec<CategorizedSearchResult> = Vec::new();
                        for hit in resp.results {
                            let title = if hit.title.is_empty() {
                                format!("Chat #{}", hit.chat_id)
                            } else {
                                hit.title
                            };
                            let initials = title.chars().take(2).collect::<String>().to_uppercase();
                            let cat = if hit.category.is_empty() {
                                category.clone()
                            } else {
                                hit.category
                            };
                            mapped.push(CategorizedSearchResult {
                                chat_id: hit.chat_id,
                                message_id: hit.message_id,
                                category: cat,
                                title,
                                subtitle: hit.snippet,
                                timestamp: "刚刚".to_string(),
                                avatar_initials: if initials.is_empty() {
                                    "TG".to_string()
                                } else {
                                    initials
                                },
                                avatar_color: hit
                                    .avatar_color
                                    .filter(|&c| c != 0)
                                    .unwrap_or(0x2AABEE),
                                is_bot: hit.is_bot,
                            });
                        }
                        for hit in resp.hits {
                            let cid = u64::try_from(hit.chat_id).unwrap_or(0);
                            let mid = u64::try_from(hit.message_id).unwrap_or(0);
                            if cid == 0
                                || mapped
                                    .iter()
                                    .any(|m| m.chat_id == cid && m.message_id == mid)
                            {
                                continue;
                            }
                            let title = shell
                                .sidebar
                                .read(cx)
                                .dialogs
                                .iter()
                                .find(|d| d.id == cid)
                                .map(|d| d.peer_name.clone())
                                .unwrap_or_else(|| format!("Chat #{cid}"));
                            let initials = derive_initials(&title);
                            let snippet = if !hit.text.trim().is_empty() {
                                hit.text
                            } else {
                                hit.snippet_html
                            };
                            mapped.push(CategorizedSearchResult {
                                chat_id: cid,
                                message_id: mid,
                                category: category.clone(),
                                title,
                                subtitle: snippet,
                                timestamp: "刚刚".to_string(),
                                avatar_initials: if initials.is_empty() {
                                    "TG".to_string()
                                } else {
                                    initials
                                },
                                avatar_color:
                                    crate::views::app_shell::shell_actions::peer_avatar_color(cid),
                                is_bot: false,
                            });
                        }
                        for peer in resp.public_peers {
                            let pid = u64::try_from(peer.peer_id).unwrap_or(0);
                            let title = if !peer.title.trim().is_empty() {
                                peer.title.clone()
                            } else if let Some(ref u) = peer.username {
                                format!("@{u}")
                            } else {
                                format!("Peer #{pid}")
                            };
                            let subtitle = match (peer.username.as_deref(), peer.about.as_deref()) {
                                (Some(u), Some(a)) if !a.trim().is_empty() => format!("@{u} · {a}"),
                                (Some(u), _) => format!("@{u}"),
                                (None, Some(a)) => a.to_string(),
                                (None, None) => peer.kind.clone(),
                            };
                            let initials = derive_initials(&title);
                            let cat = if peer.is_bot {
                                "Bots".to_string()
                            } else if peer.kind.eq_ignore_ascii_case("channel") {
                                "Channels".to_string()
                            } else {
                                "Chats".to_string()
                            };
                            mapped.push(CategorizedSearchResult {
                                chat_id: if peer.kind.eq_ignore_ascii_case("user") {
                                    0
                                } else {
                                    pid
                                },
                                message_id: 0,
                                category: cat,
                                title,
                                subtitle,
                                timestamp: String::new(),
                                avatar_initials: if initials.is_empty() {
                                    "TG".to_string()
                                } else {
                                    initials
                                },
                                avatar_color:
                                    crate::views::app_shell::shell_actions::peer_avatar_color(pid),
                                is_bot: peer.is_bot,
                            });
                        }
                        shell.sidebar.update(cx, |sb, sb_cx| {
                            sb.remote_search_results = mapped;
                            sb_cx.notify();
                        });
                        cx.notify();
                    }
                });
            },
        )
        .detach();
    }

    /// Refreshes the authoritative chat list from `GET /api/v1/chats` and enriches bot/peer metadata.
    pub fn refresh_chats(&mut self, cx: &mut Context<Self>) {
        let (Some(token), Some(uid)) = (
            self.session_sync.session_token.clone(),
            self.session_sync.user_id,
        ) else {
            return;
        };
        if !self.is_authenticated {
            return;
        }
        let Some(call_fence) = self.capture_client_fence() else {
            return;
        };
        self.session_sync.chat_list_request_generation = self
            .session_sync
            .chat_list_request_generation
            .wrapping_add(1);
        self.session_sync.chat_list_in_flight_since = Some(std::time::Instant::now());

        let show_loading_skeleton = {
            let sb = self.sidebar.read(cx);
            sb.dialogs.is_empty() && !sb.has_synced_dialogs
        };
        if show_loading_skeleton {
            self.sidebar.update(cx, |sb, sb_cx| {
                if !sb.is_loading_dialogs {
                    sb.is_loading_dialogs = true;
                    sb_cx.notify();
                }
            });
            self.stage.update(cx, |st, st_cx| {
                if st.active_chat_id.is_none() && !st.is_loading_workspace {
                    st.is_loading_workspace = true;
                    st_cx.notify();
                }
            });
        }

        let fence = SessionRequestFence {
            auth_generation: self.session_sync.auth_generation,
            request_generation: self.session_sync.chat_list_request_generation,
            token,
            user_id: uid,
        };

        cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
            if !call_fence.preflight_ui(&weak_shell, app).await {
                return;
            }
            let (res, rich_res) = futures::join!(
                call_fence.client.http_client.get_chats(&call_fence.token),
                call_fence.client.hermes.list_chats_rich(&call_fence.token),
            );
            let mut rich_chats = rich_res.ok();
            let _ = weak_shell.update(app, |shell, cx| {
                if !call_fence.is_valid(shell) {
                    return;
                }
                if shell.session_sync.chat_list_request_generation == fence.request_generation {
                    shell.session_sync.chat_list_in_flight_since = None;
                }
                if let Some(ref mut rich_list) = rich_chats {
                    shell.apply_bot_avatar_overrides_to_rich_chats(rich_list);
                }
                match res {
                    Ok(mut chats) => {
                        let rich_by_cid: std::collections::HashMap<
                            u64,
                            &gpui_telegram_client::net::hermes_client::HermesRichChatDto,
                        > = rich_chats
                            .as_ref()
                            .map(|list| {
                                list.iter()
                                    .filter(|rc| rc.chat_id > 0)
                                    .map(|rc| (rc.chat_id as u64, rc))
                                    .collect()
                            })
                            .unwrap_or_default();
                        for chat in &mut chats {
                            let rc_opt = rich_by_cid.get(&chat.chat_id).copied();
                            let is_direct_bot = (chat.is_bot.unwrap_or(false)
                                || chat.chat_type == 4
                                || rc_opt.is_some_and(|rc| rc.is_bot))
                                && !chat.is_group.unwrap_or(false)
                                && !matches!(chat.chat_type, 1 | 2 | 3 | 5)
                                && rc_opt.map_or(true, |rc| {
                                    !rc.is_group
                                        && !rc.is_channel
                                        && !matches!(rc.chat_type, 1 | 2 | 3 | 5)
                                });
                            if !is_direct_bot {
                                continue;
                            }
                            let peer_uid = rc_opt
                                .and_then(|rc| rc.peer_user_id)
                                .or_else(|| {
                                    shell
                                        .session_sync
                                        .chat_peer_user_ids
                                        .get(&chat.chat_id)
                                        .copied()
                                })
                                .filter(|&p| p > 0);
                            let fab_name = peer_uid
                                .and_then(|bid| {
                                    shell
                                        .miniapps
                                        .in_flight_bot_avatar_patches
                                        .get(&bid)
                                        .and_then(|p| p.display_name.as_deref())
                                        .or_else(|| {
                                            shell
                                                .miniapps
                                                .fabushi_bots
                                                .iter()
                                                .find(|fb| {
                                                    fb.bot_user_id > 0
                                                        && fb.bot_user_id as u64 == bid
                                                })
                                                .map(|fb| fb.display_name.as_str())
                                        })
                                })
                                .or_else(|| {
                                    shell
                                        .miniapps
                                        .fabushi_bots
                                        .iter()
                                        .find(|fb| fb.companion_chat_id == Some(chat.chat_id as i64))
                                        .map(|fb| fb.display_name.as_str())
                                });
                            if let Some(canonical) = Self::resolve_canonical_bot_chat_title(
                                chat.chat_id,
                                &chat.title,
                                rc_opt.and_then(|rc| rc.peer_display_name.as_deref()),
                                fab_name,
                            ) {
                                chat.title = canonical;
                            }
                        }
                        let applied = shell.sidebar.update(cx, |sb, sb_cx| {
                            let ok = shell.stage.update(sb_cx, |st, st_cx| {
                                let applied = shell.inspector.update(st_cx, |insp, insp_cx| {
                                    let applied = apply_fenced_chat_list_response(
                                        &fence,
                                        shell.is_authenticated,
                                        shell.session_sync.auth_generation,
                                        shell.session_sync.chat_list_request_generation,
                                        shell.session_sync.session_token.as_deref(),
                                        shell.session_sync.user_id,
                                        sb,
                                        st,
                                        insp,
                                        &chats,
                                    );
                                    if applied {
                                        insp_cx.notify();
                                    }
                                    applied
                                });
                                if applied {
                                    st_cx.notify();
                                }
                                applied
                            });
                            if ok {
                                for c in &chats {
                                    if c.is_bot.unwrap_or(false) {
                                        sb.bot_ids.insert(c.chat_id);
                                    }
                                }
                                if let Some(ref rich_list) = rich_chats {
                                    for rc in rich_list {
                                        if rc.chat_id > 0 {
                                            let cid = rc.chat_id as u64;
                                            if rc.is_bot {
                                                sb.bot_ids.insert(cid);
                                                let has_cloud_avatar = rc
                                                    .peer_avatar_shape
                                                    .as_deref()
                                                    .is_some_and(|s| !s.trim().is_empty())
                                                    || rc
                                                        .peer_avatar_color
                                                        .as_deref()
                                                        .is_some_and(|c| !c.trim().is_empty());
                                                if has_cloud_avatar {
                                                    let prev_exec = sb
                                                        .bot_grok_avatars
                                                        .get(&cid)
                                                        .map(|v| v.execution_state.clone())
                                                        .unwrap_or_else(|| "idle".to_string());
                                                    let agent_id = rc
                                                        .peer_agent_id
                                                        .as_deref()
                                                        .map(str::trim)
                                                        .filter(|s| !s.is_empty())
                                                        .map(str::to_string)
                                                        .unwrap_or_else(|| format!("bot-{cid}"));
                                                    let shape = rc
                                                        .peer_avatar_shape
                                                        .clone()
                                                        .unwrap_or_default();
                                                    let color = rc
                                                        .peer_avatar_color
                                                        .clone()
                                                        .unwrap_or_default();
                                                    let color_rgb =
                                                        crate::components::avatar::parse_fabushi_hex_color(&color)
                                                            .unwrap_or(0x3B93F0);
                                                    sb.bot_fabushi_visuals
                                                        .insert(cid, (shape.clone(), color_rgb));
                                                    sb.bot_grok_avatars.insert(
                                                        cid,
                                                        BotGrokAvatarVisual {
                                                            agent_id,
                                                            shape,
                                                            color,
                                                            execution_state: prev_exec,
                                                        },
                                                    );
                                                }
                                            }
                                            if let Some(pid) = rc.peer_user_id.filter(|&u| u > 0) {
                                                sb.peer_user_ids.insert(cid, pid);
                                            }
                                            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == cid) {
                                                d.is_pinned = rc.is_pinned;
                                                d.is_muted = rc.is_muted;
                                            }
                                            if rc.is_archived {
                                                if !sb.archived_ids.contains(&cid) {
                                                    sb.archived_ids.push(cid);
                                                }
                                            } else {
                                                sb.archived_ids.retain(|&x| x != cid);
                                            }
                                            if rc.is_forum {
                                                sb.forum_chat_ids.insert(cid);
                                                sb.forum_topics.entry(cid).or_insert_with(|| {
                                                    crate::views::sidebar::ui::dialogs_topics_view::DialogsTopicsViewUi::new(cid)
                                                });
                                            } else {
                                                sb.forum_chat_ids.remove(&cid);
                                            }
                                        }
                                    }
                                    sb.recompute_folder_badges();
                                }
                                for d in &mut sb.dialogs {
                                    if d.avatar_initials.is_empty() || d.avatar_initials == "?" {
                                        let fixed = derive_initials(&d.peer_name);
                                        if !fixed.is_empty() {
                                            d.avatar_initials = fixed;
                                        }
                                    }
                                }
                                sb_cx.notify();
                            }
                            ok
                        });
                        if applied {
                            shell.client.local_store.replace_cached_dialog_summaries(&chats);
                            if let Some(ref rich_list) = rich_chats {
                                shell.client.local_store.replace_cached_rich_chats(rich_list);
                            }
                            shell.reconcile_chat_scoped_toasts(cx);
                            if let Some(ref rich_list) = rich_chats {
                                for rc in rich_list {
                                    if rc.chat_id > 0 {
                                        let cid = rc.chat_id as u64;
                                        shell.session_sync.rich_chats_by_id.insert(cid, rc.clone());
                                        if let Some(pid) = rc.peer_user_id {
                                            if pid > 0 {
                                                shell.session_sync.chat_peer_user_ids.insert(cid, pid);
                                            }
                                        }
                                        if let Some(lead_uid) = rc.lead_user_id.filter(|&u| u > 0) {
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
                                    }
                                }
                            }
                            if let Some(selected_id) = shell.sidebar.read(cx).active_chat_id {
                                shell.sync_selected_chat_inspector_and_stage(selected_id, cx);
                            } else {
                                let _ = shell.try_apply_pending_restore_active_chat(cx);
                            }
                            shell.sync_floating_counts_to_sidebar(cx);
                            shell.prefetch_top_chat_histories(cx);
                            shell.refresh_miniapps_catalog(None, cx);
                        }
                    }
                    Err(err) => {
                        if fence.matches(
                            shell.is_authenticated,
                            shell.session_sync.auth_generation,
                            shell.session_sync.chat_list_request_generation,
                            shell.session_sync.session_token.as_deref(),
                            shell.session_sync.user_id,
                        ) {
                            shell.sidebar.update(cx, |sb, sb_cx| {
                                if sb.is_loading_dialogs {
                                    sb.is_loading_dialogs = false;
                                    sb_cx.notify();
                                }
                            });
                            shell.stage.update(cx, |st, st_cx| {
                                if st.is_loading_workspace {
                                    st.is_loading_workspace = false;
                                    st_cx.notify();
                                }
                            });
                            shell.show_non_chat_toast(
                                format!(
                                    "{}: {}",
                                    tr_str(
                                        shell.active_lang_id(),
                                        "刷新会话列表失败",
                                        "Failed to refresh chats"
                                    ),
                                    err
                                ),
                                3200,
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Telegram-style background prefetcher: warms the latest messages of the top visible dialogs
    /// into `LocalStore` and `stage.chat_histories` with bounded concurrency so opening recent chats
    /// is instant even after a fresh login.
    pub fn prefetch_top_chat_histories(&mut self, cx: &mut Context<Self>) {
        let Some(call_fence) = self.capture_client_fence() else {
            return;
        };
        let Some(self_uid) = self.session_sync.user_id else {
            return;
        };
        let active_chat_id = self.stage.read(cx).active_chat_id;
        let candidates: Vec<(u64, String, String, u32)> = {
            let sb = self.sidebar.read(cx);
            let st = self.stage.read(cx);
            let mut ordered: Vec<&DialogItemModel> =
                sb.dialogs.iter().filter(|d| d.is_pinned).collect();
            ordered.extend(sb.dialogs.iter().filter(|d| !d.is_pinned));
            ordered
                .into_iter()
                .filter(|d| {
                    Some(d.id) != active_chat_id
                        && !self.session_sync.prefetched_history_chats.contains(&d.id)
                        && !st.loaded_history_chats.contains(&d.id)
                        && st
                            .chat_histories
                            .get(&d.id)
                            .map_or(true, |h| h.iter().all(|m| m.is_local_only()))
                        && self
                            .client
                            .local_store
                            .get_cached_chat_history(d.id)
                            .map_or(true, |snap| snap.messages.is_empty())
                })
                .take(8)
                .map(|d| {
                    (
                        d.id,
                        d.peer_name.clone(),
                        d.avatar_initials.clone(),
                        d.avatar_color,
                    )
                })
                .collect()
        };
        if candidates.is_empty() {
            return;
        }
        for (cid, _, _, _) in &candidates {
            self.session_sync.prefetched_history_chats.insert(*cid);
        }

        cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
            // Yield initial startup bandwidth to active chat & primary panels before warming
            // background dialog histories (matches Telegram Desktop preload cadence).
            app.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            for chunk in candidates.chunks(3) {
                if !call_fence.preflight_ui(&weak_shell, app).await {
                    return;
                }
                let batch_futs = chunk.iter().map(|(cid, peer_name, peer_init, peer_color)| {
                    let fence = call_fence.clone();
                    let cid = *cid;
                    let peer_name = peer_name.clone();
                    let peer_init = peer_init.clone();
                    let peer_color = *peer_color;
                    async move {
                        let (msgs_res, rich_res) = futures::join!(
                            fence.client.get_chat_messages_for_session(
                                &fence.token,
                                fence.client_epoch,
                                cid,
                                Some(50),
                            ),
                            fence.client.hermes_messages_history_rich_with_token(
                                &fence.token,
                                fence.client_epoch,
                                cid as i64,
                                Some(50),
                            ),
                        );
                        (cid, peer_name, peer_init, peer_color, msgs_res.ok(), rich_res.ok())
                    }
                });
                let results = futures::future::join_all(batch_futs).await;
                let keep_going = weak_shell
                    .update(app, |shell, cx| {
                        if !call_fence.is_valid(shell) {
                            return false;
                        }
                        let mut active_updated = false;
                        for (cid, peer_name, peer_init, peer_color, msgs_opt, rich_opt) in results {
                            let Some(msgs) = msgs_opt else {
                                continue;
                            };
                            let rich_slice = rich_opt.as_deref().unwrap_or(&[]);
                            shell
                                .client
                                .local_store
                                .replace_cached_chat_history(cid, &msgs, rich_slice);

                            let still_in_sidebar = shell
                                .sidebar
                                .read(cx)
                                .dialogs
                                .iter()
                                .any(|d| d.id == cid);
                            if !still_in_sidebar {
                                continue;
                            }
                            let (visible_msgs, _) =
                                shell.decrypt_and_filter_historical_messages(cid, msgs, cx);
                            let models = build_cached_history_models(
                                &visible_msgs,
                                rich_slice,
                                self_uid,
                                &peer_name,
                                &peer_init,
                                peer_color,
                            );
                            let raw_locals = shell.client.local_store.get_local_chat_messages(cid);
                            let (persisted_locals, persisted_anchors) =
                                crate::views::app_shell::shell_truth::decode_persisted_local_chat_messages(
                                    &raw_locals,
                                );
                            if !persisted_locals.is_empty() {
                                shell
                                    .bot_browser
                                    .register_hydrated_local_messages(cid, &persisted_locals);
                            }
                            shell.stage.update(cx, |st, st_cx| {
                                for &(mid, anchor_id, created_ms) in &persisted_anchors {
                                    st.local_message_anchors
                                        .entry(mid)
                                        .or_insert((anchor_id, created_ms));
                                }
                                let should_seed = st
                                    .chat_histories
                                    .get(&cid)
                                    .map_or(true, |h| h.iter().all(|m| m.is_local_only()));
                                if st.is_viewing_main_chat(cid) {
                                    if st.messages.iter().all(|m| m.is_local_only()) {
                                        apply_authoritative_chat_history_with_locals(
                                            st,
                                            cid,
                                            models,
                                            &HashSet::new(),
                                            &persisted_locals,
                                        );
                                        st.scroll_to_bottom();
                                        st_cx.notify();
                                        active_updated = true;
                                    }
                                } else if should_seed {
                                    apply_authoritative_chat_history_with_locals(
                                        st,
                                        cid,
                                        models,
                                        &HashSet::new(),
                                        &persisted_locals,
                                    );
                                }
                            });
                        }
                        if active_updated {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    /// Fetches historical messages from the backend for `chat_id` under a session/generation fence.
    pub fn load_historical_messages(&mut self, chat_id: u64, cx: &mut Context<Self>) {
        let (Some(token), Some(uid)) = (
            self.session_sync.session_token.clone(),
            self.session_sync.user_id,
        ) else {
            return;
        };
        if !self.is_authenticated {
            return;
        }
        let Some(call_fence) = self.capture_client_fence() else {
            return;
        };
        self.session_sync.history_request_generation =
            self.session_sync.history_request_generation.wrapping_add(1);
        self.session_sync.history_in_flight_chat = Some((chat_id, std::time::Instant::now()));

        self.stage.update(cx, |st, st_cx| {
            if st.is_viewing_main_chat(chat_id)
                && st.messages.is_empty()
                && !st.loaded_history_chats.contains(&chat_id)
                && !st.show_bot_start_bar
                && !st.is_loading_history
            {
                st.is_loading_history = true;
                st_cx.notify();
            }
        });

        let active_topic_id = self.active_topic_id_for_chat(chat_id);
        let fetch_limit = if self
            .session_sync
            .pending_jump_message
            .is_some_and(|(jc, _)| jc == chat_id)
        {
            Some(200)
        } else {
            Some(50)
        };
        let fence = SessionRequestFence {
            auth_generation: self.session_sync.auth_generation,
            request_generation: self.session_sync.history_request_generation,
            token,
            user_id: uid,
        };

        cx.spawn(async move |weak_shell: WeakEntity<Self>, app: &mut AsyncApp| {
            if !call_fence.preflight_ui(&weak_shell, app).await {
                return;
            }
            let (res, rich_res) = futures::join!(
                call_fence.client.get_chat_messages_in_topic_for_session(
                    &call_fence.token,
                    call_fence.client_epoch,
                    chat_id,
                    fetch_limit,
                    active_topic_id,
                ),
                call_fence.client.hermes_messages_history_rich_with_token(
                    &call_fence.token,
                    call_fence.client_epoch,
                    chat_id as i64,
                    fetch_limit,
                ),
            );
            let rich_msgs = rich_res.ok();
            let _ = weak_shell.update(app, |shell, cx| {
                if !call_fence.is_valid(shell) {
                    return;
                }
                if shell.active_topic_id_for_chat(chat_id) != active_topic_id {
                    return;
                }
                if shell.session_sync.history_request_generation == fence.request_generation {
                    shell.session_sync.history_in_flight_chat = None;
                }
                match res {
                    Ok(msgs) => {
                        shell.client.local_store.replace_cached_chat_history(
                            chat_id,
                            &msgs,
                            rich_msgs.as_deref().unwrap_or(&[]),
                        );
                        let exp_pairs: Vec<(u64, i64)> = msgs
                            .iter()
                            .filter_map(|m| {
                                let mid = m.message_id;
                                let exp = m.expires_at_ms.or_else(|| {
                                    m.ttl_seconds
                                        .filter(|&ttl| ttl > 0)
                                        .and_then(|ttl| {
                                            m.date.map(|d| {
                                                let base_ms = if d < 10_000_000_000 { d * 1000 } else { d };
                                                base_ms.saturating_add(i64::from(ttl) * 1000)
                                            })
                                        })
                                })?;
                                Some((mid, exp))
                            })
                            .collect();
                        let protected_ids: HashSet<u64> = shell
                            .session_sync
                            .in_flight_reactions
                            .iter()
                            .filter_map(|(&(cid, mid), &cnt)| {
                                (cid == chat_id && cnt > 0).then_some(mid)
                            })
                            .collect();
                        let (visible_msgs, _) =
                            shell.decrypt_and_filter_historical_messages(chat_id, msgs, cx);
                        let msgs_for_bg = visible_msgs.clone();
                        let outbox_read_max = shell
                            .client
                            .local_store
                            .read_outbox_max_id(gpui_telegram_core::types::ChatId(chat_id as i64))
                            .and_then(|m| u64::try_from(m.0).ok());
                        let raw_locals = shell.client.local_store.get_local_chat_messages(chat_id);
                        let (persisted_locals, persisted_anchors) =
                            crate::views::app_shell::shell_truth::decode_persisted_local_chat_messages(
                                &raw_locals,
                            );
                        if !persisted_locals.is_empty() {
                            shell
                                .bot_browser
                                .register_hydrated_local_messages(chat_id, &persisted_locals);
                        }
                        let ok = shell.sidebar.update(cx, |sb, sb_cx| {
                            shell.stage.update(sb_cx, |st, st_cx| {
                                for &(mid, anchor_id, created_ms) in &persisted_anchors {
                                    st.local_message_anchors
                                        .entry(mid)
                                        .or_insert((anchor_id, created_ms));
                                }
                                let res = apply_fenced_history_response_preserving_with_locals(
                                    &fence,
                                    shell.is_authenticated,
                                    shell.session_sync.auth_generation,
                                    shell.session_sync.history_request_generation,
                                    shell.session_sync.session_token.as_deref(),
                                    shell.session_sync.user_id,
                                    sb,
                                    st,
                                    chat_id,
                                    visible_msgs,
                                    &protected_ids,
                                    &persisted_locals,
                                );
                                if res {
                                    let viewing_main = st.is_viewing_main_chat(chat_id);
                                    for (mid, exp) in exp_pairs {
                                        st.message_expirations.insert(mid, exp);
                                    }
                                    if let Some(ref rich) = rich_msgs {
                                        if viewing_main {
                                            overlay_rich_message_metadata(&mut st.messages, rich);
                                            st.row_height_cache.mark_dirty();
                                        }
                                        if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                                            overlay_rich_message_metadata(hist, rich);
                                        }
                                    }
                                    if let Some(max_read) = outbox_read_max {
                                        if viewing_main {
                                            for m in &mut st.messages {
                                                if m.is_outgoing()
                                                    && m.id > 0
                                                    && m.delivery_status != crate::views::stage::cards::DeliveryStatus::Sending
                                                    && !st.pending_local_bot_nonces.contains(&m.id)
                                                {
                                                    m.delivery_status = if m.id <= max_read {
                                                        crate::views::stage::cards::DeliveryStatus::Read
                                                    } else {
                                                        crate::views::stage::cards::DeliveryStatus::Sent
                                                    };
                                                }
                                            }
                                        }
                                        let pending_bot_nonces = &st.pending_local_bot_nonces;
                                        if let Some(hist) = st.chat_histories.get_mut(&chat_id) {
                                            for m in hist {
                                                if m.is_outgoing()
                                                    && m.id > 0
                                                    && m.delivery_status != crate::views::stage::cards::DeliveryStatus::Sending
                                                    && !pending_bot_nonces.contains(&m.id)
                                                {
                                                    m.delivery_status = if m.id <= max_read {
                                                        crate::views::stage::cards::DeliveryStatus::Read
                                                    } else {
                                                        crate::views::stage::cards::DeliveryStatus::Sent
                                                    };
                                                }
                                            }
                                        }
                                    }
                                    sb.recompute_folder_badges();
                                    st_cx.notify();
                                } else if st.active_chat_id != Some(chat_id) {
                                    // User switched rapidly to another chat within the same valid session:
                                    // retain the completed fetch in background `chat_histories` for 0ms return
                                    // WITHOUT wiping strictly-local error cards, browser takeover cards, or notices.
                                    if let Some(dlg) = sb.dialogs.iter().find(|d| d.id == chat_id) {
                                        let mut models = build_cached_history_models(
                                            &msgs_for_bg,
                                            rich_msgs.as_deref().unwrap_or(&[]),
                                            fence.user_id,
                                            &dlg.peer_name,
                                            &dlg.avatar_initials,
                                            dlg.avatar_color,
                                        );
                                        if let Some(max_read) = outbox_read_max {
                                            for m in &mut models {
                                                if m.is_outgoing() && m.id > 0 {
                                                    m.delivery_status = if m.id <= max_read {
                                                        crate::views::stage::cards::DeliveryStatus::Read
                                                    } else {
                                                        crate::views::stage::cards::DeliveryStatus::Sent
                                                    };
                                                }
                                            }
                                        }
                                        for hm in &msgs_for_bg {
                                            let mid = hm.message_id;
                                            if mid > 0 {
                                                let meta = crate::views::app_shell::shell_truth::extract_historical_message_meta(hm);
                                                st.message_meta.insert(mid, meta);
                                            }
                                        }
                                        apply_authoritative_chat_history_with_locals(
                                            st,
                                            chat_id,
                                            models,
                                            &protected_ids,
                                            &persisted_locals,
                                        );
                                    }
                                }
                                res
                            })
                        });
                        // Populate via_bot_username from known bot registries for historical inline messages
                        let resolved_via_bots: Vec<(u64, String)> = msgs_for_bg
                            .iter()
                            .filter_map(|hm| {
                                let bid = hm.via_bot_id?;
                                let uname = shell.resolve_bot_username_by_id(bid)?;
                                Some((hm.message_id, uname))
                            })
                            .collect();
                        if !resolved_via_bots.is_empty() {
                            shell.stage.update(cx, |st, st_cx| {
                                for (mid, uname) in resolved_via_bots {
                                    st.message_meta.entry(mid).or_default().via_bot_username =
                                        Some(uname);
                                }
                                st_cx.notify();
                            });
                        }
                        if ok && shell.stage.read(cx).active_chat_id == Some(chat_id) {
                            if let Some(tid) = active_topic_id {
                                let topic_snapshot = shell.stage.read(cx).messages.clone();
                                shell
                                    .session_sync
                                    .topic_histories
                                    .insert((chat_id, tid), topic_snapshot);
                            }
                            if let Some((jump_cid, jump_mid)) = shell.session_sync.pending_jump_message {
                                if jump_cid == chat_id {
                                    shell.session_sync.pending_jump_message = None;
                                    shell.stage.update(cx, |st, st_cx| {
                                        st.jump_to_message(jump_mid);
                                        st_cx.notify();
                                    });
                                }
                            }
                            // Restore newest incoming ReplyKeyboard / ReplyKeyboardRemove / ForceReply from history
                            let is_group = shell
                                .session_sync
                                .rich_chats_by_id
                                .get(&chat_id)
                                .is_some_and(|rc| rc.is_group || rc.chat_type > 0);
                            let peer_title = shell.stage.read(cx).chat_title.clone();
                            let my_uid = shell.session_sync.user_id.unwrap_or(0);
                            let my_uname_lower = shell
                                .session_sync
                                .username
                                .as_deref()
                                .map(|u| format!("@{}", u.trim().trim_start_matches('@').to_ascii_lowercase()));
                            for hm in msgs_for_bg.iter().rev() {
                                let is_out = hm
                                    .is_outgoing
                                    .unwrap_or(my_uid > 0 && hm.sender_id == my_uid);
                                if is_out {
                                    continue;
                                }
                                if let Some(ref rm) = hm.reply_markup {
                                    if matches!(
                                        rm,
                                        gpui_telegram_proto::message::ReplyMarkup::InlineKeyboard(_)
                                    ) {
                                        continue;
                                    }
                                    let mentions_me = my_uname_lower.as_deref().is_some_and(|m| {
                                        m.len() > 1 && hm.text.to_ascii_lowercase().contains(m)
                                    });
                                    let is_targeted = !is_group || mentions_me;
                                    shell.apply_message_reply_markup(
                                        chat_id,
                                        hm.message_id,
                                        &peer_title,
                                        &hm.text,
                                        rm,
                                        is_targeted,
                                        cx,
                                    );
                                    break;
                                }
                            }
                            let (_, media, files, links, voices) =
                                map_stage_media_to_gallery(&shell.stage.read(cx).messages);
                            shell.inspector.update(cx, |insp, insp_cx| {
                                insp.sync_shared_content(media, files, links, voices, Vec::new());
                                insp_cx.notify();
                            });
                            shell.prefetch_uncached_photo_media_in_stage(cx);
                            shell.hydrate_webpage_previews_for_stage(chat_id, cx);
                        }
                    }
                    Err(err) => {
                        if fence.matches(
                            shell.is_authenticated,
                            shell.session_sync.auth_generation,
                            shell.session_sync.history_request_generation,
                            shell.session_sync.session_token.as_deref(),
                            shell.session_sync.user_id,
                        ) {
                            shell.stage.update(cx, |st, st_cx| {
                                if st.active_chat_id == Some(chat_id) && st.is_loading_history {
                                    st.is_loading_history = false;
                                    st_cx.notify();
                                }
                            });
                            if shell.active_panel == ActiveWorkspacePanel::Chats
                                && !(shell.theme_state.palette.is_apple_style()
                                    && shell.sidebar.read(cx).is_plus_menu_open)
                                && shell.stage.read(cx).active_chat_id == Some(chat_id)
                            {
                                shell.show_chat_toast(
                                    chat_id,
                                    format!(
                                        "{}: {}",
                                        tr_str(
                                            shell.active_lang_id(),
                                            "加载聊天记录失败",
                                            "Failed to load history"
                                        ),
                                        err
                                    ),
                                    3200,
                                    cx,
                                );
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn append_outgoing_attachment(&mut self, kind: &str, cx: &mut Context<Self>) {
        let lang = self.active_lang_id();
        match kind {
            "poll" => {
                self.open_modal_dialog(
                    tr_str(lang, "创建投票", "Create Poll"),
                    ModalDialogKind::CreatePoll,
                    420.0,
                    480.0,
                    cx,
                );
            }
            "voice" => {
                let start = !self.rtc_talk.voice_recorder.is_recording();
                self.toggle_voice_recording(start, cx);
            }
            "photo" | "video" | "file" => {
                self.show_toast(
                    tr_str(
                        lang,
                        "请将文件拖拽至聊天窗口上传发送",
                        "Drop a local file into the chat window to upload and send",
                    ),
                    2600,
                    cx,
                );
            }
            "location" => {
                self.show_toast(
                    tr_str(
                        lang,
                        "位置共享需要选择真实位置后发送",
                        "Location sharing requires selecting a location",
                    ),
                    2600,
                    cx,
                );
            }
            _ => {}
        }
    }

    /// Downloads any remote `Photo` messages whose `url` is an uncached `file_id` into
    /// `temp_dir/fabushi_media_cache` via authenticated `download_media_range_with_token`,
    /// registers them in `LOCAL_MEDIA_PATH_CACHE`, and refreshes `ConversationStage`.
    pub fn prefetch_uncached_photo_media_in_stage(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated {
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let mut missing_ids: Vec<String> = Vec::new();
        {
            let st = self.stage.read(cx);
            for msg in st.messages.iter().rev() {
                if let MessageContent::Media {
                    media_type: crate::views::stage::cards::models::MediaType::Photo,
                    url,
                    ..
                } = &msg.content
                {
                    let trimmed = url.trim();
                    if trimmed.is_empty()
                        || trimmed.starts_with("http://")
                        || trimmed.starts_with("https://")
                        || trimmed.starts_with("file://")
                        || std::path::Path::new(trimmed).is_file()
                        || crate::views::stage::rich_meta::lookup_local_media_path(trimmed)
                            .is_some()
                    {
                        continue;
                    }
                    if !missing_ids.iter().any(|existing| existing == trimmed) {
                        missing_ids.push(trimmed.to_string());
                        if missing_ids.len() >= 8 {
                            break;
                        }
                    }
                }
            }
        }
        if missing_ids.is_empty() {
            return;
        }

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut any_cached = false;
            for file_id in missing_ids {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let dl_client = fence.client.clone();
                let exp_epoch = fence.client_epoch;
                let exp_tok = fence.token.clone();
                let fid = file_id.clone();
                let cached_path = fence
                    .client
                    .runtime()
                    .spawn(async move {
                        let cache_dir = std::env::temp_dir().join("fabushi_media_cache");
                        let _ = tokio::fs::create_dir_all(&cache_dir).await;
                        let safe_name: String = fid
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                                    c
                                } else {
                                    '_'
                                }
                            })
                            .collect();
                        let (status, bytes, ctype) = dl_client
                            .download_media_range_with_token(&exp_tok, exp_epoch, &fid, 0, None)
                            .await
                            .ok()?;
                        if !(200..300).contains(&status) || bytes.is_empty() {
                            return None;
                        }
                        let ext = match ctype.as_deref().unwrap_or("").to_ascii_lowercase().as_str()
                        {
                            s if s.contains("png") => "png",
                            s if s.contains("webp") => "webp",
                            s if s.contains("gif") => "gif",
                            s if s.contains("jpeg") || s.contains("jpg") => "jpg",
                            _ => "png",
                        };
                        let dest = cache_dir.join(format!("{safe_name}.{ext}"));
                        tokio::fs::write(&dest, &bytes).await.ok()?;
                        Some(dest)
                    })
                    .await
                    .ok()
                    .flatten();
                if let Some(dest) = cached_path {
                    crate::views::stage::rich_meta::register_local_media_path(&file_id, dest);
                    any_cached = true;
                }
            }
            if any_cached {
                let _ = weak.update(app, |shell, cx| {
                    if fence.is_valid(shell) {
                        shell.stage.update(cx, |_, st_cx| st_cx.notify());
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
}
