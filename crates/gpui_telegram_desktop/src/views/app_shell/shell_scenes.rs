//! AppShell lifecycle, server synchronization, and Moments bridge handlers for the unified
//! Douyin-style Immersive Browse Stage & Code Scenes (`ScenesWorkspace`).

use std::sync::Arc;

use fabushi_harness::scenes::DynamicSceneRegistration;
use gpui::*;
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneFeedTab, CreateCodeSceneRequest, ScenesListQuery,
};

use crate::i18n::tr_str;
use crate::views::apple_sidebar::AppleSidebarSection;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::browser::workspace::resolve_browser_tokio_handle;
use crate::views::nav_rail::NavDestination;
use crate::views::scenes::{
    ImmersiveItemPayload, ScenesWorkspace, ScenesWorkspaceEvent,
};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

impl AppShell {
    /// Lazily constructs and subscribes the singleton [`ScenesWorkspace`] entity.
    pub fn ensure_scenes_workspace(&mut self, cx: &mut Context<Self>) -> Entity<ScenesWorkspace> {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let is_authed = self.is_authenticated;

        if let Some(existing) = self.scenes_workspace.clone() {
            existing.update(cx, |w, wcx| {
                w.set_authenticated(is_authed);
                if w.palette != pal {
                    w.set_palette(pal, wcx);
                }
                if w.language_id != lang {
                    w.set_language(lang, wcx);
                }
            });
            return existing;
        }

        let cef_host = if cfg!(not(target_os = "macos")) {
            Some(self.ensure_cef_host())
        } else {
            None
        };

        let created = cx.new(|wcx| {
            let mut ws = ScenesWorkspace::new(pal, lang, cef_host, wcx);
            ws.set_authenticated(is_authed);
            ws
        });

        cx.subscribe(&created, |this, _entity, event: &ScenesWorkspaceEvent, cx| {
            this.handle_scenes_workspace_event(event.clone(), cx);
        })
        .detach();
        self.scenes_workspace = Some(created.clone());
        created
    }

    /// Opens the full-screen Douyin-style Immersive Browse Stage inside Moments (keeping the
    /// left navigation rail highlighted on `Community` / "动态").
    pub fn open_scenes_workspace(&mut self, cx: &mut Context<Self>) {
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.cleanup_settings_panel_if_active(cx);

        let sw = self.ensure_scenes_workspace(cx);
        self.active_panel = ActiveWorkspacePanel::Scenes;
        self.sync_nav_rail_destination_silent(NavDestination::Community, cx);
        self.apple_sidebar.update(cx, |sb, sbx| {
            sb.set_highlighted_destination(Some(AppleSidebarSection::Community));
            sbx.notify();
        });
        self.push_moments_items_to_scenes_workspace(cx);
        let active_tab = sw.read(cx).state.active_tab;
        let is_authed = self.is_authenticated;
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        sw.update(cx, |w, wcx| {
            w.set_authenticated(is_authed);
            w.set_palette(pal, wcx);
            w.set_language(lang, wcx);
            w.on_panel_shown(wcx);
        });
        self.refresh_scenes_feed_from_server(active_tab, cx);
        cx.notify();
    }

