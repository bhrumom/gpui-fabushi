//! Multimodal Bot discovery, DM resolution, screenshot/prompt FIFO persistence, and turn dispatch
//! for **Fabushi Point and Chat (指向提问)**.

use std::collections::HashSet;

use base64::Engine as _;
use fabushi_harness::point_and_chat::{
    PointAndChatRegionContext, build_point_and_chat_structured_context,
};
use fabushi_ui_specs::point_and_chat::{AttachedScreenRegion, PointAndChatMode};
use gpui::{App, AsyncApp, Context, WeakEntity};
use gpui_telegram_agent::fabushi_bot::{FabushiBotProvisionSpec, OFFICIAL_DEFAULT_BOT_USER_ID};
use gpui_telegram_agent::hermes::HermesImageAttachment;
use gpui_telegram_client::net::http_client::AddContactHttpRequest;
use gpui_telegram_proto::CREATOR_STUDIO_BOT_USER_ID;
use gpui_telegram_proto::miniapp_contracts::BOTFATHER_USER_ID;

use crate::i18n::tr_str;
use crate::views::app_shell::shell_actions::peer_avatar_color;
use crate::views::app_shell::shell_bot_browser::LocalFabushiBotTarget;
use crate::views::app_shell::shell_state::PointAndChatCapturedRaw;
use crate::views::app_shell::shell_truth::format_authoritative_timestamp;
use crate::views::point_and_chat::{PointBotChoice, PointChatTurnItem};
use crate::views::shell::AppShell;

const MAX_VISION_IMAGES_PER_TURN: usize = 4;
const MAX_VISION_IMAGE_BYTES: usize = 6 * 1024 * 1024;
pub(crate) const FLAGSHIP_BOT_USERNAME: &str = "fabushi_bot";
const FLAGSHIP_BOT_DISPLAY_NAME: &str = "Fabushi AI";
const FLAGSHIP_BOT_ACCENT_HEX: u32 = 0x0A84FF;

