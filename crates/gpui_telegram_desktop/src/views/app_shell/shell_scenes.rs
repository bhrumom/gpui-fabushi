//! `AppShell` orchestration for the Douyin-style Code Scenes workspace (`ScenesWorkspace`).
//!
//! Handles lazy creation, panel navigation, async server feed/like/bookmark/comment/publish
//! synchronization, dynamic HTML bundle hydration, chat sharing, and native WebView occlusion.

use std::sync::Arc;

use fabushi_harness::scenes::DynamicSceneRegistration;
use gpui::{AppContext, AsyncApp, Context, Entity, WeakEntity};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneFeedTab, CreateCodeSceneRequest, ScenesListQuery,
};

use crate::i18n::tr_str;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::apple_sidebar::AppleSidebarSection;
use crate::views::browser::workspace::resolve_browser_tokio_handle;
use crate::views::nav_rail::NavDestination;
use crate::views::scenes::{ScenesWorkspace, ScenesWorkspaceEvent};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

impl AppShell {
    /// Lazily initializes `ScenesWorkspace` and wires all event subscriptions.
    pub fn ensure_scenes_workspace(&mut self, cx: &mut Context<Self>) -> Entity<ScenesWorkspace> {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let is_auth = self.is_authenticated;

        if let Some(existing) = self.scenes_workspace.clone() {
            existing.update(cx, |w, wcx| {
                w.set_authenticated(is_auth);
                if w.palette != pal {
                    w.set_palette(pal, wcx);
                }
                if w.language_id != lang {
                    w.set_language(lang, wcx);
                }
            });
            return existing;
        }

        let tokio_handle = Some(resolve_browser_tokio_handle(None));
        let cef_host = if cfg!(not(target_os = "macos")) {
            Some(self.ensure_cef_host())
        } else {
            None
        };
        let created = cx.new(|wcx| {
            let mut w = ScenesWorkspace::new(pal, lang, tokio_handle, cef_host, wcx);
            w.set_authenticated(is_auth);
            w
        });

        cx.subscribe(&created, |this, _, event, cx| {
            this.handle_scenes_workspace_event(event.clone(), cx);
        })
        .detach();

        self.scenes_workspace = Some(created.clone());
        created
    }

    /// Opens the Douyin-style Code Scenes workspace (`ActiveWorkspacePanel::Scenes`),
    /// immediately presenting *The Pilot* and hydrating the latest server feed.
    pub fn open_scenes_workspace(&mut self, cx: &mut Context<Self>) {
        self.leave_workspace_modal_panel_for_hub(cx);
        self.dismiss_transient_popovers_for_hub(cx);
        self.leave_community_panel_if_active(cx);

        let sw = self.ensure_scenes_workspace(cx);
        self.active_panel = ActiveWorkspacePanel::Scenes;
        self.last_handled_nav_dest = Some(NavDestination::Scenes);
        self.sync_nav_rail_destination_silent(NavDestination::Scenes, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.active_section = AppleSidebarSection::Scenes;
            sb.highlight_active_section = true;
            sb.settings_active = false;
            scx.notify();
        });

