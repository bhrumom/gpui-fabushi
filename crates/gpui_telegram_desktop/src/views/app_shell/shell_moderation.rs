//! Unified Reporter-Quota Content Reporting & Moderation Overlay orchestration on `AppShell`.

use std::sync::Arc;

use gpui::{AsyncApp, Context, WeakEntity};
use gpui_telegram_proto::fabushi_scenes_contracts::CodeSceneFeedTab;
use gpui_telegram_proto::moderation_contracts::ModerationContentDomain;

use crate::i18n::tr_str;
use crate::views::content_hub::ContentHubSection;
use crate::views::content_hub::content_report_modal::{
    ContentReportModalState, format_moderation_error_for_ui,
};
use crate::views::shell::AppShell;

impl AppShell {
    /// Opens the unified Reporter-Quota Content Reporting modal for any public content item.
    pub fn open_content_report_modal(
        &mut self,
        domain: ModerationContentDomain,
        target_id: String,
        target_title: String,
        cx: &mut Context<Self>,
    ) {
        if target_id.trim().is_empty() {
            return;
        }
        if !self.require_auth_or_prompt_login(
            "登录后即可举报违规内容",
            "Sign in to report content",
            cx,
        ) {
            return;
        }
        self.clear_all_ime_preedits(cx);
        self.overlays.content_report_modal = Some(ContentReportModalState::new(
            domain,
            target_id,
            target_title,
        ));
        cx.notify();
    }

    /// Dismisses the unified Content Reporting modal and clears any transient IME preedit.
    pub fn close_content_report_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(mut modal) = self.overlays.content_report_modal.take() {
            modal.clear_ime_preedit();
            self.clear_all_ime_preedits(cx);
            cx.notify();
        }
    }

    /// Submits the active Content Report modal to `POST /api/v1/fabushi/moderation/report`
    /// using the signed-in reporter's official subscription quota.
    pub fn submit_content_report_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.overlays.content_report_modal.as_mut() else {
            return;
        };
        if modal.is_submitting || modal.result.is_some() {
            return;
        }
        let req = modal.build_request();
        let domain = modal.domain;
        let target_id = modal.target_id.clone();
        modal.is_submitting = true;
        modal.detail_focused = false;
        modal.error_message = None;
        modal.clear_ime_preedit();
        cx.notify();

        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let captured_gen = self.session_sync.account_generation();
        let lang_owned = self.active_lang_id().to_string();
        let is_zh = lang_owned.starts_with("zh");

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let join = tokio_handle
                .spawn(async move { client.submit_content_report(&req).await })
                .await;
            let outcome = match join {
                Ok(Ok(resp)) => Ok(resp),
                Ok(Err(err)) => Err(format_moderation_error_for_ui(&err.to_string(), is_zh)),
                Err(join_err) => Err(format!(
                    "{}: {join_err}",
                    tr_str(&lang_owned, "举报任务异常中断", "Report task interrupted")
                )),
            };
            let _ = weak.update(app, |shell, cx| {
                if !shell.session_sync.is_account_generation_current(captured_gen) {
                    return;
                }
                let matches_active = shell.overlays.content_report_modal.as_ref().is_some_and(
                    |m| m.domain == domain && m.target_id == target_id,
                );
                match outcome {
                    Ok(resp) => {
                        let taken_down = resp.takedown_applied;
                        if matches_active {
                            if let Some(m) = shell.overlays.content_report_modal.as_mut() {
                                m.is_submitting = false;
                                m.error_message = None;
                                m.result = Some(resp.clone());
                            }
                        }
                        if taken_down {
                            shell.refresh_surface_after_moderation_takedown(domain, cx);
                            shell.show_non_chat_toast(
                                tr_str(
                                    &lang_owned,
                                    "官方 AI 审核员已核实违规并立即下架该内容",
                                    "Official AI Reviewer confirmed violation and took down content",
                                ),
                                3400,
                                cx,
                            );
                        } else {
                            shell.show_non_chat_toast(
                                tr_str(
                                    &lang_owned,
                                    "官方 AI 审核员复核完成（未发现违规），结果已发送至消息列表",
                                    "Official AI review finished (no violation); details sent by @FabushiReviewBot",
                                ),
                                3400,
                                cx,
                            );
                        }
                    }
                    Err(err_msg) => {
                        if matches_active {
                            if let Some(m) = shell.overlays.content_report_modal.as_mut() {
                                m.is_submitting = false;
                                m.detail_focused = true;
                                m.error_message = Some(err_msg.clone());
                            }
                        }
                        shell.show_non_chat_toast(err_msg, 3600, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Refreshes the affected catalog or social feed immediately after a confirmed AI takedown.
    fn refresh_surface_after_moderation_takedown(
        &mut self,
        domain: ModerationContentDomain,
        cx: &mut Context<Self>,
    ) {
        match domain {
            ModerationContentDomain::Music => {
                self.refresh_content_hub_catalog(ContentHubSection::Music, cx);
                self.sync_moments_vertical_snapshots(cx);
            }
            ModerationContentDomain::Book => {
                self.refresh_content_hub_catalog(ContentHubSection::Books, cx);
                self.sync_moments_vertical_snapshots(cx);
            }
            ModerationContentDomain::Game => {
                self.refresh_content_hub_catalog(ContentHubSection::Games, cx);
                self.sync_moments_vertical_snapshots(cx);
            }
            ModerationContentDomain::MiniApp => {
                self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                self.sync_fapp_contributions(cx);
            }
            ModerationContentDomain::Product => {
                self.refresh_moments_shop_goods(cx);
            }
            ModerationContentDomain::Moment => {
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| {
                        w.sync_moments_from_server(wcx);
                    });
                }
            }
            ModerationContentDomain::CommunityPost => {
                if let Some(cw) = self.community_workspace.clone() {
                    cw.update(cx, |w, wcx| {
                        w.load_feed(wcx);
                    });
                }
            }
            ModerationContentDomain::CodeScene => {
                let tab = self
                    .scenes_workspace
                    .as_ref()
                    .map(|sw| sw.read(cx).state.active_tab)
                    .unwrap_or(CodeSceneFeedTab::ForYou);
                self.refresh_scenes_feed_from_server(tab, cx);
            }
            ModerationContentDomain::MarketplaceApp
            | ModerationContentDomain::AutomationApp => {
                self.refresh_content_hub_catalog(ContentHubSection::Marketplace, cx);
            }
        }
    }
}