    /// Hides and media-suspends the Scenes native WebView when navigating away.
    pub fn leave_scenes_panel_if_active(&mut self, cx: &mut Context<Self>) {
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| {
                w.hide_native_surfaces(wcx);
            });
        }
    }

    /// Convenience alias used by Moments `代码场景` tab refresh actions.
    pub fn refresh_scenes_from_server(&mut self, cx: &mut Context<Self>) {
        self.refresh_scenes_feed_from_server(CodeSceneFeedTab::ForYou, cx);
    }

    fn handle_scenes_workspace_event(
        &mut self,
        event: ScenesWorkspaceEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ScenesWorkspaceEvent::CloseToMoments => {
                self.exit_immersive_browse_to_moments(cx);
            }
            ScenesWorkspaceEvent::RefreshFeed { tab } => {
                self.refresh_scenes_feed_from_server(tab, cx);
            }
            ScenesWorkspaceEvent::ToggleLike { item_id, payload } => match payload {
                ImmersiveItemPayload::CodeScene(_) => {
                    self.sync_scene_like_to_server(item_id, cx);
                }
                ImmersiveItemPayload::MomentPost { post_id, .. } => {
                    self.toggle_moment_like_from_immersive(post_id, cx);
                }
                ImmersiveItemPayload::Book { creation_id, .. } => {
                    self.toggle_book_favorite_from_immersive(creation_id, cx);
                }
                ImmersiveItemPayload::Game { .. } => {}
            },
            ScenesWorkspaceEvent::ToggleBookmark { item_id, payload } => match payload {
                ImmersiveItemPayload::CodeScene(_) => {
                    self.sync_scene_bookmark_to_server(item_id, cx);
                }
                ImmersiveItemPayload::MomentPost { post_id, .. } => {
                    self.toggle_moment_bookmark_from_immersive(post_id, cx);
                }
                ImmersiveItemPayload::Book { creation_id, .. } => {
                    self.toggle_book_favorite_from_immersive(creation_id, cx);
                }
                ImmersiveItemPayload::Game { .. } => {}
            },
            ScenesWorkspaceEvent::RecordView { scene_id } => {
                self.sync_scene_view_to_server(scene_id, cx);
            }
            ScenesWorkspaceEvent::LoadComments { scene_id } => {
                self.load_scene_comments_from_server(scene_id, cx);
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
                self.fetch_scene_bundle_from_server(
                    scene_id,
                    slug,
                    title,
                    video_url,
                    cover_image_url,
                    cx,
                );
            }
            ScenesWorkspaceEvent::OpenBotChat {
                actor_id,
                bot_id,
                display_name,
            } => {
                self.open_bot_or_actor_chat_from_immersive(actor_id, bot_id, display_name, cx);
            }
            ScenesWorkspaceEvent::OpenBook { creation_id } => {
                self.leave_scenes_panel_if_active(cx);
                self.open_book_from_immersive(creation_id, cx);
            }
            ScenesWorkspaceEvent::LaunchGame { game_id } => {
                self.leave_scenes_panel_if_active(cx);
                self.launch_game_from_immersive(game_id, cx);
            }
            ScenesWorkspaceEvent::ShareItemToChat {
                item_id,
                title,
                summary,
                url,
            } => {
                let share_text = match url {
                    Some(u) if !u.trim().is_empty() => format!("{title}\n{summary}\n{u}"),
                    _ => format!("{title}\n{summary}"),
                };
                self.share_immersive_item_to_chat(item_id, share_text, cx);
            }
            ScenesWorkspaceEvent::ReportItem {
                domain,
                target_id,
                title,
            } => {
                self.open_content_report_modal(domain, target_id, title, cx);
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
        }
    }

    pub fn refresh_scenes_feed_from_server(
        &mut self,
        tab: CodeSceneFeedTab,
        cx: &mut Context<Self>,
    ) {
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| {
                w.state.feed_loading = true;
                wcx.notify();
            });
            self.sync_scenes_to_community_workspace(sw.read(cx).current_code_scenes(), true, cx);
        } else {
            self.sync_scenes_to_community_workspace(Vec::new(), true, cx);
        }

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
                .spawn(async move { client.scenes().list_scenes(token.as_deref(), &query).await })
                .await;
            let _ = weak.update(app, |shell, cx| match res {
                Ok(Ok(resp)) => {
                    let scenes = resp.scenes;
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.apply_server_scenes(scenes.clone(), wcx);
                        });
                    }
                    shell.sync_scenes_to_community_workspace(scenes, false, cx);
                }
                _ => {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.state.feed_loading = false;
                            wcx.notify();
                        });
                        let cur = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(cur, false, cx);
                    } else {
                        shell.sync_scenes_to_community_workspace(Vec::new(), false, cx);
                    }
                }
            });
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
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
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
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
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
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn load_scene_comments_from_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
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
            let _ = self.require_auth_or_prompt_login(
                "登录后即可发表场景评论",
                "Sign in to post a comment",
                cx,
            );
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
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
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
                "登录后即可发布互动代码场景",
                "Sign in to publish an interactive code scene",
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
                            let scenes = sw.read(cx).current_code_scenes();
                            shell.sync_scenes_to_community_workspace(scenes, false, cx);
                            shell.show_toast(
                                tr_str(
                                    &lang,
                                    "代码场景已成功发布到动态",
                                    "Code scene published to Moments",
                                )
                                .to_string(),
                                2800,
                                cx,
                            );
                        }
                        Ok(Err(err)) => {
                            sw.update(cx, |w, wcx| w.on_publish_failed(err.to_string(), wcx));
                        }
                        Err(err) => {
                            sw.update(cx, |w, wcx| {
                                w.on_publish_failed(format!("publish task failed: {err}"), wcx)
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn fetch_scene_bundle_from_server(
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
        let sid_req = scene_id.clone();
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .get_scene_html_bundle(token.as_deref(), &sid_req)
                        .await
                })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    match res {
                        Ok(Ok(html_bundle)) => {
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
                        Ok(Err(err)) => {
                            sw.update(cx, |w, wcx| {
                                w.on_bundle_fetch_failed(&scene_id, err.to_string(), wcx);
                            });
                        }
                        Err(err) => {
                            sw.update(cx, |w, wcx| {
                                w.on_bundle_fetch_failed(
                                    &scene_id,
                                    format!("bundle fetch task failed: {err}"),
                                    wcx,
                                );
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }
}