        let active_tab = sw.read(cx).state.active_tab;
        sw.update(cx, |w, wcx| {
            w.on_panel_shown(wcx);
        });
        self.refresh_scenes_feed_from_server(active_tab, cx);
        self.persist_workspace_tab_session_now(cx);
        cx.notify();
    }

    /// Hides the native WebView / CEF surface inside `ScenesWorkspace` when navigating away.
    pub fn leave_scenes_panel_if_active(&mut self, cx: &mut Context<Self>) {
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| {
                w.blur_text_input(wcx);
                w.hide_native_surfaces(wcx);
            });
        }
    }

    fn handle_scenes_workspace_event(
        &mut self,
        event: ScenesWorkspaceEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ScenesWorkspaceEvent::RefreshFeed { tab } => {
                self.refresh_scenes_feed_from_server(tab, cx);
            }
            ScenesWorkspaceEvent::ToggleLike { scene_id } => {
                self.sync_scene_like_to_server(scene_id, cx);
            }
            ScenesWorkspaceEvent::ToggleBookmark { scene_id } => {
                self.sync_scene_bookmark_to_server(scene_id, cx);
            }
            ScenesWorkspaceEvent::RecordView { scene_id } => {
                self.sync_scene_view_to_server(scene_id, cx);
            }
            ScenesWorkspaceEvent::LoadComments { scene_id } => {
                self.fetch_scene_comments_from_server(scene_id, cx);
            }
            ScenesWorkspaceEvent::SubmitComment { scene_id, body } => {
                self.submit_scene_comment_to_server(scene_id, body, cx);
            }
            ScenesWorkspaceEvent::PublishScene(req) => {
                self.publish_code_scene_to_server(req, cx);
            }
            ScenesWorkspaceEvent::FetchSceneBundle {
                scene_id,
                slug,
                title,
                video_url,
                cover_image_url,
            } => {
                self.fetch_dynamic_scene_bundle_from_server(
                    scene_id,
                    slug,
                    title,
                    video_url,
                    cover_image_url,
                    cx,
                );
            }
            ScenesWorkspaceEvent::ShareSceneToChat {
                title,
                summary,
                url,
            } => {
                let share_text = match url {
                    Some(u) => format!("🎬 Fabushi 视界代码场景 · {title}\n{summary}\n{u}"),
                    None => format!("🎬 Fabushi 视界代码场景 · {title}\n{summary}"),
                };
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(share_text));
                let lang = self.active_lang_id().to_string();
                self.show_toast(
                    tr_str(&lang, "已复制场景分享卡片内容", "Scene share text copied").to_string(),
                    2800,
                    cx,
                );
            }
            ScenesWorkspaceEvent::OpenExternalUrl(url) => {
                let _ = open_external_url_in_system_browser(&url);
            }
            ScenesWorkspaceEvent::RequireAuth {
                zh_reason,
                en_reason,
            } => {
                let _ = self.require_auth_or_prompt_login(zh_reason, en_reason, cx);
            }
            ScenesWorkspaceEvent::ReportScene { scene_id, title } => {
                self.open_content_report_modal(
                    gpui_telegram_proto::moderation_contracts::ModerationContentDomain::CodeScene,
                    scene_id,
                    title,
                    cx,
                );
            }
        }
    }

    pub fn refresh_scenes_feed_from_server(
        &mut self,
        tab: CodeSceneFeedTab,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let query = ScenesListQuery {
            tab: Some(tab.as_str().to_string()),
            limit: Some(50),
            ..Default::default()
        };
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .list_scenes(token.as_deref(), &query)
                        .await
                })
                .await;
            if let Ok(Ok(resp)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.apply_server_scenes(resp.scenes, wcx);
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn sync_scene_like_to_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            return;
        };
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { client.scenes().toggle_like(&token, &scene_id).await })
                .await;
            if let Ok(Ok(eng)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.apply_server_engagement(&eng, wcx));
                    }
                });
            }
        })
        .detach();
    }

    fn sync_scene_bookmark_to_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            return;
        };
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { client.scenes().toggle_bookmark(&token, &scene_id).await })
                .await;
            if let Ok(Ok(eng)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.apply_server_engagement(&eng, wcx));
                    }
                });
            }
        })
        .detach();
    }

    fn sync_scene_view_to_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .record_view(token.as_deref(), &scene_id)
                        .await
                })
                .await;
            if let Ok(Ok(eng)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.apply_server_engagement(&eng, wcx));
                    }
                });
            }
        })
        .detach();
    }

    fn fetch_scene_comments_from_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .list_comments(token.as_deref(), &scene_id)
                        .await
                })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    let comments = res
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|r| r.comments)
                        .unwrap_or_default();
                    sw.update(cx, |w, wcx| w.apply_server_comments(comments, wcx));
                }
            });
        })
        .detach();
    }

    fn submit_scene_comment_to_server(
        &mut self,
        scene_id: String,
        body: String,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            return;
        };
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .create_comment(&token, &scene_id, &body)
                        .await
                })
                .await;
            if let Ok(Ok(resp)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_comment_created(resp.comment, resp.comments_count, wcx);
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn publish_code_scene_to_server(
        &mut self,
        req: CreateCodeSceneRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            let _ = self.require_auth_or_prompt_login(
                "登录后即可上架自定义代码场景",
                "Sign in to publish custom code scenes",
                cx,
            );
            return;
        };
        let html_for_local = req.html_bundle.clone();
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { client.scenes().publish_scene(&token, &req).await })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    match res {
                        Ok(Ok(resp)) => {
                            let lang = shell.active_lang_id().to_string();
                            sw.update(cx, |w, wcx| {
                                w.on_scene_published(resp.scene, html_for_local, wcx);
                            });
                            shell.show_toast(
                                tr_str(&lang, "代码场景已成功上架到视界", "Code scene published to Feed")
                                    .to_string(),
                                2800,
                                cx,
                            );
                        }
                        Ok(Err(err)) => {
                            sw.update(cx, |w, wcx| w.on_publish_failed(err.to_string(), wcx));
                        }
                        Err(join_err) => {
                            sw.update(cx, |w, wcx| w.on_publish_failed(join_err.to_string(), wcx));
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn fetch_dynamic_scene_bundle_from_server(
        &mut self,
        scene_id: String,
        slug: String,
        title: String,
        video_url: Option<String>,
        cover_image_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);
        let sid_req = scene_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .get_scene_html_bundle(token.as_deref(), &sid_req)
                        .await
                })
                .await;
            if let Ok(Ok(html_bundle)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.register_dynamic_bundle(
                                &scene_id,
                                DynamicSceneRegistration {
                                    slug,
                                    title,
                                    html_bundle,
                                    video_url,
                                    cover_image_url,
                                },
                                wcx,
                            );
                        });
                    }
                });
            }
        })
        .detach();
    }
}