/// Two-pass multimodal image packer: attaches every region's primary `target_png` first, then
/// appends optional surrounding `context_png` crops when `include_context_image` is enabled,
/// strictly capped at 4 PNG images (`<= 6 MiB` each).
pub(crate) fn build_point_and_chat_vision_images(
    raw_images: &[PointAndChatCapturedRaw],
    include_context_image: bool,
) -> Vec<HermesImageAttachment> {
    let mut out = Vec::new();
    for (idx, item) in raw_images.iter().enumerate() {
        if out.len() >= MAX_VISION_IMAGES_PER_TURN {
            break;
        }
        if item.target_png.is_empty() || item.target_png.len() > MAX_VISION_IMAGE_BYTES {
            continue;
        }
        out.push(HermesImageAttachment {
            mime_type: "image/png".to_string(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&item.target_png),
            filename: Some(format!("point-and-chat-target-{}.png", idx + 1)),
        });
    }
    if include_context_image && out.len() < MAX_VISION_IMAGES_PER_TURN {
        for (idx, item) in raw_images.iter().enumerate() {
            if out.len() >= MAX_VISION_IMAGES_PER_TURN {
                break;
            }
            let Some(ref ctx_png) = item.context_png else {
                continue;
            };
            if ctx_png.is_empty() || ctx_png.len() > MAX_VISION_IMAGE_BYTES {
                continue;
            }
            out.push(HermesImageAttachment {
                mime_type: "image/png".to_string(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(ctx_png),
                filename: Some(format!("point-and-chat-context-{}.png", idx + 1)),
            });
        }
    }
    out
}

/// Converts attached Layer-0 regions into Layer-1 [`PointAndChatRegionContext`] descriptors and
/// wraps them inside a cryptographic random-nonce untrusted-screen-context fence.
pub(crate) fn build_fenced_context_for_regions(regions: &[AttachedScreenRegion]) -> Vec<String> {
    if regions.is_empty() {
        return Vec::new();
    }
    let ctx_regions: Vec<PointAndChatRegionContext> = regions
        .iter()
        .map(|r| PointAndChatRegionContext {
            app_name: r.app_name.clone(),
            window_title: r.window_title.clone(),
            browser_url: r.browser_url.clone(),
            role: r.role.clone(),
            snippet: r.snippet.clone(),
            selection_rect: r.selection_rect.to_array(),
            window_bounds: r.window_bounds.map(|wb| wb.to_array()),
            width_px: r.width_px,
            height_px: r.height_px,
            ocr_text: r.ocr_text.clone(),
            ax_text: r.ax_text.clone(),
            is_marquee: r.is_marquee,
        })
        .collect();
    let fenced = build_point_and_chat_structured_context(&ctx_regions);
    if fenced.trim().is_empty() {
        Vec::new()
    } else {
        vec![fenced]
    }
}

fn region_compact_badge(region: &AttachedScreenRegion) -> String {
    let app = region.app_name.trim();
    let snip = region.snippet.trim();
    if !app.is_empty() && !snip.is_empty() {
        format!("{app} · {snip}")
    } else if !app.is_empty() {
        app.to_string()
    } else if !snip.is_empty() {
        snip.to_string()
    } else {
        format!("Region {}×{}", region.width_px, region.height_px)
    }
}

impl AppShell {
    /// Populates `PointAndChatSharedState.available_bots` from `self.miniapps.fabushi_bots` (with
    /// flagship `@fabushi_bot` fallback) and resolves the default selected Bot & DM `chat_id`.
    pub fn refresh_point_and_chat_bots(
        &mut self,
        ipc_bot_override: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        let mut choices: Vec<PointBotChoice> = Vec::new();
        let mut seen_ids: HashSet<i64> = HashSet::new();

        for fb in &self.miniapps.fabushi_bots {
            if fb.bot_user_id <= 0
                || fb.bot_user_id == BOTFATHER_USER_ID
                || fb.bot_user_id == CREATOR_STUDIO_BOT_USER_ID
                || !seen_ids.insert(fb.bot_user_id)
            {
                continue;
            }
            let uname = fb.username.trim().trim_start_matches('@').to_string();
            let display_name = if !fb.display_name.trim().is_empty() {
                fb.display_name.trim().to_string()
            } else if !uname.is_empty() {
                uname.clone()
            } else {
                format!("Bot #{}", fb.bot_user_id)
            };
            let is_default = fb.bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID
                || uname.eq_ignore_ascii_case(FLAGSHIP_BOT_USERNAME);
            let accent_hex = crate::components::avatar::parse_fabushi_hex_color(&fb.avatar_color)
                .unwrap_or_else(|| {
                    if is_default {
                        FLAGSHIP_BOT_ACCENT_HEX
                    } else {
                        peer_avatar_color(fb.bot_user_id.max(1) as u64)
                    }
                });
            let subtitle = if !fb.title.trim().is_empty() {
                fb.title.trim().to_string()
            } else if !uname.is_empty() {
                format!("@{uname}")
            } else {
                String::new()
            };
            choices.push(PointBotChoice {
                user_id: fb.bot_user_id,
                username: uname,
                display_name,
                subtitle,
                accent_hex,
                is_default,
            });
        }

        for rc in self.session_sync.rich_chats_by_id.values() {
            if !rc.is_bot || rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3 | 5) {
                continue;
            }
            let Some(pid_u64) = rc.peer_user_id.filter(|&id| id > 0) else {
                continue;
            };
            let pid = pid_u64 as i64;
            if pid == BOTFATHER_USER_ID
                || pid == CREATOR_STUDIO_BOT_USER_ID
                || !seen_ids.insert(pid)
            {
                continue;
            }
            let uname = rc
                .peer_username
                .as_deref()
                .or(rc.username.as_deref())
                .map(|u| u.trim().trim_start_matches('@').to_string())
                .unwrap_or_default();
            if uname.eq_ignore_ascii_case("botfather")
                || uname.eq_ignore_ascii_case("creatorstudiobot")
            {
                continue;
            }
            let display_name = rc
                .peer_display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| rc.title.trim())
                .to_string();
            let is_default =
                pid == OFFICIAL_DEFAULT_BOT_USER_ID || uname.eq_ignore_ascii_case(FLAGSHIP_BOT_USERNAME);
            choices.push(PointBotChoice {
                user_id: pid,
                username: uname.clone(),
                display_name: if display_name.is_empty() {
                    FLAGSHIP_BOT_DISPLAY_NAME.to_string()
                } else {
                    display_name
                },
                subtitle: if uname.is_empty() {
                    String::new()
                } else {
                    format!("@{uname}")
                },
                accent_hex: if is_default {
                    FLAGSHIP_BOT_ACCENT_HEX
                } else {
                    peer_avatar_color(pid_u64)
                },
                is_default,
            });
        }

        if !choices.iter().any(|c| c.is_default) && seen_ids.insert(OFFICIAL_DEFAULT_BOT_USER_ID) {
            choices.insert(
                0,
                PointBotChoice {
                    user_id: OFFICIAL_DEFAULT_BOT_USER_ID,
                    username: FLAGSHIP_BOT_USERNAME.to_string(),
                    display_name: FLAGSHIP_BOT_DISPLAY_NAME.to_string(),
                    subtitle: format!("@{FLAGSHIP_BOT_USERNAME}"),
                    accent_hex: FLAGSHIP_BOT_ACCENT_HEX,
                    is_default: true,
                },
            );
        }

        choices.sort_by_key(|c| (!c.is_default, c.user_id));

        let currently_open_bot_id = self
            .stage
            .read(cx)
            .active_chat_id
            .and_then(|cid| self.resolve_fabushi_bot_target(cid, cx))
            .map(|t| t.bot_user_id);
        let existing_selected = self.point_and_chat.shared.read().selected_bot_user_id;
        let last_pref_bot = self.preferences.point_and_chat_last_bot_user_id;

        let pick_if_valid =
            |cand: Option<i64>| cand.filter(|id| choices.iter().any(|c| c.user_id == *id));
        let resolved_bot_id = pick_if_valid(ipc_bot_override)
            .or_else(|| pick_if_valid(existing_selected))
            .or_else(|| pick_if_valid(last_pref_bot))
            .or_else(|| pick_if_valid(currently_open_bot_id))
            .or_else(|| choices.iter().find(|c| c.is_default).map(|c| c.user_id))
            .or_else(|| choices.first().map(|c| c.user_id));

        if let Some(bot_id) = resolved_bot_id {
            self.point_and_chat.active_chat_id = self.resolve_bot_dm_chat_id(bot_id, cx);
        }

        let mut guard = self.point_and_chat.shared.write();
        guard.available_bots = choices;
        guard.selected_bot_user_id = resolved_bot_id;
        guard.notify_changed();
    }

    pub(crate) fn resolve_bot_dm_chat_id(&self, bot_user_id: i64, cx: &App) -> Option<u64> {
        if bot_user_id <= 0 {
            return None;
        }
        if let Some(cid) = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|fb| fb.bot_user_id == bot_user_id)
            .and_then(|fb| fb.companion_chat_id)
            .filter(|&cid| cid > 0)
        {
            return Some(cid as u64);
        }
        let target_uname = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|fb| fb.bot_user_id == bot_user_id)
            .map(|fb| fb.username.trim().trim_start_matches('@').to_string())
            .filter(|u| !u.is_empty())
            .or_else(|| {
                (bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID)
                    .then(|| FLAGSHIP_BOT_USERNAME.to_string())
            });
        for (&cid, rc) in &self.session_sync.rich_chats_by_id {
            if rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3 | 5) {
                continue;
            }
            if rc.peer_user_id == Some(bot_user_id as u64) {
                return Some(cid);
            }
            if let Some(ref want_u) = target_uname {
                let rc_u = rc
                    .peer_username
                    .as_deref()
                    .or(rc.username.as_deref())
                    .map(|u| u.trim().trim_start_matches('@'));
                if rc_u.is_some_and(|u| u.eq_ignore_ascii_case(want_u)) {
                    return Some(cid);
                }
            }
        }
        for (&cid, &pid) in &self.session_sync.chat_peer_user_ids {
            if pid == bot_user_id as u64 {
                return Some(cid);
            }
        }
        if bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID {
            let sb = self.sidebar.read(cx);
            if let Some(dlg) = sb
                .dialogs
                .iter()
                .find(|d| (700_000_000..750_000_000).contains(&d.id))
            {
                return Some(dlg.id);
            }
        }
        None
    }

    fn resolve_bot_choice_by_id(&self, bot_user_id: i64) -> Option<PointBotChoice> {
        self.point_and_chat
            .shared
            .read()
            .available_bots
            .iter()
            .find(|b| b.user_id == bot_user_id)
            .cloned()
    }

    fn build_point_and_chat_bot_target(
        &self,
        bot_user_id: i64,
        chat_id: Option<u64>,
        cx: &App,
    ) -> LocalFabushiBotTarget {
        if let Some(cid) = chat_id {
            if let Some(existing) = self.resolve_fabushi_bot_target(cid, cx) {
                if existing.bot_user_id == bot_user_id {
                    return existing;
                }
            }
        }
        if let Some(fb) = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|fb| fb.bot_user_id == bot_user_id)
        {
            let bot_u64 = fb.bot_user_id.max(0) as u64;
            let comp_prof = self.computers.bot_profiles.get(&bot_u64);
            let pref_model = match comp_prof {
                Some(p) if !p.preferred_model.trim().is_empty() => p.preferred_model.trim(),
                Some(p) if p.updated_at_ms > 0 => "",
                _ => fb.preferred_model.trim(),
            };
            return LocalFabushiBotTarget {
                bot_user_id: fb.bot_user_id,
                display_name: if fb.display_name.trim().is_empty() {
                    fb.username.clone()
                } else {
                    fb.display_name.clone()
                },
                provision_spec: Some(FabushiBotProvisionSpec {
                    bot_user_id: fb.bot_user_id,
                    owner_user_id: fb.owner_user_id,
                    username: fb.username.clone(),
                    display_name: fb.display_name.clone(),
                    description: fb.description.clone(),
                    title: fb.title.clone(),
                    agent_id: (!fb.agent_id.trim().is_empty()).then(|| fb.agent_id.clone()),
                    avatar_shape: (!fb.avatar_shape.trim().is_empty())
                        .then(|| fb.avatar_shape.clone()),
                    avatar_color: (!fb.avatar_color.trim().is_empty())
                        .then(|| fb.avatar_color.clone()),
                    preferred_model: (!pref_model.is_empty()
                        && !crate::views::drawer::InspectorAiModelCatalog::is_placeholder_model(
                            pref_model,
                        ))
                    .then(|| pref_model.to_string()),
                    thinking_level: (!fb.thinking_level.trim().is_empty())
                        .then(|| fb.thinking_level.clone()),
                    approval_mode: (!fb.approval_mode.trim().is_empty())
                        .then(|| fb.approval_mode.clone()),
                    toolset_preset: (!fb.toolset_preset.trim().is_empty())
                        .then(|| fb.toolset_preset.clone()),
                    commands: Vec::new(),
                    inline_mode_enabled: false,
                }),
            };
        }
        let choice = self.resolve_bot_choice_by_id(bot_user_id);
        LocalFabushiBotTarget {
            bot_user_id,
            display_name: choice
                .map(|c| c.display_name)
                .unwrap_or_else(|| FLAGSHIP_BOT_DISPLAY_NAME.to_string()),
            provision_spec: None,
        }
    }

    /// Updates selected target Bot, persists `point_and_chat_last_bot_user_id`, and rebinds DM chat.
    pub fn handle_point_and_chat_select_bot(
        &mut self,
        bot_user_id: i64,
        cx: &mut Context<Self>,
    ) {
        if bot_user_id <= 0 {
            return;
        }
        if self.point_and_chat.shared.read().selected_bot_user_id != Some(bot_user_id) {
            self.point_and_chat.sent_region_ids.clear();
        }
        self.point_and_chat.active_chat_id = self.resolve_bot_dm_chat_id(bot_user_id, cx);
        {
            let mut guard = self.point_and_chat.shared.write();
            guard.selected_bot_user_id = Some(bot_user_id);
            guard.notify_changed();
        }
        if self.preferences.point_and_chat_last_bot_user_id != Some(bot_user_id) {
            self.update_preferences(cx, |p| p.point_and_chat_last_bot_user_id = Some(bot_user_id));
        }
    }

    /// Submits a multimodal Point and Chat prompt to the selected Bot's real DM thread and streams
    /// deltas, tool progress, and live approval cards back into `PointAndChatSharedState`.
    pub fn handle_point_and_chat_submit_prompt(
        &mut self,
        raw_prompt: String,
        bot_user_id: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        let prompt = raw_prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        let lang = self.active_lang_id().to_string();

        if self.session_sync.user_id.is_none() || self.capture_client_fence().is_none() {
            let msg = tr_str(
                &lang,
                "请先登录 Fabushi 账号后再发送指向提问。",
                "Please sign in to Fabushi before sending a Point and Chat question.",
            )
            .to_string();
            self.show_point_popover_error(msg, false, None, cx);
            return;
        }
        if !self.can_run_local_fabushi_turn(cx) && !self.is_local_fabushi_bootstrap_pending(cx) {
            let msg = tr_str(
                &lang,
                "尚未配置可用的本机 AI 模型。请打开「AI 供应商设置」连接支持视觉理解的模型。",
                "No local AI provider is configured yet. Open Provider Settings to connect a vision-capable model.",
            )
            .to_string();
            self.show_point_popover_error(msg, true, None, cx);
            return;
        }

        let resolved_bot_id = bot_user_id
            .or_else(|| self.point_and_chat.shared.read().selected_bot().map(|b| b.user_id))
            .unwrap_or(OFFICIAL_DEFAULT_BOT_USER_ID);
        if self.preferences.point_and_chat_last_bot_user_id != Some(resolved_bot_id) {
            self.update_preferences(cx, |p| {
                p.point_and_chat_last_bot_user_id = Some(resolved_bot_id)
            });
        }

        let unsent_regions: Vec<AttachedScreenRegion> = self
            .point_and_chat
            .machine
            .attached_regions()
            .iter()
            .filter(|r| !self.point_and_chat.sent_region_ids.contains(&r.id))
            .cloned()
            .collect();
        let unsent_ids: HashSet<String> = unsent_regions.iter().map(|r| r.id.clone()).collect();
        let unsent_raw: Vec<PointAndChatCapturedRaw> = self
            .point_and_chat
            .captured_raw_images
            .iter()
            .filter(|img| unsent_ids.contains(&img.region_id))
            .cloned()
            .collect();

        let vision_images = build_point_and_chat_vision_images(
            &unsent_raw,
            self.preferences.point_and_chat_include_context_image,
        );
        let structured_context = build_fenced_context_for_regions(&unsent_regions);
        let attachment_labels: Vec<String> =
            unsent_regions.iter().map(region_compact_badge).collect();
        let primary_photo_raw = unsent_raw.first().cloned();
        for id in unsent_ids {
            self.point_and_chat.sent_region_ids.insert(id);
        }

        self.point_and_chat.next_turn_item_seq =
            self.point_and_chat.next_turn_item_seq.wrapping_add(1);
        let user_item_id = format!("pt-user-{}", self.point_and_chat.next_turn_item_seq);
        self.point_and_chat.next_turn_item_seq =
            self.point_and_chat.next_turn_item_seq.wrapping_add(1);
        let assistant_item_id = format!("pt-bot-{}", self.point_and_chat.next_turn_item_seq);
        let ts_label = format_authoritative_timestamp(Some(chrono::Utc::now().timestamp_millis()));

        self.point_and_chat.machine.set_streaming(true);
        self.point_and_chat.machine.set_pending_approval(false);
        {
            let mut guard = self.point_and_chat.shared.write();
            guard.selected_bot_user_id = Some(resolved_bot_id);
            guard.mode = PointAndChatMode::Streaming;
            guard.error_message = None;
            guard.error_needs_provider_settings = false;
            guard.pending_approval = None;
            guard.active_progress_label = Some(
                tr_str(&lang, "正在分析屏幕画面…", "Analyzing screen region…").to_string(),
            );
            guard.turns.push(PointChatTurnItem {
                id: user_item_id,
                is_user: true,
                text: prompt.clone(),
                attachment_labels,
                is_streaming: false,
                timestamp_label: ts_label.clone(),
            });
            guard.turns.push(PointChatTurnItem {
                id: assistant_item_id.clone(),
                is_user: false,
                text: String::new(),
                attachment_labels: Vec::new(),
                is_streaming: true,
                timestamp_label: ts_label,
            });
            guard.notify_changed();
        }

        if let Some(chat_id) = self.resolve_bot_dm_chat_id(resolved_bot_id, cx) {
            self.dispatch_point_and_chat_turn_to_chat(
                chat_id,
                resolved_bot_id,
                prompt,
                primary_photo_raw,
                vision_images,
                structured_context,
                assistant_item_id,
                cx,
            );
            return;
        }

        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let choice = self.resolve_bot_choice_by_id(resolved_bot_id);
        let bot_username = choice
            .as_ref()
            .map(|c| c.username.clone())
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| FLAGSHIP_BOT_USERNAME.to_string());
        let bot_title = choice
            .as_ref()
            .map(|c| c.display_name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| FLAGSHIP_BOT_DISPLAY_NAME.to_string());
        let req = AddContactHttpRequest {
            first_name: bot_title,
            last_name: None,
            username: Some(bot_username),
            phone: None,
            is_bot: true,
            bot_system_prompt: None,
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence.client.http_client.add_contact(&fence.token, req).await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(resp) if resp.chat_id > 0 => {
                        shell
                            .session_sync
                            .chat_peer_user_ids
                            .insert(resp.chat_id, resp.user_id);
                        shell.point_and_chat.active_chat_id = Some(resp.chat_id);
                        shell.dispatch_point_and_chat_turn_to_chat(
                            resp.chat_id,
                            resolved_bot_id,
                            prompt,
                            primary_photo_raw,
                            vision_images,
                            structured_context,
                            assistant_item_id,
                            cx,
                        );
                    }
                    Ok(_) => {
                        shell.mirror_point_and_chat_turn_error(
                            0,
                            None,
                            tr_str(
                                shell.active_lang_id(),
                                "无法创建该 Bot 的对话会话，请稍后重试。",
                                "Could not open DM session for this Bot. Please retry.",
                            ),
                            false,
                        );
                    }
                    Err(err) => {
                        shell.mirror_point_and_chat_turn_error(0, None, &err.to_string(), false);
                    }
                }
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_point_and_chat_turn_to_chat(
        &mut self,
        chat_id: u64,
        bot_user_id: i64,
        prompt: String,
        primary_photo_raw: Option<PointAndChatCapturedRaw>,
        vision_images: Vec<HermesImageAttachment>,
        structured_context: Vec<String>,
        assistant_item_id: String,
        cx: &mut Context<Self>,
    ) {
        self.point_and_chat.active_chat_id = Some(chat_id);
        let target = self.build_point_and_chat_bot_target(bot_user_id, Some(chat_id), cx);

        self.persist_point_and_chat_user_message(chat_id, &prompt, primary_photo_raw, cx);
        self.spawn_local_fabushi_turn_or_wait_bootstrap_for_point_and_chat(
            chat_id,
            target,
            prompt,
            vision_images,
            structured_context,
            assistant_item_id,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_image_packer_prioritizes_targets_and_caps_at_four() {
        let raw = vec![
            PointAndChatCapturedRaw {
                region_id: "r1".into(),
                target_png: vec![1, 2, 3],
                target_width: 100,
                target_height: 80,
                context_png: Some(vec![9, 9]),
            },
            PointAndChatCapturedRaw {
                region_id: "r2".into(),
                target_png: vec![4, 5, 6],
                target_width: 120,
                target_height: 90,
                context_png: Some(vec![8, 8]),
            },
            PointAndChatCapturedRaw {
                region_id: "r3".into(),
                target_png: vec![7, 8, 9],
                target_width: 120,
                target_height: 90,
                context_png: Some(vec![7, 7]),
            },
        ];

        let with_ctx = build_point_and_chat_vision_images(&raw, true);
        assert_eq!(with_ctx.len(), 4);
        assert_eq!(with_ctx[0].filename.as_deref(), Some("point-and-chat-target-1.png"));
        assert_eq!(with_ctx[1].filename.as_deref(), Some("point-and-chat-target-2.png"));
        assert_eq!(with_ctx[2].filename.as_deref(), Some("point-and-chat-target-3.png"));
        assert_eq!(with_ctx[3].filename.as_deref(), Some("point-and-chat-context-1.png"));

        let without_ctx = build_point_and_chat_vision_images(&raw, false);
        assert_eq!(without_ctx.len(), 3);
        assert!(without_ctx.iter().all(|a| a.mime_type == "image/png"));
    }
}
