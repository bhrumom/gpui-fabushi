//! Thin R3-compliant `AppShell` compatibility routing & `BrowserWorkspaceEvent` handler.
//!
//! Legacy parallel Orca desktop workspaces have been consolidated into the unified Fabushi
//! Chats & Workspace surface coordinated through [`crate::views::app_shell::FabushiLocalHarness`].

use gpui::{App, Context};

use crate::views::browser::{BrowserWorkspaceEvent, DesignHandoffTarget};
use crate::views::nav_rail::NavDestination;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

impl AppShell {
    /// Returns `false` now that all security approvals route through the unified Fabushi harness.
    pub fn has_active_orca_security_modal(&self, _cx: &App) -> bool {
        false
    }

    /// Routes legacy Agents navigation to the unified Fabushi Chats workspace.
    pub fn open_orca_bots_workspace(&mut self, cx: &mut Context<Self>) {
        self.route_legacy_workspace_to_unified_chats(cx);
    }

    /// Routes legacy Workspace navigation to the unified Fabushi Chats workspace.
    pub fn open_orca_ide_workspace(&mut self, cx: &mut Context<Self>) {
        self.route_legacy_workspace_to_unified_chats(cx);
    }

    /// Routes legacy jump palette toggles to the unified Fabushi command/search surface.
    pub fn toggle_scoped_jump_palette(&mut self, cx: &mut Context<Self>) {
        self.open_global_search_palette(None, cx);
    }

    /// Closes any legacy jump palette (no-op in unified Fabushi shell).
    pub fn close_scoped_jump_palette(&mut self, _cx: &mut Context<Self>) {}

    /// Routes legacy chat/terminal flip shortcut to the unified Fabushi Chats workspace.
    pub fn flip_chat_terminal_session(&mut self, cx: &mut Context<Self>) {
        self.route_legacy_workspace_to_unified_chats(cx);
    }

    fn route_legacy_workspace_to_unified_chats(&mut self, cx: &mut Context<Self>) {
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.cleanup_settings_panel_if_active(cx);
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        cx.notify();
    }

    fn inject_prompt_into_active_chat_composer(
        &mut self,
        prompt_markdown: String,
        cropped_png: Option<(Vec<u8>, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        let attachment_path = cropped_png.and_then(|(bytes, sha_opt)| {
            if bytes.is_empty() {
                return None;
            }
            let prefix = sha_opt
                .as_deref()
                .map(|s| {
                    s.chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .take(12)
                        .collect::<String>()
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{}", chrono::Utc::now().timestamp_millis()));
            let path = std::env::temp_dir().join(format!("fabushi-design-{prefix}.png"));
            std::fs::write(&path, &bytes).ok()?;
            Some(path)
        });

        self.composer.update(cx, |c, ccx| {
            if let Some(path) = attachment_path
                && !c.editor.attachments.contains(&path)
            {
                c.editor.attachments.push(path);
            }
            if c.text().trim().is_empty() {
                c.set_text(prompt_markdown);
            } else {
                c.ime_machine.insert_text(&format!("\n\n{prompt_markdown}"));
            }
            c.sync_autocomplete();
            ccx.notify();
        });
        self.activate_nav_destination(NavDestination::Chats, cx);
        self.set_composer_focused(true, cx);
        self.show_toast("Design capture added to chat composer", 3000, cx);
    }

    /// Handles events emitted by [`crate::views::browser::BrowserWorkspace`].
    pub fn handle_browser_workspace_event(
        &mut self,
        ev: &BrowserWorkspaceEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            BrowserWorkspaceEvent::SendDesignCaptureToChat { target, handoff } => match target {
                DesignHandoffTarget::BrowserCopilot => {
                    self.show_non_chat_toast(
                        "Design capture loaded into Browser Copilot",
                        2600,
                        cx,
                    );
                }
                DesignHandoffTarget::OrcaBot { .. } | DesignHandoffTarget::ActiveChat => {
                    let png = handoff
                        .cropped_png_bytes
                        .clone()
                        .map(|bytes| (bytes, handoff.screenshot_sha256.clone()));
                    self.inject_prompt_into_active_chat_composer(
                        handoff.prompt_markdown.clone(),
                        png,
                        cx,
                    );
                }
            },
            BrowserWorkspaceEvent::BackToChat {
                open_browser_side_panel,
            } => {
                self.return_from_browser_to_chat(*open_browser_side_panel, cx);
            }
            BrowserWorkspaceEvent::SendDockMessage {
                text,
                agent_context,
            } => {
                let trimmed = text.trim().to_string();
                if !trimmed.is_empty() {
                    self.append_outgoing_text_with_agent_context(
                        trimmed,
                        agent_context.clone(),
                        cx,
                    );
                    self.sync_browser_dock_context(cx);
                }
            }
            BrowserWorkspaceEvent::StopActiveTurn => {
                if let Some(ref bw) = self.browser_workspace {
                    bw.update(cx, |w, wcx| {
                        w.user_cancel_ai(wcx);
                        w.dock.working = false;
                        wcx.notify();
                    });
                }
                self.stage.update(cx, |st, scx| {
                    st.bot_activity_state.clear();
                    scx.notify();
                });
                let is_zh = self.active_lang_id().starts_with("zh");
                self.show_non_chat_toast(
                    if is_zh {
                        "已停止当前助手任务"
                    } else {
                        "Stopped active agent turn"
                    },
                    2000,
                    cx,
                );
            }
            BrowserWorkspaceEvent::SendTeachMessage { text } => {
                let trimmed = text.trim().to_string();
                if !trimmed.is_empty() {
                    self.return_from_browser_to_chat(false, cx);
                    self.append_outgoing_text(trimmed, cx);
                }
            }
            BrowserWorkspaceEvent::TabsUpdated => {
                self.claim_new_side_browser_tab_if_unowned(cx);
                self.sync_side_browser_pane_from_workspace(cx);
                self.persist_workspace_tab_session_now(cx);
                cx.notify();
            }
            BrowserWorkspaceEvent::OpenBrowserSettings => {
                self.navigate_settings_to(
                    crate::views::settings::settings_type::SettingsSectionType::Browser,
                    cx,
                );
                self.refresh_browser_settings_async(cx);
            }
            BrowserWorkspaceEvent::DownloadUpdated(file) => {
                use crate::views::drawer::downloads_manager::{
                    ManagedTransferItem, ManagedTransferStatus, TransferDirection,
                };
                let status = match file.state {
                    bot_browser::engine::DownloadState::Pending => ManagedTransferStatus::Active,
                    bot_browser::engine::DownloadState::Completed => {
                        ManagedTransferStatus::Completed
                    }
                    bot_browser::engine::DownloadState::Failed => {
                        if file.error.as_deref() == Some("canceled") {
                            ManagedTransferStatus::Cancelled
                        } else {
                            ManagedTransferStatus::Failed
                        }
                    }
                };
                let total_bytes = file.total_bytes.unwrap_or(
                    if file.state == bot_browser::engine::DownloadState::Completed {
                        file.bytes
                    } else {
                        0
                    },
                );
                let local_path =
                    (!file.path.trim().is_empty()).then(|| std::path::PathBuf::from(&file.path));
                self.downloads_manager.update(cx, |dm, dcx| {
                    dm.upsert_transfer(ManagedTransferItem {
                        transfer_id: format!("browser:{}", file.id),
                        direction: TransferDirection::Download,
                        file_id: file.source_url.clone().unwrap_or_else(|| file.id.clone()),
                        file_name: file.name.clone(),
                        mime_type: if file.mime.trim().is_empty() {
                            "application/octet-stream".to_string()
                        } else {
                            file.mime.clone()
                        },
                        transferred_bytes: file.bytes,
                        total_bytes,
                        speed_bytes_per_sec: 0,
                        status,
                        local_path,
                        chat_id: None,
                        message_id: None,
                        error: file.error.clone(),
                        updated_at_ms: chrono::Utc::now().timestamp_millis(),
                    });
                    dcx.notify();
                });
                cx.notify();
            }
            BrowserWorkspaceEvent::SwitchToNativeWkWebView { url: _ } => {
                #[cfg(target_os = "macos")]
                {
                    let in_side_panel = self.active_panel == ActiveWorkspacePanel::Chats
                        && self.is_side_panel_browser_visible();
                    if !in_side_panel && self.active_panel != ActiveWorkspacePanel::Browser {
                        self.open_browser_workspace(cx);
                    } else {
                        self.sync_side_browser_pane_from_workspace(cx);
                        cx.notify();
                    }
                }
            }
            BrowserWorkspaceEvent::OpenDownloadsManager => {
                self.downloads_manager.update(cx, |dm, dcx| {
                    dm.is_open = true;
                    dcx.notify();
                });
                cx.notify();
            }
            BrowserWorkspaceEvent::TakeoverResumed {
                session_id,
                had_active_waiter,
            } => {
                self.complete_browser_takeover_and_resume(
                    None,
                    session_id.clone(),
                    Some(*had_active_waiter),
                    cx,
                );
            }
            BrowserWorkspaceEvent::BrowserDataMutated { kind } => {
                self.schedule_debounced_browser_sync(*kind, cx);
            }
            BrowserWorkspaceEvent::FingerprintProfileDeleted { profile_id } => {
                self.push_deleted_fingerprint_profile_tombstones(profile_id.clone(), cx);
                self.sync_browser_settings_view(cx);
            }
            BrowserWorkspaceEvent::OpenSyncSettings => {
                self.navigate_settings_to(
                    crate::views::settings::settings_type::SettingsSectionType::Browser,
                    cx,
                );
                self.refresh_browser_settings_async(cx);
            }
            BrowserWorkspaceEvent::StatusToast { zh, en } => {
                self.enqueue_localized_toast(zh, en, 1600, cx);
                cx.notify();
            }
        }
    }
}
